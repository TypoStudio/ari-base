//! The tool gate through the real command core (plan P4 §8.2, rule 1 and S-15).
//!
//! A write tool's prompt is an ordinary `permission.requested`, and `permission.respond` decides it
//! in the one place every prompt is decided: a page that holds no elevation in the conversation
//! (here an origin of trust kind `standalone`, T2) cannot approve it alone — this computer is asked,
//! and a no runs nothing. Checked twice, once for each path that reaches the gate: a raw
//! `tools/call` on the session's MCP capability (what the agent, or anything that read its
//! `mcp.json`, can send), and the gate called the way the HTTP tool loop calls it.
//!
//! Everything goes through the loopback with the real [`RuntimeBackend`]; the agent is
//! `tests/fixtures/fake-runner.sh` and the tool host a scripted [`FakeToolHost`].
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use ari_base_lib::crypto::frame::Frame;
use ari_base_lib::crypto::session::SessionKeys;
use ari_base_lib::runtime::cancel::Cancel;
use ari_base_lib::runtime::commands::{
    CommandBackend, CommandCore, RegistryScope, RuntimeBackend, ScopeCheck,
};
use ari_base_lib::runtime::context::RuntimeContext;
use ari_base_lib::runtime::ids::ConversationId;
use ari_base_lib::runtime::native::{NativeConfirmKind, NativeDecision};
use ari_base_lib::runtime::oneshot::{ModelRunner, Oneshot, RuntimeModelRunner};
use ari_base_lib::runtime::outbox::{EventLog, CURSOR_START};
use ari_base_lib::runtime::permissions::PermissionTable;
use ari_base_lib::runtime::providers::fake_server::{script, FakeModelServer, Reply as ModelReply};
use ari_base_lib::runtime::providers::Dialect;
use ari_base_lib::runtime::runners::{self, CliRunner, HttpRunner, Runner};
use ari_base_lib::runtime::test_ctx::InMemoryRuntimeContext;
use ari_base_lib::runtime::toolhost::gate::ToolGate;
use ari_base_lib::runtime::toolhost::{CallPath, FakeToolHost, ToolCaller, ToolHost};
use ari_base_lib::runtime::{config, conversations};
use ari_base_lib::transport::{
    ApprovedBrowsers, InMemoryHost, LocalTransportConfig, LocalTransportHandle, TransportHost,
};

mod common;
use common::{json_headers, open_sealed, send, FrameSpec, Reply, TestBrowser};

const DEPLOYMENT_A: &str = "https://issue.example-a.test";
const DEPLOYMENT_B: &str = "https://issue.example-b.test";
const BROWSER_KEY_ID: &str = "brw_19CAqY3_VUp3r-nz-R9mxA";
const PAIRING_ID: &str = "pair_eBDSuDrJ2V6vMAmsykyHJg";
const DEVICE_ID: &str = "dev_5BsJZSPshSbKBs11uZRzuQ";
const CLIENT_REQUEST_ID: &str = "req_8Tdjvus_SJ8G80rLWleiEA";
const CONTROL: &str = "-";
const CONVERSATION: &str = "conv_eBDSuDrJ2V6vMAmsykyHJg";
const SETTLE: Duration = Duration::from_secs(20);

struct Harness {
    handle: LocalTransportHandle,
    ctx: Arc<InMemoryRuntimeContext>,
    gate: Arc<ToolGate>,
    oneshot: Arc<Oneshot>,
    browser: TestBrowser,
    session_id: String,
    keys: SessionKeys,
    outbound_seq: std::cell::Cell<u64>,
    next_command: std::cell::Cell<u32>,
}

impl Harness {
    fn port(&self) -> u16 {
        self.handle.port()
    }

    fn headers(&self) -> Vec<(&str, &str)> {
        json_headers(DEPLOYMENT_A, Some(self.session_id.as_str()))
    }

    async fn get(&self, path: &str) -> serde_json::Value {
        let reply = send(self.port(), "GET", path, &self.headers(), None).await;
        open_sealed(&self.keys, &reply)
    }

    fn next_seq(&self) -> u64 {
        let seq = self.outbound_seq.get() + 1;
        self.outbound_seq.set(seq);
        seq
    }

    fn command_id(&self) -> String {
        let n = self.next_command.get() + 1;
        self.next_command.set(n);
        format!("cmd_{n:0>22}")
    }

    /// One control command (conversation `"-"`, generation 0, no revision).
    async fn control(&self, inner: serde_json::Value) -> serde_json::Value {
        self.post(CONTROL, 0, serde_json::Value::Null, inner).await
    }

    /// One conversation command, carrying the generation and revision the browser holds (§3.3).
    async fn conversation(
        &self,
        generation: u32,
        expected_revision: serde_json::Value,
        inner: serde_json::Value,
    ) -> serde_json::Value {
        self.post(CONVERSATION, generation, expected_revision, inner)
            .await
    }

    async fn post(
        &self,
        conversation_id: &str,
        generation: u32,
        expected_revision: serde_json::Value,
        inner: serde_json::Value,
    ) -> serde_json::Value {
        let reply = self.post_reply(conversation_id, generation, expected_revision, inner).await;
        open_sealed(&self.keys, &reply)
    }

    /// [`Self::post`] without opening the answer, for the refusals that are an HTTP status.
    async fn post_reply(
        &self,
        conversation_id: &str,
        generation: u32,
        expected_revision: serde_json::Value,
        mut inner: serde_json::Value,
    ) -> Reply {
        let command_id = self.command_id();
        let object = inner.as_object_mut().expect("an inner object");
        object.insert("commandId".into(), serde_json::json!(command_id));
        object.insert("clientRequestId".into(), serde_json::json!(CLIENT_REQUEST_ID));
        object.insert("conversationId".into(), serde_json::json!(conversation_id));
        object.insert("generation".into(), serde_json::json!(generation));
        object.insert("issuedAtMs".into(), serde_json::json!(1));
        object.insert("expectedRevision".into(), expected_revision);

        let frame = self.frame(conversation_id, &command_id, generation, &inner);
        send(
            self.port(),
            "POST",
            &format!("/v1/conversations/{conversation_id}/commands"),
            &self.headers(),
            Some(serde_json::to_vec(&frame).unwrap().as_slice()),
        )
        .await
    }

    fn frame(
        &self,
        conversation_id: &str,
        command_id: &str,
        generation: u32,
        inner: &serde_json::Value,
    ) -> Frame {
        let mut spec = FrameSpec::new(
            DEPLOYMENT_A,
            BROWSER_KEY_ID,
            DEVICE_ID,
            conversation_id,
            command_id,
            CLIENT_REQUEST_ID,
            self.next_seq(),
            self.handle.transport().host.now_ms(),
        );
        spec.generation = generation;
        common::seal(&spec, &self.keys, &self.browser.identity, inner)
    }
}

async fn boot() -> Harness {
    let ctx = Arc::new(InMemoryRuntimeContext::new());
    ctx.register_deployment(DEPLOYMENT_A);
    ctx.register_deployment(DEPLOYMENT_B);

    let backend = Arc::new(RuntimeBackend::new(ctx.clone() as Arc<dyn RuntimeContext>));
    // As `lib.rs` does: one-shot conversations (the HTTP tool loop) run on the real coordinator.
    let oneshot = Arc::new(Oneshot::new(
        ctx.clone() as Arc<dyn RuntimeContext>,
        Arc::new(RuntimeModelRunner::new(ctx.clone() as Arc<dyn RuntimeContext>, backend.sessions().clone()))
            as Arc<dyn ModelRunner>,
    ));
    backend.set_oneshot(Arc::clone(&oneshot));
    let browser = TestBrowser::new();
    let browsers = Arc::new(ApprovedBrowsers::new());
    common::approve_windows(
        &browsers,
        &[
            ("main", browser.approval(DEPLOYMENT_A, BROWSER_KEY_ID, PAIRING_ID, DEVICE_ID)),
            ("server-1", browser.approval(DEPLOYMENT_B, BROWSER_KEY_ID, PAIRING_ID, DEVICE_ID)),
        ],
    );
    let scope = Arc::new(RegistryScope::new(
        ctx.clone() as Arc<dyn RuntimeContext>,
        Arc::clone(&browsers),
    ));
    let core = Arc::new(CommandCore::new(
        ctx.clone() as Arc<dyn RuntimeContext>,
        scope as Arc<dyn ScopeCheck>,
        backend.clone() as Arc<dyn CommandBackend>,
    ));
    let host: Arc<InMemoryHost> = Arc::new(InMemoryHost::new());

    let handle = ari_base_lib::transport::start(
        LocalTransportConfig {
            port: 0,
            bind_v6: false,
            long_poll_ms: 400,
            ..LocalTransportConfig::default()
        },
        host as Arc<dyn TransportHost>,
        browsers,
    )
    .expect("start the loopback transport");
    common::install_device_identity(&handle);
    // As `lib.rs` does: the proxy and the loop reach the core's own gate through the session store.
    backend.sessions().set_tool_gate(Arc::clone(core.tool_gate()));
    let gate = Arc::clone(core.tool_gate());
    assert!(handle.attach_core(core));

    let (session_id, keys) =
        common::open_session(handle.port(), &browser, DEPLOYMENT_A, BROWSER_KEY_ID, PAIRING_ID)
            .await;
    Harness {
        handle,
        ctx,
        gate,
        oneshot,
        browser,
        session_id,
        keys,
        outbound_seq: std::cell::Cell::new(0),
        next_command: std::cell::Cell::new(0),
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn result_of(event: &serde_json::Value) -> &serde_json::Value {
    assert_eq!(event["type"], "command.completed", "{event}");
    &event["result"]
}

fn rejection_of(event: &serde_json::Value) -> (&str, &str) {
    assert_eq!(event["type"], "command.rejected", "{event}");
    (
        event["code"].as_str().expect("a code"),
        event["message"].as_str().unwrap_or_default(),
    )
}

/// The revision the app now holds, off whichever of the three answers came back.
///
/// A rejection carries `currentRevision` rather than `revision`, and it is **not** the revision the
/// command was sent with: §3.3 bumps on acceptance, so a command that was accepted and then refused
/// by the runtime has still moved the conversation on. A test that kept its own count would send the
/// stale one next and read `revision_conflict` for a reason that has nothing to do with what it is
/// testing.
fn revision_of(event: &serde_json::Value) -> u32 {
    event["revision"]
        .as_u64()
        .or_else(|| event["currentRevision"].as_u64())
        .unwrap_or(0) as u32
}

/// The fake CLI as a `claude` runner, the scripted host on the deployment, MCP on, and one
/// conversation started on it.
async fn conversation_with_tools(harness: &Harness) -> (Arc<FakeToolHost>, u32) {
    let schema = serde_json::json!({ "type": "object", "properties": { "title": { "type": "string" } }, "required": ["title"], "additionalProperties": false });
    let host = FakeToolHost::new(vec![FakeToolHost::tool("add_item", true, schema)]);
    harness.ctx.set_tool_host(DEPLOYMENT_A, Some(host.clone() as Arc<dyn ToolHost>));

    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake-runner.sh");
    assert!(std::fs::metadata(&fixture).expect("fixture").permissions().mode() & 0o111 != 0);
    harness.ctx.ui_script().push_decision(NativeDecision::Approved); // the runner's command line
    let runner = runners::add_runner(
        &(harness.ctx.clone() as Arc<dyn RuntimeContext>),
        DEPLOYMENT_A,
        Runner::Cli(CliRunner {
            id: String::new(),
            r#type: "claude".into(),
            name: "fake runner".into(),
            binary: fixture.to_string_lossy().into_owned(),
            args_template: Vec::new(),
            stdin_mode: "stdin".into(),
            models: vec!["fake-model".into()],
            cwd_required: false,
            env: Default::default(),
            native_session: None,
            default_mode: None,
            default_effort: None,
            account: None,
            account_dir: None,
        }),
    )
    .await
    .expect("runner");
    let runner_id = runner.id().to_string();
    let event = harness
        .control(serde_json::json!({
            "type": "settings.put",
            "session": { "idleTimeoutMin": 0, "connectMcp": true, "defaultRunnerId": runner_id },
        }))
        .await;
    assert_eq!(result_of(&event)["session"]["connectMcp"], true);
    let event = harness
        .conversation(1, serde_json::Value::Null, serde_json::json!({
            "type": "conversation.start", "runnerId": runner_id, "model": "fake-model", "mode": "", "title": "tools",
        }))
        .await;
    assert_eq!(event["type"], "command.completed", "start: {event}");
    (host, revision_of(&event))
}

/// The prompt the gate raised, from the conversation's snapshot.
async fn prompt_of(harness: &Harness) -> serde_json::Value {
    tokio::time::timeout(SETTLE, async {
        loop {
            let body = harness.get(&format!("/v1/conversations/{CONVERSATION}")).await;
            if let Some(record) = body["snapshot"]["pendingPermissions"].as_array().and_then(|r| r.first().cloned()) {
                return record;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("the gate's prompt reached the conversation")
}

fn respond(record: &serde_json::Value, decision: &str) -> serde_json::Value {
    serde_json::json!({
        "type": "permission.respond",
        "permissionId": record["permissionId"],
        "turnId": record["turnId"],
        "requestHash": record["requestHash"],
        "decision": decision,
        "optionId": decision,
    })
}

/// The two halves of the property, whichever path raised the prompt: the page's yes asks this
/// computer, a no from this computer runs nothing, and the page may still refuse.
async fn the_page_alone_cannot_approve(harness: &Harness, host: &FakeToolHost, revision: u32) -> u32 {
    let record = prompt_of(harness).await;
    assert_eq!(record["toolName"], "add_item", "{record}");
    assert_ne!(record["native"], true, "the page gets a button; pressing it is what is checked");

    harness.ctx.ui_script().push_decision(NativeDecision::Denied);
    let asked = harness.ctx.ui_script().requests().len();
    let event = harness.conversation(1, serde_json::json!(revision), respond(&record, "allow")).await;
    assert_eq!(rejection_of(&event).0, "native_denied", "{event}");
    assert_eq!(harness.ctx.ui_script().requests().len(), asked + 1, "this computer was asked");
    assert_eq!(
        harness.ctx.ui_script().requests().last().map(|r| r.kind.clone()),
        Some(NativeConfirmKind::Elevation { bypass: false })
    );
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(host.calls().is_empty(), "nothing ran");

    let revision = revision_of(&event);
    let event = harness.conversation(1, serde_json::json!(revision), respond(&record, "deny")).await;
    assert_eq!(result_of(&event)["decision"], "deny", "{event}");
    assert!(host.calls().is_empty());
    revision_of(&event)
}

/// Rule 1, S-15, through the proxy: a raw `tools/call` on the session's capability.
#[tokio::test]
async fn a_page_without_elevation_cannot_approve_a_write_tool_through_the_proxy() {
    let harness = boot().await;
    let (host, revision) = conversation_with_tools(&harness).await;
    let session = conversations::session_id(harness.ctx.as_ref(), DEPLOYMENT_A, CONVERSATION)
        .expect("read")
        .expect("the conversation's session");
    let dir = config::session_dir(harness.ctx.as_ref(), DEPLOYMENT_A, &session).expect("session dir");
    let config: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("mcp.json")).expect("mcp.json")).expect("json");
    let url = config["mcpServers"]
        .as_object()
        .and_then(|servers| servers.values().next())
        .and_then(|server| server["url"].as_str())
        .expect("the capability URL")
        .to_string();

    let call = tokio::spawn(async move {
        ari_base_lib::base::http::client()
            .post(&url)
            .header("content-type", "application/json")
            .body(serde_json::json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "add_item", "arguments": { "title": "from the shell" } } }).to_string())
            .send()
            .await
            .expect("proxy")
            .json::<serde_json::Value>()
            .await
            .expect("json")
    });
    the_page_alone_cannot_approve(&harness, &host, revision).await;
    let answer = tokio::time::timeout(SETTLE, call).await.expect("answered").unwrap();
    assert_eq!(answer["result"]["isError"], true, "{answer}");
    assert_eq!(answer["result"]["content"][0]["text"], "The user did not allow this call.");
    assert!(host.calls().is_empty());
}

/// Rule 1, through the gate as the HTTP tool loop calls it (the loop itself is lane L's).
#[tokio::test]
async fn a_page_without_elevation_cannot_approve_a_write_tool_from_the_loop() {
    let harness = boot().await;
    let (host, revision) = conversation_with_tools(&harness).await;
    let gate = Arc::clone(&harness.gate);
    let call = tokio::spawn(async move {
        let conversation: ConversationId = CONVERSATION.parse().expect("id");
        let caller = ToolCaller { origin: DEPLOYMENT_A, conversation_id: &conversation, turn_id: "", path: CallPath::Loop, principal: None };
        gate.call(&caller, "add_item", serde_json::json!({ "title": "from the model" }), &Cancel::new()).await
    });
    the_page_alone_cannot_approve(&harness, &host, revision).await;
    let outcome = tokio::time::timeout(SETTLE, call).await.expect("answered").unwrap();
    assert_eq!(outcome.text, "The user did not allow this call.");
    assert!(host.calls().is_empty());
}

// A late approval after any termination action must never reach a host write.
async fn proxy_prompt_is_cancelled(action: &str) {
    let harness = boot().await;
    let (host, revision) = conversation_with_tools(&harness).await;
    let session = conversations::session_id(harness.ctx.as_ref(), DEPLOYMENT_A, CONVERSATION).unwrap().unwrap();
    let dir = config::session_dir(harness.ctx.as_ref(), DEPLOYMENT_A, &session).unwrap();
    let config: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join("mcp.json")).unwrap()).unwrap();
    let url = config["mcpServers"].as_object().unwrap().values().next().unwrap()["url"].as_str().unwrap().to_string();
    let call = tokio::spawn(async move {
        ari_base_lib::base::http::client().post(url).json(&serde_json::json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "add_item", "arguments": { "title": "must not run" } }
        })).send().await.unwrap().json::<serde_json::Value>().await.unwrap()
    });
    let pending = prompt_of(&harness).await;
    let body = match action {
        "conversation.interrupt" => serde_json::json!({"type": action, "turnId": pending["turnId"], "reason": "user"}),
        "conversation.stop" => serde_json::json!({"type": action, "reason": "user"}),
        _ => serde_json::json!({"type": action}),
    };
    let ended = harness.conversation(1, serde_json::json!(revision), body).await;
    assert_eq!(ended["type"], "command.completed", "{ended}");
    let reply = tokio::time::timeout(Duration::from_secs(2), call).await.expect("termination closes the pending call immediately").unwrap();
    assert_eq!(reply["result"]["isError"], true, "{reply}");
    harness.ctx.ui_script().push_decision(NativeDecision::Approved);
    let _late = harness.conversation(1, serde_json::json!(revision_of(&ended)), respond(&pending, "allow")).await;
    assert!(host.calls().is_empty(), "a late yes ran the write after {action}");
    let permissions = PermissionTable::new(harness.ctx.clone());
    assert!(permissions.pending_records(DEPLOYMENT_A, CONVERSATION).unwrap().is_empty(), "the prompt remains open after {action}");
}

#[tokio::test]
async fn interrupt_cancels_a_proxy_approval_before_a_late_yes() {
    proxy_prompt_is_cancelled("conversation.interrupt").await;
}
#[tokio::test]
async fn stop_cancels_a_proxy_approval_before_a_late_yes() {
    proxy_prompt_is_cancelled("conversation.stop").await;
}
#[tokio::test]
async fn remove_cancels_a_proxy_approval_before_a_late_yes() {
    proxy_prompt_is_cancelled("conversation.remove").await;
}

// ---------------------------------------------------------------------------
// The HTTP tool loop through the real core and gate (plan §8.3; lane H's request to L, joined here)
// ---------------------------------------------------------------------------

/// An Ollama-dialect runner on `server` (which says its model takes tools), `host` on the
/// deployment, and one conversation started on it through the core — so its run path is one-shot
/// and its turns are the tool loop calling the core's own gate.
async fn http_conversation(harness: &Harness, server: &FakeModelServer, host: Arc<dyn ToolHost>) -> u32 {
    server.route("/api/show", ModelReply::status(200, r#"{"capabilities":["completion","tools"]}"#));
    harness.ctx.set_tool_host(DEPLOYMENT_A, Some(host));
    runners::save(
        harness.ctx.as_ref(),
        &[Runner::Http(HttpRunner {
            id: "rnr_http".into(),
            r#type: "ollama".into(),
            name: "fake model".into(),
            base_url: server.base_url(),
            api_key: None,
            models: vec!["m".into()],
            account: None,
            socket: None,
            served_model: None,
            served_body: None,
        })],
    )
    .await
    .expect("runner");
    let event = harness
        .conversation(1, serde_json::Value::Null, serde_json::json!({
            "type": "conversation.start", "runnerId": "rnr_http", "model": "m", "mode": "", "title": "loop",
        }))
        .await;
    assert_eq!(event["type"], "command.completed", "start: {event}");
    revision_of(&event)
}

fn item_host() -> Arc<FakeToolHost> {
    let schema = serde_json::json!({ "type": "object", "properties": { "title": { "type": "string" } }, "required": ["title"], "additionalProperties": false });
    FakeToolHost::new(vec![FakeToolHost::tool("add_item", true, schema)])
}

fn events_of(harness: &Harness, kind: &str) -> Vec<serde_json::Value> {
    EventLog::new(harness.ctx.clone() as Arc<dyn RuntimeContext>)
        .events_after(DEPLOYMENT_A, CONVERSATION, 1, CURSOR_START)
        .expect("events")
        .into_iter()
        .filter(|e| e.kind == kind)
        .map(|e| e.payload)
        .collect()
}

async fn turn_ended(harness: &Harness) -> serde_json::Value {
    tokio::time::timeout(SETTLE, async {
        loop {
            if let Some(ended) = events_of(harness, "turn.ended").pop() {
                return ended;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the turn ended")
}

/// Rule 1 through lane L's loop and lane H's gate together: the model's write call is held as an
/// ordinary prompt filed under the running turn; the page's yes asks this computer (T2); only then
/// does the host run it, once, with what was approved — and the answer to the prompt is taken while
/// the turn waits, so the wait is off the conversation's lane.
#[tokio::test]
async fn an_http_conversation_holds_a_write_tool_for_approval_through_the_real_gate() {
    let harness = boot().await;
    let server = FakeModelServer::start().await;
    server.push(script::calls(Dialect::Ollama, "", &[("", "add_item", r#"{"title":"장보기"}"#)]));
    server.push(script::text(Dialect::Ollama, &["할 일을 남겼습니다."]));
    let host = item_host();
    let revision = http_conversation(&harness, &server, host.clone() as Arc<dyn ToolHost>).await;

    let event = harness.conversation(1, serde_json::json!(revision), serde_json::json!({ "type": "conversation.prompt", "text": "장보기 할 일" })).await;
    assert_eq!(event["type"], "command.completed", "{event}");
    let record = prompt_of(&harness).await;
    assert_eq!(record["toolName"], "add_item", "{record}");
    let started = events_of(&harness, "turn.started");
    assert_eq!(record["turnId"], started[0]["turnId"], "the prompt is filed under the loop's own turn");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(host.calls().is_empty(), "nothing runs while the prompt is open");

    harness.ctx.ui_script().push_decision(NativeDecision::Approved);
    let answered = tokio::time::timeout(
        Duration::from_secs(5),
        harness.conversation(1, serde_json::json!(revision_of(&event)), respond(&record, "allow")),
    )
    .await
    .expect("the answer is taken while the turn waits");
    assert_eq!(result_of(&answered)["decision"], "allow", "{answered}");
    let ended = turn_ended(&harness).await;
    assert_eq!(ended["outcome"], "completed", "{ended}");
    assert_eq!(host.calls().len(), 1);
    assert_eq!(host.calls()[0].args, serde_json::json!({ "title": "장보기" }));
    assert_eq!(host.calls()[0].turn_id, started[0]["turnId"].as_str().unwrap());
    let call = &events_of(&harness, "conversation.tool-call")[0];
    assert_eq!(call["source"], "host");
    assert_eq!(events_of(&harness, "conversation.tool-result")[0]["ok"], true);
    let text: String = events_of(&harness, "conversation.delta").iter().map(|d| d["textDelta"].as_str().unwrap_or("").to_string()).collect();
    assert!(text.contains("할 일을 남겼습니다."), "{text}");
}

/// The loop half of the late-yes property: interrupt, stop and remove each end a call waiting on
/// its prompt at once, close the prompt, and a yes arriving afterwards runs nothing.
async fn loop_prompt_is_cancelled(action: &str) {
    let harness = boot().await;
    let server = FakeModelServer::start().await;
    server.push(script::calls(Dialect::Ollama, "", &[("", "add_item", r#"{"title":"must not run"}"#)]));
    server.push(script::text(Dialect::Ollama, &["(never asked)"]));
    let host = item_host();
    let revision = http_conversation(&harness, &server, host.clone() as Arc<dyn ToolHost>).await;
    let event = harness.conversation(1, serde_json::json!(revision), serde_json::json!({ "type": "conversation.prompt", "text": "할 일" })).await;
    assert_eq!(event["type"], "command.completed", "{event}");
    let pending = prompt_of(&harness).await;
    let body = match action {
        "conversation.interrupt" => serde_json::json!({"type": action, "turnId": pending["turnId"], "reason": "user"}),
        "conversation.stop" => serde_json::json!({"type": action, "reason": "user"}),
        _ => serde_json::json!({"type": action}),
    };
    let ended = harness.conversation(1, serde_json::json!(revision_of(&event)), body).await;
    assert_eq!(ended["type"], "command.completed", "{ended}");
    assert!(
        harness.oneshot.wait_for_idle(DEPLOYMENT_A, CONVERSATION, Duration::from_secs(2)).await,
        "{action}: the turn waiting on its prompt did not end"
    );
    if action != "conversation.remove" {
        let turn = turn_ended(&harness).await;
        assert_eq!(turn["outcome"], "interrupted", "{action}: {turn}");
    }
    let permissions = PermissionTable::new(harness.ctx.clone());
    tokio::time::timeout(Duration::from_secs(2), async {
        while !permissions.pending_records(DEPLOYMENT_A, CONVERSATION).map(|r| r.is_empty()).unwrap_or(true) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the prompt remains open after {action}"));
    harness.ctx.ui_script().push_decision(NativeDecision::Approved);
    let _late = harness.conversation(1, serde_json::json!(revision_of(&ended)), respond(&pending, "allow")).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(host.calls().is_empty(), "a late yes ran the write after {action}");
    assert_eq!(server.seen_at("/api/chat").len(), 1, "{action}: no further model request");
}

#[tokio::test]
async fn interrupt_cancels_a_loop_approval_before_a_late_yes() {
    loop_prompt_is_cancelled("conversation.interrupt").await;
}
#[tokio::test]
async fn stop_cancels_a_loop_approval_before_a_late_yes() {
    loop_prompt_is_cancelled("conversation.stop").await;
}
#[tokio::test]
async fn remove_cancels_a_loop_approval_before_a_late_yes() {
    loop_prompt_is_cancelled("conversation.remove").await;
}
/// Rule 1 through the real loop: a T2 page's yes is not enough when this computer says no.
#[tokio::test]
async fn a_page_without_elevation_cannot_approve_a_write_tool_through_the_real_loop() {
    let harness = boot().await;
    let server = FakeModelServer::start().await;
    server.push(script::calls(Dialect::Ollama, "", &[("", "add_item", r#"{"title":"x"}"#)]));
    server.push(script::text(Dialect::Ollama, &["그만둡니다."]));
    let host = item_host();
    let revision = http_conversation(&harness, &server, host.clone() as Arc<dyn ToolHost>).await;
    let event = harness.conversation(1, serde_json::json!(revision), serde_json::json!({ "type": "conversation.prompt", "text": "할 일" })).await;
    assert_eq!(event["type"], "command.completed", "{event}");
    the_page_alone_cannot_approve(&harness, &host, revision_of(&event)).await;
    let ended = turn_ended(&harness).await;
    assert_eq!(ended["outcome"], "completed", "{ended}");
    assert!(host.calls().is_empty());
    assert_eq!(events_of(&harness, "conversation.tool-result")[0]["ok"], false);
}


/// Plan §8.3, first row: lane L's loop, lane H's gate and host, and this repository's `server/`
/// under `node`. The model asks for `add_note`; the prompt is approved (T2: the page's yes and
/// this computer's); the note is then in the server's own database, and the model is given the
/// result and answers.
#[cfg(feature = "standalone")]
#[tokio::test]
async fn an_http_conversation_calls_add_note_on_the_real_server() {
    use ari_base_lib::standalone::{self, server::{ServerSpec, Supervisor}};
    if !Path::new(env!("CARGO_MANIFEST_DIR")).join("../../server/base").is_dir() {
        eprintln!("skipped: server/ is this product's own, not the sample this test drives; test your package against the run contract (docs/public/standalone-run-contract.md)");
        return;
    }
    let node = std::env::var_os("PATH")
        .and_then(|paths| std::env::split_paths(&paths).map(|dir| dir.join("node")).find(|p| p.is_file()))
        .expect("node on PATH (server/ needs Node 22.13 or later)");
    let data = tempfile::tempdir().expect("data");
    let supervisor = Arc::new(Supervisor::new());
    let ready = supervisor
        .start(ServerSpec {
            node,
            script: Path::new(env!("CARGO_MANIFEST_DIR")).join("../../server/start.js").canonicalize().expect("server/start.js"),
            data_dir: data.path().to_path_buf(),
            port: None,
        })
        .await
        .expect("the server starts");
    let real = standalone::tool_host_of(&supervisor, &ready.origin).expect("the live server's host");
    let notes = || -> Vec<String> {
        let conn = rusqlite::Connection::open(data.path().join("app.db")).expect("app.db");
        let mut statement = conn.prepare("SELECT title FROM notes ORDER BY id").expect("notes");
        statement.query_map([], |r| r.get(0)).expect("rows").map(Result::unwrap).collect()
    };

    let harness = boot().await;
    let server = FakeModelServer::start().await;
    server.push(script::calls(Dialect::Ollama, "", &[("", "add_note", r#"{"title":"장보기"}"#)]));
    server.push(script::text(Dialect::Ollama, &["메모를 남겼습니다."]));
    let revision = http_conversation(&harness, &server, real).await;
    let event = harness.conversation(1, serde_json::json!(revision), serde_json::json!({ "type": "conversation.prompt", "text": "장보기 메모 남겨줘" })).await;
    assert_eq!(event["type"], "command.completed", "{event}");

    let record = prompt_of(&harness).await;
    assert_eq!(record["toolName"], "add_note", "{record}");
    assert!(notes().is_empty(), "nothing written while the prompt is open");
    harness.ctx.ui_script().push_decision(NativeDecision::Approved);
    let answered = harness.conversation(1, serde_json::json!(revision_of(&event)), respond(&record, "allow")).await;
    assert_eq!(result_of(&answered)["decision"], "allow", "{answered}");
    let ended = turn_ended(&harness).await;
    assert_eq!(ended["outcome"], "completed", "{ended}");
    assert_eq!(notes(), ["장보기"], "the note is in the server's database");
    // What a page hears (F5): the web's `onToolDone('add_note')` takes a call by this bare name and `source: "host"`.
    let call = &events_of(&harness, "conversation.tool-call")[0];
    assert_eq!((&call["name"], &call["source"]), (&serde_json::json!("add_note"), &serde_json::json!("host")), "{call}");
    let result = &events_of(&harness, "conversation.tool-result")[0];
    assert_eq!(result["toolUseId"], call["toolUseId"], "{result}");
    assert_eq!(result["ok"], true, "{result}");
    let text: String = events_of(&harness, "conversation.delta").iter().map(|d| d["textDelta"].as_str().unwrap_or("").to_string()).collect();
    assert!(text.contains("메모를 남겼습니다."), "{text}");
    // What the model was given for the call is the server's own answer.
    let second = &server.seen_at("/api/chat")[1].body;
    assert!(second.to_string().contains("장보기"), "{second}");
    supervisor.stop().await;
}

/// The cases both paths must refuse before a host is reached, and nothing about them is asked.
const REFUSED_CALLS: &[(&str, &str)] = &[
    ("rm", r#"{}"#),
    ("add_item", r#"{}"#),
    ("add_item", r#"{"title":5}"#),
    ("add_item", r#"{"title":"x","extra":1}"#),
];

/// Plan §8.3: the proxy path (a raw `tools/call` on a session's capability) and the loop path (a
/// model's call in an HTTP conversation) refuse the same calls with the same words — the loop's
/// own early checks (L) and the gate's (H) agree — and neither raises a prompt or reaches the host.
#[tokio::test]
async fn the_proxy_and_the_loop_refuse_the_same_calls_for_the_same_reasons() {
    // Through the proxy.
    let harness = boot().await;
    let (host, _) = conversation_with_tools(&harness).await;
    let session = conversations::session_id(harness.ctx.as_ref(), DEPLOYMENT_A, CONVERSATION).unwrap().unwrap();
    let dir = config::session_dir(harness.ctx.as_ref(), DEPLOYMENT_A, &session).unwrap();
    let config: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join("mcp.json")).unwrap()).unwrap();
    let url = config["mcpServers"].as_object().unwrap().values().next().unwrap()["url"].as_str().unwrap().to_string();
    let mut proxied = Vec::new();
    for (name, args) in REFUSED_CALLS {
        let arguments: serde_json::Value = serde_json::from_str(args).unwrap();
        let reply: serde_json::Value = ari_base_lib::base::http::client()
            .post(&url)
            .json(&serde_json::json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": name, "arguments": arguments } }))
            .send().await.unwrap().json().await.unwrap();
        assert_eq!(reply["result"]["isError"], true, "{name} {args}: {reply}");
        proxied.push(reply["result"]["content"][0]["text"].as_str().unwrap().to_string());
    }
    assert!(host.calls().is_empty());
    assert!(PermissionTable::new(harness.ctx.clone()).pending_records(DEPLOYMENT_A, CONVERSATION).unwrap().is_empty());

    // Through the loop, one turn per call (three invalid calls in a row would end a turn).
    let harness = boot().await;
    let server = FakeModelServer::start().await;
    let host = item_host();
    let mut revision = http_conversation(&harness, &server, host.clone() as Arc<dyn ToolHost>).await;
    for (i, (name, args)) in REFUSED_CALLS.iter().enumerate() {
        server.push(script::calls(Dialect::Ollama, "", &[("", name, args)]));
        server.push(script::text(Dialect::Ollama, &["알겠습니다."]));
        let event = harness.conversation(1, serde_json::json!(revision), serde_json::json!({ "type": "conversation.prompt", "text": "해 줘" })).await;
        assert_eq!(event["type"], "command.completed", "{event}");
        revision = revision_of(&event);
        tokio::time::timeout(SETTLE, async {
            while events_of(&harness, "turn.ended").len() <= i {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the turn ended");
    }
    let looped: Vec<String> = events_of(&harness, "conversation.tool-result")
        .iter()
        .map(|r| {
            assert_eq!(r["ok"], false, "{r}");
            r["text"].as_str().unwrap().to_string()
        })
        .collect();
    assert!(host.calls().is_empty());
    assert!(harness.ctx.ui_script().requests().is_empty(), "nothing was asked");
    // The loop offers one tool of its own after the host's (`run_subagent`), so its list of the
    // tools that exist names that one too; the reasons are otherwise word for word the proxy's.
    let proxied: Vec<String> = proxied.iter().map(|text| text.replace("The tools are: add_item.", "The tools are: add_item, run_subagent.")).collect();
    assert_eq!(looped, proxied, "the two paths gave different reasons");
}
