//! The loopback MCP proxy, end to end (`runtime::mcp_proxy`, plan P4 §1.6, S-15).
//!
//! An agent session is handed `http://127.0.0.1:<port>/mcp/<capability>` and no credential. The
//! proxy no longer forwards bytes to a server: it answers MCP itself from the tool gate. These tests
//! hold a capability the way the agent's own shell could (it can read its `mcp.json`) and check that
//! it buys exactly what the agent has — the gate's list, the gate's checks, and for a write tool the
//! same prompt in the same conversation — and nothing more.

use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use simple_issue_tracker_relay_lib::runtime::context::RuntimeContext;
use simple_issue_tracker_relay_lib::runtime::conversations;
use simple_issue_tracker_relay_lib::runtime::events::EventFilter;
use simple_issue_tracker_relay_lib::runtime::mcp_proxy;
use simple_issue_tracker_relay_lib::runtime::origins::{ensure_origin, TrustKind, BUNDLED_ORIGIN};
use simple_issue_tracker_relay_lib::runtime::permissions::{
    Elevation, Elevations, PermissionError, PermissionTable, DECIDED_BY_CLOSED,
};
use simple_issue_tracker_relay_lib::runtime::protocol::Decision;
use simple_issue_tracker_relay_lib::runtime::test_ctx::InMemoryRuntimeContext;
use simple_issue_tracker_relay_lib::runtime::toolhost::gate::ToolGate;
use simple_issue_tracker_relay_lib::runtime::toolhost::{FakeToolHost, ToolHost};
use simple_issue_tracker_relay_lib::runtime::turns::{self, ConversationRow};
use simple_issue_tracker_relay_lib::runtime::SharedRuntime;

const CONV: &str = "conv_eBDSuDrJ2V6vMAmsykyHJg";

struct Fixture {
    ctx: Arc<InMemoryRuntimeContext>,
    gate: Arc<ToolGate>,
    host: Arc<FakeToolHost>,
    table: PermissionTable,
    url: String,
}

/// A bundled-screen conversation whose CLI session is `session`, a scripted host, and the session's
/// capability.
fn fixture(session: &str) -> Fixture {
    let ctx = Arc::new(InMemoryRuntimeContext::new());
    ensure_origin(ctx.as_ref(), BUNDLED_ORIGIN, TrustKind::Bundled, "Ari").expect("bundled");
    turns::create(
        ctx.as_ref(),
        &ConversationRow {
            deployment_id: BUNDLED_ORIGIN.into(),
            conversation_id: CONV.into(),
            run_path: "resident".into(),
            revision: 1,
            generation: 1,
        },
    )
    .expect("conversation");
    conversations::set_session_id(ctx.as_ref(), BUNDLED_ORIGIN, CONV, session).expect("session");
    let schema = json!({ "type": "object", "properties": { "title": { "type": "string" } }, "required": ["title"], "additionalProperties": false });
    let host = FakeToolHost::new(vec![
        FakeToolHost::tool("add_note", true, schema),
        FakeToolHost::tool("list_notes", false, json!({ "type": "object", "additionalProperties": false })),
    ]);
    ctx.set_tool_host(BUNDLED_ORIGIN, Some(host.clone() as Arc<dyn ToolHost>));
    let shared: SharedRuntime = ctx.clone();
    let gate = Arc::new(ToolGate::new(shared.clone(), Arc::new(Elevations::new())));
    let url = mcp_proxy::register(&shared, BUNDLED_ORIGIN, session, "ari-00000001", Arc::clone(&gate)).expect("register");
    Fixture { table: PermissionTable::new(shared), ctx, gate, host, url }
}

fn rpc(method: &str, params: serde_json::Value) -> String {
    json!({ "jsonrpc": "2.0", "id": 7, "method": method, "params": params }).to_string()
}

async fn post(url: &str, body: String) -> reqwest::Response {
    reqwest::Client::new()
        .post(url)
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", "2025-06-18")
        .body(body)
        .send()
        .await
        .expect("reach the proxy")
}

async fn json_of(response: reqwest::Response) -> serde_json::Value {
    response.json().await.expect("json")
}

impl Fixture {
    async fn wait_for_prompt(&self) -> simple_issue_tracker_relay_lib::runtime::permissions::PendingRecord {
        for _ in 0..300 {
            if let Some(record) = self.table.pending_records(BUNDLED_ORIGIN, CONV).expect("pending").into_iter().next() {
                return record;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("no prompt");
    }
}

/// S-15. A raw `tools/call` on a write tool, made with nothing but the capability URL, raises the
/// prompt in that conversation — the tool's name and arguments in it — and the HTTP call returns only
/// after the answer. A read tool runs, as it does for the agent.
#[tokio::test]
async fn a_capability_holder_gets_the_agents_prompt_and_nothing_more() {
    let f = fixture("session-holder");
    let tools = json_of(post(&f.url, rpc("tools/list", json!({}))).await).await;
    let listed: Vec<(&str, bool)> = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| (t["name"].as_str().unwrap(), t["annotations"]["readOnlyHint"].as_bool().unwrap()))
        .collect();
    assert_eq!(listed, [("add_note", false), ("list_notes", true)]);

    let read = json_of(post(&f.url, rpc("tools/call", json!({ "name": "list_notes", "arguments": {} }))).await).await;
    assert_eq!(read["result"]["isError"], false, "{read}");

    let url = f.url.clone();
    let write = tokio::spawn(async move { post(&url, rpc("tools/call", json!({ "name": "add_note", "arguments": { "title": "from a shell" } }))).await });
    let record = f.wait_for_prompt().await;
    assert_eq!(record.tool_name, "add_note");
    assert!(record.summary.contains("\"title\": \"from a shell\""), "{}", record.summary);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!write.is_finished(), "the call waits for the person");
    assert_eq!(f.host.calls().len(), 1, "only the read ran");

    // The page of the bundled screen approves, as it would for the agent.
    f.table
        .decide(BUNDLED_ORIGIN, CONV, &record.permission_id, &record.request_hash, &record.turn_id, "allow", Decision::Allow, Elevation::Approve)
        .expect("decided");
    let internal = f.table.internal_ref(BUNDLED_ORIGIN, CONV, &record.permission_id).unwrap().unwrap();
    assert!(f.gate.answered(BUNDLED_ORIGIN, CONV, &internal, Decision::Allow));
    let done = json_of(write.await.unwrap()).await;
    assert_eq!(done["result"]["isError"], false, "{done}");
    assert_eq!(f.host.calls().len(), 2);
    assert_eq!(f.host.calls()[1].args, json!({ "title": "from a shell" }));

    // Outside the list or the schema: refused before anyone is asked.
    let unknown = json_of(post(&f.url, rpc("tools/call", json!({ "name": "rm", "arguments": {} }))).await).await;
    assert!(unknown["result"]["content"][0]["text"].as_str().unwrap().starts_with("Unknown tool"), "{unknown}");
    let invalid = json_of(post(&f.url, rpc("tools/call", json!({ "name": "add_note", "arguments": { "title": 1 } }))).await).await;
    assert!(invalid["result"]["content"][0]["text"].as_str().unwrap().starts_with("Invalid arguments"), "{invalid}");
    assert_eq!(f.host.calls().len(), 2);
    mcp_proxy::release(&f.url);
}

/// S-15. Only the tool methods are served; everything else is refused here, and the host sees
/// nothing of it.
#[tokio::test]
async fn only_the_tool_methods_are_served() {
    let f = fixture("session-methods");
    for method in ["resources/list", "resources/read", "prompts/list", "sampling/createMessage", "completion/complete", "logging/setLevel"] {
        let reply = json_of(post(&f.url, rpc(method, json!({}))).await).await;
        assert_eq!(reply["error"]["code"], -32601, "{method}: {reply}");
    }
    let batch = post(&f.url, format!("[{}]", rpc("tools/list", json!({})))).await;
    assert_eq!(batch.status(), 400);
    assert_eq!(json_of(batch).await["error"]["code"], -32600);
    for method in [reqwest::Method::GET, reqwest::Method::DELETE] {
        let reply = reqwest::Client::new().request(method.clone(), &f.url).send().await.unwrap();
        assert_eq!(reply.status(), 405, "{method}");
    }
    let huge = post(&f.url, format!("{{\"pad\":\"{}\"}}", "x".repeat(1024 * 1024 + 1))).await;
    assert_eq!(huge.status(), 413);
    // A notification named tools/call executes nothing.
    let notice = post(&f.url, json!({ "jsonrpc": "2.0", "method": "tools/call", "params": { "name": "list_notes" } }).to_string()).await;
    assert_eq!(notice.status(), 202);

    let init = json_of(post(&f.url, rpc("initialize", json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "t", "version": "1" } }))).await).await;
    assert_eq!(init["result"]["capabilities"], json!({ "tools": {} }), "{init}");
    assert_eq!(f.host.calls().len(), 0);
    assert_eq!(f.host.lists(), 0, "nothing above asked the host even for its list");
    mcp_proxy::release(&f.url);
}

/// S-15. A request that goes away while its prompt is open closes the prompt for every tab; a later
/// yes is refused as already decided, and nothing runs.
#[tokio::test]
async fn a_request_that_goes_away_closes_its_prompt() {
    let f = fixture("session-gone");
    let mut events = f.ctx.events().subscribe(EventFilter::Conversation { deployment_id: BUNDLED_ORIGIN.into(), conversation_id: CONV.into() });
    let url = f.url.clone();
    let write = tokio::spawn(async move { post(&url, rpc("tools/call", json!({ "name": "add_note", "arguments": { "title": "x" } }))).await });
    let record = f.wait_for_prompt().await;
    write.abort(); // the client hangs up
    let mut closed = false;
    for _ in 0..300 {
        while let Ok(event) = events.try_recv() {
            closed |= event.name == "permission.decided"
                && event.payload["decidedBy"] == DECIDED_BY_CLOSED
                && event.payload["permissionId"] == record.permission_id.as_str();
        }
        if closed {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(closed, "permission.decided (closed) was recorded");
    assert_eq!(
        f.table.decide(BUNDLED_ORIGIN, CONV, &record.permission_id, &record.request_hash, &record.turn_id, "allow", Decision::Allow, Elevation::Approve),
        Err(PermissionError::AlreadyDecided)
    );
    assert!(f.host.calls().is_empty());
    mcp_proxy::release(&f.url);
}

/// A capability whose session is no conversation's (yet, or any more) lists nothing and runs nothing.
#[tokio::test]
async fn a_session_without_a_conversation_gets_no_tools() {
    let f = fixture("session-joined");
    let ctx: SharedRuntime = f.ctx.clone();
    let stray = mcp_proxy::register(&ctx, BUNDLED_ORIGIN, "session-of-nobody", "ari-00000002", Arc::clone(&f.gate)).expect("register");
    let tools = json_of(post(&stray, rpc("tools/list", json!({}))).await).await;
    assert_eq!(tools["result"]["tools"], json!([]), "{tools}");
    let call = json_of(post(&stray, rpc("tools/call", json!({ "name": "list_notes", "arguments": {} }))).await).await;
    assert_eq!(call["result"]["content"][0]["text"], "No tools are available.");
    assert!(f.host.calls().is_empty());
    mcp_proxy::release(&stray);
    mcp_proxy::release(&f.url);
}

/// Re-registering a session (a resume) retires the capability its previous run was given.
#[tokio::test]
async fn a_resumed_session_gets_a_fresh_capability_and_the_old_one_dies() {
    let f = fixture("session-r");
    let ctx: SharedRuntime = f.ctx.clone();
    let first = f.url.clone();
    let second = mcp_proxy::register(&ctx, BUNDLED_ORIGIN, "session-r", "ari-00000003", Arc::clone(&f.gate)).expect("register");
    assert_ne!(first, second);
    let list = || rpc("tools/list", json!({}));
    assert_eq!(post(&first, list()).await.status(), 404);
    assert_eq!(post(&second, list()).await.status(), 200);
    // The previous child exiting afterwards releases its own capability, not the new one — this is
    // the 404 a session resumed twice right after a restart used to get (IST-62).
    mcp_proxy::release(&first);
    assert_eq!(post(&second, list()).await.status(), 200);
    mcp_proxy::release(&second);
    assert_eq!(post(&second, list()).await.status(), 404);
}

/// An unknown capability and a browser are refused before the gate is asked anything.
#[tokio::test]
async fn unknown_capabilities_and_browsers_never_reach_the_gate() {
    let f = fixture("session-b");
    let port = mcp_proxy::port().expect("port");
    let list = || rpc("tools/list", json!({}));
    assert_eq!(post(&format!("http://127.0.0.1:{port}/mcp/not-a-capability"), list()).await.status(), 404);
    assert_eq!(post(&format!("http://127.0.0.1:{port}/"), list()).await.status(), 404);

    // A page cannot use a capability it somehow learned: browsers always send `Origin`.
    let res = reqwest::Client::new()
        .post(&f.url)
        .header("origin", "https://evil.example")
        .body(list())
        .send()
        .await
        .expect("reach the proxy");
    assert_eq!(res.status(), 403);
    assert_eq!(f.host.lists(), 0);
    mcp_proxy::release(&f.url);
}
