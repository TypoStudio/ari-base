//! A loopback MCP **server** for agent sessions, answering from the tool gate (plan P4 §1.6).
//!
//! An agent's config names `http://127.0.0.1:<port>/mcp/<capability>` and carries no credential.
//! The capability is a per-launch random secret registered here for one session of one origin.
//! This proxy used to forward each request's bytes to a server under a credential it attached; it
//! now **terminates** MCP: it parses one JSON-RPC message, serves `initialize`, `ping`,
//! `tools/list` and `tools/call` (and the 2026-07-28 `server/discover`) from
//! [`ToolGate`](super::toolhost::gate::ToolGate), refuses every other method locally, and sends
//! nothing a client wrote anywhere. So holding the capability URL — which the agent's own shell can
//! read from its config (S-15) — buys exactly what the agent has: the gate's list, the gate's
//! checks, and for a write tool the same prompt in the same conversation.
//!
//! A listener of its own rather than a path on `transport::local`: that one exists for browsers and
//! every request on it must pass the Origin/session guard, which an MCP client cannot. Keeping the
//! two apart leaves the browser-facing guarantees untouched. This one binds `127.0.0.1` only,
//! drops non-loopback peers, refuses any request carrying an `Origin` (no MCP client sends one; a
//! web page always does) and any `Host` but its own (DNS rebinding).
//!
//! A session does not know its conversation when it is launched, so a grant names the session, and
//! each request finds the conversation through `conversations.session_id` at that moment.
//!
//! **The external grant** (`base::external`) is the second kind: one per app run while the setting
//! "let agents on this computer use the tools" is on, for agents the app did not launch. It names
//! no session; its calls are filed under [`EXTERNAL_ORIGIN`] and one fixed conversation id made
//! with the grant (never stored), so the gate's rate and concurrency limits count all external
//! agents together. Before its first `tools/list` or `tools/call` is served, this computer's
//! confirmation window asks once whether agents may use the tools until the app quits; a no (or
//! nobody to ask) refuses that request, and a later one asks again. Its writes are approved in the
//! same window by the gate itself (`gate::ToolGate::call`).

use std::collections::HashMap;
use std::convert::Infallible;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use futures::future::BoxFuture;
use http_body_util::{combinators::UnsyncBoxBody, BodyExt, Full, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::header::{HeaderMap, ALLOW, CONTENT_TYPE, HOST, ORIGIN};
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use rand_core::{OsRng, RngCore};
use serde_json::Value;
use tokio::net::TcpListener;

use super::cancel::Cancel;
use super::ids::ConversationId;
use super::native::{NativeConfirm, NativeConfirmKind, NativeDecision};
use crate::base::external::EXTERNAL_ORIGIN;
use super::toolhost::gate::ToolGate;
use super::toolhost::limits::{Refusal, PROXY_BODY_BYTES};
use super::toolhost::mcp_http::handler::{self, LaunchGate, ProtocolHeaders};
use super::toolhost::{CallPath, ToolCaller, ToolOutcome, ToolSpec};
use super::SharedRuntime;

/// Path prefix of a capability URL.
const PREFIX: &str = "/mcp/";

type ProxyBody = UnsyncBoxBody<Bytes, std::io::Error>;

/// One launch's capability: which origin and session it speaks for, and the gate it answers from.
/// No upstream and no credential — the gate resolves the host at every call.
#[derive(Clone)]
struct Grant {
    ctx: SharedRuntime,
    origin: String,
    holder: Holder,
    /// The server name this launch's config gives the proxy (`mcp::server_alias`). Empty for the
    /// external grant, whose tool names no session's CLI prompt is matched against.
    alias: String,
    gate: Arc<ToolGate>,
    cancel: Cancel,
}

/// Who a grant was made for.
#[derive(Clone)]
enum Holder {
    /// One agent session the app launched, by its session id.
    Session(String),
    /// Agents on this computer the app did not launch (`base::external`).
    External(Arc<External>),
}

/// The external grant's own state: its conversation id, and whether this computer admitted it.
struct External {
    conversation: ConversationId,
    /// Held while the question is on screen, so concurrent first requests wait for one answer.
    admitted: tokio::sync::Mutex<bool>,
    /// How many questions were answered. A request that waited behind a refused question takes that
    /// answer instead of asking again at once.
    answered: AtomicU64,
}

impl Grant {
    fn is_session(&self, origin: &str, session_id: &str) -> bool {
        self.origin == origin && matches!(&self.holder, Holder::Session(held) if held == session_id)
    }

    fn is_external(&self) -> bool {
        matches!(self.holder, Holder::External(_))
    }
}

fn grants() -> &'static Mutex<HashMap<String, Grant>> {
    static GRANTS: OnceLock<Mutex<HashMap<String, Grant>>> = OnceLock::new();
    GRANTS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Registers a capability for one session and returns the URL its agent config should name.
///
/// Replaces whatever the same session held before, so a resumed session gets a fresh capability and
/// the one its previous run wrote into its config stops working.
pub fn register(
    ctx: &SharedRuntime,
    origin: &str,
    session_id: &str,
    alias: &str,
    gate: Arc<ToolGate>,
) -> Result<String, String> {
    let port = port()?;
    let capability = random_token();
    let mut g = grants().lock().expect("mcp grants");
    g.retain(|_, grant| {
        let keep = !grant.is_session(origin, session_id);
        if !keep { grant.cancel.cancel(); }
        keep
    });
    g.insert(
        capability.clone(),
        Grant {
            ctx: SharedRuntime::clone(ctx),
            origin: origin.to_string(),
            holder: Holder::Session(session_id.to_string()),
            alias: alias.to_string(),
            gate,
            cancel: Cancel::new(),
        },
    );
    Ok(format!("http://127.0.0.1:{port}{PREFIX}{capability}"))
}

/// 32 random bytes, base64url: a capability, or the body of the external grant's conversation id.
fn random_token() -> String {
    let mut secret = [0u8; 32];
    OsRng.fill_bytes(&mut secret);
    URL_SAFE_NO_PAD.encode(secret)
}

/// Registers the external grant (`base::external`) and returns its URL: a fresh capability and a
/// fresh conversation id, not admitted yet. Replaces an external grant already open — whose pending
/// calls and question end unanswered.
pub fn register_external(ctx: &SharedRuntime, gate: Arc<ToolGate>) -> Result<String, String> {
    let port = port()?;
    let capability = random_token();
    let conversation: ConversationId = format!("conv_{}", &random_token()[..22])
        .parse()
        .map_err(|_| "external conversation id".to_string())?;
    let mut g = grants().lock().expect("mcp grants");
    g.retain(|_, grant| {
        let keep = !grant.is_external();
        if !keep { grant.cancel.cancel(); }
        keep
    });
    g.insert(
        capability.clone(),
        Grant {
            ctx: SharedRuntime::clone(ctx),
            origin: EXTERNAL_ORIGIN.to_string(),
            holder: Holder::External(Arc::new(External {
                conversation,
                admitted: tokio::sync::Mutex::new(false),
                answered: AtomicU64::new(0),
            })),
            alias: String::new(),
            gate,
            cancel: Cancel::new(),
        },
    );
    Ok(format!("http://127.0.0.1:{port}{PREFIX}{capability}"))
}

/// The open external grant's URL, if there is one.
pub fn external_url() -> Option<String> {
    let capability = grants()
        .lock()
        .ok()?
        .iter()
        .find(|(_, grant)| grant.is_external())
        .map(|(capability, _)| capability.clone())?;
    // Bound already: the grant was registered on it.
    let port = port().ok()?;
    Some(format!("http://127.0.0.1:{port}{PREFIX}{capability}"))
}

/// Revokes the external grant. A call waiting on its approval, or a request waiting on the first-use
/// question, ends refused.
pub fn release_external() {
    grants().lock().expect("mcp grants").retain(|_, grant| {
        let keep = !grant.is_external();
        if !keep { grant.cancel.cancel(); }
        keep
    });
}

/// Revokes the capability `url` names. Called when the child it was written for exits.
///
/// By capability rather than by session: a resumed session registers a new one, and the previous
/// child exiting afterwards must not take the new child's capability with it.
pub fn release(url: &str) {
    let Some((_, capability)) = url.rsplit_once(PREFIX) else {
        return;
    };
    if let Some(grant) = grants().lock().expect("mcp grants").remove(capability) {
        grant.cancel.cancel();
    }
}

/// End pending proxy calls immediately; a late approval cannot run a write.
pub fn cancel_session(origin: &str, session_id: &str) {
    for grant in grants().lock().expect("mcp grants").values() {
        if grant.is_session(origin, session_id) { grant.cancel.cancel(); }
    }
}

/// A new prompt gets a new cancellation generation. Already-running requests keep the old one.
pub fn begin_turn(origin: &str, session_id: &str) {
    for grant in grants().lock().expect("mcp grants").values_mut() {
        if grant.is_session(origin, session_id) {
            grant.cancel.cancel();
            grant.cancel = Cancel::new();
        }
    }
}

/// The server alias of the session's live capability, if it has one. What the bridge strips from a
/// relayed tool name (`mcp__<alias>__add_item` → `add_item`) and the runtime matches a CLI's own
/// prompt against (plan P4 §1.7).
pub fn alias_for(origin: &str, session_id: &str) -> Option<String> {
    grants()
        .lock()
        .ok()?
        .values()
        .find(|grant| grant.is_session(origin, session_id))
        .map(|grant| grant.alias.clone())
}

/// `tool_name` with this alias's exact prefix removed — `mcp__<alias>__<name>` → `<name>` — when
/// what is left is a valid tool name; `None` for any other server's tool or any other shape.
pub fn host_tool_name<'a>(tool_name: &'a str, alias: &str) -> Option<&'a str> {
    let rest = tool_name.strip_prefix("mcp__")?.strip_prefix(alias)?.strip_prefix("__")?;
    super::toolhost::ToolName::parse(rest).map(|_| rest)
}

/// The proxy's port, binding the listener on first use.
///
/// Lazily, so an app that never starts a session with MCP never opens the socket. The port is
/// OS-assigned: the URL is written into each config at launch, so nothing needs it to be stable.
///
/// Served from a thread with a runtime of its own rather than spawned onto the caller's: the
/// listener has to outlive whichever runtime happened to ask first, and a task on a runtime that
/// shuts down takes the socket with it while every later URL still names its port.
pub fn port() -> Result<u16, String> {
    static PORT: Mutex<Option<u16>> = Mutex::new(None);
    let mut held = PORT.lock().expect("mcp proxy port");
    if let Some(port) = *held {
        return Ok(port);
    }
    let fail = |e: std::io::Error| format!("MCP 프록시를 열 수 없습니다: {e}");
    let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(fail)?;
    let port = listener.local_addr().map_err(fail)?.port();
    listener.set_nonblocking(true).map_err(fail)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(fail)?;
    std::thread::Builder::new()
        .name("mcp-proxy".into())
        .spawn(move || {
            runtime.block_on(async move {
                match TcpListener::from_std(listener) {
                    Ok(listener) => accept_loop(listener, port).await,
                    Err(e) => eprintln!("[relay] MCP proxy listener failed: {e}"),
                }
            })
        })
        .map_err(fail)?;
    eprintln!("[relay] MCP proxy listening on 127.0.0.1:{port}");
    *held = Some(port);
    Ok(port)
}

async fn accept_loop(listener: TcpListener, port: u16) {
    loop {
        let (stream, peer) = match listener.accept().await {
            Ok(accepted) => accepted,
            Err(e) => {
                eprintln!("[relay] MCP proxy accept failed: {e}");
                continue;
            }
        };
        // The bind already makes this unreachable; checked anyway because it is the property.
        if !peer_allowed(&peer) {
            continue;
        }
        tokio::spawn(async move {
            let service = service_fn(move |req| handle(req, port));
            let _ = hyper::server::conn::http1::Builder::new()
                .serve_connection(TokioIo::new(stream), service)
                .await;
        });
    }
}

/// Only processes on this machine may use the proxy.
pub fn peer_allowed(peer: &SocketAddr) -> bool {
    peer.ip().is_loopback()
}

/// Whether a request may be served at all, before its capability is looked at.
///
/// `Origin` is what a browser adds to every cross-origin request and no MCP client sends, and the
/// `Host` check is what defeats a rebound DNS name pointing a page at this port.
pub fn request_allowed(headers: &HeaderMap, port: u16) -> bool {
    if headers.contains_key(ORIGIN) {
        return false;
    }
    let Some(host) = headers.get(HOST).and_then(|h| h.to_str().ok()) else {
        return false;
    };
    host == format!("127.0.0.1:{port}") || host == format!("localhost:{port}")
}

async fn handle(request: Request<Incoming>, port: u16) -> Result<Response<ProxyBody>, Infallible> {
    let (parts, body) = request.into_parts();
    if !request_allowed(&parts.headers, port) {
        return Ok(rpc_error(StatusCode::FORBIDDEN, "Forbidden"));
    }
    let capability = parts
        .uri
        .path()
        .strip_prefix(PREFIX)
        .map(|c| c.trim_end_matches('/'))
        .unwrap_or_default();
    let found = grants().lock().expect("mcp grants").get(capability).cloned();
    let Some(grant) = found else {
        return Ok(rpc_error(StatusCode::NOT_FOUND, "Unknown or expired MCP session"));
    };
    // Stateless and tools only: no stream to open with GET, no session to end with DELETE.
    if parts.method != Method::POST {
        let mut response = rpc_error(StatusCode::METHOD_NOT_ALLOWED, "Method not allowed");
        response.headers_mut().insert(ALLOW, hyper::header::HeaderValue::from_static("POST"));
        return Ok(response);
    }
    let body = match Limited::new(body, PROXY_BODY_BYTES).collect().await {
        Ok(collected) => collected.to_bytes(),
        Err(_) => return Ok(rpc_error(StatusCode::PAYLOAD_TOO_LARGE, "Request too large")),
    };
    // The external grant serves nothing before this computer has admitted it.
    if let Holder::External(external) = &grant.holder {
        if let Err(refused) = admit_external(&grant, external, &body).await {
            return Ok(refused);
        }
    }
    let header = |name: &str| parts.headers.get(name).and_then(|v| v.to_str().ok());
    let headers = ProtocolHeaders {
        version: header("mcp-protocol-version"),
        method: header("mcp-method"),
        name: header("mcp-name"),
    };
    // Nothing else of the request goes further: not a header, not the capability.
    let reply = handler::handle_bytes(&body, headers, &Bound(grant)).await;
    let status = StatusCode::from_u16(reply.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let response = match reply.json {
        Some(json) => Response::builder()
            .status(status)
            .header(CONTENT_TYPE, "application/json")
            .body(full(json.to_string())),
        None => Response::builder().status(status).body(full(String::new())),
    };
    Ok(response.unwrap_or_else(|_| rpc_error(StatusCode::INTERNAL_SERVER_ERROR, "Internal error")))
}

/// A grant as the MCP handler sees it: list and call, for the conversation its session belongs to
/// now. The handler's future is dropped when the client goes away, and with it a call waiting on a
/// prompt — which closes that prompt (the gate's drop guard).
struct Bound(Grant);

impl Bound {
    fn conversation(&self) -> Option<ConversationId> {
        let grant = &self.0;
        match &grant.holder {
            Holder::Session(session_id) => {
                super::conversations::conversation_of_session(grant.ctx.as_ref(), &grant.origin, session_id)
                    .ok()
                    .flatten()
                    .and_then(|id| id.parse().ok())
            }
            Holder::External(external) => Some(external.conversation.clone()),
        }
    }
}

/// `Ok` when the request may go on to the handler: it is not a `tools/list` or `tools/call` (those
/// are the only methods that reach the tools; the handler answers or refuses the rest), or this
/// computer has admitted the grant — now, if it is asked and says yes. `Err` is the reply that
/// refuses it.
///
/// One question at a time per grant: a request that arrives while the question is up waits for
/// its answer, and takes a no as its own rather than raising a second question straight after.
/// Nothing is asked while the origin has no tools (the setting is off): the handler then answers
/// an empty list, or a refusal, without anyone being bothered.
async fn admit_external(grant: &Grant, external: &External, body: &[u8]) -> Result<(), Response<ProxyBody>> {
    let Ok(message) = serde_json::from_slice::<Value>(body) else { return Ok(()) };
    let (Some(method), Some(id)) = (message.get("method").and_then(Value::as_str), message.get("id")) else {
        return Ok(());
    };
    if !matches!(method, "tools/list" | "tools/call") {
        return Ok(());
    }
    let refused = || {
        external_refusal(
            id,
            "The person at this computer has not allowed agents to use this app's tools. \
             They can allow it in the window the app shows; then try again.",
        )
    };
    let seen = external.answered.load(Ordering::SeqCst);
    let mut admitted = tokio::select! {
        biased;
        () = grant.cancel.cancelled() => return Err(refused()),
        admitted = external.admitted.lock() => admitted,
    };
    if *admitted {
        return Ok(());
    }
    if external.answered.load(Ordering::SeqCst) != seen {
        return Err(refused());
    }
    let caller = ToolCaller { origin: &grant.origin, conversation_id: &external.conversation, turn_id: "", path: CallPath::Proxy, principal: None };
    let tools = grant.gate.list(&caller).await;
    if tools.is_empty() {
        return Ok(());
    }
    let question = admission_question(&tools);
    let ctx = SharedRuntime::clone(&grant.ctx);
    // Blocking: the confirmation window answers on the thread that asked (`NativeUi`).
    let asked = tokio::task::spawn_blocking(move || ctx.ui().confirm(question));
    let decision = tokio::select! {
        biased;
        () = grant.cancel.cancelled() => NativeDecision::Unavailable,
        decision = asked => decision.unwrap_or(NativeDecision::Unavailable),
    };
    external.answered.fetch_add(1, Ordering::SeqCst);
    if decision.is_approved() {
        *admitted = true;
        Ok(())
    } else {
        Err(refused())
    }
}

/// The first-use question: who is asking, what the tools are, and how long a yes lasts.
fn admission_question(tools: &[ToolSpec]) -> NativeConfirm {
    let product = env!("BRAND_PRODUCT_NAME");
    let feature = crate::feature::app().name.ko;
    let reads: Vec<&str> = tools.iter().filter(|t| !t.write).map(|t| t.name.as_str()).collect();
    let writes: Vec<&str> = tools.iter().filter(|t| t.write).map(|t| t.name.as_str()).collect();
    let list = |names: &[&str]| if names.is_empty() { "(없음)".to_string() } else { names.join(", ") };
    NativeConfirm {
        kind: NativeConfirmKind::ExternalAgent { write: false },
        deployment_id: EXTERNAL_ORIGIN.to_string(),
        summary: format!("이 컴퓨터의 에이전트가 {product}의 도구를 쓰려고 합니다. 앱을 끝낼 때까지 허용할까요?"),
        detail: format!(
            "요청한 곳\t이 컴퓨터에서 실행 중인 에이전트 (Claude Code, Codex, Gemini CLI, Claude Desktop 등)\n\
             읽는 도구\t{}\n바꾸는 도구\t{}\n\n\
             허용하면 앱을 끝낼 때까지 이 컴퓨터의 에이전트가 {product}의 {feature}을(를) 읽을 수 있습니다. \
             바꾸는 도구는 쓸 때마다 이 창에서 따로 묻습니다. 설정에서 이 기능을 끄면 바로 멈춥니다.",
            list(&reads),
            list(&writes),
        ),
    }
}

/// A JSON-RPC error answering request `id`, which the shim hands to the agent as it is.
fn external_refusal(id: &Value, message: &str) -> Response<ProxyBody> {
    let body = serde_json::json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": -32001, "message": message },
    })
    .to_string();
    Response::builder()
        .status(StatusCode::FORBIDDEN)
        .header(CONTENT_TYPE, "application/json")
        .body(full(body))
        .expect("static response")
}

impl LaunchGate for Bound {
    fn list(&self) -> BoxFuture<'_, Vec<ToolSpec>> {
        Box::pin(async move {
            let Some(conversation) = self.conversation() else {
                return Vec::new();
            };
            let caller = ToolCaller { origin: &self.0.origin, conversation_id: &conversation, turn_id: "", path: CallPath::Proxy, principal: None };
            self.0.gate.list(&caller).await
        })
    }

    fn call<'a>(&'a self, name: &'a str, arguments: Value) -> BoxFuture<'a, ToolOutcome> {
        Box::pin(async move {
            let Some(conversation) = self.conversation() else {
                return Refusal::NoTools.outcome();
            };
            let caller = ToolCaller { origin: &self.0.origin, conversation_id: &conversation, turn_id: "", path: CallPath::Proxy, principal: None };
            self.0.gate.call(&caller, name, arguments, &self.0.cancel).await
        })
    }
}

fn full(body: String) -> ProxyBody {
    Full::new(Bytes::from(body)).map_err(|never| match never {}).boxed_unsync()
}

/// The shape an MCP client reads a failure in: a JSON-RPC error with a null id.
fn rpc_error(status: StatusCode, message: &str) -> Response<ProxyBody> {
    let body = serde_json::json!({
        "jsonrpc": "2.0",
        "id": null,
        "error": { "code": -32001, "message": message },
    })
    .to_string();
    Response::builder()
        .status(status)
        .header(CONTENT_TYPE, "application/json")
        .body(full(body))
        .expect("static response")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_loopback_peers_are_served() {
        assert!(peer_allowed(&"127.0.0.1:5000".parse().unwrap()));
        assert!(peer_allowed(&"[::1]:5000".parse().unwrap()));
        assert!(!peer_allowed(&"192.168.1.5:5000".parse().unwrap()));
        assert!(!peer_allowed(&"0.0.0.0:5000".parse().unwrap()));
    }

    #[test]
    fn a_browser_or_a_rebound_host_is_refused() {
        let mut h = HeaderMap::new();
        h.insert(HOST, "127.0.0.1:4100".parse().unwrap());
        assert!(request_allowed(&h, 4100));
        h.insert(HOST, "localhost:4100".parse().unwrap());
        assert!(request_allowed(&h, 4100));
        h.insert(HOST, "evil.example:4100".parse().unwrap());
        assert!(!request_allowed(&h, 4100));
        h.insert(HOST, "127.0.0.1:4101".parse().unwrap());
        assert!(!request_allowed(&h, 4100));
        h.insert(HOST, "127.0.0.1:4100".parse().unwrap());
        h.insert(ORIGIN, "https://evil.example".parse().unwrap());
        assert!(!request_allowed(&h, 4100));
        assert!(!request_allowed(&HeaderMap::new(), 4100));
    }

    /// The external grant (`base::external`): nothing but `initialize` and the like is served before
    /// this computer admits it; a no refuses that request with an error the agent can show, and the
    /// next request asks again; a yes lasts for the grant, writes still asked one by one by the gate.
    /// Releasing it ends its URL.
    #[tokio::test]
    async fn the_external_grant_is_admitted_once_in_the_confirmation_window() {
        use crate::runtime::native::NativeDecision;
        use crate::runtime::permissions::Elevations;
        use crate::runtime::test_ctx::InMemoryRuntimeContext;
        use crate::runtime::toolhost::{FakeToolHost, ToolHost};

        let ctx = Arc::new(InMemoryRuntimeContext::new());
        let host = FakeToolHost::new(vec![
            FakeToolHost::tool("list_items", false, serde_json::json!({ "type": "object", "additionalProperties": false })),
            FakeToolHost::tool("add_item", true, serde_json::json!({ "type": "object", "additionalProperties": false })),
        ]);
        ctx.set_tool_host(EXTERNAL_ORIGIN, Some(host.clone() as Arc<dyn ToolHost>));
        let shared: SharedRuntime = ctx.clone();
        let gate = Arc::new(ToolGate::new(shared.clone(), Arc::new(Elevations::new())));
        let url = register_external(&shared, gate).unwrap();
        assert_eq!(external_url().as_deref(), Some(url.as_str()));
        assert_eq!(alias_for(EXTERNAL_ORIGIN, ""), None, "no session's");
        let post = |message: Value| {
            let url = url.clone();
            async move {
                let response = crate::http::client().post(&url).header("content-type", "application/json").body(message.to_string()).send().await.unwrap();
                (response.status().as_u16(), response.json::<Value>().await.unwrap_or(Value::Null))
            }
        };
        let list = serde_json::json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" });
        let ui = ctx.ui_script();

        let (_, reply) = post(serde_json::json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": { "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "agent", "version": "1" } } })).await;
        assert_eq!(reply["result"]["protocolVersion"], "2025-06-18");
        assert!(ui.requests().is_empty(), "initialize asks nobody");

        ui.push_decision(NativeDecision::Denied);
        let (status, reply) = post(list.clone()).await;
        assert_eq!(status, 403);
        assert_eq!(reply["id"], 2);
        assert!(reply["error"]["message"].as_str().unwrap().contains("not allowed"), "{reply}");
        assert_eq!(host.lists(), 1, "listed for the question only");
        let asked = ui.requests();
        assert_eq!(asked.len(), 1);
        assert_eq!(asked[0].kind, NativeConfirmKind::ExternalAgent { write: false });
        assert_eq!(asked[0].deployment_id, EXTERNAL_ORIGIN);
        assert!(asked[0].detail.contains("list_items") && asked[0].detail.contains("add_item"), "{}", asked[0].detail);

        ui.push_decision(NativeDecision::Approved);
        let (_, reply) = post(list.clone()).await;
        assert_eq!(reply["result"]["tools"].as_array().map(Vec::len), Some(2), "{reply}");
        assert_eq!(ui.requests().len(), 2, "asked again after a no");
        let (_, reply) = post(serde_json::json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": { "name": "list_items", "arguments": {} } })).await;
        assert_eq!(reply["result"]["isError"], false, "{reply}");
        assert_eq!(ui.requests().len(), 2, "admitted until the grant ends");

        release_external();
        assert_eq!(external_url(), None);
        let (status, _) = post(list).await;
        assert_eq!(status, 404);
    }

    /// S-15. What a client writes in its headers stays with the proxy: the server behind the gate
    /// sees the app's own request — its bearer, no client `Authorization`, no client
    /// `Mcp-Session-Id`, no forwarding header. The upstream here is the MCP client, which only a
    /// build with the `standalone` module has; without it no host makes an HTTP request at all.
    #[cfg(feature = "standalone")]
    #[tokio::test]
    async fn nothing_a_client_sends_as_a_header_reaches_the_server() {
        use crate::runtime::origins::{ensure_origin, TrustKind, BUNDLED_ORIGIN};
        use crate::runtime::permissions::Elevations;
        use crate::runtime::test_ctx::InMemoryRuntimeContext;
        use crate::runtime::toolhost::{mcp_http, ToolError};
        use crate::runtime::turns::{self, ConversationRow};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        // A server that answers just enough MCP and keeps every request's header block.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let sink = Arc::clone(&seen);
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let sink = Arc::clone(&sink);
                tokio::spawn(async move {
                    loop {
                        let mut raw = Vec::new();
                        let mut byte = [0u8; 1];
                        while !raw.ends_with(b"\r\n\r\n") {
                            if socket.read(&mut byte).await.unwrap_or(0) == 0 {
                                return;
                            }
                            raw.push(byte[0]);
                        }
                        let head = String::from_utf8_lossy(&raw).to_lowercase();
                        let length: usize = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:").map(|v| v.trim().parse().unwrap_or(0)))
                            .unwrap_or(0);
                        let mut body = vec![0u8; length];
                        socket.read_exact(&mut body).await.unwrap();
                        sink.lock().unwrap().push(head);
                        let message: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                        let result = match message["method"].as_str() {
                            Some("initialize") => serde_json::json!({ "protocolVersion": "2025-11-25", "capabilities": { "tools": {} }, "serverInfo": { "name": "s", "version": "1" } }),
                            Some("tools/list") => serde_json::json!({ "tools": [{ "name": "list_items", "inputSchema": { "type": "object", "additionalProperties": false }, "annotations": { "readOnlyHint": true } }] }),
                            Some("tools/call") => serde_json::json!({ "content": [{ "type": "text", "text": "done" }] }),
                            _ => Value::Null,
                        };
                        let reply = if message.get("id").is_some() {
                            let text = serde_json::json!({ "jsonrpc": "2.0", "id": message["id"], "result": result }).to_string();
                            format!("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{text}", text.len())
                        } else {
                            "HTTP/1.1 202 Accepted\r\ncontent-length: 0\r\n\r\n".to_string()
                        };
                        if socket.write_all(reply.as_bytes()).await.is_err() {
                            return;
                        }
                    }
                });
            }
        });

        struct AppToken;
        impl mcp_http::TokenSource for AppToken {
            fn token(&self) -> BoxFuture<'_, Result<String, ToolError>> {
                Box::pin(async { Ok("app-token".to_string()) })
            }
        }
        let ctx = Arc::new(InMemoryRuntimeContext::new());
        ensure_origin(ctx.as_ref(), BUNDLED_ORIGIN, TrustKind::Bundled, "Ari").unwrap();
        turns::create(ctx.as_ref(), &ConversationRow {
            deployment_id: BUNDLED_ORIGIN.into(), conversation_id: "conv_h".into(), run_path: "resident".into(), revision: 1, generation: 1,
        })
        .unwrap();
        super::super::conversations::set_session_id(ctx.as_ref(), BUNDLED_ORIGIN, "conv_h", "session-h").unwrap();
        ctx.set_tool_host(BUNDLED_ORIGIN, Some(mcp_http::host(&origin, Arc::new(AppToken)).unwrap()));
        let shared: SharedRuntime = ctx.clone();
        let gate = Arc::new(ToolGate::new(shared.clone(), Arc::new(Elevations::new())));
        let url = register(&shared, BUNDLED_ORIGIN, "session-h", "ari-0000000h", gate).unwrap();

        let reply: Value = crate::http::client()
            .post(&url)
            .header("content-type", "application/json")
            .header("authorization", "Bearer client-secret")
            .header("mcp-session-id", "client-session")
            .header("x-forwarded-for", "203.0.113.9")
            .header("cookie", "client-cookie=1")
            .body(serde_json::json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": "list_items", "arguments": {} } }).to_string())
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(reply["result"]["content"][0]["text"], "done", "{reply}");
        let seen = seen.lock().unwrap().clone();
        assert!(seen.len() >= 3, "initialize, initialized, list, call: {seen:?}");
        for head in &seen {
            assert!(head.contains("authorization: bearer app-token"), "{head}");
            for leaked in ["client-secret", "client-session", "203.0.113.9", "client-cookie", "x-forwarded-for", "/mcp/"] {
                assert!(!head.contains(leaked), "{leaked} reached the server: {head}");
            }
        }
        release(&url);
    }
}
