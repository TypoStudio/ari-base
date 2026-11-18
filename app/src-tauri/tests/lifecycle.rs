//! Pausing and stopping, over a real socket (RLY-5-4).
//!
//! The unit tests next to `auth::lifecycle` cover the table of what each operation stops and keeps.
//! This file is about what only exists once there is a listener and a browser:
//!
//!  - **A pause is visible to the browser and invisible to the agent.** A session-bound request of
//!     a paused server is an empty `503`, a new turn comes back `command.rejected{paused}`, and the
//!     fake session that was running before the pause is *still running* afterwards — design §8's
//!     "신규 요청을 차단하되 실행 중 작업을 임의로 끊지 않는다". `GET /v1/health` keeps answering,
//!     which is how a page tells a paused app from an app that is gone.
//!  - **전체 작업 중단 stops work and leaves the connections up.**
//!
//! The app under test is assembled the way `lib::run` assembles it: one `PausedDeployments` shared
//! between the transport host and the command core. A test that paused the guard and the core separately would pass while shipping
//! a pause that only half applies.

mod common;

use std::sync::{Arc, Mutex};

use common::{open_sealed, send, FrameSpec, Reply, TestBrowser};

use simple_issue_tracker_relay_lib::transport::session::SESSION_HEADER;
use simple_issue_tracker_relay_lib::auth::lifecycle::{Lifecycle, SessionControl};
use simple_issue_tracker_relay_lib::crypto::frame::Frame;
use simple_issue_tracker_relay_lib::crypto::session::SessionKeys;
use simple_issue_tracker_relay_lib::runtime::commands::{
    BackendFuture, BackendRequest, CommandBackend, CommandCore, CommandMeta, RegistryScope,
    ScopeCheck,
};
use simple_issue_tracker_relay_lib::runtime::protocol::{reject, ConversationPrompt, InnerCommand};
use simple_issue_tracker_relay_lib::runtime::context::RuntimeContext;
use simple_issue_tracker_relay_lib::runtime::test_ctx::InMemoryRuntimeContext;
use simple_issue_tracker_relay_lib::runtime::turns::{self, ConversationRow};
use simple_issue_tracker_relay_lib::runtime::conversations;
use simple_issue_tracker_relay_lib::state::ConnectionStatus;
use simple_issue_tracker_relay_lib::transport::{
    ApprovedBrowsers, InMemoryHost, LocalTransportConfig, LocalTransportHandle, PausedDeployments,
    TransportHost,
};

const A: &str = "https://issue.example-a.test";
const B: &str = "https://issue.example-b.test";
const BROWSER_KEY_ID: &str = "brw_19CAqY3_VUp3r-nz-R9mxA";
const PAIRING_ID: &str = "pair_eBDSuDrJ2V6vMAmsykyHJg";
const DEVICE_ID: &str = "dev_5BsJZSPshSbKBs11uZRzuQ";
const CONVERSATION_A: &str = "conv_aaaaaaaaaaaaaaaaaaaaaa";
const CONVERSATION_B: &str = "conv_bbbbbbbbbbbbbbbbbbbbbb";
const CLIENT_REQUEST_ID: &str = "req_8Tdjvus_SJ8G80rLWleiEA";
const LONG_POLL_MS: u64 = 300;

// ---------------------------------------------------------------------------
// Doubles
// ---------------------------------------------------------------------------

/// A backend that runs nothing. What reaches it is what the pause gate let through.
#[derive(Default)]
struct FakeBackend {
    ran: Mutex<Vec<String>>,
}

impl CommandBackend for FakeBackend {
    fn run<'a>(
        &'a self,
        request: BackendRequest,
    ) -> BackendFuture<'a, Result<serde_json::Value, String>> {
        Box::pin(async move {
            self.ran
                .lock()
                .unwrap()
                .push(request.command.type_name().to_string());
            Ok(serde_json::json!({ "ran": request.command.type_name() }))
        })
    }
}

/// Sessions this app is "running", so that "still running afterwards" is an assertion rather than an
/// absence of evidence. `stop_deployment` removes them.
#[derive(Default)]
struct FakeSessions {
    live: Mutex<Vec<(String, String)>>,
}

impl FakeSessions {
    fn running(&self, deployment_id: &str) -> Vec<String> {
        self.live
            .lock()
            .unwrap()
            .iter()
            .filter(|(d, _)| d == deployment_id)
            .map(|(_, s)| s.clone())
            .collect()
    }

    fn start(&self, deployment_id: &str, session_id: &str) {
        self.live
            .lock()
            .unwrap()
            .push((deployment_id.to_string(), session_id.to_string()));
    }
}

impl SessionControl for FakeSessions {
    fn stop_deployment<'a>(
        &'a self,
        deployment_id: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Vec<String>> + Send + 'a>> {
        Box::pin(async move {
            let mine = self.running(deployment_id);
            self.live.lock().unwrap().retain(|(d, _)| d != deployment_id);
            mine
        })
    }
}

// ---------------------------------------------------------------------------
// The app under test
// ---------------------------------------------------------------------------

struct App {
    handle: LocalTransportHandle,
    /// The *same* core the transport answers with. Held as well so a test can ask it directly: the
    /// guard refuses a paused server's `POST /commands` before the core is reached, so the core's own
    /// refusal — which is what the server-relayed path (RLY-4-3) will run into — has to be asked for.
    core: Arc<CommandCore>,
    ctx: Arc<InMemoryRuntimeContext>,
    lifecycle: Arc<Lifecycle>,
    pauses: Arc<PausedDeployments>,
    sessions: Arc<FakeSessions>,
    backend: Arc<FakeBackend>,
    browser: TestBrowser,
    statuses: Arc<Mutex<Vec<(String, ConnectionStatus)>>>,
    session_a: String,
    keys_a: SessionKeys,
    session_b: String,
    keys_b: SessionKeys,
    seq_a: std::cell::Cell<u64>,
    seq_b: std::cell::Cell<u64>,
}

async fn boot() -> App {
    let ctx = Arc::new(InMemoryRuntimeContext::new());
    ctx.register_deployment(A);
    ctx.register_deployment(B);

    let browser = TestBrowser::new();
    // The page's key, approved for one window per server.
    let browsers = Arc::new(ApprovedBrowsers::new());
    common::approve_windows(
        &browsers,
        &[
            ("server-2", browser.approval(A, BROWSER_KEY_ID, PAIRING_ID, DEVICE_ID)),
            ("server-3", browser.approval(B, BROWSER_KEY_ID, PAIRING_ID, DEVICE_ID)),
        ],
    );
    let backend = Arc::new(FakeBackend::default());
    let scope = Arc::new(RegistryScope::new(
        ctx.clone() as Arc<dyn RuntimeContext>,
        Arc::clone(&browsers),
    ));

    let sessions = Arc::new(FakeSessions::default());
    let statuses = Arc::new(Mutex::new(Vec::new()));

    let lifecycle = Lifecycle::new(
        ctx.clone() as Arc<dyn RuntimeContext>,
        Arc::new(PausedDeployments::new()),
        Arc::clone(&sessions) as Arc<dyn SessionControl>,
        Arc::new(|| vec![A.to_string(), B.to_string()]),
    );
    {
        let recorder = Arc::clone(&statuses);
        lifecycle.set_status_sink(Arc::new(move |id: &str, status| {
            recorder.lock().unwrap().push((id.to_string(), status));
        }));
    }
    let pauses = Arc::clone(lifecycle.pauses());

    // The same table on both surfaces, as `lib::run` wires it.
    let host: Arc<InMemoryHost> = Arc::new(InMemoryHost::new().with_pauses(Arc::clone(&pauses)));
    let core = Arc::new(
        CommandCore::new(
            ctx.clone() as Arc<dyn RuntimeContext>,
            scope as Arc<dyn ScopeCheck>,
            backend.clone() as Arc<dyn CommandBackend>,
        )
        .with_pause_gate(Arc::clone(&pauses)),
    );

    let handle = simple_issue_tracker_relay_lib::transport::start(
        LocalTransportConfig {
            port: 0,
            bind_v6: false,
            long_poll_ms: LONG_POLL_MS,
            ..LocalTransportConfig::default()
        },
        host as Arc<dyn TransportHost>,
        browsers,
    )
    .expect("start the loopback transport");
    // The device's own identity key, as `lib::run` hands it over: without it the handshake answers
    // 503, because a browser has to be able to tell this app from anything else on the port
    // (RLY-4-1 결함 4). `common::open_session` verifies the challenge signature against it.
    common::install_device_identity(&handle);
    assert!(handle.attach_core(Arc::clone(&core)));

    let (session_a, keys_a) =
        common::open_session(handle.port(), &browser, A, BROWSER_KEY_ID, PAIRING_ID).await;
    let (session_b, keys_b) =
        common::open_session(handle.port(), &browser, B, BROWSER_KEY_ID, PAIRING_ID).await;

    let app = App {
        handle,
        core,
        ctx,
        lifecycle,
        pauses,
        sessions,
        backend,
        browser,
        statuses,
        session_a,
        keys_a,
        session_b,
        keys_b,
        seq_a: std::cell::Cell::new(0),
        seq_b: std::cell::Cell::new(0),
    };
    app.conversation(A, CONVERSATION_A);
    app.conversation(B, CONVERSATION_B);
    app
}

impl App {
    fn port(&self) -> u16 {
        self.handle.port()
    }

    fn session_of(&self, deployment_id: &str) -> &str {
        if deployment_id == A {
            &self.session_a
        } else {
            &self.session_b
        }
    }

    fn keys_of(&self, deployment_id: &str) -> &SessionKeys {
        if deployment_id == A {
            &self.keys_a
        } else {
            &self.keys_b
        }
    }

    fn next_seq(&self, deployment_id: &str) -> u64 {
        let cell = if deployment_id == A {
            &self.seq_a
        } else {
            &self.seq_b
        };
        let seq = cell.get() + 1;
        cell.set(seq);
        seq
    }

    fn headers<'a>(&'a self, deployment_id: &'a str) -> Vec<(&'a str, &'a str)> {
        vec![
            ("Origin", deployment_id),
            (SESSION_HEADER, self.session_of(deployment_id)),
            ("Content-Type", "application/json"),
        ]
    }

    /// A session-bound read. `GET /v1/conversations` is the smallest one there is.
    async fn get(&self, deployment_id: &str, path: &str) -> Reply {
        send(self.port(), "GET", path, &self.headers(deployment_id), None).await
    }

    /// The pre-session probe, which a pause must never take down.
    async fn health(&self, deployment_id: &str) -> Reply {
        send(
            self.port(),
            "GET",
            "/v1/health",
            &[("Origin", deployment_id)],
            None,
        )
        .await
    }

    fn conversation(&self, deployment_id: &str, conversation_id: &str) {
        turns::create(
            self.ctx.as_ref(),
            &ConversationRow {
                deployment_id: deployment_id.into(),
                conversation_id: conversation_id.into(),
                kind: "issue".into(),
                project_id: Some("proj_dev".into()),
                issue_id: Some("DEV-1".into()),
                revision: 1,
                generation: 1,
            },
        )
        .expect("create conversation");
        conversations::save_start(
            self.ctx.as_ref(),
            deployment_id,
            conversation_id,
            &conversations::StartMeta {
                workspace_id: "wks_1".into(),
                runner_id: "rnr_claude".into(),
                model: "sonnet".into(),
                mode: "default".into(),
                effort: None,
                title: Some("이슈 작업".into()),
                context: None,
                instructions: None,
            },
        )
        .expect("save start");
    }

    fn prompt_frame(&self, deployment_id: &str, conversation_id: &str, command_id: &str) -> Frame {
        let seq = self.next_seq(deployment_id);
        let spec = FrameSpec::new(
            deployment_id,
            BROWSER_KEY_ID,
            DEVICE_ID,
            conversation_id,
            command_id,
            CLIENT_REQUEST_ID,
            seq,
            self.handle.transport().host.now_ms(),
        );
        common::seal(
            &spec,
            self.keys_of(deployment_id),
            &self.browser.identity,
            &serde_json::json!({
                "type": "conversation.prompt",
                "commandId": command_id,
                "clientRequestId": CLIENT_REQUEST_ID,
                "conversationId": conversation_id,
                "generation": 1,
                "issuedAtMs": 1,
                // No `expectedRevision`: these tests send several turns in a row and the revision
                // gate is `command_core.rs`'s subject, not this file's.
                "text": "계속 진행해 주세요",
            }),
        )
    }

    /// Sends a new turn and answers the inner event the browser opens.
    async fn prompt(
        &self,
        deployment_id: &str,
        conversation_id: &str,
        command_id: &str,
    ) -> serde_json::Value {
        let frame = self.prompt_frame(deployment_id, conversation_id, command_id);
        let reply = send(
            self.port(),
            "POST",
            &format!("/v1/conversations/{conversation_id}/commands"),
            &self.headers(deployment_id),
            Some(serde_json::to_vec(&frame).unwrap().as_slice()),
        )
        .await;
        open_sealed(self.keys_of(deployment_id), &reply)
    }

    /// The same turn, handed straight to the core — the path a server-relayed command takes.
    async fn prompt_via_core(&self, deployment_id: &str, conversation_id: &str, command_id: &str)
        -> simple_issue_tracker_relay_lib::runtime::commands::CommandOutcome {
        self.core
            .handle(
                deployment_id,
                InnerCommand::ConversationPrompt(ConversationPrompt {
                    command_id: command_id.parse().unwrap(),
                    client_request_id: format!("req_{command_id}").parse().unwrap(),
                    conversation_id: conversation_id.parse().unwrap(),
                    generation: 1,
                    issued_at_ms: 1_789_000_000_000,
                    expected_revision: None,
                    text: "계속 진행해 주세요".into(),
                    attachment_ids: None,
                }),
                CommandMeta {
                    browser_key_id: BROWSER_KEY_ID.into(),
                    device_id: DEVICE_ID.into(),
                    account_user_id: "u_alice".into(),
                local: false,
            },
            )
            .await
    }
}

/// A turn that got through. The core answers `command.completed` when the backend is quick enough to
/// finish inside the request (this file's fake always is) and `command.accepted` when it is not, so a
/// test about *being allowed* must accept either — the thing under test is that it is not
/// `command.rejected`.
fn assert_ran(event: &serde_json::Value) {
    let kind = event["type"].as_str().unwrap_or_default();
    assert!(
        kind == "command.completed" || kind == "command.accepted",
        "the turn should have been allowed: {event}"
    );
    if kind == "command.completed" {
        assert_eq!(event["outcome"], "ok", "{event}");
    }
}

// ---------------------------------------------------------------------------
// 연결 일시 중지
// ---------------------------------------------------------------------------

/// The whole of design §8's sentence about pausing, in one test: new requests are refused, the
/// running session is not, and the probe still answers.
#[tokio::test]
async fn a_paused_server_refuses_new_requests_and_lets_running_work_carry_on() {
    let app = boot().await;
    app.sessions.start(A, "s_running");

    // Before: an ordinary read and an ordinary turn.
    assert_eq!(app.get(A, "/v1/conversations").await.status, 200);
    assert_ran(&app.prompt(A, CONVERSATION_A, "cmd_aaaaaaaaaaaaaaaaaaaaaa").await);

    app.lifecycle.pause(A);

    // 1. Every session-bound request: 503, and nothing in the body — the status is the answer.
    let refused = app.get(A, "/v1/conversations").await;
    assert_eq!(refused.status, 503);
    assert_eq!(refused.body, "", "a refusal says nothing about the app's data");
    // The origin is echoed so the page can actually read the status rather than seeing an opaque
    // network error.
    assert_eq!(refused.header("access-control-allow-origin"), Some(A));

    // 2. A new turn over the loopback API never even reaches the core — the guard refuses the POST
    //    the same way it refuses the read.
    let posted = send(
        app.port(),
        "POST",
        &format!("/v1/conversations/{CONVERSATION_A}/commands"),
        &app.headers(A),
        Some(
            serde_json::to_vec(&app.prompt_frame(A, CONVERSATION_A, "cmd_bbbbbbbbbbbbbbbbbbbbbb"))
                .unwrap()
                .as_slice(),
        ),
    )
    .await;
    assert_eq!(posted.status, 503);

    // 3. And the core refuses one on its own account, with the code the browser branches on. This is
    //    the path a server-relayed command takes (RLY-4-3), where there is no loopback guard in
    //    front — so the two refusals are not one check written twice.
    let rejected = app
        .prompt_via_core(A, CONVERSATION_A, "cmd_cccccccccccccccccccccc")
        .await;
    assert_eq!(rejected.rejected_code(), Some(reject::PAUSED));
    assert_eq!(
        app.backend.ran.lock().unwrap().len(),
        1,
        "the refused turn never reached the runtime"
    );
    // A read and a stop still go through the core while paused: the way out of a pause is to look
    // and to stop (design §8).
    assert!(app.pauses.is_paused(A));

    // 4. The session that was already running is untouched.
    assert_eq!(app.sessions.running(A), vec!["s_running".to_string()]);

    // 5. The probe keeps answering, so a page can tell a paused app from a missing one.
    let health = app.health(A).await;
    assert_eq!(health.status, 200);
    assert_eq!(health.json()["ok"], true);

    // And resuming restores both surfaces — the same session id, without a new handshake.
    app.lifecycle.resume(A);
    assert_eq!(app.get(A, "/v1/conversations").await.status, 200);
    assert_ran(&app.prompt(A, CONVERSATION_A, "cmd_dddddddddddddddddddddd").await);
    assert!(
        app.prompt_via_core(A, CONVERSATION_A, "cmd_eeeeeeeeeeeeeeeeeeeeee")
            .await
            .rejected_code()
            .is_none(),
        "the core takes turns again"
    );
}

/// One server's pause is one server's (D8), and 전체 is every server's.
#[tokio::test]
async fn pausing_one_server_leaves_the_other_answering_and_전체_covers_both() {
    let app = boot().await;

    app.lifecycle.pause(A);
    assert_eq!(app.get(A, "/v1/conversations").await.status, 503);
    assert_eq!(
        app.get(B, "/v1/conversations").await.status,
        200,
        "B was never paused"
    );
    assert_ran(&app.prompt(B, CONVERSATION_B, "cmd_aaaaaaaaaaaaaaaaaaaaaa").await);

    app.lifecycle.pause_all(true);
    assert_eq!(app.get(A, "/v1/conversations").await.status, 503);
    assert_eq!(app.get(B, "/v1/conversations").await.status, 503);
    assert_eq!(app.health(B).await.status, 200);

    app.lifecycle.pause_all(false);
    assert_eq!(app.get(A, "/v1/conversations").await.status, 200);
    assert_eq!(app.get(B, "/v1/conversations").await.status, 200);
    assert!(!app.pauses.is_paused(A), "A was paused on its own before 전체 — it is not left behind");
}

// ---------------------------------------------------------------------------
// 전체 작업 중단
// ---------------------------------------------------------------------------

/// The separate menu item: work stops everywhere, and no connection is paused or signed out.
#[tokio::test]
async fn aborting_all_work_stops_sessions_and_leaves_the_connections_up() {
    let app = boot().await;
    app.sessions.start(A, "s_a");
    app.sessions.start(B, "s_b");

    let report = app.lifecycle.abort_all_work().await;
    assert_eq!(report.sessions_stopped, 2);
    assert!(app.sessions.running(A).is_empty());
    assert!(app.sessions.running(B).is_empty());

    // Nothing about the connections moved: new work is still accepted, and the tray still says what
    // it said. Somebody who also wants the connection closed pauses it.
    assert_eq!(app.get(A, "/v1/conversations").await.status, 200);
    assert_ran(&app.prompt(A, CONVERSATION_A, "cmd_aaaaaaaaaaaaaaaaaaaaaa").await);
    assert!(!app.pauses.is_paused(A) && !app.pauses.is_paused(B));
    assert!(
        app.statuses.lock().unwrap().is_empty(),
        "no status changed: 전체 작업 중단 is not a disconnection"
    );

    // The browser is told, per conversation, that its turn ended and why.
    let events = app.ctx.drain_emitted();
    let aborted: Vec<_> = events
        .iter()
        .filter(|e| e.name == "runtime.error" && e.payload["code"] == "aborted_by_user")
        .collect();
    assert!(!aborted.is_empty(), "somebody has to be told: {events:?}");
}
