//! The app's own code sends a user turn (`CommandCore::app_prompt`) through the real command core:
//! recorded, sequenced and refused exactly as a page's `conversation.prompt`, for the app's own
//! screens' conversations only, with no way for a page to send as the app.
//!
//! The conversation runs on an HTTP runner (a scripted `FakeModelServer`) through the real
//! `RuntimeBackend` and one-shot coordinator, which record the turn's events themselves.

use std::sync::Arc;
use std::time::Duration;

use ari_base_lib::runtime::commands::{AppPromptError, AppStart, CommandBackend, CommandCore, CommandMeta, InMemoryScope, RegistryScope, RuntimeBackend, ScopeCheck};
use ari_base_lib::runtime::context::RuntimeContext;
use ari_base_lib::runtime::ids::ConversationId;
use ari_base_lib::runtime::oneshot::{ModelRunner, Oneshot, RuntimeModelRunner};
use ari_base_lib::runtime::origins::{self, TrustKind, BUNDLED_ORIGIN};
use ari_base_lib::runtime::outbox::{EventLog, CURSOR_START};
use ari_base_lib::runtime::protocol::InnerCommand;
use ari_base_lib::runtime::providers::fake_server::{script, FakeModelServer, Reply as ModelReply};
use ari_base_lib::runtime::providers::Dialect;
use ari_base_lib::runtime::runners::{self, HttpRunner, Runner};
use ari_base_lib::runtime::test_ctx::InMemoryRuntimeContext;
use ari_base_lib::transport::{ApprovedBrowsers, PausedDeployments};

const OTHER: &str = "https://issue.example-a.test";
const BROWSER: &str = "brw_19CAqY3_VUp3r-nz-R9mxA";
const CONV: &str = "conv_eBDSuDrJ2V6vMAmsykyHJg";
const SETTLE: Duration = Duration::from_secs(20);

struct Rig {
    ctx: Arc<InMemoryRuntimeContext>,
    core: Arc<CommandCore>,
    pauses: Arc<PausedDeployments>,
    server: FakeModelServer,
    next: std::sync::atomic::AtomicU32,
}

async fn rig() -> Rig {
    rig_with(false).await
}

/// `registry`: the scope the app runs (`RegistryScope`, no page approved) instead of the in-memory one.
async fn rig_with(registry: bool) -> Rig {
    let ctx = Arc::new(InMemoryRuntimeContext::new());
    origins::ensure_origin(ctx.as_ref(), BUNDLED_ORIGIN, TrustKind::Bundled, "app").expect("bundled");
    ctx.register_deployment(OTHER);
    let backend = Arc::new(RuntimeBackend::new(ctx.clone() as Arc<dyn RuntimeContext>));
    backend.set_oneshot(Arc::new(Oneshot::new(
        ctx.clone() as Arc<dyn RuntimeContext>,
        Arc::new(RuntimeModelRunner::new(ctx.clone() as Arc<dyn RuntimeContext>, backend.sessions().clone())) as Arc<dyn ModelRunner>,
    )));
    let scope: Arc<dyn ScopeCheck> = if registry {
        Arc::new(RegistryScope::new(ctx.clone() as Arc<dyn RuntimeContext>, Arc::new(ApprovedBrowsers::new())))
    } else {
        let scope = Arc::new(InMemoryScope::new());
        scope.approve_browser(BUNDLED_ORIGIN, BROWSER);
        scope.approve_browser(OTHER, BROWSER);
        scope
    };
    let pauses = Arc::new(PausedDeployments::new());
    let core = CommandCore::new(ctx.clone() as Arc<dyn RuntimeContext>, scope, backend.clone() as Arc<dyn CommandBackend>)
        .with_pause_gate(Arc::clone(&pauses));
    backend.sessions().set_tool_gate(Arc::clone(core.tool_gate()));
    let server = FakeModelServer::start().await;
    server.route("/api/show", ModelReply::status(200, r#"{"capabilities":["completion"]}"#));
    runners::save(
        ctx.as_ref(),
        &[Runner::Http(HttpRunner { id: "rnr_http".into(), r#type: "ollama".into(), name: "model".into(), base_url: server.base_url(), api_key: None, models: vec!["m".into()], account: None, ..Default::default() })],
    )
    .await
    .expect("runner");
    Rig { ctx, core: Arc::new(core), pauses, server, next: std::sync::atomic::AtomicU32::new(0) }
}

fn page() -> CommandMeta {
    CommandMeta { browser_key_id: BROWSER.into(), device_id: "dev_5BsJZSPshSbKBs11uZRzuQ".into(), local: true }
}

impl Rig {
    /// A command as a page sends it: `type` and its own fields, plus the §3.0 ones.
    fn command(&self, conversation: &str, mut fields: serde_json::Value) -> InnerCommand {
        let n = self.next.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        let object = fields.as_object_mut().expect("object");
        object.insert("commandId".into(), serde_json::json!(format!("cmd_{n:0>22}")));
        object.insert("clientRequestId".into(), serde_json::json!(format!("req_{n:0>22}")));
        object.insert("conversationId".into(), serde_json::json!(conversation));
        object.insert("generation".into(), serde_json::json!(1));
        object.insert("issuedAtMs".into(), serde_json::json!(1));
        object.entry("expectedRevision").or_insert(serde_json::Value::Null);
        serde_json::from_value(fields).expect("a command")
    }

    async fn start(&self, origin: &str, conversation: &str) {
        let start = self.command(conversation, serde_json::json!({ "type": "conversation.start", "runnerId": "rnr_http", "model": "m", "mode": "" }));
        let outcome = self.core.handle(origin, start, page()).await;
        assert!(outcome.rejected_code().is_none(), "{:?}", outcome.response);
    }

    fn events(&self, origin: &str, conversation: &str) -> Vec<(String, serde_json::Value)> {
        EventLog::new(self.ctx.clone() as Arc<dyn RuntimeContext>)
            .events_after(origin, conversation, 1, CURSOR_START)
            .expect("events")
            .into_iter()
            .map(|e| (e.kind, e.payload))
            .collect()
    }

    fn user_texts(&self) -> Vec<String> {
        self.events(BUNDLED_ORIGIN, CONV)
            .into_iter()
            .filter(|(kind, e)| kind == "conversation.delta" && e["channel"] == "user")
            .map(|(_, e)| e["textDelta"].as_str().unwrap_or_default().to_string())
            .collect()
    }

    async fn turns_ended(&self, n: usize) {
        tokio::time::timeout(SETTLE, async {
            while self.events(BUNDLED_ORIGIN, CONV).iter().filter(|(kind, _)| kind == "turn.ended").count() < n {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the turn ended");
    }
}

fn conv() -> ConversationId {
    CONV.parse().expect("id")
}

/// The app's turn runs as a page's would: the question in the history under the command's id,
/// `command.accepted` before the turn, `turn.started` naming the command, the model asked the text.
#[tokio::test]
async fn the_apps_turn_is_recorded_and_sequenced_like_a_pages() {
    let rig = rig().await;
    rig.start(BUNDLED_ORIGIN, CONV).await;
    rig.server.push(script::text(Dialect::Ollama, &["noted"]));
    let accepted = rig.core.app_prompt(&conv(), "The document was saved.".into()).await.expect("sent");
    rig.turns_ended(1).await;

    let events = rig.events(BUNDLED_ORIGIN, CONV);
    let at = |kind: &str| events.iter().position(|(k, e)| k == kind && (e["commandId"] == accepted.command_id.as_str() || e["turnId"] == accepted.command_id.as_str()));
    let question = at("conversation.delta").expect("the question is in the history");
    assert_eq!(events[question].1["channel"], "user");
    assert_eq!(events[question].1["textDelta"], "The document was saved.");
    let accepted_at = at("command.accepted").expect("accepted");
    let started = events.iter().position(|(k, e)| k == "turn.started" && e["commandId"] == accepted.command_id.as_str()).expect("turn.started names the command");
    let completed = at("command.completed").expect("completed");
    assert!(accepted_at < question && question < completed && accepted_at < started, "{events:#?}");
    assert_eq!(events[completed].1["revision"], accepted.revision);
    let ended = events.iter().rev().find(|(k, _)| k == "turn.ended").expect("ended");
    assert_eq!(ended.1["outcome"], "completed", "{ended:?}");

    let asked: Vec<serde_json::Value> = rig.server.seen().into_iter().filter(|s| s.path == "/api/chat").map(|s| s.body).collect();
    let messages = asked.last().expect("the model was asked")["messages"].as_array().expect("messages").clone();
    assert_eq!(messages.last().unwrap()["content"], "The document was saved.");

    // De-duplicated like any command: every one of the app's sends is its own command.
    rig.server.push(script::text(Dialect::Ollama, &["again"]));
    let second = rig.core.app_prompt(&conv(), "Saved again.".into()).await.expect("sent");
    assert_ne!(second.command_id, accepted.command_id);
    assert!(second.revision > accepted.revision);
    rig.turns_ended(2).await;
    assert_eq!(rig.user_texts(), ["The document was saved.", "Saved again."]);
}

/// While a turn is under way the app's prompt is refused as `TurnRunning`, and nothing of it is
/// recorded; once the turn is over it goes through.
#[tokio::test]
async fn a_prompt_while_a_turn_runs_is_turn_running_and_records_nothing() {
    let rig = rig().await;
    rig.start(BUNDLED_ORIGIN, CONV).await;
    // A reply that takes a while: the turn is under way until its last piece.
    rig.server.push(script::text(Dialect::Ollama, &["a", "b", "c", "d"]).paced(Duration::from_millis(400)));
    let prompt = rig.command(CONV, serde_json::json!({ "type": "conversation.prompt", "text": "a page's question" }));
    assert!(rig.core.handle(BUNDLED_ORIGIN, prompt, page()).await.rejected_code().is_none());
    assert!(rig.server.wait_for_requests(1).await);
    let before = rig.events(BUNDLED_ORIGIN, CONV).len();
    assert_eq!(rig.core.app_prompt(&conv(), "An event.".into()).await, Err(AppPromptError::TurnRunning));
    assert_eq!(rig.events(BUNDLED_ORIGIN, CONV).len(), before, "nothing recorded");
    assert_eq!(rig.user_texts(), ["a page's question"]);

    rig.turns_ended(1).await;
    rig.server.push(script::text(Dialect::Ollama, &["ok"]));
    rig.core.app_prompt(&conv(), "An event.".into()).await.expect("sent once the turn is over");
    rig.turns_ended(2).await;
}

/// Under the scope the app runs, where a key nobody approved — and the app's own sends carry none —
/// acts as no account: the app still sends to the conversation it started itself (2026-12-19: every
/// app's first turn was refused as `NoSuchConversation`).
#[tokio::test]
async fn the_app_sends_to_the_conversation_it_started_under_the_apps_own_scope() {
    let rig = rig_with(true).await;
    rig.core
        .app_start(AppStart { conversation_id: conv(), runner_id: "rnr_http".into(), model: "m".into(), title: None, context: None, instructions: None })
        .await
        .expect("started");
    rig.server.push(script::text(Dialect::Ollama, &["noted"]));
    rig.core.app_prompt(&conv(), "Make the app.".into()).await.expect("sent");
    rig.turns_ended(1).await;
    assert_eq!(rig.user_texts(), ["Make the app."]);
}

/// Only a conversation of the app's own screens: an unknown id, and another origin's conversation
/// under any id, are `NoSuchConversation`, and nothing is recorded in the other origin's.
#[tokio::test]
async fn only_the_apps_own_conversations_can_be_sent_to() {
    let rig = rig().await;
    assert_eq!(rig.core.app_prompt(&conv(), "x".into()).await, Err(AppPromptError::NoSuchConversation));
    rig.start(OTHER, CONV).await;
    let before = rig.events(OTHER, CONV).len();
    assert_eq!(rig.core.app_prompt(&conv(), "x".into()).await, Err(AppPromptError::NoSuchConversation));
    assert_eq!(rig.events(OTHER, CONV).len(), before);
    assert!(rig.server.seen().iter().all(|s| s.path == "/api/show"), "no model was asked");
}

/// The app's turn framed for the model shows a plain line: the history records the shown line,
/// marked as the app's (`fromApp`), and the conversation's title comes from it, while the model is
/// asked the framed text whole. A page cannot name a shown line: `shown` is not on the wire, so a
/// prompt naming it is not a command at all.
#[tokio::test]
async fn the_apps_framed_turn_shows_its_plain_line_and_the_model_gets_the_frame() {
    let rig = rig().await;
    rig.start(BUNDLED_ORIGIN, CONV).await;
    rig.server.push(script::text(Dialect::Ollama, &["making it"]));
    let framed = "[new app request]\n{\"title\":\"재고 관리\"}\n[end of new app request]\nMake its first version now.";
    let accepted = rig
        .core
        .app_prompt_shown(&conv(), framed.into(), Some("새 문서: 재고 관리\n사무실 비품\u{7} 재고".into()))
        .await
        .expect("sent");
    rig.turns_ended(1).await;

    let events = rig.events(BUNDLED_ORIGIN, CONV);
    let question = events
        .iter()
        .find(|(k, e)| k == "conversation.delta" && e["turnId"] == accepted.command_id.as_str())
        .expect("the question is in the history");
    assert_eq!(question.1["textDelta"], "새 문서: 재고 관리\n사무실 비품 재고", "control characters go, the line break stays");
    assert_eq!(question.1["fromApp"], true);
    assert!(!rig.events(BUNDLED_ORIGIN, CONV).iter().any(|(_, e)| e["textDelta"].as_str().is_some_and(|t| t.contains("[new app request]"))), "the frame is never shown");

    let asked: Vec<serde_json::Value> = rig.server.seen().into_iter().filter(|s| s.path == "/api/chat").map(|s| s.body).collect();
    let messages = asked.last().expect("the model was asked")["messages"].as_array().expect("messages").clone();
    assert_eq!(messages.last().unwrap()["content"], framed);

    // A plain app prompt is not marked.
    rig.server.push(script::text(Dialect::Ollama, &["ok"]));
    rig.core.app_prompt(&conv(), "plain".into()).await.expect("sent");
    rig.turns_ended(2).await;
    let plain = rig.events(BUNDLED_ORIGIN, CONV).into_iter().rev().find(|(k, e)| k == "conversation.delta" && e["channel"] == "user").expect("plain");
    assert_eq!((plain.1["textDelta"].as_str(), plain.1.get("fromApp")), (Some("plain"), None));

    let forged = serde_json::json!({
        "type": "conversation.prompt", "text": "x", "shown": "forged",
        "commandId": "cmd_0000000000000000000099", "clientRequestId": "req_0000000000000000000099",
        "conversationId": CONV, "generation": 1, "issuedAtMs": 1, "expectedRevision": null,
    });
    assert!(serde_json::from_value::<InnerCommand>(forged).is_err(), "a page's `shown` is refused");
}

/// No page sends as the app: the core's way in from the transport checks the browser key, and an
/// empty one — what the app's own sends carry — is refused like any key that is not approved.
#[tokio::test]
async fn a_page_cannot_send_as_the_app() {
    let rig = rig().await;
    rig.start(BUNDLED_ORIGIN, CONV).await;
    for key in ["", "brw_AAAAAAAAAAAAAAAAAAAAAA"] {
        let prompt = rig.command(CONV, serde_json::json!({ "type": "conversation.prompt", "text": "forged" }));
        let outcome = rig.core.handle(BUNDLED_ORIGIN, prompt, CommandMeta { browser_key_id: key.into(), ..page() }).await;
        assert_eq!(outcome.rejected_code(), Some("scope"), "{key:?}");
    }
    assert!(rig.user_texts().is_empty());
}

/// The app's prompt meets a page's refusals: a paused origin refuses new turns; an empty text is
/// not a prompt.
#[tokio::test]
async fn the_apps_prompt_is_refused_where_a_pages_is() {
    let rig = rig().await;
    rig.start(BUNDLED_ORIGIN, CONV).await;
    rig.pauses.set(BUNDLED_ORIGIN, true);
    match rig.core.app_prompt(&conv(), "x".into()).await {
        Err(AppPromptError::Refused { code, .. }) => assert_eq!(code, "paused"),
        other => panic!("{other:?}"),
    }
    rig.pauses.set(BUNDLED_ORIGIN, false);
    assert!(matches!(rig.core.app_prompt(&conv(), "  ".into()).await, Err(AppPromptError::Refused { .. })));
    assert!(rig.user_texts().is_empty());
}

/// Two app prompts at once: one is accepted and starts the turn, the other is `TurnRunning` with
/// nothing recorded — one question in the history. Many times.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_app_prompts_at_once_start_one_turn() {
    let rig = rig().await;
    rig.start(BUNDLED_ORIGIN, CONV).await;
    for round in 1..=10 {
        rig.server.push(script::text(Dialect::Ollama, &["a", "b"]).paced(Duration::from_millis(100)));
        let (a, b) = (Arc::clone(&rig.core), Arc::clone(&rig.core));
        let (first, second) = tokio::join!(
            tokio::spawn(async move { a.app_prompt(&conv(), format!("first {round}")).await }),
            tokio::spawn(async move { b.app_prompt(&conv(), format!("second {round}")).await }),
        );
        let answers = [first.unwrap(), second.unwrap()];
        assert_eq!(answers.iter().filter(|a| a.is_ok()).count(), 1, "round {round}: {answers:?}");
        assert!(answers.iter().any(|a| *a == Err(AppPromptError::TurnRunning)), "round {round}: {answers:?}");
        rig.turns_ended(round).await;
        assert_eq!(rig.user_texts().len(), round, "round {round}: one question each round");
    }
}

/// A page's prompt and the app's at once: whichever the lane takes first starts the turn; when it is
/// the page's, the app's is `TurnRunning` and nothing of it is in the history. Many times.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pages_prompt_and_the_apps_at_once_never_leave_the_apps_question_unanswered() {
    let rig = Arc::new(rig().await);
    rig.start(BUNDLED_ORIGIN, CONV).await;
    for round in 1..=10 {
        rig.server.push(script::text(Dialect::Ollama, &["a", "b"]).paced(Duration::from_millis(100)));
        let page_prompt = rig.command(CONV, serde_json::json!({ "type": "conversation.prompt", "text": format!("page {round}") }));
        let (a, b) = (Arc::clone(&rig.core), Arc::clone(&rig.core));
        let (from_page, from_app) = tokio::join!(
            tokio::spawn(async move { a.handle(BUNDLED_ORIGIN, page_prompt, page()).await }),
            tokio::spawn(async move { b.app_prompt(&conv(), format!("app {round}")).await }),
        );
        let (from_page, from_app) = (from_page.unwrap(), from_app.unwrap());
        rig.turns_ended(round).await;
        let texts = rig.user_texts();
        match from_app {
            Ok(_) => assert!(texts.contains(&format!("app {round}")), "round {round}"),
            Err(AppPromptError::TurnRunning) => assert!(!texts.contains(&format!("app {round}")), "round {round}: recorded and refused: {texts:?}"),
            other => panic!("round {round}: {other:?} (page: {:?})", from_page.response),
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
}

/// A prompt sent the instant a turn's end is seen — `turn.ended` heard as it is recorded, while the
/// runtime may not have let go of the turn yet — is either accepted, with its turn, or
/// `TurnRunning` with nothing recorded; never a question recorded and then refused. Many times.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_prompt_sent_as_a_turn_ends_is_taken_or_turn_running_never_recorded_and_refused() {
    use ari_base_lib::runtime::events::EventFilter;
    let rig = rig().await;
    rig.start(BUNDLED_ORIGIN, CONV).await;
    const ROUNDS: usize = 30;
    for _ in 0..=ROUNDS {
        rig.server.push(script::text(Dialect::Ollama, &["ok"]));
    }
    let mut heard = rig.ctx.events().subscribe(EventFilter::Conversation { deployment_id: BUNDLED_ORIGIN.into(), conversation_id: CONV.into() });
    rig.core.app_prompt(&conv(), "event 0".into()).await.expect("the first");
    let mut busy = 0;
    for round in 1..=ROUNDS {
        tokio::time::timeout(SETTLE, async {
            while let Some(event) = heard.recv().await {
                if event.name == "turn.ended" {
                    return;
                }
            }
        })
        .await
        .expect("the turn ended");
        loop {
            match rig.core.app_prompt(&conv(), format!("event {round}")).await {
                Ok(_) => break,
                Err(AppPromptError::TurnRunning) => {
                    busy += 1;
                    tokio::task::yield_now().await;
                }
                Err(other) => panic!("round {round}: {other:?} — the question is in the history: {:?}", rig.user_texts()),
            }
        }
    }
    rig.turns_ended(ROUNDS + 1).await;
    let texts = rig.user_texts();
    assert_eq!(texts.len(), ROUNDS + 1, "one question per accepted prompt: {texts:?}");
    println!("TurnRunning answers while a turn was being let go of: {busy}");
}
