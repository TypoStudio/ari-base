//! Security verification A — the direct (loopback) connection (RLY-2-12).
//!
//! Design §9's "필수 검증" lists what has to be shown before the remote path may ship. This file is
//! the automated half for the **direct** connection: one named test per requirement, each of which
//! asserts two things rather than one — that the request was refused, **and that nothing moved**.
//! A 403 with a row written behind it is not a refusal, so every test here takes a [`Counts`]
//! snapshot (sessions, `commands`, `events`, `permissions`, executions) and compares it after.
//!
//! The results table, and the list of §9 items this file does *not* cover, are in
//! [`docs/relay-security-verification.md`](../../../docs/relay-security-verification.md).
//!
//! ## Why raw HTTP and a real listener
//!
//! Every request goes over a real TCP socket on an OS-assigned loopback port, written by hand
//! (`tests/common`). `Host`, `Origin`, the method, the request target's form and the body size are
//! exactly the values under test, and a client library decides all five for the caller. The one
//! test that does not go over the socket is the §5 ordering proof, which calls
//! `crypto::frame::verify_and_open` directly because "which check stopped it" is not observable
//! from outside — every frame refusal is the same 403 on purpose.
//!
//! ## What "no process spawned" means here
//!
//! The backend is a fake that records what it was asked and runs nothing. `RuntimeBackend` is the
//! only path from a command to a CLI child, and it sits behind this same `CommandBackend` seam, so
//! "the backend was never called" is "no process was spawned". The one exception is `runners.list`,
//! which is delegated to the real backend in the secret-exposure test because what is under test
//! there is the projection the app ships.

mod common;

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use p256::ecdsa::{Signature, SigningKey};
use p256::SecretKey;
use rand_core::OsRng;

use common::{json_headers, open_sealed, open_session, send, FrameSpec, Reply, TestBrowser};

use simple_issue_tracker_relay_lib::auth::LeaseGate;
use simple_issue_tracker_relay_lib::crypto::envelope::EnvelopeHeader;
use simple_issue_tracker_relay_lib::crypto::frame::{seal_command, verify_and_open, Frame, FrameError};
use simple_issue_tracker_relay_lib::crypto::identity::CommandBinding;
use simple_issue_tracker_relay_lib::crypto::keys::PublicJwk;
use simple_issue_tracker_relay_lib::crypto::session::{Direction, SessionKeys};
use simple_issue_tracker_relay_lib::crypto::PROTOCOL_VERSION;
use simple_issue_tracker_relay_lib::runtime::commands::{
    BackendFuture, BackendRequest, CommandBackend, CommandCore, RegistryScope, RuntimeBackend,
    ScopeCheck,
};
use simple_issue_tracker_relay_lib::runtime::context::RuntimeContext;
use simple_issue_tracker_relay_lib::runtime::conversations;
use simple_issue_tracker_relay_lib::runtime::dedupe::{Begin, Dedupe};
use simple_issue_tracker_relay_lib::runtime::outbox::EventLog;
use simple_issue_tracker_relay_lib::runtime::permissions::{
    Gate, PermissionTable, RaisedPermission,
};
use simple_issue_tracker_relay_lib::runtime::protocol::{
    reject, InnerEvent, PermissionOption,
};
use simple_issue_tracker_relay_lib::runtime::test_ctx::InMemoryRuntimeContext;
use simple_issue_tracker_relay_lib::runtime::turns::{self, ConversationRow};
use simple_issue_tracker_relay_lib::transport::guard::resolve_route;
use simple_issue_tracker_relay_lib::transport::session::DEFAULT_IDLE_TIMEOUT_MS;
use simple_issue_tracker_relay_lib::transport::{
    ApprovedBrowsers, InMemoryHost, LocalTransportConfig, LocalTransportHandle, TransportHost,
};

const DEPLOYMENT_A: &str = "https://issue.example-a.test";
const DEPLOYMENT_B: &str = "https://issue.example-b.test";
const BROWSER_KEY_A: &str = "brw_19CAqY3_VUp3r-nz-R9mxA";
const BROWSER_KEY_B: &str = "brw_8Tdjvus_SJ8G80rLWleiEA";
const PAIRING_A: &str = "pair_eBDSuDrJ2V6vMAmsykyHJg";
const PAIRING_B: &str = "pair_zGXqvyeSkOnjFVYyQRmpxw";
const DEVICE_A: &str = "dev_5BsJZSPshSbKBs11uZRzuQ";
const DEVICE_B: &str = "dev_bbbbbbbbbbbbbbbbbbbbbb";
const CONV_A: &str = "conv_eBDSuDrJ2V6vMAmsykyHJg";
const CONV_B: &str = "conv_bbbbbbbbbbbbbbbbbbbbbb";
const ORG_A: &str = "org_9f3c21";
const ORG_B: &str = "org_bbbbbb";
const REQ: &str = "req_8Tdjvus_SJ8G80rLWleiEA";
/// Short enough that "nothing was waiting" is a fast assertion rather than a 25 second one.
const LONG_POLL_MS: u64 = 300;

// ---------------------------------------------------------------------------
// The app under test
// ---------------------------------------------------------------------------

/// A backend that runs nothing, remembers everything, and can be held open.
#[derive(Default)]
struct FakeBackend {
    ran: Mutex<Vec<String>>,
    /// Bumped the moment a command enters the backend, before any hold — which is what lets a test
    /// know a turn is genuinely in flight rather than merely posted.
    entered: AtomicUsize,
    hold: Mutex<Option<(String, Arc<tokio::sync::Notify>)>>,
    /// Delegated to for `runners.list` alone: the secret-exposure test is about the projection the
    /// app ships, and a fake projection would prove nothing.
    real: Mutex<Option<RuntimeBackend>>,
}

impl FakeBackend {
    fn ran(&self) -> Vec<String> {
        self.ran.lock().unwrap().clone()
    }

    fn calls(&self) -> usize {
        self.ran.lock().unwrap().len()
    }

    fn entered(&self) -> usize {
        self.entered.load(Ordering::SeqCst)
    }

    /// Makes `command_id` block inside the backend until [`release`](FakeBackend::release).
    fn hold(&self, command_id: &str) {
        *self.hold.lock().unwrap() = Some((
            command_id.to_string(),
            Arc::new(tokio::sync::Notify::new()),
        ));
    }

    fn release(&self) {
        if let Some((_, gate)) = self.hold.lock().unwrap().as_ref() {
            gate.notify_waiters();
        }
    }
}

impl CommandBackend for FakeBackend {
    fn run<'a>(
        &'a self,
        request: BackendRequest,
    ) -> BackendFuture<'a, Result<serde_json::Value, String>> {
        Box::pin(async move {
            let command_id = request.command.common().command_id.to_string();
            let type_name = request.command.type_name().to_string();
            self.entered.fetch_add(1, Ordering::SeqCst);

            let gate = self
                .hold
                .lock()
                .unwrap()
                .as_ref()
                .filter(|(held, _)| *held == command_id)
                .map(|(_, gate)| Arc::clone(gate));
            if let Some(gate) = gate {
                gate.notified().await;
            }

            if matches!(
                request.command,
                simple_issue_tracker_relay_lib::runtime::protocol::InnerCommand::RunnersList(_)
            ) {
                let real = self.real.lock().unwrap().take();
                if let Some(real) = real {
                    let answer = real.run(request).await;
                    *self.real.lock().unwrap() = Some(real);
                    self.ran.lock().unwrap().push(type_name);
                    return answer;
                }
            }
            self.ran.lock().unwrap().push(type_name);
            Ok(serde_json::json!({ "ran": command_id }))
        })
    }
}

/// A lease whose answer the test sets. Stands in for the heartbeat outcome of RLY-2-11.
#[derive(Default)]
struct ScriptedLease {
    active: AtomicBool,
}

impl ScriptedLease {
    fn active() -> ScriptedLease {
        ScriptedLease {
            active: AtomicBool::new(true),
        }
    }

    fn refuse(&self) {
        self.active.store(false, Ordering::SeqCst);
    }
}

impl LeaseGate for ScriptedLease {
    fn is_active(&self, _deployment_id: &str) -> bool {
        self.active.load(Ordering::SeqCst)
    }
}

/// Everything that survives a restart (the store, the approvals, the browser's identity key) and
/// the one listener currently serving it.
struct App {
    ctx: Arc<InMemoryRuntimeContext>,
    browsers: Arc<ApprovedBrowsers>,
    browser: TestBrowser,
    handle: LocalTransportHandle,
    host: Arc<InMemoryHost>,
    backend: Arc<FakeBackend>,
    lease: Arc<ScriptedLease>,
}

/// One open connection session, and the outbound counter the browser keeps for it.
struct Conn {
    session_id: String,
    keys: SessionKeys,
    seq: std::cell::Cell<u64>,
}

impl Conn {
    fn next_seq(&self) -> u64 {
        let seq = self.seq.get() + 1;
        self.seq.set(seq);
        seq
    }
}

/// Session count, and every table a refused request could have written to.
#[derive(Debug, PartialEq, Eq)]
struct Counts {
    sessions: usize,
    commands: i64,
    events: i64,
    permissions_decided: i64,
    executions: usize,
}

impl App {
    /// One deployment's window attached, one page key approved for it.
    async fn boot() -> App {
        App::build(&[DEPLOYMENT_A]).await
    }

    /// Both deployments' windows attached, the same page key approved for both — the arrangement an
    /// allow-list alone would let through, and the one D8's session binding has to stop.
    async fn boot_multi() -> App {
        App::build(&[DEPLOYMENT_A, DEPLOYMENT_B]).await
    }

    async fn build(deployments: &[&str]) -> App {
        let ctx = Arc::new(InMemoryRuntimeContext::new());
        ctx.register_deployment(DEPLOYMENT_A);
        ctx.register_deployment(DEPLOYMENT_B);

        let browser = TestBrowser::new();
        // One window per server: A's page in `main`, B's in `server-1`.
        let browsers = Arc::new(ApprovedBrowsers::new());
        let windows: Vec<_> = deployments
            .iter()
            .map(|deployment| {
                let (label, key, pairing, device) = if *deployment == DEPLOYMENT_A {
                    ("main", BROWSER_KEY_A, PAIRING_A, DEVICE_A)
                } else {
                    ("server-1", BROWSER_KEY_A, PAIRING_B, DEVICE_B)
                };
                (label, browser.approval(deployment, key, pairing, device))
            })
            .collect();
        common::approve_windows(&browsers, &windows);

        let (handle, host, backend, lease) = App::serve(&ctx, &browsers);
        App {
            ctx,
            browsers,
            browser,
            handle,
            host,
            backend,
            lease,
        }
    }

    /// Starts a listener over the given store and approvals. Called again by
    /// [`restart`](App::restart), which is what makes a crash observable.
    fn serve(
        ctx: &Arc<InMemoryRuntimeContext>,
        browsers: &Arc<ApprovedBrowsers>,
    ) -> (
        LocalTransportHandle,
        Arc<InMemoryHost>,
        Arc<FakeBackend>,
        Arc<ScriptedLease>,
    ) {
        let backend = Arc::new(FakeBackend {
            real: Mutex::new(Some(RuntimeBackend::new(
                ctx.clone() as Arc<dyn RuntimeContext>
            ))),
            ..FakeBackend::default()
        });
        let lease = Arc::new(ScriptedLease::active());
        // `RegistryScope` — what the app runs. A second, hand-built approval list would be testing
        // the test rather than the isolation.
        let scope = Arc::new(RegistryScope::new(
            ctx.clone() as Arc<dyn RuntimeContext>,
            Arc::clone(browsers),
        ));
        let core = Arc::new(
            CommandCore::new(
                ctx.clone() as Arc<dyn RuntimeContext>,
                scope as Arc<dyn ScopeCheck>,
                backend.clone() as Arc<dyn CommandBackend>,
            )
            .with_lease_gate(lease.clone() as Arc<dyn LeaseGate>),
        );

        let host: Arc<InMemoryHost> = Arc::new(InMemoryHost::new());
        let handle = simple_issue_tracker_relay_lib::transport::start(
            LocalTransportConfig {
                port: 0,
                bind_v6: false,
                long_poll_ms: LONG_POLL_MS,
                ..LocalTransportConfig::default()
            },
            Arc::clone(&host) as Arc<dyn TransportHost>,
            Arc::clone(browsers),
        )
        .expect("start the loopback transport");
        // An app with no identity key cannot sign the challenge transcript, so the handshake
        // answers 503 (결함 4). Re-installed on every `serve`, restarts included.
        common::install_device_identity(&handle);
        assert!(handle.attach_core(core));

        (handle, host, backend, lease)
    }

    /// A crash and a cold start: the listener goes away, the store is closed and reopened over the
    /// same directory, and a **new** command core — with a new, empty in-flight set — serves it.
    fn restart(&mut self) {
        self.ctx.reopen_storage();
        let (handle, host, backend, lease) = App::serve(&self.ctx, &self.browsers);
        self.handle = handle;
        self.host = host;
        self.backend = backend;
        self.lease = lease;
    }

    fn port(&self) -> u16 {
        self.handle.port()
    }

    async fn connect(&self) -> Conn {
        self.connect_to(DEPLOYMENT_A, BROWSER_KEY_A, PAIRING_A).await
    }

    async fn connect_to(&self, deployment: &str, key_id: &str, pairing: &str) -> Conn {
        let (session_id, keys) =
            open_session(self.port(), &self.browser, deployment, key_id, pairing).await;
        Conn {
            session_id,
            keys,
            seq: std::cell::Cell::new(0),
        }
    }

    async fn get(&self, conn: &Conn, path: &str) -> Reply {
        send(
            self.port(),
            "GET",
            path,
            &[
                ("Origin", DEPLOYMENT_A),
                ("X-Relay-Session", conn.session_id.as_str()),
            ],
            None,
        )
        .await
    }

    async fn post(&self, conn: &Conn, path: &str, body: &[u8]) -> Reply {
        send(
            self.port(),
            "POST",
            path,
            &json_headers(DEPLOYMENT_A, Some(conn.session_id.as_str())),
            Some(body),
        )
        .await
    }

    async fn post_frame(&self, conn: &Conn, path: &str, frame: &Frame) -> Reply {
        self.post(conn, path, &serde_json::to_vec(frame).expect("frame json"))
            .await
    }

    /// A signed, sealed `conversation.prompt` on this connection, taking the next outbound `seq`.
    fn prompt(&self, conn: &Conn, command_id: &str, conversation_id: &str) -> Frame {
        let seq = conn.next_seq();
        self.prompt_at(conn, command_id, conversation_id, seq, self.host.now_ms())
    }

    fn prompt_at(
        &self,
        conn: &Conn,
        command_id: &str,
        conversation_id: &str,
        seq: u64,
        now_ms: u64,
    ) -> Frame {
        let client_request_id = format!("req_{command_id}");
        let spec = FrameSpec::new(
            DEPLOYMENT_A,
            BROWSER_KEY_A,
            DEVICE_A,
            conversation_id,
            command_id,
            &client_request_id,
            seq,
            now_ms,
        );
        common::seal(
            &spec,
            &conn.keys,
            &self.browser.identity,
            &prompt_json(command_id, &client_request_id, conversation_id),
        )
    }

    /// Puts a conversation in the store the way `conversation.start` would.
    fn conversation(&self, deployment: &str, conversation_id: &str, org_id: &str, revision: u32) {
        turns::create(
            self.ctx.as_ref(),
            &ConversationRow {
                deployment_id: deployment.into(),
                conversation_id: conversation_id.into(),
                kind: "issue".into(),
                project_id: Some("proj_dev".into()),
                issue_id: Some("DEV-1284".into()),
                revision,
                generation: 1,
            },
        )
        .expect("create the conversation");
        conversations::save_start(
            self.ctx.as_ref(),
            deployment,
            conversation_id,
            &conversations::StartMeta {
                org_id: org_id.into(),
                workspace_id: "wks_1".into(),
                runner_id: "rnr_claude".into(),
                model: "sonnet".into(),
                mode: "default".into(),
                effort: None,
                title: Some("토큰 만료 재로그인".into()),
            },
        )
        .expect("save the start arguments");
    }

    fn log(&self) -> EventLog {
        EventLog::new(self.ctx.clone() as Arc<dyn RuntimeContext>)
    }

    fn permissions(&self) -> PermissionTable {
        PermissionTable::new(self.ctx.clone() as Arc<dyn RuntimeContext>)
    }

    fn scalar(&self, sql: &str) -> i64 {
        let storage = self.ctx.storage().expect("storage");
        storage
            .conn()
            .query_row(sql, [], |row| row.get(0))
            .expect("count")
    }

    fn counts(&self) -> Counts {
        Counts {
            sessions: self.handle.transport().sessions.session_count(),
            commands: self.scalar("SELECT COUNT(*) FROM commands"),
            events: self.scalar("SELECT COUNT(*) FROM events"),
            permissions_decided: self
                .scalar("SELECT COUNT(*) FROM permissions WHERE decision IS NOT NULL"),
            executions: self.backend.calls(),
        }
    }
}

fn prompt_json(
    command_id: &str,
    client_request_id: &str,
    conversation_id: &str,
) -> serde_json::Value {
    serde_json::json!({
        "type": "conversation.prompt",
        "commandId": command_id,
        "clientRequestId": client_request_id,
        "conversationId": conversation_id,
        "generation": 1,
        "issuedAtMs": 1,
        "expectedRevision": null,
        "text": "토큰 만료 시 재로그인 흐름을 정리해줘.",
    })
}

// ---------------------------------------------------------------------------
// 1. 위조 Origin
// ---------------------------------------------------------------------------

/// Every spelling of an origin that is not this deployment's, on every route — reading and
/// mutating, with and without a session.
#[tokio::test]
async fn a_forged_origin_is_refused_on_every_route_and_writes_nothing() {
    let app = App::boot().await;
    app.conversation(DEPLOYMENT_A, CONV_A, ORG_A, 1);
    let conn = app.connect().await;
    let before = app.counts();

    // Each of these is a real way a page ends up sending something that is not the serialized
    // origin the app paired with. The last is a homograph: `е` is Cyrillic U+0435.
    let forged: [Option<&str>; 10] = [
        None,
        Some(""),
        Some("null"),
        Some("*"),
        Some("http://issue.example-a.test"),
        Some("https://issue.example-a.test:8443"),
        Some("https://evil.issue.example-a.test"),
        Some("https://issue.example-a.test/"),
        Some("https://issue.exampl\u{0435}-a.test"),
        Some(DEPLOYMENT_B),
    ];

    let reads = [
        "/v1/capabilities".to_string(),
        "/v1/conversations".to_string(),
        format!("/v1/conversations/{CONV_A}"),
        format!("/v1/conversations/{CONV_A}/events?after=-1"),
    ];
    let writes = [
        "/v1/connections/challenge".to_string(),
        "/v1/connections/open".to_string(),
        "/v1/pairings/complete".to_string(),
        format!("/v1/conversations/{CONV_A}/commands"),
        format!("/v1/conversations/{CONV_A}/permissions/perm_aaaaaaaaaaaaaaaaaaaa/respond"),
    ];

    for origin in forged {
        for path in &reads {
            let mut headers = vec![("X-Relay-Session", conn.session_id.as_str())];
            if let Some(origin) = origin {
                headers.push(("Origin", origin));
            }
            let reply = send(app.port(), "GET", path, &headers, None).await;
            assert_eq!(reply.status, 403, "GET {path} from {origin:?}");
            assert!(reply.body.is_empty(), "GET {path} from {origin:?}");
            assert!(
                reply.header("access-control-allow-origin").is_none(),
                "a refused origin is never echoed: GET {path} from {origin:?}"
            );
        }

        for path in &writes {
            let mut headers = vec![
                ("Content-Type", "application/json"),
                ("X-Relay-Session", conn.session_id.as_str()),
            ];
            if let Some(origin) = origin {
                headers.push(("Origin", origin));
            }
            let reply = send(app.port(), "POST", path, &headers, Some(b"{}")).await;
            assert_eq!(reply.status, 403, "POST {path} from {origin:?}");
            assert!(reply.body.is_empty(), "POST {path} from {origin:?}");
            assert!(
                reply.header("access-control-allow-origin").is_none(),
                "POST {path} from {origin:?}"
            );
        }
    }

    assert_eq!(app.counts(), before, "not one refusal changed anything");
    // The session the forged requests borrowed still works from its own origin, so the 403s were
    // the origin rule and not a session that had gone bad.
    assert_eq!(app.get(&conn, "/v1/capabilities").await.status, 200);
}

/// D8 — both servers are paired, so an allow-list alone would let B's page through. The session
/// binding is what stops it.
#[tokio::test]
async fn a_session_of_one_deployment_is_refused_from_the_other_deployments_origin() {
    let app = App::boot_multi().await;
    app.conversation(DEPLOYMENT_A, CONV_A, ORG_A, 1);
    let conn = app.connect().await;
    let before = app.counts();

    for path in [
        "/v1/capabilities".to_string(),
        "/v1/conversations".to_string(),
        format!("/v1/conversations/{CONV_A}"),
    ] {
        let reply = send(
            app.port(),
            "GET",
            &path,
            &[
                ("Origin", DEPLOYMENT_B),
                ("X-Relay-Session", conn.session_id.as_str()),
            ],
            None,
        )
        .await;
        assert_eq!(reply.status, 403, "{path}");
        assert!(reply.body.is_empty());
        assert!(reply.header("access-control-allow-origin").is_none());
    }

    // A frame sealed by this session but claiming the other server is refused at §5 step 2, before
    // its signature is even checked.
    let frame = {
        let seq = conn.next_seq();
        let spec = FrameSpec {
            deployment_id: DEPLOYMENT_B,
            ..FrameSpec::new(
                DEPLOYMENT_A,
                BROWSER_KEY_A,
                DEVICE_A,
                CONV_A,
                "cmd_crossdeployment___",
                REQ,
                seq,
                app.host.now_ms(),
            )
        };
        common::seal(
            &spec,
            &conn.keys,
            &app.browser.identity,
            &prompt_json("cmd_crossdeployment___", REQ, CONV_A),
        )
    };
    let reply = app
        .post_frame(&conn, &format!("/v1/conversations/{CONV_A}/commands"), &frame)
        .await;
    assert_eq!(reply.status, 403);
    assert_eq!(app.counts(), before);
}

// ---------------------------------------------------------------------------
// 2. 위조 Host
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_forged_host_is_refused_including_an_absolute_form_target() {
    let app = App::boot().await;
    let port = app.port();
    let conn = app.connect().await;
    let before = app.counts();

    // The three spellings the app bound answer, so the refusals below are the header and not the
    // route.
    for host in [
        format!("127.0.0.1:{port}"),
        format!("localhost:{port}"),
        format!("[::1]:{port}"),
    ] {
        let reply = send(
            port,
            "GET",
            "/v1/health",
            &[("Host", host.as_str()), ("Origin", DEPLOYMENT_A)],
            None,
        )
        .await;
        assert_eq!(reply.status, 200, "Host: {host}");
    }

    // A name that resolves to this machine but that the app never bound — the DNS-rebinding shape
    // — and the port confusions next to it.
    for host in [
        "attacker.test".to_string(),
        format!("attacker.test:{port}"),
        "127.0.0.1".to_string(),
        format!("127.0.0.1:{}", port.wrapping_add(1)),
        format!("[::1]:{}", port.wrapping_add(1)),
        format!("0.0.0.0:{port}"),
        "localhost".to_string(),
    ] {
        for (method, path) in [
            ("GET", "/v1/capabilities"),
            ("POST", "/v1/connections/challenge"),
        ] {
            let reply = send(
                port,
                method,
                path,
                &[
                    ("Host", host.as_str()),
                    ("Origin", DEPLOYMENT_A),
                    ("Content-Type", "application/json"),
                    ("X-Relay-Session", conn.session_id.as_str()),
                ],
                Some(b"{}"),
            )
            .await;
            assert_eq!(reply.status, 403, "{method} {path} with Host: {host}");
            assert!(reply.body.is_empty());
            assert!(reply.header("access-control-allow-origin").is_none());
        }
    }

    // Absolute-form (RFC 9112 §3.2.2): the authority in the request target is what names the
    // server, and a `Host` header sent beside it must be ignored. A proxy-style target addressed
    // to somebody else is not a request to this app.
    for target in [
        "http://attacker.test/v1/health",
        "https://attacker.test/v1/capabilities",
        &format!("http://attacker.test:{port}/v1/health"),
    ] {
        let reply = send(
            port,
            "GET",
            target,
            &[
                ("Host", &format!("127.0.0.1:{port}")),
                ("Origin", DEPLOYMENT_A),
                ("X-Relay-Session", conn.session_id.as_str()),
            ],
            None,
        )
        .await;
        assert_eq!(reply.status, 403, "absolute-form {target}");
        assert!(reply.body.is_empty(), "absolute-form {target}");
    }

    assert_eq!(app.counts(), before);
}

// ---------------------------------------------------------------------------
// 3. 위조 기기 키
// ---------------------------------------------------------------------------

/// A key approved under one server used against the other. Both servers are registered, so this is
/// the approval table answering rather than the origin allow-list.
#[tokio::test]
async fn a_browser_key_approved_for_another_deployment_opens_no_session_here() {
    let app = App::boot_multi().await;
    // A second page, in another window, approved only on B. Its key id is therefore a real id —
    // on the wrong server.
    let other = TestBrowser::new();
    common::approve_windows(
        &app.browsers,
        &[("server-2", other.approval(DEPLOYMENT_B, BROWSER_KEY_B, PAIRING_B, DEVICE_B))],
    );
    let before = app.counts();

    let reply = send(
        app.port(),
        "POST",
        "/v1/connections/challenge",
        &json_headers(DEPLOYMENT_A, None),
        Some(&common::challenge_body(
            DEPLOYMENT_A,
            BROWSER_KEY_B,
            &other.agree_jwk(),
        )),
    )
    .await;
    assert_eq!(reply.status, 403, "B's key is not approved on A");
    assert!(reply.body.is_empty());

    // And the mirror image: A's approved key, named for server B in the body, from B's page.
    let reply = send(
        app.port(),
        "POST",
        "/v1/connections/challenge",
        &json_headers(DEPLOYMENT_B, None),
        Some(&common::challenge_body(
            DEPLOYMENT_A,
            BROWSER_KEY_A,
            &app.browser.agree_jwk(),
        )),
    )
    .await;
    assert_eq!(reply.status, 403, "the body names a server the origin is not");

    assert_eq!(app.counts(), before);
    assert_eq!(app.handle.transport().sessions.session_count(), 0);
}

/// A JWK whose coordinates are not a point on P-256. Refused before any key agreement — an
/// attacker-chosen "point" is how a shared secret gets forced to a value the other side picked.
#[tokio::test]
async fn an_off_curve_agreement_key_opens_no_session() {
    let app = App::boot().await;
    let before = app.counts();

    let off_curve = PublicJwk {
        kty: "EC".into(),
        crv: "P-256".into(),
        x: URL_SAFE_NO_PAD.encode([1u8; 32]),
        y: URL_SAFE_NO_PAD.encode([2u8; 32]),
    };
    let reply = send(
        app.port(),
        "POST",
        "/v1/connections/challenge",
        &json_headers(DEPLOYMENT_A, None),
        Some(&common::challenge_body(
            DEPLOYMENT_A,
            BROWSER_KEY_A,
            &off_curve,
        )),
    )
    .await;
    assert_eq!(reply.status, 403, "an off-curve point is not a key");
    assert!(reply.body.is_empty());

    // The identity element, the other point a curve implementation has to refuse.
    let identity = PublicJwk {
        kty: "EC".into(),
        crv: "P-256".into(),
        x: URL_SAFE_NO_PAD.encode([0u8; 32]),
        y: URL_SAFE_NO_PAD.encode([0u8; 32]),
    };
    let reply = send(
        app.port(),
        "POST",
        "/v1/connections/challenge",
        &json_headers(DEPLOYMENT_A, None),
        Some(&common::challenge_body(
            DEPLOYMENT_A,
            BROWSER_KEY_A,
            &identity,
        )),
    )
    .await;
    assert_eq!(reply.status, 403);

    assert_eq!(app.counts(), before);
    assert_eq!(app.handle.transport().sessions.session_count(), 0);
}

/// The transcript is correct in every byte; only the key that signed it is not the approved one.
#[tokio::test]
async fn a_signature_from_an_unapproved_key_over_a_valid_transcript_opens_no_session() {
    let app = App::boot().await;
    let before = app.counts();

    let challenge = send(
        app.port(),
        "POST",
        "/v1/connections/challenge",
        &json_headers(DEPLOYMENT_A, None),
        Some(&common::challenge_body(
            DEPLOYMENT_A,
            BROWSER_KEY_A,
            &app.browser.agree_jwk(),
        )),
    )
    .await;
    assert_eq!(challenge.status, 200);
    let challenge = challenge.json();

    let nonce = URL_SAFE_NO_PAD
        .decode(challenge["serverNonce"].as_str().unwrap())
        .unwrap();
    let device_jwk: PublicJwk =
        serde_json::from_value(challenge["deviceAgreePublicJwk"].clone()).unwrap();
    let device_agree =
        simple_issue_tracker_relay_lib::crypto::keys::jwk_to_public(&device_jwk).unwrap();
    let payload = simple_issue_tracker_relay_lib::transport::session::connect_payload(
        simple_issue_tracker_relay_lib::transport::session::ConnectRole::Browser,
        DEPLOYMENT_A,
        challenge["challengeId"].as_str().unwrap(),
        BROWSER_KEY_A,
        &nonce,
        &app.browser.agree.public_key(),
        &device_agree,
        0,
    )
    .unwrap();

    let impostor = SigningKey::from(&SecretKey::random(&mut OsRng));
    let signature: Signature = ecdsa::signature::Signer::sign(&impostor, &payload);
    let reply = send(
        app.port(),
        "POST",
        "/v1/connections/open",
        &json_headers(DEPLOYMENT_A, None),
        Some(
            serde_json::to_vec(&serde_json::json!({
                "challengeId": challenge["challengeId"],
                "browserSignature": URL_SAFE_NO_PAD.encode(signature.to_bytes()),
            }))
            .unwrap()
            .as_slice(),
        ),
    )
    .await;
    assert_eq!(reply.status, 403);
    assert!(reply.body.is_empty());
    assert_eq!(app.handle.transport().sessions.session_count(), 0);
    assert_eq!(app.counts(), before);

    // A frame signed by that same impostor, on a session the real browser opened, is refused too —
    // the session key is not what authenticates a command (§2.2).
    let conn = app.connect().await;
    let command_id = "cmd_impostorsignature_";
    let seq = conn.next_seq();
    let spec = FrameSpec::new(
        DEPLOYMENT_A,
        BROWSER_KEY_A,
        DEVICE_A,
        CONV_A,
        command_id,
        REQ,
        seq,
        app.host.now_ms(),
    );
    let frame = common::seal(
        &spec,
        &conn.keys,
        &impostor,
        &prompt_json(command_id, REQ, CONV_A),
    );
    let reply = app
        .post_frame(&conn, &format!("/v1/conversations/{CONV_A}/commands"), &frame)
        .await;
    assert_eq!(reply.status, 403, "a command signed by an unapproved key");
    assert_eq!(app.backend.calls(), 0);
    assert_eq!(app.scalar("SELECT COUNT(*) FROM commands"), 0);
}

// ---------------------------------------------------------------------------
// 4. 재전송
// ---------------------------------------------------------------------------

#[tokio::test]
async fn an_identical_frame_sent_twice_is_refused_and_never_executed_twice() {
    let app = App::boot().await;
    app.conversation(DEPLOYMENT_A, CONV_A, ORG_A, 1);
    let conn = app.connect().await;

    let frame = app.prompt(&conn, "cmd_replayidentical___", CONV_A);
    let path = format!("/v1/conversations/{CONV_A}/commands");

    let first = app.post_frame(&conn, &path, &frame).await;
    let event = open_sealed(&conn.keys, &first);
    assert_eq!(event["type"], "command.completed", "{event}");
    assert_eq!(app.backend.calls(), 1);
    let after_first = app.counts();

    // The same bytes again. The outer `seq` does not move forward, which is a transport replay and
    // never reaches the command at all.
    let second = app.post_frame(&conn, &path, &frame).await;
    assert_eq!(second.status, 403);
    assert!(second.body.is_empty());
    assert_eq!(app.counts(), after_first, "the replay changed nothing");
    assert_eq!(app.backend.calls(), 1);
    assert_eq!(
        app.scalar("SELECT COUNT(*) FROM commands WHERE command_id = 'cmd_replayidentical___'"),
        1
    );
}

/// §3.4's resend: a browser that lost its connection re-opens one and sends the **same**
/// `commandId` under a fresh envelope. It gets the recorded result, and nothing runs again.
#[tokio::test]
async fn the_same_command_resealed_on_a_new_session_replays_the_record_and_runs_once() {
    let app = App::boot().await;
    app.conversation(DEPLOYMENT_A, CONV_A, ORG_A, 1);
    let path = format!("/v1/conversations/{CONV_A}/commands");
    let command_id = "cmd_resendaftersession";

    let first = app.connect().await;
    let frame = app.prompt(&first, command_id, CONV_A);
    let original = open_sealed(&first.keys, &app.post_frame(&first, &path, &frame).await);
    assert_eq!(original["type"], "command.completed", "{original}");
    assert_eq!(app.backend.calls(), 1);

    // A new handshake: new session id, new session keys, and the outbound counter starts over at 1.
    let second = app.connect().await;
    assert_ne!(second.session_id, first.session_id);
    let resent = app.prompt(&second, command_id, CONV_A);
    assert_eq!(resent.envelope.seq, 1, "the new session counts from the start");

    let replay = open_sealed(&second.keys, &app.post_frame(&second, &path, &resent).await);
    assert_eq!(
        replay, original,
        "§3.4 — 기록된 결과를 그대로 돌려준다, including its generation and seq"
    );
    assert_eq!(app.backend.calls(), 1, "the CLI was still told once");
    assert_eq!(
        app.scalar(&format!(
            "SELECT COUNT(*) FROM commands WHERE command_id = '{command_id}'"
        )),
        1,
        "one dedupe row, not two"
    );
}

#[tokio::test]
async fn an_events_poll_replayed_with_an_old_cursor_answers_identically_and_changes_nothing() {
    let app = App::boot().await;
    app.conversation(DEPLOYMENT_A, CONV_A, ORG_A, 1);
    let conn = app.connect().await;

    let log = app.log();
    for text in ["첫 줄", "둘째 줄", "셋째 줄"] {
        log.record(DEPLOYMENT_A, CONV_A, delta(text))
            .expect("record");
    }
    let before = app.counts();

    let path = format!("/v1/conversations/{CONV_A}/events?after=-1");
    let first = open_sealed(&conn.keys, &app.get(&conn, &path).await);
    let second = open_sealed(&conn.keys, &app.get(&conn, &path).await);
    let third = open_sealed(&conn.keys, &app.get(&conn, &path).await);

    assert_eq!(first["events"].as_array().unwrap().len(), 3);
    assert_eq!(first, second, "a read is idempotent");
    assert_eq!(second, third);
    assert_eq!(app.counts(), before, "reading recorded nothing");
}

// ---------------------------------------------------------------------------
// 5. 만료
// ---------------------------------------------------------------------------

#[tokio::test]
async fn an_expired_session_id_is_refused_on_reads_and_on_commands() {
    let app = App::boot().await;
    app.conversation(DEPLOYMENT_A, CONV_A, ORG_A, 1);
    let conn = app.connect().await;
    let frame = app.prompt(&conn, "cmd_afterexpiry_______", CONV_A);
    let before = app.counts();

    app.host.advance_ms(DEFAULT_IDLE_TIMEOUT_MS);

    let reply = app.get(&conn, "/v1/capabilities").await;
    assert_eq!(reply.status, 401);
    assert!(reply.body.is_empty());
    assert_eq!(
        app.handle.transport().sessions.session_count(),
        0,
        "the expired session was dropped, not merely refused"
    );

    let reply = app
        .post_frame(&conn, &format!("/v1/conversations/{CONV_A}/commands"), &frame)
        .await;
    assert_eq!(reply.status, 401);
    assert_eq!(
        app.counts(),
        Counts {
            sessions: 0,
            ..before
        }
    );
    assert_eq!(app.backend.calls(), 0);
}

#[tokio::test]
async fn a_frame_whose_expiry_has_passed_is_refused_and_reserves_nothing() {
    let app = App::boot().await;
    app.conversation(DEPLOYMENT_A, CONV_A, ORG_A, 1);
    let conn = app.connect().await;
    let before = app.counts();

    let frame = app.prompt(&conn, "cmd_expiredframe______", CONV_A);
    // Past `expiresAtMs` and the 2 second leeway, and well inside the session's idle window — so
    // what refuses this is the frame's own expiry, not the session's.
    app.host.advance_ms(60_000);

    let reply = app
        .post_frame(&conn, &format!("/v1/conversations/{CONV_A}/commands"), &frame)
        .await;
    assert_eq!(reply.status, 403);
    assert!(reply.body.is_empty());
    assert_eq!(app.counts(), before, "§5 step 4 runs before step 5");
    assert_eq!(
        app.scalar("SELECT COUNT(*) FROM commands"),
        0,
        "an expired frame never reaches the dedupe store"
    );
}

#[tokio::test]
async fn a_permission_answered_a_day_later_is_still_decided() {
    let app = App::boot().await;
    app.conversation(DEPLOYMENT_A, CONV_A, ORG_A, 1);
    let conn = app.connect().await;
    let (permission_id, request_hash) = raise(&app);

    // IST-22: prompts wait until answered. A day later the answer still reaches the agent.
    app.ctx.advance_ms(24 * 60 * 60 * 1000);

    let command_id = "cmd_lateanswer________";
    let seq = conn.next_seq();
    let spec = FrameSpec::new(
        DEPLOYMENT_A,
        BROWSER_KEY_A,
        DEVICE_A,
        CONV_A,
        command_id,
        REQ,
        seq,
        app.host.now_ms(),
    );
    let inner = serde_json::json!({
        "type": "permission.respond",
        "commandId": command_id,
        "clientRequestId": REQ,
        "conversationId": CONV_A,
        "generation": 1,
        "issuedAtMs": 1,
        "expectedRevision": null,
        "permissionId": permission_id,
        "turnId": "turn_1",
        "requestHash": request_hash,
        "decision": "allow",
        "optionId": "allow",
    });
    let frame = common::seal(&spec, &conn.keys, &app.browser.identity, &inner);

    let reply = app
        .post_frame(
            &conn,
            &format!("/v1/conversations/{CONV_A}/permissions/{permission_id}/respond"),
            &frame,
        )
        .await;
    let event = open_sealed(&conn.keys, &reply);
    assert_eq!(event["type"], "command.completed", "{event}");
    assert_eq!(app.backend.calls(), 1, "the answer reached the agent");
    assert_eq!(
        app.scalar("SELECT COUNT(*) FROM permissions WHERE decision IS NOT NULL"),
        1,
        "the late answer decided the prompt"
    );
}

/// The heartbeat stopped being answered. Design §8: new work is refused, running work keeps its
/// lease.
#[tokio::test]
async fn a_refused_lease_stops_a_new_turn_and_leaves_the_running_one_alone() {
    let app = App::boot().await;
    app.conversation(DEPLOYMENT_A, CONV_A, ORG_A, 1);
    app.conversation(DEPLOYMENT_A, CONV_B, ORG_A, 1);
    let conn = app.connect().await;

    // A turn that is genuinely in flight: it is inside the backend and will not come out until the
    // test lets it.
    app.backend.hold("cmd_inflightturn______");
    let running = app.prompt(&conn, "cmd_inflightturn______", CONV_A);
    let port = app.port();
    let session_id = conn.session_id.clone();
    let body = serde_json::to_vec(&running).expect("frame json");
    let inflight = tokio::spawn(async move {
        send(
            port,
            "POST",
            &format!("/v1/conversations/{CONV_A}/commands"),
            &json_headers(DEPLOYMENT_A, Some(&session_id)),
            Some(&body),
        )
        .await
    });
    wait_until(|| app.backend.entered() == 1, "the turn reached the backend").await;

    // The lease dies while it runs.
    app.lease.refuse();

    let refused = app.prompt(&conn, "cmd_newturnnolease____", CONV_B);
    let event = open_sealed(
        &conn.keys,
        &app.post_frame(&conn, &format!("/v1/conversations/{CONV_B}/commands"), &refused)
            .await,
    );
    assert_eq!(event["type"], "command.rejected", "{event}");
    assert_eq!(event["code"], reject::LEASE_INACTIVE);
    assert_eq!(
        event["retryable"], true,
        "the browser may try again once the lease comes back"
    );
    assert_eq!(
        app.backend.entered(),
        1,
        "the refused turn never reached the runtime"
    );

    // A read still works — the way out of a dead lease is to look and to stop.
    assert_eq!(app.get(&conn, "/v1/conversations").await.status, 200);

    // And the turn that was already running finishes normally: it was not interrupted.
    app.backend.release();
    let reply = tokio::time::timeout(std::time::Duration::from_secs(10), inflight)
        .await
        .expect("the in-flight turn answered")
        .expect("the request task");
    let event = open_sealed(&conn.keys, &reply);
    assert_eq!(
        event["type"], "command.completed",
        "the running turn was left alone: {event}"
    );
    assert_eq!(app.backend.ran(), vec!["conversation.prompt".to_string()]);
}

// ---------------------------------------------------------------------------
// 6. 다른 계정·조직·비공개 프로젝트 격리
// ---------------------------------------------------------------------------

/// The other server's conversation is not listed, not readable, and not addressable — on a session
/// that is otherwise fully authorised (D8).
#[tokio::test]
async fn another_deployments_conversation_is_invisible_and_out_of_scope() {
    let app = App::boot_multi().await;
    app.conversation(DEPLOYMENT_A, CONV_A, ORG_A, 1);
    app.conversation(DEPLOYMENT_B, CONV_B, ORG_B, 1);
    let conn = app.connect().await;

    // Not listed.
    let list = open_sealed(&conn.keys, &app.get(&conn, "/v1/conversations").await);
    let conversations = list["conversations"].as_array().expect("a list");
    assert_eq!(conversations.len(), 1, "{list}");
    assert_eq!(conversations[0]["conversationId"], CONV_A);
    assert!(
        !serde_json::to_string(&list).unwrap().contains(ORG_B),
        "the other server's org id does not appear either"
    );

    // Not readable — a 404, indistinguishable from an id that never existed.
    for path in [
        format!("/v1/conversations/{CONV_B}"),
        format!("/v1/conversations/{CONV_B}/events?after=-1"),
    ] {
        let reply = app.get(&conn, &path).await;
        assert_eq!(reply.status, 404, "{path}");
        assert!(reply.body.is_empty(), "{path}");
    }

    let before = app.counts();

    // And a command addressed to it is a recorded `scope` refusal rather than an execution.
    let frame = app.prompt(&conn, "cmd_crossorgscope_____", CONV_B);
    let event = open_sealed(
        &conn.keys,
        &app.post_frame(&conn, &format!("/v1/conversations/{CONV_B}/commands"), &frame)
            .await,
    );
    assert_eq!(event["type"], "command.rejected", "{event}");
    assert_eq!(event["code"], reject::SCOPE);
    assert_eq!(app.backend.calls(), before.executions, "nothing ran");
    assert_eq!(
        app.scalar(&format!(
            "SELECT COUNT(*) FROM events WHERE conversation_id = '{CONV_B}'"
        )),
        0,
        "the refusal was not written into the other server's transcript"
    );
}

/// IST-75: a second account on the same server lives beside the first — its own registration, its
/// own device, its own org — rather than replacing it. A browser profile acts as one account at a
/// time, so re-pairing the same browser key as the second account moves that approval to it, and its
/// sessions then carry the second account's device id. Cross-org separation inside one server is
/// still the server's to enforce (and the lease's, RLY-2-11); what this pins is that the app never
/// mixes the two accounts' registrations or orgs.
#[tokio::test]
async fn two_accounts_on_one_deployment_keep_their_own_registrations_and_orgs() {
    use simple_issue_tracker_relay_lib::auth::enrollment::{self, Enrollment};

    let app = App::boot().await;
    let storage = app.ctx.storage().expect("storage");

    let record = |account: &str, org: &str, device: &str| Enrollment {
        deployment_id: DEPLOYMENT_A.to_string(),
        device_id: device.to_string(),
        account_user_id: account.to_string(),
        org_ids: vec![org.to_string()],
        browser_key_id: BROWSER_KEY_A.to_string(),
        browser_public_jwk: app.browser.identity_jwk(),
        pairing_id: PAIRING_A.to_string(),
        at: "2026-09-12T00:00:00.000Z".to_string(),
    };
    enrollment::record(storage.conn(), &record("u_alice", ORG_A, DEVICE_A)).expect("first account");
    enrollment::record(storage.conn(), &record("u_bob", ORG_B, "dev_bob")).expect("second account");

    let rows: Vec<(String, String, String)> = storage
        .conn()
        .prepare(
            "SELECT account_user_id, org_ids_json, device_id FROM enrollments
              WHERE deployment_id = ?1 ORDER BY account_user_id",
        )
        .expect("prepare")
        .query_map(rusqlite::params![DEPLOYMENT_A], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("rows");
    assert_eq!(rows.len(), 2, "one row per (server, account)");
    assert_eq!(rows[0].0, "u_alice");
    assert!(rows[0].1.contains(ORG_A) && !rows[0].1.contains(ORG_B));
    assert_eq!(rows[0].2, DEVICE_A);
    assert_eq!(rows[1].0, "u_bob");
    assert!(rows[1].1.contains(ORG_B) && !rows[1].1.contains(ORG_A));
    assert_eq!(rows[1].2, "dev_bob");

    // The one browser profile now acts as the account it last paired as.
    let approvals: Vec<_> = enrollment::load_approved_browsers(storage.conn())
        .expect("approvals")
        .into_iter()
        .filter(|b| b.deployment_id == DEPLOYMENT_A)
        .collect();
    assert_eq!(approvals.len(), 1);
    assert_eq!(approvals[0].account_user_id, "u_bob");
    assert_eq!(approvals[0].device_id, "dev_bob");
}

// ---------------------------------------------------------------------------
// 7. 앱 재시작 후 재전송
// ---------------------------------------------------------------------------

/// Design §8 — a command accepted before the app died has an unknown outcome. The resend is
/// refused with `unverified_after_restart`, permanently, and nothing is re-run.
#[tokio::test]
async fn a_command_accepted_before_a_crash_is_unverified_after_the_restart() {
    let mut app = App::boot().await;
    app.conversation(DEPLOYMENT_A, CONV_A, ORG_A, 1);
    let path = format!("/v1/conversations/{CONV_A}/commands");

    // One command that finished before the crash, so the two answers can be told apart.
    let conn = app.connect().await;
    let done = app.prompt(&conn, "cmd_finishedbefore____", CONV_A);
    let recorded = open_sealed(&conn.keys, &app.post_frame(&conn, &path, &done).await);
    assert_eq!(recorded["type"], "command.completed");

    // And one that was accepted — the row is written before execution — and never recorded a
    // result, which is exactly the state a crash mid-execution leaves behind.
    let crashed = "cmd_crashedmidrun_____";
    let dedupe = Dedupe::new(app.ctx.clone() as Arc<dyn RuntimeContext>);
    let Begin::Fresh(token) = dedupe
        .begin(DEPLOYMENT_A, crashed, CONV_A, REQ)
        .expect("reserve the pair")
    else {
        panic!("the first delivery is fresh");
    };
    // Forgotten rather than released: a process that crashes here never gets to record a result,
    // and the token dying with it is the whole point.
    std::mem::forget(token);
    drop(dedupe);

    app.restart();
    assert_eq!(app.backend.calls(), 0, "a fresh process has run nothing");

    let conn = app.connect().await;
    let resent = app.prompt(&conn, crashed, CONV_A);
    let event = open_sealed(&conn.keys, &app.post_frame(&conn, &path, &resent).await);
    assert_eq!(event["type"], "command.rejected", "{event}");
    assert_eq!(event["code"], reject::UNVERIFIED_AFTER_RESTART);
    assert_eq!(event["retryable"], false, "the browser must not retry by itself");
    assert_eq!(app.backend.calls(), 0, "no second execution");

    // The answer is stable: a third delivery says the same thing rather than deciding to try.
    let again = app.prompt(&conn, crashed, CONV_A);
    let event = open_sealed(&conn.keys, &app.post_frame(&conn, &path, &again).await);
    assert_eq!(event["code"], reject::UNVERIFIED_AFTER_RESTART);
    assert_eq!(app.backend.calls(), 0);

    // The command that *did* finish still replays its recorded result across the restart.
    let replayed = app.prompt(&conn, "cmd_finishedbefore____", CONV_A);
    let event = open_sealed(&conn.keys, &app.post_frame(&conn, &path, &replayed).await);
    assert_eq!(event, recorded, "§7.3 — 처리한 명령 ID는 재시작 후에도 유지한다");
    assert_eq!(app.backend.calls(), 0);
}

// ---------------------------------------------------------------------------
// 7b. RLY-4-1 결함 1·2 — 수신 방향 고정과 "확인 후 확정"
// ---------------------------------------------------------------------------

/// 결함 1. The browser holds both direction keys. Sealing a command under `k_d2b` — the key this
/// app uses for its *own* answers — and labelling it `device-to-browser` used to open, and the
/// nonce it carried (`1 ‖ seq`) is one the app's independent outbound counter hands out as well:
/// one key, one nonce, two plaintexts. The receiver pins its own role instead.
#[tokio::test]
async fn a_frame_labelled_device_to_browser_is_refused_and_leaves_no_command_row() {
    let app = App::boot().await;
    app.conversation(DEPLOYMENT_A, CONV_A, ORG_A, 1);
    let conn = app.connect().await;
    let before = app.counts();

    let command_id = "cmd_reverseddirection_";
    let seq = conn.next_seq();
    let now_ms = app.host.now_ms();
    let expires_at_ms = now_ms + 30_000;
    let header = EnvelopeHeader {
        protocol_version: PROTOCOL_VERSION,
        deployment_id: DEPLOYMENT_A.into(),
        key_generation: 0,
        sender_id: BROWSER_KEY_A.into(),
        target_id: DEVICE_A.into(),
        conversation_id: CONV_A.into(),
        seq,
        expires_at_ms,
        direction: Direction::DeviceToBrowser,
    };
    let binding = CommandBinding {
        deployment_id: DEPLOYMENT_A.into(),
        command_id: command_id.into(),
        client_request_id: REQ.into(),
        conversation_id: CONV_A.into(),
        target_device_id: DEVICE_A.into(),
        generation: 1,
        seq,
        expires_at_ms,
    };
    // Signed by the approved identity key and sealed under the app's own sending key: every check
    // but the direction passes.
    let frame = seal_command(
        &header,
        &binding,
        &conn.keys.device_to_browser,
        &app.browser.identity,
        &serde_json::to_vec(&prompt_json(command_id, REQ, CONV_A)).expect("inner"),
    )
    .expect("seal");

    let reply = app
        .post_frame(&conn, &format!("/v1/conversations/{CONV_A}/commands"), &frame)
        .await;
    assert_eq!(reply.status, 403, "body: {}", reply.body);
    assert!(reply.body.is_empty());
    assert_eq!(
        app.counts(),
        before,
        "no `commands` row, no event, nothing executed"
    );
}

/// 결함 2. A frame that never passed the signature check must not move session state. One forged
/// `seq = u64::MAX` used to park the inbound counter at the top of the range, and every later
/// frame — all of them `<= previous` — was refused for the rest of the session's life.
#[tokio::test]
async fn a_forged_max_seq_frame_does_not_shut_the_session_down() {
    let app = App::boot().await;
    app.conversation(DEPLOYMENT_A, CONV_A, ORG_A, 1);
    let conn = app.connect().await;
    let before = app.counts();
    let path = format!("/v1/conversations/{CONV_A}/commands");

    let command_id = "cmd_maxseqforgery____";
    let mut forged = app.prompt_at(&conn, command_id, CONV_A, u64::MAX, app.host.now_ms());
    forged.envelope.signature = Some(URL_SAFE_NO_PAD.encode([0u8; 64]));

    let reply = app.post_frame(&conn, &path, &forged).await;
    assert_eq!(reply.status, 403, "an unsigned frame is not a frame");
    assert_eq!(app.counts(), before, "and it reserved nothing");

    // The session is still usable: the counter stayed where the last *verified* frame left it.
    let good = app.prompt(&conn, "cmd_aftertheforgery___", CONV_A);
    let reply = app.post_frame(&conn, &path, &good).await;
    assert_eq!(reply.status, 200, "body: {}", reply.body);
    let event = open_sealed(&conn.keys, &reply);
    assert_eq!(event["type"], "command.completed", "{event}");
}

// ---------------------------------------------------------------------------
// 8. 평문 대체 차단
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_plaintext_body_is_never_accepted_in_place_of_a_frame() {
    let app = App::boot().await;
    app.conversation(DEPLOYMENT_A, CONV_A, ORG_A, 1);
    let conn = app.connect().await;
    let before = app.counts();
    let path = format!("/v1/conversations/{CONV_A}/commands");

    // The inner command, in the clear. Valid JSON, valid schema, no envelope.
    let plaintext = serde_json::to_vec(&prompt_json("cmd_plaintext_________", REQ, CONV_A))
        .expect("inner json");
    let reply = app.post(&conn, &path, &plaintext).await;
    assert_eq!(reply.status, 400, "an inner command is not a frame");
    assert!(reply.body.is_empty());

    // The same bytes as `text/plain`, which is what a form post or a beacon would send.
    let reply = send(
        app.port(),
        "POST",
        &path,
        &[
            ("Origin", DEPLOYMENT_A),
            ("Content-Type", "text/plain"),
            ("X-Relay-Session", conn.session_id.as_str()),
        ],
        Some(&plaintext),
    )
    .await;
    assert_eq!(reply.status, 415, "one media type, and it is not this one");

    // An envelope with no ciphertext at all — the shape a "just send it unencrypted" client would
    // reach for.
    let bare = serde_json::json!({
        "binding": {
            "commandId": "cmd_plaintext_________",
            "clientRequestId": REQ,
            "targetDeviceId": DEVICE_A,
            "generation": 1,
        },
        "envelope": {
            "protocolVersion": PROTOCOL_VERSION,
            "deploymentId": DEPLOYMENT_A,
            "keyGeneration": 0,
            "senderId": BROWSER_KEY_A,
            "targetId": DEVICE_A,
            "conversationId": CONV_A,
            "seq": 1,
            "expiresAtMs": app.host.now_ms() + 30_000,
            "direction": "browser-to-device",
            "ciphertext": "",
            "plaintext": prompt_json("cmd_plaintext_________", REQ, CONV_A),
        },
    });
    let reply = app
        .post(&conn, &path, &serde_json::to_vec(&bare).unwrap())
        .await;
    assert_eq!(
        reply.status, 400,
        "`deny_unknown_fields` refuses an envelope carrying a plaintext field"
    );

    assert_eq!(app.counts(), before);
    assert_eq!(app.backend.calls(), 0);
}

#[tokio::test]
async fn a_frame_of_another_protocol_version_is_refused_before_its_signature_is_checked() {
    let app = App::boot().await;
    app.conversation(DEPLOYMENT_A, CONV_A, ORG_A, 1);
    let conn = app.connect().await;
    let before = app.counts();
    let path = format!("/v1/conversations/{CONV_A}/commands");

    for version in [0u8, 2u8] {
        let command_id = "cmd_wrongversion______";
        let seq = conn.next_seq();
        let spec = FrameSpec {
            protocol_version: version,
            ..FrameSpec::new(
                DEPLOYMENT_A,
                BROWSER_KEY_A,
                DEVICE_A,
                CONV_A,
                command_id,
                REQ,
                seq,
                app.host.now_ms(),
            )
        };
        let frame = common::seal(
            &spec,
            &conn.keys,
            &app.browser.identity,
            &prompt_json(command_id, REQ, CONV_A),
        );
        let reply = app.post_frame(&conn, &path, &frame).await;
        assert_eq!(reply.status, 403, "protocolVersion {version}");
        assert!(reply.body.is_empty());
    }
    assert_eq!(app.counts(), before, "no downgrade path, and no side effect");

    // Every refusal on the wire is the same 403 on purpose, so the *order* of §5 is asserted where
    // it is observable: a frame that is both an unsupported version and unsigned stops at step 1.
    let command_id = "cmd_versionbeforesig__";
    let spec = FrameSpec {
        protocol_version: 2,
        ..FrameSpec::new(
            DEPLOYMENT_A,
            BROWSER_KEY_A,
            DEVICE_A,
            CONV_A,
            command_id,
            REQ,
            1,
            app.host.now_ms(),
        )
    };
    let mut frame = common::seal(
        &spec,
        &conn.keys,
        &app.browser.identity,
        &prompt_json(command_id, REQ, CONV_A),
    );
    frame.envelope.signature = None;
    let error = verify_and_open(
        &frame,
        DEPLOYMENT_A,
        app.browser.identity.verifying_key(),
        &conn.keys,
        Direction::BrowserToDevice,
        app.host.now_ms(),
        &mut |_, _| panic!("de-duplication must not be reached"),
    )
    .expect_err("an unsupported version never opens");
    assert_eq!(error, FrameError::UnsupportedProtocolVersion { got: 2 });
}

/// There is no route, and no flag, that would give a session without key material.
#[tokio::test]
async fn a_connection_without_key_material_is_refused_and_no_plaintext_route_exists() {
    let app = App::boot().await;
    let before = app.counts();

    // A challenge that offers no agreement key, and one whose key is the empty string.
    for body in [
        serde_json::json!({
            "deploymentId": DEPLOYMENT_A,
            "browserKeyId": BROWSER_KEY_A,
            "keyGeneration": 0,
        }),
        serde_json::json!({
            "deploymentId": DEPLOYMENT_A,
            "browserKeyId": BROWSER_KEY_A,
            "browserAgreePublicJwk": { "kty": "EC", "crv": "P-256", "x": "", "y": "" },
            "keyGeneration": 0,
        }),
    ] {
        let reply = send(
            app.port(),
            "POST",
            "/v1/connections/challenge",
            &json_headers(DEPLOYMENT_A, None),
            Some(serde_json::to_vec(&body).unwrap().as_slice()),
        )
        .await;
        assert!(
            reply.status == 400 || reply.status == 403,
            "no key material, no challenge: {} {}",
            reply.status,
            reply.body
        );
    }

    // An `/open` with no signature at all.
    let reply = send(
        app.port(),
        "POST",
        "/v1/connections/open",
        &json_headers(DEPLOYMENT_A, None),
        Some(
            serde_json::to_vec(&serde_json::json!({ "challengeId": "chl_nothing__________" }))
                .unwrap()
                .as_slice(),
        ),
    )
    .await;
    assert_eq!(reply.status, 400);
    assert_eq!(app.handle.transport().sessions.session_count(), 0);
    assert_eq!(app.counts(), before);

    // The route table itself: every route that carries business data needs a session, and there is
    // no second, unsealed spelling of any of them. (`docs/relay-security-verification.md` records
    // the matching grep over `src/transport` for a plaintext-session flag — there is none.)
    for (path, needs_session) in [
        ("/v1/health", false),
        ("/v1/connections/challenge", false),
        ("/v1/connections/open", false),
        ("/v1/pairings/complete", false),
        ("/v1/capabilities", true),
        ("/v1/conversations", true),
        ("/v1/conversations/conv_1", true),
        ("/v1/conversations/conv_1/events", true),
        ("/v1/conversations/conv_1/commands", true),
        ("/v1/conversations/conv_1/permissions/perm_1/respond", true),
    ] {
        let (_, spec) = resolve_route(path).unwrap_or_else(|| panic!("{path} is a route"));
        assert_eq!(spec.needs_session, needs_session, "{path}");
    }
    for path in [
        "/v1/conversations/conv_1/commands/plain",
        "/v1/commands",
        "/v1/plain",
        "/v1/conversations/conv_1/prompt",
        "/v1/connections/open/plain",
        "/v1/debug",
    ] {
        assert!(
            resolve_route(path).is_none(),
            "{path} must not be a route at all"
        );
        let reply = send(
            app.port(),
            "GET",
            path,
            &[("Origin", DEPLOYMENT_A)],
            None,
        )
        .await;
        assert_eq!(reply.status, 404, "{path}");
    }
    // `/v1/health` is the one plaintext answer. It carries liveness and `knowsYou` — whether this
    // app has a registration for **the asking origin**, which is a fact about the asker and nobody
    // else (RLY-5-52). This harness pairs with A, so A is told `true`; that an origin nobody paired
    // with is told `false` is pinned in `transport_local.rs`. Nothing else is in the body: no device
    // id, no key, no other deployment.
    let health = send(
        app.port(),
        "GET",
        "/v1/health",
        &[("Origin", DEPLOYMENT_A)],
        None,
    )
    .await;
    assert_eq!(health.json(), serde_json::json!({ "ok": true, "knowsYou": true }));
}

// ---------------------------------------------------------------------------
// 9. GET 무변경
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_get_changes_nothing_even_with_a_body() {
    let app = App::boot().await;
    app.conversation(DEPLOYMENT_A, CONV_A, ORG_A, 1);
    let conn = app.connect().await;
    let before = app.counts();

    // A real, valid frame — sent with the wrong method. If `GET` reached the handler this would
    // execute.
    let frame = app.prompt(&conn, "cmd_getwithabody______", CONV_A);
    let body = serde_json::to_vec(&frame).expect("frame json");

    for path in [
        "/v1/connections/challenge".to_string(),
        "/v1/connections/open".to_string(),
        "/v1/pairings/complete".to_string(),
        format!("/v1/conversations/{CONV_A}/commands"),
        format!("/v1/conversations/{CONV_A}/permissions/perm_aaaaaaaaaaaaaaaaaaaa/respond"),
    ] {
        let reply = send(
            app.port(),
            "GET",
            &path,
            &json_headers(DEPLOYMENT_A, Some(conn.session_id.as_str())),
            Some(&body),
        )
        .await;
        assert_eq!(reply.status, 405, "GET {path}");
        assert!(reply.body.is_empty(), "GET {path}");
    }

    assert_eq!(app.counts(), before, "no row moved");
    assert_eq!(app.backend.calls(), 0);

    // The same frame by `POST` does run, which is what makes the 405s above a method rule rather
    // than a frame that was never going to work.
    let reply = app
        .post_frame(&conn, &format!("/v1/conversations/{CONV_A}/commands"), &frame)
        .await;
    assert_eq!(open_sealed(&conn.keys, &reply)["type"], "command.completed");
    assert_eq!(app.backend.calls(), 1);
}

// ---------------------------------------------------------------------------
// 10. 크기·빈도
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_body_over_the_cap_is_refused_before_it_is_parsed() {
    let app = App::boot().await;
    app.conversation(DEPLOYMENT_A, CONV_A, ORG_A, 1);
    let conn = app.connect().await;
    let before = app.counts();
    let path = format!("/v1/conversations/{CONV_A}/commands");

    let default_cap = simple_issue_tracker_relay_lib::transport::DEFAULT_MAX_BODY_BYTES;
    let oversize = vec![b'x'; default_cap + 1];
    let reply = app.post(&conn, &path, &oversize).await;
    assert_eq!(reply.status, 413);
    assert!(reply.body.is_empty());

    // A frame padded to just over the cap — valid in every other way — is refused the same way, so
    // the limit is not something a well-formed request can talk its way past.
    let mut frame = app.prompt(&conn, "cmd_oversizeframe_____", CONV_A);
    frame.binding.client_request_id = format!("req_{}", "x".repeat(default_cap));
    let reply = app
        .post(&conn, &path, &serde_json::to_vec(&frame).unwrap())
        .await;
    assert_eq!(reply.status, 413);

    // RLY-3-5 raised the cap on **one** route — the attachment upload, which carries file chunks —
    // and this is the assertion that the raise stopped there. The command surface still refuses a
    // body over the default (above), and the upload route refuses one over its own ceiling.
    let attachments = format!("/v1/conversations/{CONV_A}/attachments");
    let attachment_cap = simple_issue_tracker_relay_lib::transport::ATTACHMENT_MAX_BODY_BYTES;
    assert!(attachment_cap > default_cap);
    let reply = app
        .post(&conn, &attachments, &vec![b'x'; attachment_cap + 1])
        .await;
    assert_eq!(reply.status, 413, "the upload route has a ceiling too");
    // And a body between the two caps reaches the parser there, which is what proves the two
    // refusals above were the size rather than the shape.
    let reply = app
        .post(&conn, &attachments, &vec![b'x'; default_cap + 1])
        .await;
    assert_eq!(reply.status, 400, "{}", reply.body);

    // Inside the cap, the same nonsense is refused for being the wrong shape — which proves the
    // two refusals above were the size.
    let reply = app.post(&conn, &path, &vec![b'x'; 1024]).await;
    assert_eq!(reply.status, 400);

    assert_eq!(app.counts(), before);
}

#[tokio::test]
async fn a_burst_past_the_sessions_bucket_is_refused_without_processing_the_excess() {
    let app = App::boot().await;
    app.conversation(DEPLOYMENT_A, CONV_A, ORG_A, 1);
    let conn = app.connect().await;
    let before = app.counts();

    // The clock is held still, so nothing refills: this is one second's worth of requests, in one
    // second, by construction.
    let burst = simple_issue_tracker_relay_lib::transport::RateConfig::default().burst;
    for n in 0..burst {
        let reply = app.get(&conn, "/v1/capabilities").await;
        assert_eq!(reply.status, 200, "request {n} of the allowance");
    }

    let reply = app.get(&conn, "/v1/capabilities").await;
    assert_eq!(reply.status, 429, "one past the allowance");
    assert!(reply.body.is_empty());

    // The excess is refused at the guard, so a command in it is never opened, never de-duplicated
    // and never run.
    let frame = app.prompt(&conn, "cmd_ratelimited_______", CONV_A);
    let reply = app
        .post_frame(&conn, &format!("/v1/conversations/{CONV_A}/commands"), &frame)
        .await;
    assert_eq!(reply.status, 429);
    assert_eq!(app.counts(), before, "nothing in the excess was processed");

    // A second session has its own allowance, so one tab cannot spend another's.
    let other = app.connect().await;
    assert_eq!(app.get(&other, "/v1/capabilities").await.status, 200);
}

// ---------------------------------------------------------------------------
// 11. 비밀 노출
// ---------------------------------------------------------------------------

#[tokio::test]
async fn no_secret_no_absolute_path_and_no_session_key_reaches_any_answer() {
    let app = App::boot().await;
    app.conversation(DEPLOYMENT_A, CONV_A, ORG_A, 1);
    let conn = app.connect().await;

    // A runner catalogue with everything §3.2 forbids sending — and a CLI environment, which it
    // does send (README §3.2, 러너).
    std::fs::write(
        app.ctx.dir().join("runners.json"),
        serde_json::json!({
            "runners": [
                {
                    "kind": "cli",
                    "id": "rnr_claude",
                    "type": "claude",
                    "name": "Claude Code",
                    "binary": "/Users/someone/.local/bin/claude",
                    "argsTemplate": ["-p", "{{prompt}}"],
                    "models": ["sonnet", "opus"],
                    "env": { "ANTHROPIC_API_KEY": "sk-ant-notreal" },
                },
                {
                    "kind": "http",
                    "id": "rnr_ollama",
                    "type": "ollama",
                    "name": "Ollama",
                    "baseUrl": "http://127.0.0.1:11434",
                    "apiKey": "token-notreal",
                    "models": ["qwen3"],
                },
            ]
        })
        .to_string(),
    )
    .expect("write the runner catalogue");

    let command_id = "cmd_runnerslist_______";
    let seq = conn.next_seq();
    let spec = FrameSpec {
        generation: 0,
        ..FrameSpec::new(
            DEPLOYMENT_A,
            BROWSER_KEY_A,
            DEVICE_A,
            "-",
            command_id,
            REQ,
            seq,
            app.host.now_ms(),
        )
    };
    let frame = common::seal(
        &spec,
        &conn.keys,
        &app.browser.identity,
        &serde_json::json!({
            "type": "runners.list",
            "commandId": command_id,
            "clientRequestId": REQ,
            "conversationId": "-",
            "generation": 0,
            "issuedAtMs": 1,
            "expectedRevision": null,
        }),
    );
    let runners_reply = app.post_frame(&conn, "/v1/conversations/-/commands", &frame).await;
    let runners = open_sealed(&conn.keys, &runners_reply);
    assert_eq!(runners["type"], "command.completed", "{runners}");
    assert_eq!(runners["result"]["runners"].as_array().unwrap().len(), 2);
    assert_eq!(
        runners["result"]["runners"][0]["env"]["ANTHROPIC_API_KEY"],
        "sk-ant-notreal",
        "the environment is the page's setting and comes back as stored: {runners}"
    );

    let capabilities_reply = app.get(&conn, "/v1/capabilities").await;
    let capabilities = open_sealed(&conn.keys, &capabilities_reply);
    assert_eq!(capabilities["deploymentId"], DEPLOYMENT_A);

    // The whole sealed plaintext of both, not just their result fields: a secret that reached any
    // part of an answer is a secret that left the machine.
    for answer in [&runners, &capabilities] {
        let text = serde_json::to_string(answer).expect("serialise");
        for forbidden in [
            "apiKey",
            "token-notreal",
            "baseUrl",
            "binary",
            "/Users/",
            "C:\\\\",
        ] {
            assert!(
                !text.contains(forbidden),
                "`{forbidden}` reached the protocol: {text}"
            );
        }
    }

    // And no session key byte appears in anything the socket carried. Both directions, in the two
    // encodings a leak would plausibly take.
    let mut bodies = vec![runners_reply.body.clone(), capabilities_reply.body.clone()];
    bodies.push(app.get(&conn, "/v1/conversations").await.body);
    bodies.push(
        app.get(&conn, &format!("/v1/conversations/{CONV_A}/events?after=-1"))
            .await
            .body,
    );
    bodies.push(
        send(
            app.port(),
            "GET",
            "/v1/health",
            &[("Origin", DEPLOYMENT_A)],
            None,
        )
        .await
        .body,
    );
    // A refusal's body too: the one place a handler is tempted to explain itself.
    bodies.push(
        send(
            app.port(),
            "GET",
            "/v1/capabilities",
            &[("Origin", "https://evil.test")],
            None,
        )
        .await
        .body,
    );

    for key in [&conn.keys.browser_to_device, &conn.keys.device_to_browser] {
        let b64 = URL_SAFE_NO_PAD.encode(key);
        let hex: String = key.iter().map(|b| format!("{b:02x}")).collect();
        for body in &bodies {
            assert!(!body.contains(&b64), "a session key reached a response body");
            assert!(!body.contains(&hex), "a session key reached a response body");
        }
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn delta(text: &str) -> InnerEvent {
    InnerEvent::ConversationDelta(
        simple_issue_tracker_relay_lib::runtime::protocol::ConversationDelta {
            conversation_id: CONV_A.into(),
            generation: 0,
            seq: 0,
            emitted_at_ms: 0,
            turn_id: "turn_1".into(),
            channel: "assistant".into(),
            text_delta: text.into(),
        },
    )
}

/// Raises a permission prompt the way the bridge does, and returns `(permissionId, requestHash)`.
fn raise(app: &App) -> (String, String) {
    let event = app
        .permissions()
        .raise(
            DEPLOYMENT_A,
            CONV_A,
            RaisedPermission {
                turn_id: "turn_1".into(),
                tool_name: "Bash".into(),
                summary: "git status".into(),
                options: vec![
                    PermissionOption {
                        option_id: "allow".into(),
                        label: "허용".into(),
                    },
                    PermissionOption {
                        option_id: "deny".into(),
                        label: "거부".into(),
                    },
                ],
                internal_ref: serde_json::json!({ "cliRequestId": 42 }),
                request: serde_json::json!({ "toolName": "Bash", "command": "git status" }),
                gate: Gate::Page,
            },
        )
        .expect("raise the prompt");
    let InnerEvent::PermissionRequested(requested) = &event else {
        panic!("permission.requested");
    };
    (
        requested.permission_id.clone(),
        requested.request_hash.clone(),
    )
}

/// Polls `condition` until it holds. Used where the thing being waited for is another task
/// reaching a point, which a sleep would only guess at.
async fn wait_until(mut condition: impl FnMut() -> bool, what: &str) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !condition() {
        assert!(std::time::Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
}
