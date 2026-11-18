//! The loopback MCP proxy, end to end (`runtime::mcp_proxy`).
//!
//! An agent session is handed `http://127.0.0.1:<port>/mcp/<capability>` and no credential. These
//! tests stand a fake deployment up on loopback (the one plain-http origin `mcp::reachable_base`
//! allows) and check what reaches it through the proxy: the credential that is current at request
//! time, not the one at registration; a job's own token for a job session; nothing at all for an
//! unknown capability or a browser.

use std::sync::{Arc, Mutex};

use simple_issue_tracker_relay_lib::runtime::mcp;
use simple_issue_tracker_relay_lib::runtime::mcp_proxy::{self, Upstream};
use simple_issue_tracker_relay_lib::runtime::test_ctx::InMemoryRuntimeContext;
use simple_issue_tracker_relay_lib::runtime::{logins, SharedRuntime};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Notify;

/// One request as the deployment saw it.
#[derive(Clone, Debug)]
struct Seen {
    method: String,
    path: String,
    authorization: String,
    protocol_version: String,
    body: String,
}

#[derive(Clone, Copy)]
enum Mode {
    /// `200 application/json`, echoing an `Mcp-Session-Id`.
    Json,
    /// `200 text/event-stream`: one event, then a second only after the test says so.
    Sse,
    /// Like `Json`, but `401` for this one bearer token — a token deleted on the token screen —
    /// and a fresh agent token for a device-signed reissue (IST-62).
    Refuses(&'static str),
}

/// What the fake deployment hands out on a reissue.
const FRESH: &str = "itk_fresh_secret";

struct FakeDeployment {
    base: String,
    seen: Arc<Mutex<Vec<Seen>>>,
    release_second_event: Arc<Notify>,
}

impl FakeDeployment {
    async fn start(mode: Mode) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let port = listener.local_addr().expect("addr").port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let release = Arc::new(Notify::new());
        let (sink, gate) = (Arc::clone(&seen), Arc::clone(&release));
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let (sink, gate) = (Arc::clone(&sink), Arc::clone(&gate));
                tokio::spawn(async move {
                    let Some(req) = read_request(&mut socket).await else {
                        return;
                    };
                    sink.lock().expect("seen").push(req.clone());
                    match mode {
                        Mode::Refuses(_) if req.path.ends_with("/agent-token") => {
                            let payload = format!(
                                r#"{{"success":true,"data":{{"deviceId":"dev_test","agentToken":"{FRESH}"}}}}"#
                            );
                            let response = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                                payload.len()
                            );
                            let _ = socket.write_all(response.as_bytes()).await;
                        }
                        Mode::Refuses(dead) if req.authorization == format!("Bearer {dead}") => {
                            let payload = r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32001,"message":"Invalid or expired credentials"}}"#;
                            let response = format!(
                                "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                                payload.len()
                            );
                            let _ = socket.write_all(response.as_bytes()).await;
                        }
                        Mode::Json | Mode::Refuses(_) => {
                            let payload = format!(
                                r#"{{"jsonrpc":"2.0","id":1,"result":{{"echo":{}}}}}"#,
                                req.body
                            );
                            let response = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nMcp-Session-Id: sess-1\r\nWWW-Authenticate: Bearer realm=\"x\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                                payload.len()
                            );
                            let _ = socket.write_all(response.as_bytes()).await;
                        }
                        Mode::Sse => {
                            let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
                            let _ = socket.write_all(head.as_bytes()).await;
                            let _ = socket.write_all(b"data: one\n\n").await;
                            let _ = socket.flush().await;
                            gate.notified().await;
                            let _ = socket.write_all(b"data: two\n\n").await;
                        }
                    }
                    let _ = socket.flush().await;
                });
            }
        });
        FakeDeployment {
            base: format!("http://127.0.0.1:{port}"),
            seen,
            release_second_event: release,
        }
    }

    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().expect("seen").clone()
    }
}

/// Reads a head and a `Content-Length` body.
async fn read_request(socket: &mut tokio::net::TcpStream) -> Option<Seen> {
    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    let head_end = loop {
        let n = socket.read(&mut buf).await.ok()?;
        if n == 0 {
            return None;
        }
        raw.extend_from_slice(&buf[..n]);
        if let Some(i) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            break i;
        }
    };
    let head = String::from_utf8_lossy(&raw[..head_end]).to_string();
    let header = |name: &str| {
        head.lines()
            .find(|l| l.to_ascii_lowercase().starts_with(&format!("{name}:")))
            .map(|l| l[l.find(':').unwrap() + 1..].trim().to_string())
            .unwrap_or_default()
    };
    let length: usize = header("content-length").parse().unwrap_or(0);
    while raw.len() < head_end + 4 + length {
        let n = socket.read(&mut buf).await.ok()?;
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&buf[..n]);
    }
    let mut first = head.lines().next()?.split_whitespace();
    Some(Seen {
        method: first.next()?.to_string(),
        path: first.next()?.to_string(),
        authorization: header("authorization"),
        protocol_version: header("mcp-protocol-version"),
        body: String::from_utf8_lossy(&raw[head_end + 4..]).to_string(),
    })
}

/// Pairs the context with `base` the way `auth::pairing` does: remember the login, adopt it.
async fn pair(ctx: &SharedRuntime, base: &str, token: &str) {
    logins::remember_as(
        ctx.as_ref(),
        base,
        token,
        "u1".into(),
        "Al".into(),
        "al@x.test".into(),
    )
    .await
    .expect("remember");
    let scopes: Vec<String> = mcp::TOKEN_SCOPES.iter().map(|s| s.to_string()).collect();
    assert!(mcp::adopt(ctx.as_ref(), base, "u1", token, &scopes, None)
        .await
        .expect("adopt"));
}

async fn post(url: &str) -> reqwest::Response {
    reqwest::Client::new()
        .post(url)
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", "2025-06-18")
        .body(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#)
        .send()
        .await
        .expect("reach the proxy")
}

/// The whole point: a session registered under one credential keeps working after the pairing is
/// replaced, stops cleanly while disconnected, and leaves nothing in the agent's hands.
#[tokio::test]
async fn an_account_capability_forwards_with_the_credential_current_at_request_time() {
    let server = FakeDeployment::start(Mode::Json).await;
    let ctx: SharedRuntime = Arc::new(InMemoryRuntimeContext::new());
    pair(&ctx, &server.base, "itk_first_secret").await;

    let url =
        mcp_proxy::register(&ctx, &server.base, "session-a", Upstream::Account("u1".into())).expect("register");
    assert!(url.starts_with("http://127.0.0.1:"), "{url}");
    assert!(!url.contains("itk_"), "{url}");

    let res = post(&url).await;
    assert_eq!(res.status(), 200);
    assert_eq!(res.headers()["mcp-session-id"], "sess-1");
    // Would send the client into OAuth discovery for a credential it does not manage.
    assert!(res.headers().get("www-authenticate").is_none());
    let body: serde_json::Value = res.json().await.expect("json");
    assert_eq!(body["result"]["echo"]["method"], "tools/list");

    let seen = server.seen();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].method, "POST");
    assert_eq!(seen[0].path, "/api/mcp");
    assert_eq!(seen[0].authorization, "Bearer itk_first_secret");
    assert_eq!(seen[0].protocol_version, "2025-06-18");
    assert!(seen[0].body.contains("tools/list"));

    // Re-paired: the device and its token are replaced. Same capability, new credential.
    pair(&ctx, &server.base, "itk_second_secret").await;
    assert_eq!(post(&url).await.status(), 200);
    assert_eq!(server.seen()[1].authorization, "Bearer itk_second_secret");

    // Disconnected, as `auth::disconnect` leaves it: a clear 401 and nothing sent upstream.
    mcp::forget(ctx.as_ref(), &server.base, "u1", "itk_second_secret").await;
    logins::forget(ctx.as_ref(), &server.base, "u1").await;
    let res = post(&url).await;
    assert_eq!(res.status(), 401);
    let body: serde_json::Value = res.json().await.expect("json");
    assert_eq!(body["jsonrpc"], "2.0");
    assert!(body["error"]["message"].is_string());
    assert_eq!(server.seen().len(), 2);

    // Paired again: the running session recovers without being restarted.
    pair(&ctx, &server.base, "itk_third_secret").await;
    assert_eq!(post(&url).await.status(), 200);
    assert_eq!(server.seen()[2].authorization, "Bearer itk_third_secret");

    // The session ended: its capability is gone.
    mcp_proxy::release(&url);
    assert_eq!(post(&url).await.status(), 404);
    assert_eq!(server.seen().len(), 3);
}

/// A trigger job's session reaches the server as the job, never as the account — the server tells
/// the two kinds of write apart by exactly this.
#[tokio::test]
async fn a_job_capability_forwards_with_the_job_token() {
    let server = FakeDeployment::start(Mode::Json).await;
    let ctx: SharedRuntime = Arc::new(InMemoryRuntimeContext::new());
    pair(&ctx, &server.base, "itk_account_secret").await;

    let url = mcp_proxy::register(
        &ctx,
        &server.base,
        "session-job",
        Upstream::Job("itk_job_secret".into()),
    )
    .expect("register");
    assert_eq!(post(&url).await.status(), 200);
    assert_eq!(server.seen()[0].authorization, "Bearer itk_job_secret");
    mcp_proxy::release(&url);
}

/// Re-registering a session (a resume) retires the capability its previous run was given.
#[tokio::test]
async fn a_resumed_session_gets_a_fresh_capability_and_the_old_one_dies() {
    let server = FakeDeployment::start(Mode::Json).await;
    let ctx: SharedRuntime = Arc::new(InMemoryRuntimeContext::new());
    pair(&ctx, &server.base, "itk_account_secret").await;

    let first =
        mcp_proxy::register(&ctx, &server.base, "session-r", Upstream::Account("u1".into())).expect("register");
    let second =
        mcp_proxy::register(&ctx, &server.base, "session-r", Upstream::Account("u1".into())).expect("register");
    assert_ne!(first, second);
    assert_eq!(post(&first).await.status(), 404);
    assert_eq!(post(&second).await.status(), 200);
    // The previous child exiting afterwards releases its own capability, not the new one — this is
    // the 404 a session resumed twice right after a restart used to get (IST-62).
    mcp_proxy::release(&first);
    assert_eq!(post(&second).await.status(), 200);
    mcp_proxy::release(&second);
    assert_eq!(post(&second).await.status(), 404);
}

/// An unknown capability and a browser are refused before anything is sent upstream.
#[tokio::test]
async fn unknown_capabilities_and_browsers_never_reach_the_server() {
    let server = FakeDeployment::start(Mode::Json).await;
    let ctx: SharedRuntime = Arc::new(InMemoryRuntimeContext::new());
    pair(&ctx, &server.base, "itk_account_secret").await;
    let url =
        mcp_proxy::register(&ctx, &server.base, "session-b", Upstream::Account("u1".into())).expect("register");
    let port = mcp_proxy::port().expect("port");

    let res = post(&format!("http://127.0.0.1:{port}/mcp/not-a-capability")).await;
    assert_eq!(res.status(), 404);
    let res = post(&format!("http://127.0.0.1:{port}/")).await;
    assert_eq!(res.status(), 404);

    // A page cannot use a capability it somehow learned: browsers always send `Origin`.
    let res = reqwest::Client::new()
        .post(&url)
        .header("origin", "https://evil.example")
        .body("{}")
        .send()
        .await
        .expect("reach the proxy");
    assert_eq!(res.status(), 403);

    assert!(server.seen().is_empty(), "{:?}", server.seen());
    mcp_proxy::release(&url);
}

/// A `text/event-stream` answer is streamed through, not buffered until the server closes.
#[tokio::test]
async fn an_event_stream_is_passed_through_as_it_arrives() {
    let server = FakeDeployment::start(Mode::Sse).await;
    let ctx: SharedRuntime = Arc::new(InMemoryRuntimeContext::new());
    pair(&ctx, &server.base, "itk_account_secret").await;
    let url =
        mcp_proxy::register(&ctx, &server.base, "session-s", Upstream::Account("u1".into())).expect("register");

    let mut res = post(&url).await;
    assert_eq!(res.status(), 200);
    assert_eq!(res.headers()["content-type"], "text/event-stream");
    // The first event arrives while the server is still holding the second.
    let first = tokio::time::timeout(std::time::Duration::from_secs(5), res.chunk())
        .await
        .expect("the first event was not held back")
        .expect("chunk")
        .expect("some bytes");
    assert_eq!(&first[..], b"data: one\n\n");

    server.release_second_event.notify_one();
    let mut rest = Vec::new();
    while let Some(chunk) = res.chunk().await.expect("chunk") {
        rest.extend_from_slice(&chunk);
    }
    assert_eq!(rest, b"data: two\n\n");
    mcp_proxy::release(&url);
}

/// Enrols the context on `base` the way a finished pairing leaves it.
fn enrol(ctx: &SharedRuntime, base: &str) {
    use simple_issue_tracker_relay_lib::auth::enrollment::{self, Enrollment};
    use simple_issue_tracker_relay_lib::crypto::device_identity::DeviceIdentity;
    let jwk = DeviceIdentity::load_or_create(ctx.secrets())
        .expect("identity")
        .public_jwk();
    let storage = ctx.storage().expect("storage");
    enrollment::ensure_deployment(storage.conn(), base, "2026-11-03T00:00:00Z").expect("deployment");
    enrollment::record(
        storage.conn(),
        &Enrollment {
            deployment_id: base.to_string(),
            device_id: "dev_test".to_string(),
            account_user_id: "u1".to_string(),
            org_ids: vec!["org_a".to_string()],
            browser_key_id: "brw_test".to_string(),
            browser_public_jwk: jwk,
            pairing_id: "pair_test".to_string(),
            at: "2026-11-03T00:00:00Z".to_string(),
        },
    )
    .expect("enrol");
}

/// IST-62: the agent token was deleted on the server while the device stayed registered. The proxy
/// gets a new one with the device key and retries, so the agent's call succeeds and the next one
/// goes out under the new token without asking again.
#[tokio::test]
async fn a_refused_account_token_is_reissued_and_the_call_retried() {
    let server = FakeDeployment::start(Mode::Refuses("itk_deleted_secret")).await;
    let ctx: SharedRuntime = Arc::new(InMemoryRuntimeContext::new());
    pair(&ctx, &server.base, "itk_deleted_secret").await;
    enrol(&ctx, &server.base);
    let url =
        mcp_proxy::register(&ctx, &server.base, "session-x", Upstream::Account("u1".into())).expect("register");

    let res = post(&url).await;
    assert_eq!(res.status(), 200);
    let seen = server.seen();
    assert_eq!(seen.len(), 3, "{seen:?}");
    assert_eq!(seen[0].authorization, "Bearer itk_deleted_secret");
    assert_eq!(seen[1].path, "/api/agent/devices/dev_test/agent-token");
    assert!(seen[1].authorization.starts_with("Relay-Device dev_test."), "{}", seen[1].authorization);
    assert_eq!(seen[2].authorization, format!("Bearer {FRESH}"));
    assert!(seen[2].body.contains("tools/list"), "the retry carries the same body");

    // Filed where the old one was: the login slot and the MCP credential both.
    assert_eq!(ctx.account_token(&server.base, "u1").as_deref(), Some(FRESH));
    assert_eq!(post(&url).await.status(), 200);
    assert_eq!(server.seen().len(), 4);
    assert_eq!(server.seen()[3].authorization, format!("Bearer {FRESH}"));
    mcp_proxy::release(&url);
}

/// Without a registration to sign with there is nothing to reissue: the agent is told to reconnect,
/// in place of the server's bare "Invalid or expired credentials".
#[tokio::test]
async fn a_refused_token_without_a_registration_says_reconnect() {
    let server = FakeDeployment::start(Mode::Refuses("itk_orphan_secret")).await;
    let ctx: SharedRuntime = Arc::new(InMemoryRuntimeContext::new());
    pair(&ctx, &server.base, "itk_orphan_secret").await;
    let url =
        mcp_proxy::register(&ctx, &server.base, "session-y", Upstream::Account("u1".into())).expect("register");

    let res = post(&url).await;
    assert_eq!(res.status(), 401);
    let body: serde_json::Value = res.json().await.expect("json");
    assert!(body["error"]["message"].as_str().unwrap_or_default().contains("Reconnect"), "{body}");
    assert_eq!(server.seen().len(), 1, "no reissue was attempted");
    mcp_proxy::release(&url);
}
