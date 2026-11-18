//! The one-shot coordinator end to end (plan P3 §1.7).
//!
//! A conversation whose runner holds no session answers each prompt with one model call. What is
//! here is the turn: what it records and in what order, how it stops, when it times out, which
//! folder it runs in, and what an event may carry. Ported from the quick-chat suite (`tests/
//! quickchat.rs`, RLY-3-6) when protocol v2 removed the tool loop: the cases that were about the
//! tracker — tools, proposals, approvals, launches, navigation, the step cap — went with it.
//!
//! The model is a fake; the runtime context, the event log, the conversation rows and the storage
//! are the real thing.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use simple_issue_tracker_relay_lib::runtime::oneshot::{
    ModelRunner, ModelTurn, Oneshot, OneshotConfig, OneshotFuture, PromptInput,
};
use simple_issue_tracker_relay_lib::runtime::outbox::{EventLog, CURSOR_START};
use simple_issue_tracker_relay_lib::runtime::permissions::{Gate, PermissionTable, RaisedPermission};
use simple_issue_tracker_relay_lib::runtime::protocol::PermissionOption;
use simple_issue_tracker_relay_lib::runtime::test_ctx::InMemoryRuntimeContext;
use simple_issue_tracker_relay_lib::runtime::turns::{self, ConversationRow};
use simple_issue_tracker_relay_lib::runtime::RuntimeContext;

const CONV: &str = "conv_eBDSuDrJ2V6vMAmsykyHJg";

// ---------------------------------------------------------------------------
// The fake model
// ---------------------------------------------------------------------------

/// A scripted runner: one reply per call, in order, and whatever is asked past the end repeats the
/// last line. Records what it was sent.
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

    fn calls(&self) -> usize {
        self.seen.lock().expect("seen").len()
    }
}

impl ModelRunner for ScriptedModel {
    fn send<'a>(&'a self, turn: ModelTurn) -> OneshotFuture<'a, Result<String, String>> {
        Box::pin(async move {
            // Recorded **before** the gate: a test that wants to interrupt a call in flight has to
            // be able to see that the turn is in one.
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

    fn interrupt<'a>(&'a self, _deployment_id: String, _conversation_id: String) -> OneshotFuture<'a, ()> {
        self.interrupts.fetch_add(1, Ordering::SeqCst);
        Box::pin(async {})
    }
}

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

struct Harness {
    ctx: Arc<InMemoryRuntimeContext>,
    oneshot: Arc<Oneshot>,
    model: Arc<ScriptedModel>,
    deployment: String,
}

impl Harness {
    fn build(deployment: &str, model: Arc<ScriptedModel>, config: OneshotConfig) -> Harness {
        let ctx = Arc::new(InMemoryRuntimeContext::new());
        ctx.register_deployment(deployment);
        turns::create(
            ctx.as_ref(),
            &ConversationRow {
                deployment_id: deployment.to_string(),
                conversation_id: CONV.to_string(),
                kind: "oneshot".into(),
                project_id: None,
                issue_id: None,
                revision: 1,
                generation: 1,
            },
        )
        .expect("create the conversation");
        let oneshot = Arc::new(Oneshot::with_config(
            Arc::clone(&ctx) as Arc<dyn RuntimeContext>,
            Arc::clone(&model) as Arc<dyn ModelRunner>,
            config,
        ));
        Harness {
            ctx,
            oneshot,
            model,
            deployment: deployment.to_string(),
        }
    }

    fn new(deployment: &str, replies: &[&str]) -> Harness {
        Harness::build(deployment, ScriptedModel::new(replies), OneshotConfig::default())
    }

    fn prompt(&self, command_id: &str, text: &str) {
        self.oneshot
            .prompt(
                &self.deployment,
                CONV,
                PromptInput {
                    command_id: command_id.into(),
                    text: text.into(),
                },
            )
            .expect("the prompt is accepted");
    }

    async fn ask(&self, command_id: &str, text: &str) {
        self.prompt(command_id, text);
        assert!(
            self.oneshot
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

    /// Starts the harness conversation in `workspace_id`, the way `conversation.start` records it.
    fn start_in(&self, workspace_id: &str) {
        simple_issue_tracker_relay_lib::runtime::conversations::save_start(
            self.ctx.as_ref(),
            &self.deployment,
            CONV,
            &simple_issue_tracker_relay_lib::runtime::conversations::StartMeta {
                workspace_id: workspace_id.to_string(),
                ..Default::default()
            },
        )
        .expect("save the start");
    }
}

// ---------------------------------------------------------------------------
// The turn
// ---------------------------------------------------------------------------

/// One prompt is one model call, and the page can draw the turn from its events alone.
#[tokio::test]
async fn a_turn_is_one_model_call_and_records_its_events_in_order() {
    let harness = Harness::new("https://one.example-1.test", &["세 건 있습니다."]);

    harness.ask("cmd_1", "토큰 만료 흐름 정리해줘").await;

    assert_eq!(
        harness.types(),
        vec!["turn.started", "conversation.delta", "turn.ended"],
        "the page has to be able to draw the turn from this alone"
    );
    assert_eq!(harness.model.calls(), 1, "one call per prompt, no loop");
    let seen = harness.model.seen.lock().expect("seen")[0].clone();
    assert_eq!(seen.prompt, "토큰 만료 흐름 정리해줘", "the prompt is the page's text, with no preamble");

    let started = harness.first("turn.started");
    assert_eq!(started["commandId"], "cmd_1");
    let delta = harness.first("conversation.delta");
    assert_eq!(delta["channel"], "assistant");
    assert_eq!(delta["textDelta"], "세 건 있습니다.");
    assert_eq!(delta["turnId"], started["turnId"]);
    assert_eq!(harness.first("turn.ended")["outcome"], "completed");
}

/// A second prompt while the first is still answering is refused rather than queued behind it.
#[tokio::test]
async fn a_second_prompt_during_a_turn_is_refused() {
    let (release, gate) = tokio::sync::watch::channel(false);
    let harness = Harness::build(
        "https://one.example-2.test",
        ScriptedModel::holding(&["답"], gate),
        OneshotConfig::default(),
    );
    harness.prompt("cmd_1", "첫 질문");
    let refused = harness
        .oneshot
        .prompt(&harness.deployment, CONV, PromptInput { command_id: "cmd_2".into(), text: "둘째".into() })
        .expect_err("a turn is in flight");
    assert!(refused.contains("preempted"), "{refused}");
    release.send(true).expect("release");
    assert!(harness.oneshot.wait_for_idle(&harness.deployment, CONV, Duration::from_secs(5)).await);
}

#[tokio::test]
async fn an_interrupt_stops_the_turn_mid_way() {
    let (release, gate) = tokio::sync::watch::channel(false);
    let model = ScriptedModel::holding(&["늦은 답"], gate);
    let harness = Harness::build("https://one.example-9.test", Arc::clone(&model), OneshotConfig::default());

    harness.prompt("cmd_1", "오래 걸리는 질문");
    assert!(harness.oneshot.is_running(&harness.deployment, CONV));
    // Wait until the turn is genuinely inside the model call, so the interrupt has something to
    // land in the middle of rather than before.
    for _ in 0..500 {
        if model.calls() == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(model.calls(), 1, "the turn never reached the model");

    harness.oneshot.interrupt(&harness.deployment, CONV).await.expect("interrupted");
    assert_eq!(model.interrupts.load(Ordering::SeqCst), 1, "the runner was told to stop");
    // The model is let go only now: the cancellation was taken while the call was in flight, and
    // the turn has to honour it on the far side of the wait rather than record the reply.
    release.send(true).expect("release the model");
    assert!(
        harness
            .oneshot
            .wait_for_idle(&harness.deployment, CONV, Duration::from_secs(5))
            .await
    );

    assert_eq!(harness.first("turn.ended")["outcome"], "interrupted");
    assert!(
        !harness.types().contains(&"conversation.delta".to_string()),
        "the late reply is not recorded: {:?}",
        harness.types()
    );
}

/// IST-22. A CLI that asked a question is silent until it is answered, and questions no longer
/// expire — so the model timeout must not end the turn while one is open.
#[tokio::test]
async fn an_open_question_does_not_count_against_the_model_timeout() {
    let (release, gate) = tokio::sync::watch::channel(false);
    let model = ScriptedModel::holding(&["답했습니다"], gate);
    let harness = Harness::build(
        "https://one.example-ask.test",
        Arc::clone(&model),
        OneshotConfig { model_timeout: Duration::from_millis(40) },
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

    harness.prompt("cmd_1", "질문");
    // Many timeouts' worth of waiting on the user.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(harness.oneshot.is_running(&harness.deployment, CONV), "the turn waits for the answer");

    permissions.close_pending(&harness.deployment, CONV).expect("answered");
    release.send(true).expect("release the model");
    assert!(harness.oneshot.wait_for_idle(&harness.deployment, CONV, Duration::from_secs(5)).await);
    assert_eq!(harness.first("turn.ended")["outcome"], "completed");
    assert!(!harness.types().contains(&"runtime.error".to_string()), "{:?}", harness.types());
}

/// The negative control: with no question open, a model that says nothing is still timed out.
#[tokio::test]
async fn a_silent_model_with_no_open_question_is_still_timed_out() {
    let (_release, gate) = tokio::sync::watch::channel(false);
    let harness = Harness::build(
        "https://one.example-silent.test",
        ScriptedModel::holding(&["답했습니다"], gate),
        OneshotConfig { model_timeout: Duration::from_millis(40) },
    );
    harness.ask("cmd_1", "질문").await;
    assert_eq!(harness.first("runtime.error")["code"], "model_error");
    assert_eq!(harness.first("turn.ended")["outcome"], "failed");
}

// ---------------------------------------------------------------------------
// The working folder, and what an event may carry
// ---------------------------------------------------------------------------

/// A workspace id the registry does not know fails the turn before the model is asked anything,
/// instead of quietly running in the default folder.
#[tokio::test]
async fn an_unknown_workspace_fails_the_turn_without_asking_the_model() {
    let harness = Harness::new("https://one.example-folder-2.test", &["답"]);
    harness.start_in("wks_forgottenXXXXXXXXXXXXX");

    harness.ask("cmd_1", "질문").await;

    assert_eq!(harness.model.calls(), 0);
    assert_eq!(harness.first("runtime.error")["code"], "workspace_not_found");
    assert_eq!(harness.first("turn.ended")["outcome"], "failed");
}

/// A registered workspace is where the runner works, and its path stays on this side: design §5
/// keeps absolute paths off the protocol in both directions, and no event carries one.
#[tokio::test]
async fn a_registered_workspace_is_the_runners_folder_and_no_event_carries_its_path() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().canonicalize().expect("canonical");
    let root_text = root.to_str().expect("utf-8").to_string();
    let harness = Harness::new(
        "https://one.example-folder.test",
        // A reply that happens to quote the folder is the model's text, recorded as such; the test
        // keeps it out so that the assertion below is about what the app adds.
        &["여기서 작업합니다."],
    );
    let workspace = simple_issue_tracker_relay_lib::runtime::workspaces::ensure(
        harness.ctx.as_ref(),
        &harness.deployment,
        None,
        "notes",
    )
    .await
    .expect("a workspace");
    harness.ctx.ui_script().push_folder(Some(root.clone()));
    simple_issue_tracker_relay_lib::runtime::workspaces::register_root(
        harness.ctx.as_ref(),
        &harness.deployment,
        &workspace.workspace_id,
    )
    .await
    .expect("the folder is registered");
    harness.start_in(&workspace.workspace_id);

    harness.ask("cmd_1", "이 폴더 구조 알려줘").await;

    let seen = harness.model.seen.lock().expect("seen").clone();
    assert_eq!(seen[0].cwd.as_deref(), Some(root_text.as_str()));
    assert_eq!(harness.first("turn.ended")["outcome"], "completed");
    for (kind, payload) in harness.events() {
        let text = payload.to_string();
        assert!(
            !text.contains(&root_text),
            "{kind} carries an absolute path (design §5): {text}"
        );
    }
}
