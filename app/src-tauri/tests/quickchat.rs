//! The quick-chat coordinator end to end (RLY-3-6).
//!
//! `runtime::quickchat`'s own unit tests cover the parser and the summaries. What is here is the
//! loop: what it asks, in what order, what it records, and what it refuses — all the things that
//! only exist once the model, the tracker and the event log are wired together.
//!
//! Every case is a way the move from the browser to the app could go wrong:
//!
//!  1. a turn produces the events a browser has to see, **in order**, and the proposal at the end;
//!  2. a proposal is applied once — a second decision is `permission_already_decided`, whichever
//!     tab sends it;
//!  3. two tabs sending the same `commandId` for `quick.start-issue-work` dispatch **one** job;
//!  4. `quick.navigate` carries the tab that asked, so the other tab can ignore it;
//!  5. `conversation.interrupt` stops a loop mid-way rather than at the next answer;
//!  6. the step cap ends the turn with `runtime.error { code: "quick_step_cap" }`;
//!  7. no event carries the tracker token or an absolute path;
//!  8. a decision reaches **both** tabs as one `quick.decided`, and the refused second answer adds
//!     no second one (RLY-5-2);
//!  9. an apply the tracker refused settles nothing — the claim is released, both tabs are told, and
//!     the next press is a real attempt (RLY-5-2 follow-up).
//!
//! The model and the tracker are fakes; the runtime context, the event log, the conversation rows
//! and the storage are the real thing.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use simple_issue_tracker_relay_lib::runtime::outbox::{EventLog, CURSOR_START};
use simple_issue_tracker_relay_lib::runtime::permissions::{Gate, PermissionTable, RaisedPermission};
use simple_issue_tracker_relay_lib::runtime::protocol::{Decision, PermissionOption};
use simple_issue_tracker_relay_lib::runtime::quickchat::{
    ApplyRequest, AppliedChange, CloseRunRequest, IntentOutcome, IntentRequest, IssueWorkSpec,
    JobDispatcher, ModelRunner, ModelTurn, OpenRunRequest, OpenedRun, PromptInput, ProposalRecord,
    QuickChat, QuickConfig, QuickFuture, ToolSpec, TrackerApi, TrackerApiError,
};
use simple_issue_tracker_relay_lib::runtime::test_ctx::InMemoryRuntimeContext;
use simple_issue_tracker_relay_lib::runtime::turns::{self, ConversationRow};
use simple_issue_tracker_relay_lib::runtime::RuntimeContext;
use simple_issue_tracker_relay_lib::storage::secrets::{SecretScope, SecretStore, NAME_LOGIN_TOKEN};

const CONV: &str = "conv_eBDSuDrJ2V6vMAmsykyHJg";
/// The login this app made to that server. Never an event field — case 7 is the assertion.
const TOKEN: &str = "jwt-for-a-very-secret-login";
/// A directory on this machine. Design §5 keeps these off the protocol in both directions.
const LOCAL_PATH: &str = "/Users/someone/work/issue-tracker";

// ---------------------------------------------------------------------------
// The fake model
// ---------------------------------------------------------------------------

/// A scripted runner: one reply per step, in order, and whatever is asked past the end repeats the
/// last line. Records what it was sent, which is how the prompt shape is checked.
struct ScriptedModel {
    replies: Mutex<Vec<String>>,
    seen: Mutex<Vec<ModelTurn>>,
    /// Held open until released, so a test can interrupt a turn that is genuinely mid-flight.
    hold: Mutex<Option<tokio::sync::watch::Receiver<bool>>>,
    interrupts: AtomicUsize,
}

impl ScriptedModel {
    fn new(replies: &[&str]) -> Arc<ScriptedModel> {
        Arc::new(ScriptedModel {
            replies: Mutex::new(replies.iter().map(|s| s.to_string()).collect()),
            seen: Mutex::new(Vec::new()),
            hold: Mutex::new(None),
            interrupts: AtomicUsize::new(0),
        })
    }

    fn holding(replies: &[&str], gate: tokio::sync::watch::Receiver<bool>) -> Arc<ScriptedModel> {
        let model = ScriptedModel::new(replies);
        *model.hold.lock().expect("hold") = Some(gate);
        model
    }

    fn prompts(&self) -> Vec<String> {
        self.seen.lock().expect("seen").iter().map(|t| t.prompt.clone()).collect()
    }

    fn calls(&self) -> usize {
        self.seen.lock().expect("seen").len()
    }
}

impl ModelRunner for ScriptedModel {
    fn send<'a>(&'a self, turn: ModelTurn) -> QuickFuture<'a, Result<String, String>> {
        Box::pin(async move {
            // Recorded **before** the gate: a test that wants to interrupt a call in flight has to
            // be able to see that the loop is in one.
            let index = {
                let mut seen = self.seen.lock().expect("seen");
                seen.push(turn);
                seen.len() - 1
            };
            let gate = self.hold.lock().expect("hold").clone();
            if let Some(mut gate) = gate {
                if !*gate.borrow_and_update() {
                    let _ = gate.changed().await;
                }
            }
            let replies = self.replies.lock().expect("replies");
            Ok(replies
                .get(index)
                .or_else(|| replies.last())
                .cloned()
                .unwrap_or_default())
        })
    }

    fn interrupt<'a>(&'a self, _deployment_id: String, _conversation_id: String) -> QuickFuture<'a, ()> {
        self.interrupts.fetch_add(1, Ordering::SeqCst);
        Box::pin(async {})
    }
}

// ---------------------------------------------------------------------------
// The fake tracker
// ---------------------------------------------------------------------------

#[derive(Default)]
struct TrackerState {
    intents: Vec<IntentRequest>,
    closes: Vec<CloseRunRequest>,
    applies: Vec<ApplyRequest>,
    opens: Vec<OpenRunRequest>,
}

struct FakeTracker {
    state: Mutex<TrackerState>,
    /// What each intent answers, by tool name. Anything unlisted answers `{}`.
    answers: Mutex<HashMap<String, IntentOutcome>>,
    proposals: Mutex<Vec<ProposalRecord>>,
    applied: Mutex<Vec<AppliedChange>>,
    tool_limit_after: Mutex<Option<usize>>,
    /// How many of the next `/approve` calls refuse. The server being down for one press is the
    /// ordinary case behind "a claim is not an outcome" (RLY-5-2).
    apply_failures: Mutex<usize>,
}

impl FakeTracker {
    fn new() -> Arc<FakeTracker> {
        Arc::new(FakeTracker {
            state: Mutex::new(TrackerState::default()),
            answers: Mutex::new(HashMap::new()),
            proposals: Mutex::new(Vec::new()),
            applied: Mutex::new(Vec::new()),
            tool_limit_after: Mutex::new(None),
            apply_failures: Mutex::new(0),
        })
    }

    fn answer(&self, tool: &str, result: serde_json::Value, awaiting_approval: bool) {
        self.answers.lock().expect("answers").insert(
            tool.to_string(),
            IntentOutcome { result, awaiting_approval },
        );
    }

    fn hold(&self, proposals: Vec<ProposalRecord>) {
        *self.proposals.lock().expect("proposals") = proposals;
    }

    fn apply_result(&self, applied: Vec<AppliedChange>) {
        *self.applied.lock().expect("applied") = applied;
    }

    /// The next `n` approvals fail; after that the tracker works again.
    fn fail_next_applies(&self, n: usize) {
        *self.apply_failures.lock().expect("apply failures") = n;
    }

    fn intents(&self) -> Vec<IntentRequest> {
        self.state.lock().expect("tracker").intents.clone()
    }

    fn closes(&self) -> Vec<CloseRunRequest> {
        self.state.lock().expect("tracker").closes.clone()
    }

    fn applies(&self) -> Vec<ApplyRequest> {
        self.state.lock().expect("tracker").applies.clone()
    }

    fn opens(&self) -> Vec<OpenRunRequest> {
        self.state.lock().expect("tracker").opens.clone()
    }
}

impl TrackerApi for FakeTracker {
    fn open_run<'a>(&'a self, request: OpenRunRequest) -> QuickFuture<'a, Result<OpenedRun, TrackerApiError>> {
        Box::pin(async move {
            self.state.lock().expect("tracker").opens.push(request);
            Ok(OpenedRun {
                run_id: Some("run_1".into()),
                system_prompt: "너는 이슈 트래커 도우미다".into(),
                tools: vec![ToolSpec {
                    name: "search_issues".into(),
                    description: "이슈를 찾는다".into(),
                    input_schema: serde_json::json!({ "type": "object" }),
                }],
            })
        })
    }

    fn call_intent<'a>(&'a self, request: IntentRequest) -> QuickFuture<'a, Result<IntentOutcome, TrackerApiError>> {
        Box::pin(async move {
            let count = {
                let mut state = self.state.lock().expect("tracker");
                state.intents.push(request.clone());
                state.intents.len()
            };
            if self
                .tool_limit_after
                .lock()
                .expect("limit")
                .is_some_and(|after| count > after)
            {
                return Err(TrackerApiError::Refused {
                    status: 400,
                    code: Some("RUN_TOOL_LIMIT".into()),
                    message: "이 실행의 도구 호출 한도를 넘었습니다".into(),
                });
            }
            Ok(self
                .answers
                .lock()
                .expect("answers")
                .get(&request.intent)
                .cloned()
                .unwrap_or(IntentOutcome {
                    result: serde_json::json!({}),
                    awaiting_approval: false,
                }))
        })
    }

    fn close_run<'a>(&'a self, request: CloseRunRequest) -> QuickFuture<'a, Result<Vec<ProposalRecord>, TrackerApiError>> {
        Box::pin(async move {
            self.state.lock().expect("tracker").closes.push(request);
            Ok(self.proposals.lock().expect("proposals").clone())
        })
    }

    fn apply_run<'a>(&'a self, request: ApplyRequest) -> QuickFuture<'a, Result<Vec<AppliedChange>, TrackerApiError>> {
        Box::pin(async move {
            self.state.lock().expect("tracker").applies.push(request);
            {
                let mut left = self.apply_failures.lock().expect("apply failures");
                if *left > 0 {
                    *left -= 1;
                    return Err(TrackerApiError::Refused {
                        status: 502,
                        code: None,
                        message: "승인 서버에 연결할 수 없습니다".into(),
                    });
                }
            }
            Ok(self.applied.lock().expect("applied").clone())
        })
    }
}

// ---------------------------------------------------------------------------
// The fake launcher
// ---------------------------------------------------------------------------

#[derive(Default)]
struct FakeJobs {
    dispatched: Mutex<Vec<IssueWorkSpec>>,
}

impl FakeJobs {
    fn new() -> Arc<FakeJobs> {
        Arc::new(FakeJobs::default())
    }

    fn dispatched(&self) -> Vec<IssueWorkSpec> {
        self.dispatched.lock().expect("jobs").clone()
    }
}

impl JobDispatcher for FakeJobs {
    fn dispatch<'a>(&'a self, spec: IssueWorkSpec) -> QuickFuture<'a, Result<String, String>> {
        Box::pin(async move {
            let mut jobs = self.dispatched.lock().expect("jobs");
            jobs.push(spec);
            Ok(format!("job_{}", jobs.len()))
        })
    }
}

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

struct Harness {
    ctx: Arc<InMemoryRuntimeContext>,
    quick: Arc<QuickChat>,
    tracker: Arc<FakeTracker>,
    model: Arc<ScriptedModel>,
    jobs: Arc<FakeJobs>,
    deployment: String,
}

impl Harness {
    fn build(deployment: &str, model: Arc<ScriptedModel>, config: QuickConfig) -> Harness {
        let ctx = Arc::new(InMemoryRuntimeContext::new());
        ctx.register_deployment(deployment);
        // The credential of the account the conversation runs as (IST-75).
        ctx.secret_store()
            .put(
                SecretScope::Deployment(deployment),
                &format!("{NAME_LOGIN_TOKEN}/u_alice"),
                TOKEN,
            )
            .expect("store the login");
        turns::create(
            ctx.as_ref(),
            &ConversationRow {
                deployment_id: deployment.to_string(),
                conversation_id: CONV.to_string(),
                kind: "quick".into(),
                project_id: None,
                issue_id: None,
                revision: 1,
                generation: 1,
            },
        )
        .expect("create the conversation");
        simple_issue_tracker_relay_lib::runtime::conversations::set_account(
            ctx.as_ref(),
            deployment,
            CONV,
            "u_alice",
        )
        .expect("the conversation's account");

        let tracker = FakeTracker::new();
        let jobs = FakeJobs::new();
        let quick = Arc::new(QuickChat::with_config(
            Arc::clone(&ctx) as Arc<dyn RuntimeContext>,
            Arc::clone(&tracker) as Arc<dyn TrackerApi>,
            Arc::clone(&model) as Arc<dyn ModelRunner>,
            Arc::clone(&jobs) as Arc<dyn JobDispatcher>,
            config,
        ));
        Harness {
            ctx,
            quick,
            tracker,
            model,
            jobs,
            deployment: deployment.to_string(),
        }
    }

    fn new(deployment: &str, replies: &[&str]) -> Harness {
        Harness::build(deployment, ScriptedModel::new(replies), QuickConfig::default())
    }

    async fn ask(&self, command_id: &str, text: &str, tab: Option<&str>) {
        self.quick
            .prompt(
                &self.deployment,
                CONV,
                PromptInput {
                    command_id: command_id.into(),
                    text: text.into(),
                    browser_tab_id: tab.map(str::to_string),
                },
            )
            .expect("the prompt is accepted");
        assert!(
            self.quick
                .wait_for_idle(&self.deployment, CONV, Duration::from_secs(5))
                .await,
            "the turn did not finish"
        );
    }

    /// Every event the conversation recorded, oldest first, as `(type, payload)`.
    fn events(&self) -> Vec<(String, serde_json::Value)> {
        EventLog::new(Arc::clone(&self.ctx) as Arc<dyn RuntimeContext>)
            .events_after(&self.deployment, CONV, 1, CURSOR_START)
            .expect("read the events")
            .into_iter()
            .map(|e| (e.kind, e.payload))
            .collect()
    }

    fn types(&self) -> Vec<String> {
        self.events().into_iter().map(|(kind, _)| kind).collect()
    }

    fn first(&self, kind: &str) -> serde_json::Value {
        self.events()
            .into_iter()
            .find(|(k, _)| k == kind)
            .unwrap_or_else(|| panic!("no {kind} among {:?}", self.types()))
            .1
    }
}

/// One browser tab's view of the conversation (RLY-5-2).
///
/// Two tabs of one browser share the key, the session and the conversation; what they do not share
/// is a cursor. So a "tab" here is a cursor over the same event log, read the way `poll.ts` reads
/// it — which is what makes "both tabs saw it" a statement about the log rather than about a
/// subscription list the app does not keep.
struct Tab<'a> {
    harness: &'a Harness,
    cursor: i64,
}

impl<'a> Tab<'a> {
    fn attach(harness: &'a Harness) -> Tab<'a> {
        Tab { harness, cursor: CURSOR_START }
    }

    /// Everything recorded since this tab last polled, as `(type, payload)`.
    fn poll(&mut self) -> Vec<(String, serde_json::Value)> {
        let events = EventLog::new(Arc::clone(&self.harness.ctx) as Arc<dyn RuntimeContext>)
            .events_after(&self.harness.deployment, CONV, 1, self.cursor)
            .expect("read the events");
        if let Some(last) = events.last() {
            self.cursor = last.seq as i64;
        }
        events.into_iter().map(|e| (e.kind, e.payload)).collect()
    }

    /// The `quick.decided` events this tab has been handed since it last polled.
    fn decided(&mut self) -> Vec<serde_json::Value> {
        self.poll()
            .into_iter()
            .filter(|(kind, _)| kind == "quick.decided")
            .map(|(_, payload)| payload)
            .collect()
    }
}

/// The script the ticket names: text, a `search_issues` call, text, and a held `create_issue`.
fn tool_call(tool: &str, input: serde_json::Value) -> String {
    serde_json::json!({ "tool": tool, "input": input }).to_string()
}

// ---------------------------------------------------------------------------
// 1. The turn
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_turn_runs_the_loop_and_records_its_events_in_order() {
    let harness = Harness::new(
        "https://issue.example-quick-1.test",
        &[
            &format!("먼저 찾아볼게요.\n{}", tool_call("search_issues", serde_json::json!({ "keyword": "토큰" }))),
            "세 건 있습니다. 하나로 묶어 등록해 두었습니다.",
        ],
    );
    harness
        .tracker
        .answer("search_issues", serde_json::json!({ "items": [1, 2, 3] }), false);
    harness.tracker.hold(vec![ProposalRecord {
        tool: "create_issue".into(),
        input: serde_json::json!({ "title": "토큰 만료 재로그인" }),
        preview: serde_json::json!({ "title": "토큰 만료 재로그인", "reversible": true }),
    }]);

    harness.ask("cmd_1", "토큰 만료 흐름 정리해줘", Some("tab-a")).await;

    assert_eq!(
        harness.types(),
        vec![
            "turn.started",
            // The prose the model wrote alongside the call — kept, as the browser loop kept it.
            "conversation.delta",
            "quick.tool-result",
            // The answer.
            "conversation.delta",
            "quick.proposal",
            "turn.ended",
        ],
        "the browser has to be able to draw the turn from this alone"
    );

    // The loop asked the server to open the run before it asked the model anything.
    assert_eq!(harness.tracker.opens().len(), 1);
    assert_eq!(harness.tracker.opens()[0].question, "토큰 만료 흐름 정리해줘");

    // Step 0 carries the preamble and the catalogue; step 1 carries the tool result.
    let prompts = harness.model.prompts();
    assert_eq!(prompts.len(), 2);
    assert!(prompts[0].contains("너는 이슈 트래커 도우미다"));
    assert!(prompts[0].contains("### search_issues"));
    assert!(prompts[0].contains("[user] 토큰 만료 흐름 정리해줘"));
    assert!(prompts[1].starts_with("[tool_result]"), "{}", prompts[1]);

    let intents = harness.tracker.intents();
    assert_eq!(intents.len(), 1);
    assert_eq!(intents[0].intent, "search_issues");
    assert_eq!(intents[0].run_id.as_deref(), Some("run_1"));
    assert!(
        !intents[0].idempotency_key.is_empty(),
        "a retried step must be the same call, not a second one"
    );

    let closed = harness.tracker.closes();
    assert_eq!(closed.len(), 1);
    assert_eq!(closed[0].stopped_by, "answer");
    // The note the model wrote alongside its tool call is part of the answer, not a discard:
    // "먼저 찾아볼게요" belongs to what the user reads even though it arrived attached to a call.
    assert_eq!(
        closed[0].answer,
        "먼저 찾아볼게요.\n\n세 건 있습니다. 하나로 묶어 등록해 두었습니다."
    );
    assert_eq!(closed[0].steps.len(), 1);

    let result = harness.first("quick.tool-result");
    assert_eq!(result["ok"], true);
    assert_eq!(result["summary"], "search_issues · 3건");

    let proposal = harness.first("quick.proposal");
    assert_eq!(proposal["kind"], "create_issue");
    assert!(proposal["proposalId"].as_str().expect("id").starts_with("prp_"));
    assert_eq!(proposal["payload"]["title"], "토큰 만료 재로그인");

    assert_eq!(harness.first("turn.ended")["outcome"], "completed");
}

#[tokio::test]
async fn a_held_write_says_so_to_the_model_rather_than_reading_as_done() {
    let harness = Harness::new(
        "https://issue.example-quick-2.test",
        &[
            &tool_call("create_issue", serde_json::json!({ "title": "새 이슈" })),
            "승인을 기다리는 중입니다.",
        ],
    );
    harness
        .tracker
        .answer("create_issue", serde_json::json!({ "title": "새 이슈" }), true);

    harness.ask("cmd_1", "이슈 하나 만들어줘", None).await;

    let prompts = harness.model.prompts();
    assert!(
        prompts[1].contains("미리보기") && prompts[1].contains("승인"),
        "a preview changed nothing, and the model has to be told in as many words: {}",
        prompts[1]
    );
    assert_eq!(harness.first("quick.tool-result")["summary"], "create_issue · 승인 대기");
}

// ---------------------------------------------------------------------------
// 2. Approval
// ---------------------------------------------------------------------------

/// A turn that ends holding one `create_issue` proposal, and the id it was published under.
async fn with_one_proposal(deployment: &str, tool: &str, preview: serde_json::Value) -> (Harness, String) {
    let harness = Harness::new(deployment, &["등록해 두었습니다."]);
    harness.tracker.hold(vec![ProposalRecord {
        tool: tool.into(),
        input: preview.clone(),
        preview,
    }]);
    harness.ask("cmd_1", "등록해줘", Some("tab-a")).await;
    let proposal_id = harness.first("quick.proposal")["proposalId"]
        .as_str()
        .expect("proposalId")
        .to_string();
    (harness, proposal_id)
}

#[tokio::test]
async fn a_proposal_is_applied_once_and_the_second_answer_is_refused() {
    let (harness, proposal_id) = with_one_proposal(
        "https://issue.example-quick-3.test",
        "create_issue",
        serde_json::json!({ "title": "새 이슈" }),
    )
    .await;
    harness.tracker.apply_result(vec![AppliedChange {
        tool: "create_issue".into(),
        result: serde_json::json!({ "issue": { "code": "FON-12" } }),
    }]);

    let first = harness
        .quick
        .approve(&harness.deployment, CONV, &proposal_id, Decision::Allow, Some("tab-a"))
        .await
        .expect("the first decision wins");
    assert_eq!(first["decision"], "allow");

    // The app applied it with its own login — the browser never had one to send.
    let applies = harness.tracker.applies();
    assert_eq!(applies.len(), 1);
    assert_eq!(applies[0].auth.token, TOKEN);
    assert_eq!(applies[0].run_id, "run_1");
    assert_eq!(applies[0].decision, Decision::Allow);

    // The other tab, a moment later.
    let second = harness
        .quick
        .approve(&harness.deployment, CONV, &proposal_id, Decision::Deny, Some("tab-b"))
        .await
        .expect_err("a decided proposal cannot be decided again");
    assert!(
        second.contains("permission_already_decided"),
        "the refusal has to name the code a browser matches on: {second}"
    );
    assert_eq!(
        harness.tracker.applies().len(),
        1,
        "the refused answer must not reach the server at all"
    );
}

#[tokio::test]
async fn both_tabs_are_told_the_decision_once_and_the_refused_answer_adds_nothing() {
    let (harness, proposal_id) = with_one_proposal(
        "https://issue.example-quick-9.test",
        "create_issue",
        serde_json::json!({ "title": "새 이슈" }),
    )
    .await;
    harness.tracker.apply_result(vec![AppliedChange {
        tool: "create_issue".into(),
        result: serde_json::json!({ "issue": { "code": "FON-12" } }),
    }]);

    // Two tabs on the same quick chat, each caught up to the proposal and waiting.
    let mut tab_a = Tab::attach(&harness);
    let mut tab_b = Tab::attach(&harness);
    assert!(tab_a.decided().is_empty(), "nothing is decided yet");
    assert!(tab_b.decided().is_empty());

    // Tab A presses 승인.
    harness
        .quick
        .approve(&harness.deployment, CONV, &proposal_id, Decision::Allow, Some("tab-a"))
        .await
        .expect("the first decision wins");

    // Both hear it — the one that pressed the button and the one that did not. Design §8: "첫
    // 응답만 적용하고 다른 탭에는 결정 상태를 전달한다".
    for (name, tab) in [("tab-a", &mut tab_a), ("tab-b", &mut tab_b)] {
        let decided = tab.decided();
        assert_eq!(decided.len(), 1, "{name} has to be told exactly once");
        assert_eq!(decided[0]["proposalId"], proposal_id.as_str());
        assert_eq!(decided[0]["decision"], "allow");
        // Which is how the other tab knows it was not its own answer landing.
        assert_eq!(decided[0]["decidedByTabId"], "tab-a");
        // The launch half is a different event; this one is the decision.
        assert!(decided[0]["jobId"].is_null(), "no job was launched");
    }

    // Tab B answers anyway — its box was open when the click happened, or the user was quick.
    let refused = harness
        .quick
        .approve(&harness.deployment, CONV, &proposal_id, Decision::Deny, Some("tab-b"))
        .await
        .expect_err("a decided proposal cannot be decided again");
    assert!(refused.contains("permission_already_decided"), "{refused}");

    // One decision, one announcement. A second `quick.decided` would have both tabs redraw the
    // outcome as a deny that never happened.
    assert!(tab_a.decided().is_empty(), "the refusal is not a decision");
    assert!(tab_b.decided().is_empty());
    assert_eq!(
        harness
            .types()
            .into_iter()
            .filter(|kind| kind == "quick.decided")
            .count(),
        1,
    );
    assert_eq!(harness.tracker.applies().len(), 1);
}

#[tokio::test]
async fn an_apply_that_failed_leaves_the_proposal_answerable_and_says_so_to_every_tab() {
    let (harness, proposal_id) = with_one_proposal(
        "https://issue.example-quick-10.test",
        "create_issue",
        serde_json::json!({ "title": "새 이슈" }),
    )
    .await;
    harness.tracker.apply_result(vec![AppliedChange {
        tool: "create_issue".into(),
        result: serde_json::json!({ "issue": { "code": "FON-12" } }),
    }]);
    // The approval server is down for the first press.
    harness.tracker.fail_next_applies(1);

    let mut tab_a = Tab::attach(&harness);
    let mut tab_b = Tab::attach(&harness);
    tab_a.poll();
    tab_b.poll();

    let failed = harness
        .quick
        .approve(&harness.deployment, CONV, &proposal_id, Decision::Allow, Some("tab-a"))
        .await
        .expect_err("the tracker refused, so nothing was applied");
    assert!(failed.contains("quick_tracker_error"), "{failed}");

    // Nothing was decided, because nothing happened. Both tabs read the failure — the tab that did
    // not press the button would otherwise see a box that silently stopped working.
    for (name, tab) in [("tab-a", &mut tab_a), ("tab-b", &mut tab_b)] {
        let events = tab.poll();
        assert!(
            events.iter().all(|(kind, _)| kind != "quick.decided"),
            "{name} must not be told a decision was taken: {events:?}"
        );
        let (_, reported) = events
            .iter()
            .find(|(kind, _)| kind == "quick.tool-result")
            .unwrap_or_else(|| panic!("{name} was told nothing about the failure"));
        assert_eq!(reported["ok"], false);
        assert_eq!(reported["toolCallId"], proposal_id.as_str());
        assert!(
            reported["summary"]
                .as_str()
                .expect("summary")
                .contains("승인 서버에 연결할 수 없습니다"),
            "{reported}"
        );
    }

    // …and the press can be repeated, which is the whole point: the claim was released, so this is
    // a first decision again rather than `permission_already_decided`.
    let second = harness
        .quick
        .approve(&harness.deployment, CONV, &proposal_id, Decision::Allow, Some("tab-b"))
        .await
        .expect("a failed apply left the proposal answerable");
    assert_eq!(second["decision"], "allow");
    assert_eq!(second["applied"], serde_json::json!(["create_issue"]));
    assert_eq!(harness.tracker.applies().len(), 2, "two attempts, one success");

    // One decision, announced once, and it is the one that actually landed.
    let decided_a = tab_a.decided();
    let decided_b = tab_b.decided();
    assert_eq!(decided_a.len(), 1);
    assert_eq!(decided_b.len(), 1);
    assert_eq!(decided_a[0]["decidedByTabId"], "tab-b");
    assert_eq!(
        harness
            .types()
            .into_iter()
            .filter(|kind| kind == "quick.decided")
            .count(),
        1,
    );
}

/// An approval that applied something is followed by one ordinary turn whose prompt is the applied
/// result, so the model reports what was done. A refused apply starts no such turn.
#[tokio::test]
async fn an_applied_approval_hands_the_result_back_to_the_model_for_a_report() {
    let (harness, proposal_id) = with_one_proposal(
        "https://issue.example-quick-20.test",
        "create_issue",
        serde_json::json!({ "title": "새 이슈" }),
    )
    .await;
    // The report turn closes its own run; it holds nothing new.
    harness.tracker.hold(Vec::new());
    harness.tracker.apply_result(vec![AppliedChange {
        tool: "create_issue".into(),
        result: serde_json::json!({ "issue": { "code": "FON-12" } }),
    }]);
    harness.tracker.fail_next_applies(1);
    let calls_before = harness.model.calls();

    harness
        .quick
        .approve(&harness.deployment, CONV, &proposal_id, Decision::Allow, Some("tab-a"))
        .await
        .expect_err("refused");
    assert!(harness.quick.wait_for_idle(&harness.deployment, CONV, Duration::from_secs(5)).await);
    assert_eq!(harness.model.calls(), calls_before, "nothing was applied, so nothing to report");

    let mut tab = Tab::attach(&harness);
    tab.poll();
    harness
        .quick
        .approve(&harness.deployment, CONV, &proposal_id, Decision::Allow, Some("tab-a"))
        .await
        .expect("applied");
    assert!(harness.quick.wait_for_idle(&harness.deployment, CONV, Duration::from_secs(5)).await);

    let prompts = harness.model.prompts();
    assert_eq!(prompts.len(), calls_before + 1, "one report turn");
    let report = prompts.last().expect("report prompt");
    assert!(report.contains("[tool_result · 적용됨]"), "{report}");
    assert!(report.contains("FON-12"), "the server's result reaches the model: {report}");
    assert!(!report.contains("[user]"), "the app, not the user, started this turn: {report}");

    let types: Vec<String> = tab.poll().into_iter().map(|(kind, _)| kind).collect();
    assert_eq!(
        types,
        vec![
            "quick.decided",
            "quick.tool-result",
            "turn.started",
            "conversation.delta",
            "turn.ended",
        ],
    );
    let applied = harness
        .events()
        .into_iter()
        .filter(|(kind, p)| kind == "quick.tool-result" && p["ok"] == true)
        .map(|(_, p)| p)
        .last()
        .expect("applied row");
    assert_eq!(applied["summary"], "create_issue · 적용됨");
}

/// The claim is on the proposal, not on its run: a sibling the server did not report as applied
/// is still answerable, and two held writes of one tool each get their own result.
#[tokio::test]
async fn a_decision_settles_the_proposals_it_applied_and_pairs_results_by_position() {
    let harness = Harness::new("https://issue.example-quick-21.test", &["세 건 등록해 두었습니다."]);
    harness.tracker.hold(vec![
        ProposalRecord { tool: "create_issue".into(), input: serde_json::json!({ "title": "하나" }), preview: serde_json::json!({ "title": "하나" }) },
        ProposalRecord { tool: "create_issue".into(), input: serde_json::json!({ "title": "둘" }), preview: serde_json::json!({ "title": "둘" }) },
        ProposalRecord { tool: "update_issue".into(), input: serde_json::json!({ "title": "셋" }), preview: serde_json::json!({ "title": "셋" }) },
    ]);
    harness.ask("cmd_1", "등록해줘", Some("tab-a")).await;
    let ids: Vec<String> = harness
        .events()
        .into_iter()
        .filter(|(kind, _)| kind == "quick.proposal")
        .map(|(_, p)| p["proposalId"].as_str().expect("id").to_string())
        .collect();
    assert_eq!(ids.len(), 3);

    harness.tracker.hold(Vec::new());
    // The server reports the first two as applied, the third not.
    harness.tracker.apply_result(vec![
        AppliedChange { tool: "create_issue".into(), result: serde_json::json!({ "code": "FON-1" }) },
        AppliedChange { tool: "create_issue".into(), result: serde_json::json!({ "code": "FON-2" }) },
    ]);
    let mut tab = Tab::attach(&harness);
    tab.poll();
    harness
        .quick
        .approve(&harness.deployment, CONV, &ids[0], Decision::Allow, Some("tab-a"))
        .await
        .expect("applied");

    let rows: Vec<serde_json::Value> = tab
        .poll()
        .into_iter()
        .filter(|(kind, _)| kind == "quick.tool-result")
        .map(|(_, p)| p)
        .collect();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["toolCallId"], ids[0].as_str());
    assert_eq!(rows[1]["toolCallId"], ids[1].as_str(), "the second result belongs to the second proposal");

    // Applied by that call, so decided.
    let refused = harness
        .quick
        .approve(&harness.deployment, CONV, &ids[1], Decision::Allow, Some("tab-b"))
        .await
        .expect_err("applied already");
    assert!(refused.contains("permission_already_decided"), "{refused}");
    // Not reported as applied, so still a first decision.
    let applies = harness.tracker.applies().len();
    let third = harness
        .quick
        .approve(&harness.deployment, CONV, &ids[2], Decision::Allow, Some("tab-b"))
        .await;
    assert!(
        !third.as_ref().err().is_some_and(|e| e.contains("permission_already_decided")),
        "{third:?}"
    );
    assert_eq!(harness.tracker.applies().len(), applies + 1, "it reached the server");
    assert!(harness.quick.wait_for_idle(&harness.deployment, CONV, Duration::from_secs(5)).await);
}

/// A launch that failed after the approval leaves the proposal answerable, so the browser's retry
/// (approve, then launch) is a real attempt rather than `permission_already_decided`.
#[tokio::test]
async fn a_failed_launch_releases_the_decision() {
    let (harness, proposal_id) = with_one_proposal(
        "https://issue.example-quick-22.test",
        "start_issue_work",
        serde_json::json!({ "projectPrefix": "FON" }),
    )
    .await;
    harness.tracker.hold(Vec::new());
    // No issue code anywhere: nothing can start.
    harness.tracker.apply_result(vec![AppliedChange {
        tool: "start_issue_work".into(),
        result: serde_json::json!({ "projectPrefix": "FON" }),
    }]);
    harness
        .quick
        .approve(&harness.deployment, CONV, &proposal_id, Decision::Allow, Some("tab-a"))
        .await
        .expect("approved");
    assert!(harness.quick.wait_for_idle(&harness.deployment, CONV, Duration::from_secs(5)).await);

    harness
        .quick
        .start_issue_work(&harness.deployment, CONV, &proposal_id, "cmd_launch", Some("tab-a"))
        .await
        .expect_err("nothing to start");
    assert!(harness.jobs.dispatched().is_empty());

    harness
        .quick
        .approve(&harness.deployment, CONV, &proposal_id, Decision::Allow, Some("tab-a"))
        .await
        .expect("a failed launch left the proposal answerable");
    assert!(harness.quick.wait_for_idle(&harness.deployment, CONV, Duration::from_secs(5)).await);
}

#[tokio::test]
async fn a_proposal_of_another_conversation_is_not_found_rather_than_denied() {
    let (harness, _) = with_one_proposal(
        "https://issue.example-quick-4.test",
        "create_issue",
        serde_json::json!({ "title": "새 이슈" }),
    )
    .await;

    let refused = harness
        .quick
        .approve(&harness.deployment, CONV, "prp_0000000000000000000000", Decision::Allow, None)
        .await
        .expect_err("no such proposal");
    assert!(refused.contains("quick_proposal_not_found"), "{refused}");
    assert!(harness.tracker.applies().is_empty());
}

// ---------------------------------------------------------------------------
// 3. start_issue_work — once per commandId
// ---------------------------------------------------------------------------

#[tokio::test]
async fn two_tabs_sending_the_same_command_id_dispatch_one_job() {
    let (harness, proposal_id) = with_one_proposal(
        "https://issue.example-quick-5.test",
        "start_issue_work",
        serde_json::json!({
            "issueCode": "FON-12",
            "projectPrefix": "FON",
            "issue": { "title": "재로그인", "description": "토큰 만료" },
        }),
    )
    .await;
    harness.tracker.apply_result(vec![AppliedChange {
        tool: "start_issue_work".into(),
        result: serde_json::json!({
            "issueCode": "FON-12",
            "projectPrefix": "FON",
            "issue": { "title": "재로그인", "description": "토큰 만료" },
            "instruction": "테스트부터",
        }),
    }]);
    harness
        .quick
        .approve(&harness.deployment, CONV, &proposal_id, Decision::Allow, Some("tab-a"))
        .await
        .expect("approved");

    // Both tabs saw the same approval and both sent the launch. One command id, one job.
    let first = harness
        .quick
        .start_issue_work(&harness.deployment, CONV, &proposal_id, "cmd_launch", Some("tab-a"))
        .await
        .expect("the first launch runs");
    let second = harness
        .quick
        .start_issue_work(&harness.deployment, CONV, &proposal_id, "cmd_launch", Some("tab-b"))
        .await
        .expect("the second is answered from the record");

    assert_eq!(first["duplicate"], false);
    assert_eq!(second["duplicate"], true);
    assert_eq!(first["jobId"], second["jobId"]);
    let dispatched = harness.jobs.dispatched();
    assert_eq!(dispatched.len(), 1, "동일한 명령 ID로 한 번만");
    assert_eq!(dispatched[0].issue_code, "FON-12");
    assert_eq!(dispatched[0].project_prefix, "FON");
    // The brief came from the applied directive, not from the preview.
    assert!(dispatched[0].brief.contains("테스트부터"));

    // RLY-5-2 — one launch, one announcement. The duplicate answered from the record records
    // nothing, so the other tab is not told twice that work started once.
    let launched: Vec<serde_json::Value> = harness
        .events()
        .into_iter()
        .filter(|(kind, payload)| kind == "quick.decided" && !payload["jobId"].is_null())
        .map(|(_, payload)| payload)
        .collect();
    assert_eq!(launched.len(), 1);
    assert_eq!(launched[0]["jobId"], first["jobId"]);
    assert_eq!(launched[0]["decision"], "allow");
    assert_eq!(launched[0]["decidedByTabId"], "tab-a");

    // A different command id is a different, deliberate request.
    harness
        .quick
        .start_issue_work(&harness.deployment, CONV, &proposal_id, "cmd_launch_again", Some("tab-b"))
        .await
        .expect("a second command is a second request");
    assert_eq!(harness.jobs.dispatched().len(), 2);
}

#[tokio::test]
async fn an_unapproved_proposal_cannot_be_launched() {
    let (harness, proposal_id) = with_one_proposal(
        "https://issue.example-quick-6.test",
        "start_issue_work",
        serde_json::json!({ "issueCode": "FON-12", "projectPrefix": "FON" }),
    )
    .await;

    let refused = harness
        .quick
        .start_issue_work(&harness.deployment, CONV, &proposal_id, "cmd_launch", Some("tab-a"))
        .await
        .expect_err("nobody approved it");
    assert!(refused.contains("quick_proposal_not_approved"), "{refused}");
    assert!(harness.jobs.dispatched().is_empty());
}

// IST-19 — the batch form: one job per issue the server resolved, and its refusals come back
// alongside the launches rather than failing them.
#[tokio::test]
async fn a_batch_launch_dispatches_one_job_per_started_issue() {
    let (harness, proposal_id) = with_one_proposal(
        "https://issue.example-quick-19.test",
        "start_issues_work",
        serde_json::json!({ "issueCodes": ["FON-12", "FON-13", "FON-99"] }),
    )
    .await;
    harness.tracker.apply_result(vec![AppliedChange {
        tool: "start_issues_work".into(),
        result: serde_json::json!({
            "started": [
                { "issueCode": "FON-12", "projectPrefix": "FON", "issue": { "title": "재로그인" } },
                { "issueCode": "FON-13", "projectPrefix": "FON", "issue": { "title": "로그아웃" } },
            ],
            "failed": [{ "issueCode": "FON-99", "error": "이슈 FON-99 미존재" }],
        }),
    }]);
    harness
        .quick
        .approve(&harness.deployment, CONV, &proposal_id, Decision::Allow, Some("tab-a"))
        .await
        .expect("approved");

    let out = harness
        .quick
        .start_issue_work(&harness.deployment, CONV, &proposal_id, "cmd_batch", Some("tab-a"))
        .await
        .expect("the batch launches");
    let dispatched = harness.jobs.dispatched();
    assert_eq!(
        dispatched.iter().map(|d| d.issue_code.as_str()).collect::<Vec<_>>(),
        ["FON-12", "FON-13"]
    );
    assert_eq!(out["jobIds"].as_array().expect("jobIds").len(), 2);
    assert_eq!(out["failed"][0]["issueCode"], "FON-99");

    // The same command again is still one launch.
    let again = harness
        .quick
        .start_issue_work(&harness.deployment, CONV, &proposal_id, "cmd_batch", Some("tab-b"))
        .await
        .expect("answered from the record");
    assert_eq!(again["duplicate"], true);
    assert_eq!(harness.jobs.dispatched().len(), 2);
}

// ---------------------------------------------------------------------------
// 4. navigate_to belongs to the tab that asked
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_navigation_carries_the_tab_that_asked_for_it() {
    let harness = Harness::new(
        "https://issue.example-quick-7.test",
        &[
            &tool_call("navigate_to", serde_json::json!({ "target": "docs" })),
            "문서관리 화면을 열었습니다.",
        ],
    );
    harness.tracker.answer(
        "navigate_to",
        serde_json::json!({ "route": "/docs", "target": "docs", "label": "문서관리" }),
        false,
    );

    harness.ask("cmd_1", "문서관리 열어줘", Some("tab-b")).await;

    let navigate = harness.first("quick.navigate");
    assert_eq!(navigate["targetTabId"], "tab-b");
    assert_eq!(navigate["route"], "/docs");
}

#[tokio::test]
async fn a_prompt_with_no_tab_moves_no_screen() {
    let harness = Harness::new(
        "https://issue.example-quick-8.test",
        &[
            &tool_call("navigate_to", serde_json::json!({ "target": "docs" })),
            "열었습니다.",
        ],
    );
    harness
        .tracker
        .answer("navigate_to", serde_json::json!({ "route": "/docs" }), false);

    harness.ask("cmd_1", "문서관리 열어줘", None).await;

    // The event is still recorded — every tab has to be able to see that a move was asked for —
    // but it names no tab, so no tab applies it.
    assert_eq!(harness.first("quick.navigate")["targetTabId"], "");
}

// ---------------------------------------------------------------------------
// 5. Interrupt
// ---------------------------------------------------------------------------

#[tokio::test]
async fn an_interrupt_stops_the_loop_mid_way() {
    let (release, gate) = tokio::sync::watch::channel(false);
    let model = ScriptedModel::holding(
        &[&tool_call("search_issues", serde_json::json!({}))],
        gate,
    );
    let harness = Harness::build(
        "https://issue.example-quick-9.test",
        Arc::clone(&model),
        QuickConfig::default(),
    );

    harness
        .quick
        .prompt(
            &harness.deployment,
            CONV,
            PromptInput {
                command_id: "cmd_1".into(),
                text: "오래 걸리는 질문".into(),
                browser_tab_id: Some("tab-a".into()),
            },
        )
        .expect("accepted");
    assert!(harness.quick.is_running(&harness.deployment, CONV));
    // Wait until the loop is genuinely inside the model call, so the interrupt has something to
    // land in the middle of rather than before.
    for _ in 0..500 {
        if model.calls() == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(model.calls(), 1, "the loop never reached the model");

    harness
        .quick
        .interrupt(&harness.deployment, CONV)
        .await
        .expect("interrupted");
    // The model is let go only now: the cancellation was taken while the call was in flight, and
    // the loop has to honour it on the far side of the wait rather than parse the reply.
    release.send(true).expect("release the model");
    assert!(
        harness
            .quick
            .wait_for_idle(&harness.deployment, CONV, Duration::from_secs(5))
            .await
    );

    assert_eq!(model.calls(), 1, "no second step after the interrupt");
    assert!(
        harness.tracker.intents().is_empty(),
        "an interrupted turn must not carry out the tool call it was about to make"
    );
    assert_eq!(harness.first("turn.ended")["outcome"], "interrupted");
    assert_eq!(harness.tracker.closes()[0].stopped_by, "interrupted");
}

/// IST-22. A CLI that asked a question is silent until it is answered, and questions no longer
/// expire — so the model timeout must not end the turn while one is open. Ending it left the
/// question on screen with no turn to carry the answer, and the next message queued behind a CLI
/// that was still waiting.
#[tokio::test]
async fn an_open_question_does_not_count_against_the_model_timeout() {
    let (release, gate) = tokio::sync::watch::channel(false);
    let model = ScriptedModel::holding(&["답했습니다"], gate);
    let harness = Harness::build(
        "https://issue.example-quick-ask.test",
        Arc::clone(&model),
        QuickConfig { model_timeout: Duration::from_millis(40), ..QuickConfig::default() },
    );
    let permissions = PermissionTable::new(Arc::clone(&harness.ctx) as Arc<dyn RuntimeContext>);
    permissions
        .raise(
            &harness.deployment,
            CONV,
            RaisedPermission {
                turn_id: String::new(),
                tool_name: "AskUserQuestion".into(),
                summary: "어떻게 할까요?".into(),
                options: vec![PermissionOption { option_id: "allow".into(), label: "허용".into() }],
                internal_ref: serde_json::json!(1),
                request: serde_json::json!({ "toolName": "AskUserQuestion" }),
                gate: Gate::Page,
            },
        )
        .expect("raise");

    harness
        .quick
        .prompt(
            &harness.deployment,
            CONV,
            PromptInput { command_id: "cmd_1".into(), text: "질문".into(), browser_tab_id: None },
        )
        .expect("accepted");
    // Many timeouts' worth of waiting on the user.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(harness.quick.is_running(&harness.deployment, CONV), "the turn waits for the answer");

    permissions.close_pending(&harness.deployment, CONV).expect("answered");
    release.send(true).expect("release the model");
    assert!(harness.quick.wait_for_idle(&harness.deployment, CONV, Duration::from_secs(5)).await);
    assert_eq!(harness.first("turn.ended")["outcome"], "completed");
    assert!(!harness.types().contains(&"runtime.error".to_string()), "{:?}", harness.types());
}

/// The negative control: with no question open, a model that says nothing is still timed out.
#[tokio::test]
async fn a_silent_model_with_no_open_question_is_still_timed_out() {
    let (_release, gate) = tokio::sync::watch::channel(false);
    let harness = Harness::build(
        "https://issue.example-quick-silent.test",
        ScriptedModel::holding(&["답했습니다"], gate),
        QuickConfig { model_timeout: Duration::from_millis(40), ..QuickConfig::default() },
    );
    harness.ask("cmd_1", "질문", None).await;
    assert_eq!(harness.first("runtime.error")["code"], "quick_model_error");
    assert_eq!(harness.first("turn.ended")["outcome"], "failed");
}

// ---------------------------------------------------------------------------
// 6. The step cap
// ---------------------------------------------------------------------------

#[tokio::test]
async fn the_step_cap_ends_the_turn_and_says_so() {
    let harness = Harness::build(
        "https://issue.example-quick-10.test",
        // Always another tool call: a model that never answers is exactly what the cap is for.
        ScriptedModel::new(&[&tool_call("search_issues", serde_json::json!({}))]),
        QuickConfig { max_steps: 3, ..QuickConfig::default() },
    );

    harness.ask("cmd_1", "끝나지 않는 질문", Some("tab-a")).await;

    let error = harness.first("runtime.error");
    assert_eq!(error["code"], "quick_step_cap");
    assert_eq!(error["commandId"], "cmd_1");
    assert_eq!(error["fatal"], false);
    assert_eq!(harness.tracker.intents().len(), 3, "exactly the cap, not one more");
    assert_eq!(harness.tracker.closes()[0].stopped_by, "max_steps");
    assert_eq!(harness.first("turn.ended")["outcome"], "failed");
}

#[tokio::test]
async fn the_servers_own_ceiling_ends_the_turn_wherever_the_loop_thinks_it_is() {
    let harness = Harness::build(
        "https://issue.example-quick-11.test",
        ScriptedModel::new(&[&tool_call("search_issues", serde_json::json!({}))]),
        QuickConfig { max_steps: 12, ..QuickConfig::default() },
    );
    *harness.tracker.tool_limit_after.lock().expect("limit") = Some(2);

    harness.ask("cmd_1", "끝나지 않는 질문", None).await;

    // Three calls: two answered, the third refused with the server's code. The app's cap is a
    // courtesy; this is the ceiling that holds.
    assert_eq!(harness.tracker.intents().len(), 3);
    assert_eq!(harness.tracker.closes()[0].stopped_by, "server_limit");
    let results = harness
        .events()
        .into_iter()
        .filter(|(kind, _)| kind == "quick.tool-result")
        .collect::<Vec<_>>();
    assert_eq!(results.last().expect("a result").1["ok"], false);
}

// ---------------------------------------------------------------------------
// 7. What an event may carry
// ---------------------------------------------------------------------------

#[tokio::test]
async fn no_event_carries_the_login_token_or_a_local_path() {
    let harness = Harness::new(
        "https://issue.example-quick-12.test",
        &[
            &tool_call("search_issues", serde_json::json!({ "keyword": "토큰" })),
            "찾았습니다.",
        ],
    );
    // The server's own answers are tracker data — but a result that happened to mention a path
    // must not turn into an event field either, so the summary is built from the shape.
    harness.tracker.answer(
        "search_issues",
        serde_json::json!({ "items": [1], "note": LOCAL_PATH }),
        false,
    );
    harness.tracker.hold(vec![ProposalRecord {
        tool: "create_issue".into(),
        input: serde_json::json!({ "title": "새 이슈" }),
        preview: serde_json::json!({ "title": "새 이슈" }),
    }]);

    harness.ask("cmd_1", "찾아줘", Some("tab-a")).await;

    for (kind, payload) in harness.events() {
        let text = payload.to_string();
        assert!(!text.contains(TOKEN), "{kind} carries the login token: {text}");
        assert!(
            !text.contains(LOCAL_PATH),
            "{kind} carries an absolute path (design §5): {text}"
        );
    }
    // And the loop did send the token where it belongs.
    assert_eq!(harness.tracker.intents()[0].auth.token, TOKEN);
}

// ---------------------------------------------------------------------------
// IST-6 — the working folder
// ---------------------------------------------------------------------------

/// Starts the harness conversation in `workspace_id`, the way `conversation.start` records it.
fn start_in(harness: &Harness, workspace_id: &str) {
    simple_issue_tracker_relay_lib::runtime::conversations::save_start(
        harness.ctx.as_ref(),
        &harness.deployment,
        CONV,
        &simple_issue_tracker_relay_lib::runtime::conversations::StartMeta {
            workspace_id: workspace_id.to_string(),
            ..Default::default()
        },
    )
    .expect("save the start");
}

/// A folder chosen through `workspace.pick-folder` is where the runner works, and the server is
/// not told the `fld_` id as if it were a project.
#[tokio::test]
async fn a_picked_folder_is_the_runners_working_directory() {
    let harness = Harness::new("https://issue.example-quick-folder.test", &["여기서 작업합니다."]);
    let dir = tempfile::tempdir().expect("tempdir");
    harness.ctx.ui_script().push_folder(Some(dir.path().to_path_buf()));
    let folder = simple_issue_tracker_relay_lib::runtime::quick_folders::pick(
        harness.ctx.as_ref(),
        &harness.deployment,
    )
    .expect("the folder is picked");
    start_in(&harness, &folder.folder_id);

    harness.ask("cmd_1", "이 폴더 구조 알려줘", None).await;

    let seen = harness.model.seen.lock().expect("seen").clone();
    assert_eq!(
        seen[0].cwd.as_deref(),
        Some(dir.path().canonicalize().expect("canonical").to_str().expect("utf-8")),
    );
    assert_eq!(harness.tracker.opens()[0].context["projectId"], serde_json::Value::Null);
}

/// A `fld_` id this run of the app never handed out — after a restart, say — fails the turn before
/// the model is asked anything, instead of quietly running in the default folder.
#[tokio::test]
async fn an_unknown_folder_fails_the_turn_without_asking_the_model() {
    let harness = Harness::new("https://issue.example-quick-folder-2.test", &["답"]);
    start_in(&harness, "fld_forgotten-by-a-restart");

    harness.ask("cmd_1", "질문", None).await;

    assert_eq!(harness.model.calls(), 0);
    assert_eq!(harness.first("turn.ended")["outcome"], "failed");
}

/// The server's own spelling of a tool definition, parsed rather than hand-built (RLY-5-122).
///
/// `intentRunner.getToolDefinitions` writes `input_schema`; `ToolSpec` renames its fields to
/// camelCase and so looked for `inputSchema`. It found nothing, left the schema `null`, and every
/// tool reached the model as `입력 스키마: null` — the model had to guess each call's arguments.
///
/// The tests all built `ToolSpec` by hand, which is why none of them saw it. This one starts from
/// the JSON, which is the only place the two sides actually meet.
#[test]
fn a_tool_definition_is_read_the_way_the_server_writes_it() {
    let body = serde_json::json!({
        "runId": "run_1",
        "systemPrompt": "너는 이슈 트래커 도우미다",
        "tools": [{
            "name": "search_issues",
            "description": "이슈를 찾는다",
            "input_schema": { "type": "object", "properties": { "keyword": { "type": "string" } } },
        }],
    });

    let opened: simple_issue_tracker_relay_lib::runtime::quickchat::OpenedRun =
        serde_json::from_value(body).expect("the server's own shape parses");

    assert_eq!(opened.run_id.as_deref(), Some("run_1"));
    assert_eq!(opened.tools.len(), 1);
    assert_eq!(opened.tools[0].input_schema["type"], "object");
    assert_eq!(
        opened.tools[0].input_schema["properties"]["keyword"]["type"],
        "string",
        "the schema reaches the model whole, not as null",
    );
}
