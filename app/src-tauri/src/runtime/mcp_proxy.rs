//! A loopback MCP proxy, so an agent session never holds a server credential.
//!
//! An agent used to be handed the server's MCP endpoint together with a bearer token, copied into
//! its config at launch. That snapshot is what broke: re-pairing replaces the device and its token,
//! a disconnect revokes it, a server reset forgets it — and every running or `--resume`d session
//! kept sending the old one and got `401 Invalid or expired credentials` while the relay itself was
//! connected fine.
//!
//! Now the agent's config names `http://127.0.0.1:<port>/mcp/<capability>` and carries no
//! credential at all. The capability is a per-session random secret registered here; each request
//! made with it is forwarded to `{base}/api/mcp` under the credential that is current **at request
//! time** — [`mcp::target`] for the account, or the session's own job token for a personal-trigger
//! job (the server tells job writes from the owner's by that token, so the two are never merged).
//!
//! A listener of its own rather than a path on `transport::local`: that one exists for browsers and
//! every request on it must pass the Origin/session guard, which an MCP client cannot. Keeping the
//! two apart leaves the browser-facing guarantees untouched. This one binds `127.0.0.1` only,
//! drops non-loopback peers, refuses any request carrying an `Origin` (no MCP client sends one; a
//! web page always does) and any `Host` but its own (DNS rebinding).

use std::collections::HashMap;
use std::convert::Infallible;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Mutex, OnceLock};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use http_body_util::{combinators::UnsyncBoxBody, BodyExt, Full, Limited, StreamBody};
use hyper::body::{Bytes, Frame, Incoming};
use hyper::header::{HeaderMap, HeaderName, CONTENT_TYPE, HOST, ORIGIN};
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use rand_core::{OsRng, RngCore};
use tokio::net::TcpListener;

use super::{mcp, SharedRuntime};

/// Path prefix of a capability URL.
const PREFIX: &str = "/mcp/";

/// Largest request body forwarded. Generous: `attach_file` carries file content.
const MAX_BODY_BYTES: usize = 64 * 1024 * 1024;

/// Request headers an MCP client sends that the server may need. Everything else — notably any
/// `Authorization` the client might add — is dropped.
const FORWARD_REQUEST: &[&str] = &[
    "content-type",
    "accept",
    "mcp-session-id",
    "mcp-protocol-version",
    "last-event-id",
];

/// Response headers passed back. `WWW-Authenticate` is deliberately not one of them: it would send
/// the client into OAuth discovery for a credential the relay, not the agent, manages.
const FORWARD_RESPONSE: &[&str] = &[
    "content-type",
    "cache-control",
    "mcp-session-id",
    "mcp-protocol-version",
    "allow",
];

type ProxyBody = UnsyncBoxBody<Bytes, std::io::Error>;

/// Which credential a capability forwards under.
#[derive(Clone)]
pub enum Upstream {
    /// One account connected to the server (IST-75), its credential resolved afresh on every
    /// request.
    Account(String),
    /// A personal-trigger job's own token, minted by the server for that job.
    Job(String),
}

struct Grant {
    ctx: SharedRuntime,
    deployment_id: String,
    session_id: String,
    upstream: Upstream,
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
    deployment_id: &str,
    session_id: &str,
    upstream: Upstream,
) -> Result<String, String> {
    let port = port()?;
    let mut secret = [0u8; 32];
    OsRng.fill_bytes(&mut secret);
    let capability = URL_SAFE_NO_PAD.encode(secret);
    let mut g = grants().lock().expect("mcp grants");
    g.retain(|_, grant| grant.deployment_id != deployment_id || grant.session_id != session_id);
    g.insert(
        capability.clone(),
        Grant {
            ctx: SharedRuntime::clone(ctx),
            deployment_id: deployment_id.to_string(),
            session_id: session_id.to_string(),
            upstream,
        },
    );
    Ok(format!("http://127.0.0.1:{port}{PREFIX}{capability}"))
}

/// Revokes the capability `url` names. Called when the child it was written for exits.
///
/// By capability rather than by session: a resumed session registers a new one, and the previous
/// child exiting afterwards must not take the new child's capability with it.
pub fn release(url: &str) {
    let Some((_, capability)) = url.rsplit_once(PREFIX) else {
        return;
    };
    grants().lock().expect("mcp grants").remove(capability);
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
    let found = grants()
        .lock()
        .expect("mcp grants")
        .get(capability)
        .map(|g| {
            (
                SharedRuntime::clone(&g.ctx),
                g.deployment_id.clone(),
                g.upstream.clone(),
            )
        });
    let Some((ctx, deployment_id, upstream)) = found else {
        return Ok(rpc_error(
            StatusCode::NOT_FOUND,
            "Unknown or expired MCP session",
        ));
    };

    let account = match &upstream {
        Upstream::Account(account) => Some(account.clone()),
        Upstream::Job(_) => None,
    };
    // The credential that is current now, not the one the session was started with.
    let target = match upstream {
        Upstream::Job(token) => mcp::job_target(&deployment_id, &token),
        Upstream::Account(account) => match mcp::target(ctx.as_ref(), &deployment_id, &account).await {
            Ok(t) => t,
            Err(e) => return Ok(rpc_error(StatusCode::SERVICE_UNAVAILABLE, &e.message())),
        },
    };
    let Some(target) = target else {
        return Ok(rpc_error(
            StatusCode::UNAUTHORIZED,
            "The relay is not connected to this server. Reconnect it from the browser.",
        ));
    };

    let body = match Limited::new(body, MAX_BODY_BYTES).collect().await {
        Ok(collected) => collected.to_bytes(),
        Err(_) => {
            return Ok(rpc_error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "Request too large",
            ))
        }
    };
    let mut upstream = match forward(&target, &parts, &body).await {
        Ok(res) => res,
        Err(response) => return Ok(response),
    };
    // The account's token was refused while the device itself is still registered: deleted on the
    // token screen, or swept with an old device. Get a new one with the device key and try once
    // more, so the agent never learns there was a gap. A job token is the server's to end.
    if let Some(account) = account.filter(|_| upstream.status() == reqwest::StatusCode::UNAUTHORIZED) {
        let retried = match recover(ctx.as_ref(), &deployment_id, &account).await {
            true => mcp::target(ctx.as_ref(), &deployment_id, &account).await.ok().flatten(),
            false => None,
        };
        if let Some(target) = retried {
            upstream = match forward(&target, &parts, &body).await {
                Ok(res) => res,
                Err(response) => return Ok(response),
            };
        }
        if upstream.status() == reqwest::StatusCode::UNAUTHORIZED {
            return Ok(rpc_error(
                StatusCode::UNAUTHORIZED,
                "The issue tracker no longer accepts this relay's credential. Reconnect this computer from the browser.",
            ));
        }
    }

    let mut response = Response::builder().status(upstream.status().as_u16());
    for name in FORWARD_RESPONSE {
        for value in upstream.headers().get_all(*name) {
            response = response.header(HeaderName::from_static(name), value.clone());
        }
    }
    // Streamed, not buffered: a streamable-HTTP server may answer `text/event-stream`.
    let stream = futures::stream::unfold(Some(upstream), |state| async move {
        let mut res = state?;
        match res.chunk().await {
            Ok(Some(chunk)) => Some((Ok(Frame::data(chunk)), Some(res))),
            Ok(None) => None,
            // An error frame makes hyper abort the connection, so the client sees a truncated
            // response rather than a short one that looks complete.
            Err(e) => Some((Err(std::io::Error::other(e)), None)),
        }
    });
    Ok(response
        .body(StreamBody::new(stream).boxed_unsync())
        .unwrap_or_else(|_| rpc_error(StatusCode::BAD_GATEWAY, "Bad upstream response")))
}

/// Sends one request upstream under `target`'s credential, or the error response to give instead.
async fn forward(
    target: &mcp::McpTarget,
    parts: &hyper::http::request::Parts,
    body: &Bytes,
) -> Result<reqwest::Response, Response<ProxyBody>> {
    let mut forward = client()
        .request(parts.method.clone(), &target.url)
        .bearer_auth(&target.token);
    for name in FORWARD_REQUEST {
        for value in parts.headers.get_all(*name) {
            forward = forward.header(*name, value.clone());
        }
    }
    if !body.is_empty() {
        forward = forward.body(body.clone());
    }
    forward.send().await.map_err(|e| {
        eprintln!("[relay] MCP proxy upstream failed: {e}");
        rpc_error(
            StatusCode::BAD_GATEWAY,
            "The issue tracker server could not be reached",
        )
    })
}

/// How long one reissue answers for every request that hits the same `401`. A session opens with
/// several calls at once, and they must not each ask the server for a token.
const RECOVER_WINDOW: std::time::Duration = std::time::Duration::from_secs(30);

/// Gets this server a new agent token, once per [`RECOVER_WINDOW`]. `true` when there is one worth
/// retrying with.
async fn recover(
    ctx: &dyn super::context::RuntimeContext,
    deployment_id: &str,
    account: &str,
) -> bool {
    // Per `(server, account)`: each account's device holds its own agent token (IST-75).
    static LAST: OnceLock<tokio::sync::Mutex<HashMap<(String, String), (std::time::Instant, bool)>>> =
        OnceLock::new();
    // Held across the request on purpose: the callers that arrive meanwhile wait for its answer
    // instead of sending their own.
    let mut last = LAST
        .get_or_init(|| tokio::sync::Mutex::new(HashMap::new()))
        .lock()
        .await;
    let key = (deployment_id.to_string(), account.to_string());
    if let Some((at, ok)) = last.get(&key) {
        if at.elapsed() < RECOVER_WINDOW {
            return *ok;
        }
    }
    let ok = match crate::auth::agent_token::reissue(ctx, deployment_id, account).await {
        Ok(()) => {
            eprintln!("[relay] agent token reissued for {deployment_id}");
            true
        }
        Err(e) => {
            eprintln!("[relay] agent token could not be reissued for {deployment_id}: {e}");
            false
        }
    };
    last.insert(key, (std::time::Instant::now(), ok));
    ok
}

/// One client for every forwarded request. No total timeout: a response may be a long stream.
fn client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        crate::http::builder()
            .connect_timeout(std::time::Duration::from_secs(15))
            .build()
            .unwrap_or_else(|_| crate::http::client())
    })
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
        .body(
            Full::new(Bytes::from(body))
                .map_err(|never| match never {})
                .boxed_unsync(),
        )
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
}
