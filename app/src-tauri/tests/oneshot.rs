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

use simple_issue_tracker_relay_lib::runtime::cancel::Cancel;
use simple_issue_tracker_relay_lib::runtime::oneshot::{
    ModelRunner, ModelTurn, Oneshot, OneshotConfig, OneshotFuture, PromptInput, TurnDone, TurnFailure, TurnOutput,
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
    /// Turns that saw their cancel while held.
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
    fn send<'a>(
        &'a self,
        turn: ModelTurn,
        out: &'a dyn TurnOutput,
        cancel: &'a Cancel,
    ) -> OneshotFuture<'a, Result<TurnDone, TurnFailure>> {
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
                    // The turn's cancel is noticed while held, as a real runner races it; the
                    // reply is still given once released, so the coordinator has to be the one
                    // that does not record it.
                    tokio::select! {
                        _ = gate.changed() => {}
                        () = cancel.cancelled() => {
                            self.interrupts.fetch_add(1, Ordering::SeqCst);
                            let _ = gate.changed().await;
                        }
                    }
                }
            }
            let reply = {
                let replies = self.replies.lock().expect("replies");
                replies.get(index).or_else(|| replies.last()).cloned().unwrap_or_default()
            };
            out.delta(&reply);
            Ok(TurnDone::default())
        })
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
                run_path: "oneshot".into(),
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
    for _ in 0..500 {
        if model.interrupts.load(Ordering::SeqCst) == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(model.interrupts.load(Ordering::SeqCst), 1, "the runner saw the turn's cancel");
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

// ---------------------------------------------------------------------------
// HTTP runners: streamed, with a sealed history, cancelled mid-request (plan P4 §2.6–2.7)
// ---------------------------------------------------------------------------

mod http {
    use super::*;
    use simple_issue_tracker_relay_lib::runtime::conversations::{save_start, StartMeta};
    use simple_issue_tracker_relay_lib::runtime::oneshot::RuntimeModelRunner;
    use simple_issue_tracker_relay_lib::runtime::providers::fake_server::{script, FakeModelServer, Reply};
    use simple_issue_tracker_relay_lib::runtime::providers::Dialect;
    use simple_issue_tracker_relay_lib::runtime::runners::{self, HttpRunner, Runner};
    use simple_issue_tracker_relay_lib::runtime::sessions::{self, SessionStore};

    pub(super) const ORIGIN: &str = "https://one.example-http.test";

    pub(super) struct Http {
        pub ctx: Arc<InMemoryRuntimeContext>,
        pub store: SessionStore,
        pub oneshot: Arc<Oneshot>,
    }

    impl Http {
        /// A conversation on an HTTP runner of `runner_type` whose endpoint is `server`.
        pub async fn new(runner_type: &str, server: &FakeModelServer) -> Http {
            let ctx = Arc::new(InMemoryRuntimeContext::new());
            ctx.register_deployment(ORIGIN);
            turns::create(
                ctx.as_ref(),
                &ConversationRow {
                    deployment_id: ORIGIN.into(),
                    conversation_id: CONV.into(),
                    run_path: "oneshot".into(),
                    revision: 1,
                    generation: 1,
                },
            )
            .expect("create the conversation");
            runners::save(
                ctx.as_ref(),
                &[Runner::Http(HttpRunner {
                    id: "rnr_http".into(),
                    r#type: runner_type.into(),
                    name: "fake".into(),
                    base_url: server.base_url(),
                    api_key: Some("k".into()),
                    models: vec![],
                    account: None,
                })],
            )
            .await
            .expect("seed the runner");
            save_start(
                ctx.as_ref(),
                ORIGIN,
                CONV,
                &StartMeta { runner_id: "rnr_http".into(), model: "m".into(), ..Default::default() },
            )
            .expect("start record");
            let store = SessionStore::new();
            let oneshot = Http::coordinator(&ctx, &store);
            Http { ctx, store, oneshot }
        }

        /// A coordinator over the same storage — what the app builds again after a restart.
        pub fn coordinator(ctx: &Arc<InMemoryRuntimeContext>, store: &SessionStore) -> Arc<Oneshot> {
            let shared: Arc<dyn RuntimeContext> = Arc::clone(ctx) as Arc<dyn RuntimeContext>;
            Arc::new(Oneshot::new(
                Arc::clone(&shared),
                Arc::new(RuntimeModelRunner::new(shared, store.clone())) as Arc<dyn ModelRunner>,
            ))
        }

        pub fn prompt(&self, command_id: &str, text: &str) {
            self.oneshot
                .prompt(ORIGIN, CONV, PromptInput { command_id: command_id.into(), text: text.into() })
                .expect("accepted");
        }

        pub async fn ask(&self, command_id: &str, text: &str) {
            self.prompt(command_id, text);
            assert!(self.oneshot.wait_for_idle(ORIGIN, CONV, Duration::from_secs(10)).await, "the turn did not finish");
        }

        pub fn events(&self) -> Vec<(String, serde_json::Value)> {
            EventLog::new(Arc::clone(&self.ctx) as Arc<dyn RuntimeContext>)
                .events_after(ORIGIN, CONV, 1, CURSOR_START)
                .expect("events")
                .into_iter()
                .map(|e| (e.kind, e.payload))
                .collect()
        }

        pub fn of(&self, kind: &str) -> Vec<serde_json::Value> {
            self.events().into_iter().filter(|(k, _)| k == kind).map(|(_, p)| p).collect()
        }

        pub fn shown(&self) -> String {
            self.of("conversation.delta").iter().map(|d| d["textDelta"].as_str().unwrap_or("").to_string()).collect()
        }

        pub async fn wait_for_text(&self, text: &str) {
            for _ in 0..500 {
                if self.shown().contains(text) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("never shown: {text}; events {:?}", self.events());
        }
    }

    fn anthropic_head(text: &str) -> Vec<u8> {
        let events = [
            serde_json::json!({ "type": "message_start", "message": { "id": "msg_1", "type": "message", "role": "assistant", "content": [],
                "usage": { "input_tokens": 3, "output_tokens": 1 } } }),
            serde_json::json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "text", "text": "" } }),
            serde_json::json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "text_delta", "text": text } }),
        ];
        events.iter().map(|e| format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap())).collect::<String>().into_bytes()
    }

    /// Text reaches the page as it streams; the turn's usage is on `turn.ended`; and what the model
    /// was told and answered is there for the next turn — after a restart too, because it is stored,
    /// not held in memory.
    #[tokio::test]
    async fn an_http_turn_streams_and_its_history_survives_a_restart() {
        let server = FakeModelServer::start().await;
        server.push(script::text(Dialect::Anthropic, &["첫 ", "답입니다."]));
        server.push(script::text(Dialect::Anthropic, &["둘째 답."]));
        let http = Http::new("anthropic", &server).await;

        http.ask("cmd_1", "첫 질문").await;
        assert!(http.of("conversation.delta").len() >= 2, "streamed in pieces: {:?}", http.events());
        assert_eq!(http.shown(), "첫 답입니다.");
        let ended = &http.of("turn.ended")[0];
        assert_eq!(ended["outcome"], "completed");
        assert_eq!(ended["usage"]["inputTokens"], script::INPUT_TOKENS);
        assert_eq!(ended["usage"]["outputTokens"], script::OUTPUT_TOKENS);

        // A restart: a new coordinator and runner over the same storage.
        let after = Http { oneshot: Http::coordinator(&http.ctx, &http.store), ctx: Arc::clone(&http.ctx), store: http.store.clone() };
        after.ask("cmd_2", "둘째 질문").await;
        let second = &server.seen()[1].body;
        assert_eq!(
            second["messages"],
            serde_json::json!([
                { "role": "user", "content": [{ "type": "text", "text": "첫 질문" }] },
                { "role": "assistant", "content": [{ "type": "text", "text": "첫 답입니다." }] },
                { "role": "user", "content": [{ "type": "text", "text": "둘째 질문" }] },
            ])
        );
    }

    /// `conversation.interrupt` mid-stream: the request is dropped (the server sees the connection
    /// go, which is how a local server stops generating), the turn ends `interrupted`, and the text
    /// already shown is what the history keeps.
    #[tokio::test]
    async fn an_interrupt_drops_the_request_and_keeps_what_was_shown() {
        let server = FakeModelServer::start().await;
        server.push(Reply::hang("text/event-stream", anthropic_head("부분")));
        server.push(script::text(Dialect::Anthropic, &["다음."]));
        let http = Http::new("anthropic", &server).await;

        http.prompt("cmd_1", "긴 질문");
        http.wait_for_text("부분").await;
        http.oneshot.interrupt(ORIGIN, CONV).await.expect("interrupt");
        assert!(http.oneshot.wait_for_idle(ORIGIN, CONV, Duration::from_secs(5)).await);
        assert_eq!(http.of("turn.ended")[0]["outcome"], "interrupted");
        assert!(server.wait_for_disconnects(1).await, "the request was left running");

        http.ask("cmd_2", "다음 질문").await;
        let messages = &server.seen()[1].body["messages"];
        assert_eq!(messages[1], serde_json::json!({ "role": "assistant", "content": [{ "type": "text", "text": "부분" }] }));
    }

    /// 전체 작업 중단 stops a server's sessions, and its one-shot turns with them.
    #[tokio::test]
    async fn stopping_the_servers_work_cancels_its_one_shot_turn() {
        let server = FakeModelServer::start().await;
        server.push(Reply::hang("text/event-stream", anthropic_head("…")));
        let http = Http::new("anthropic", &server).await;
        http.prompt("cmd_1", "질문");
        http.wait_for_text("…").await;
        sessions::stop_deployment(&http.store, ORIGIN).await;
        assert!(http.oneshot.wait_for_idle(ORIGIN, CONV, Duration::from_secs(5)).await);
        assert_eq!(http.of("turn.ended")[0]["outcome"], "interrupted");
        assert!(server.wait_for_disconnects(1).await);
    }

    /// The loop end to end through the coordinator: the model's native call goes to the gate, the
    /// page sees `conversation.tool-call` (the host's tool, the app's id) and its result, then the
    /// answer; `turn.ended.usage` sums both requests and the ledger has the turn under its runner.
    #[tokio::test]
    async fn an_http_turn_calls_a_host_tool_and_records_it() {
        use simple_issue_tracker_relay_lib::runtime::toolhost::gate::UncheckedGate;
        use simple_issue_tracker_relay_lib::runtime::toolhost::{FakeToolHost, ToolHost};
        let server = FakeModelServer::start().await;
        server.push(script::calls(Dialect::Ollama, "", &[("", "add_note", r#"{"title":"장보기"}"#)]));
        server.push(script::text(Dialect::Ollama, &["메모를 남겼습니다."]));
        server.route("/api/show", Reply::status(200, r#"{"capabilities":["completion","tools"]}"#));
        let http = Http::new("ollama", &server).await;
        let schema = serde_json::json!({ "type": "object", "additionalProperties": false, "required": ["title"], "properties": { "title": { "type": "string" } } });
        let host = FakeToolHost::new(vec![FakeToolHost::tool("add_note", true, schema)]);
        http.ctx.set_tool_host(ORIGIN, Some(host.clone() as Arc<dyn ToolHost>));
        let shared: Arc<dyn RuntimeContext> = Arc::clone(&http.ctx) as Arc<dyn RuntimeContext>;
        let runner = RuntimeModelRunner::new(Arc::clone(&shared), http.store.clone())
            .with_tool_access(Arc::new(UncheckedGate::new(Arc::clone(&shared))));
        let http = Http {
            oneshot: Arc::new(Oneshot::new(shared, Arc::new(runner) as Arc<dyn ModelRunner>)),
            ctx: Arc::clone(&http.ctx),
            store: http.store.clone(),
        };

        http.ask("cmd_1", "장보기 메모 남겨줘").await;

        assert_eq!(host.calls().len(), 1);
        assert_eq!(host.calls()[0].args, serde_json::json!({ "title": "장보기" }));
        let types: Vec<String> = http.events().into_iter().map(|(k, _)| k).collect();
        assert_eq!(
            types,
            ["turn.started", "conversation.tool-call", "conversation.tool-result", "conversation.delta", "turn.ended"],
        );
        let call = &http.of("conversation.tool-call")[0];
        assert_eq!(call["name"], "add_note");
        assert_eq!(call["source"], "host");
        assert_eq!(call["input"], serde_json::json!({ "title": "장보기" }));
        let result = &http.of("conversation.tool-result")[0];
        assert_eq!(result["toolUseId"], call["toolUseId"]);
        assert_eq!(result["ok"], true);
        let ended = &http.of("turn.ended")[0];
        assert_eq!(ended["outcome"], "completed");
        assert_eq!(ended["usage"]["outputTokens"], 2 * script::OUTPUT_TOKENS);
        let storage = http.ctx.storage().expect("storage");
        let ledger: (String, i64) = storage
            .conn()
            .query_row("SELECT runner_id, output FROM usage WHERE kind = 'turn'", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .expect("one ledger row");
        assert_eq!(ledger, ("rnr_http".to_string(), 2 * script::OUTPUT_TOKENS as i64));
    }

    /// §2.2. An Ollama model whose server does not list `tools` among its capabilities is asked
    /// without tools — the host is not even listed — and the answer is remembered for the model.
    #[tokio::test]
    async fn a_model_without_tool_support_is_asked_without_tools() {
        use simple_issue_tracker_relay_lib::runtime::toolhost::gate::UncheckedGate;
        use simple_issue_tracker_relay_lib::runtime::toolhost::{FakeToolHost, ToolHost};
        let server = FakeModelServer::start().await;
        server.route("/api/show", Reply::status(200, r#"{"capabilities":["completion","vision"]}"#));
        server.push(script::text(Dialect::Ollama, &["도구 없이 답합니다."]));
        server.push(script::text(Dialect::Ollama, &["또."]));
        let http = Http::new("ollama", &server).await;
        let schema = serde_json::json!({ "type": "object", "additionalProperties": false });
        let host = FakeToolHost::new(vec![FakeToolHost::tool("add_note", true, schema)]);
        http.ctx.set_tool_host(ORIGIN, Some(host.clone() as Arc<dyn ToolHost>));
        let shared: Arc<dyn RuntimeContext> = Arc::clone(&http.ctx) as Arc<dyn RuntimeContext>;
        let runner = RuntimeModelRunner::new(Arc::clone(&shared), http.store.clone())
            .with_tool_access(Arc::new(UncheckedGate::new(Arc::clone(&shared))));
        let http = Http {
            oneshot: Arc::new(Oneshot::new(shared, Arc::new(runner) as Arc<dyn ModelRunner>)),
            ctx: Arc::clone(&http.ctx),
            store: http.store.clone(),
        };
        http.ask("cmd_1", "질문").await;
        http.ask("cmd_2", "질문 둘").await;
        let chats = server.seen_at("/api/chat");
        assert_eq!(chats.len(), 2);
        assert!(chats.iter().all(|c| c.body.get("tools").is_none()), "{:?}", chats[0].body);
        assert_eq!(host.lists(), 0);
        assert_eq!(server.seen_at("/api/show").len(), 1, "asked once for the model");
        assert_eq!(http.of("turn.ended")[1]["outcome"], "completed");
    }

    /// §2.2. A generic OpenAI-style server gets tools only when its account's switch is on; when it
    /// then refuses the first request that offered them, the turn fails `tools_unsupported`.
    #[tokio::test]
    async fn an_opt_in_server_that_refuses_tools_is_tools_unsupported() {
        use simple_issue_tracker_relay_lib::runtime::accounts::model::{AccountOptions, Tools};
        use simple_issue_tracker_relay_lib::runtime::toolhost::gate::UncheckedGate;
        use simple_issue_tracker_relay_lib::runtime::toolhost::{FakeToolHost, ToolHost};
        let server = FakeModelServer::start().await;
        server.push(Reply::status(400, r#"{"error":{"message":"tools param requires --jinja flag"}}"#));
        let http = Http::new("llamacpp", &server).await;
        runners::save(
            http.ctx.as_ref(),
            &[Runner::Http(HttpRunner {
                id: "rnr_http".into(),
                r#type: "llamacpp".into(),
                name: "fake".into(),
                base_url: server.base_url(),
                api_key: None,
                models: vec![],
                account: Some(AccountOptions { managed: false, tools: Some(Tools::On), max_output_tokens: None, prices: Default::default() }),
            })],
        )
        .await
        .expect("switch on");
        let schema = serde_json::json!({ "type": "object", "additionalProperties": false });
        http.ctx.set_tool_host(ORIGIN, Some(FakeToolHost::new(vec![FakeToolHost::tool("add_note", true, schema)]) as Arc<dyn ToolHost>));
        let shared: Arc<dyn RuntimeContext> = Arc::clone(&http.ctx) as Arc<dyn RuntimeContext>;
        let runner = RuntimeModelRunner::new(Arc::clone(&shared), http.store.clone())
            .with_tool_access(Arc::new(UncheckedGate::new(Arc::clone(&shared))));
        let http = Http {
            oneshot: Arc::new(Oneshot::new(shared, Arc::new(runner) as Arc<dyn ModelRunner>)),
            ctx: Arc::clone(&http.ctx),
            store: http.store.clone(),
        };
        http.ask("cmd_1", "질문").await;
        assert!(server.seen()[0].body.get("tools").is_some());
        let error = &http.of("runtime.error")[0];
        assert_eq!(error["code"], "tools_unsupported");
        assert!(error["message"].as_str().unwrap().contains("--jinja"), "{error}");
    }

    /// A vendor error mid-stream fails the turn with the vendor's sentence; the turn's question is
    /// not kept for the next one as if it had been answered.
    #[tokio::test]
    async fn a_vendor_error_fails_the_turn_with_its_message() {
        let server = FakeModelServer::start().await;
        server.push(script::error(Dialect::Ollama, "model is overloaded"));
        let http = Http::new("ollama", &server).await;
        http.ask("cmd_1", "질문").await;
        let error = &http.of("runtime.error")[0];
        assert_eq!(error["code"], "model_error");
        assert!(error["message"].as_str().unwrap().contains("model is overloaded"), "{error}");
        assert_eq!(http.of("turn.ended")[0]["outcome"], "failed");
    }
}
