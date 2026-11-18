//! How a connection ends, over a real socket (RLY-5-4).
//!
//! The unit tests next to `auth::lifecycle` cover the table of what each operation stops and keeps.
//! This file is about the two halves that only exist once there is a listener and a browser:
//!
//!  1. **A pause is visible to the browser and invisible to the agent.** A session-bound request of
//!     a paused server is an empty `503`, a new turn comes back `command.rejected{paused}`, and the
//!     fake session that was running before the pause is *still running* afterwards — design §8's
//!     "신규 요청을 차단하되 실행 중 작업을 임의로 끊지 않는다". `GET /v1/health` keeps answering,
//!     which is how a page tells a paused app from an app that is gone.
//!  2. **A logout of A leaves B working.** A's sessions stop, A's loopback session 401s, A's secrets
//!     are gone from the store, A's pairing rows are still there — and every one of those is checked
//!     against B in the same test, because "it stopped everything" and "it stopped the right server"
//!     are the two outcomes that look identical from one server's side (D8).
//!
//! The app under test is assembled the way `lib::run` assembles it: one `PausedDeployments` shared
//! between the transport host and the command core, the coordinator holding the transport for its
//! session registry. A test that paused the guard and the core separately would pass while shipping
//! a pause that only half applies.

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use common::{open_sealed, send, FrameSpec, Reply, TestBrowser};

use simple_issue_tracker_relay_lib::auth::lifecycle::{
    AccountLogout, LeaseControl, Lifecycle, SessionControl, TriggerControl,
};
use simple_issue_tracker_relay_lib::auth::{self, Enrollment};
use simple_issue_tracker_relay_lib::crypto::frame::Frame;
use simple_issue_tracker_relay_lib::crypto::keys::public_to_jwk;
use simple_issue_tracker_relay_lib::crypto::session::SessionKeys;
use simple_issue_tracker_relay_lib::runtime::commands::{
    BackendFuture, BackendRequest, CommandBackend, CommandCore, CommandMeta, RegistryScope,
    ScopeCheck,
};
use simple_issue_tracker_relay_lib::runtime::protocol::{reject, ConversationPrompt, InnerCommand};
use simple_issue_tracker_relay_lib::runtime::context::RuntimeContext;
use simple_issue_tracker_relay_lib::runtime::jobs::{Job, JobMode, JobStore, JobStatus};
use simple_issue_tracker_relay_lib::runtime::test_ctx::InMemoryRuntimeContext;
use simple_issue_tracker_relay_lib::runtime::turns::{self, ConversationRow};
use simple_issue_tracker_relay_lib::runtime::{conversations, logins};
use simple_issue_tracker_relay_lib::state::ConnectionStatus;
use simple_issue_tracker_relay_lib::storage::secrets::{SecretScope, SecretStore, NAME_LOGIN_TOKEN};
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
const ACCOUNT: &str = "u_alice";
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
/// absence of evidence. `stop_deployment` removes them; `interrupt_deployment` leaves them.
#[derive(Default)]
struct FakeSessions {
    live: Mutex<Vec<(String, String)>>,
    interrupted: Mutex<Vec<String>>,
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
    fn interrupt_deployment<'a>(
        &'a self,
        deployment_id: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = usize> + Send + 'a>> {
        Box::pin(async move {
            self.interrupted
                .lock()
                .unwrap()
                .push(deployment_id.to_string());
            self.running(deployment_id).len()
        })
    }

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

    fn session_ids<'a>(
        &'a self,
        deployment_id: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Vec<String>> + Send + 'a>> {
        Box::pin(async move { self.running(deployment_id) })
    }

    fn interrupt_sessions<'a>(
        &'a self,
        deployment_id: &'a str,
        ids: &'a [String],
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = usize> + Send + 'a>> {
        Box::pin(async move {
            let running = self.running(deployment_id);
            ids.iter().filter(|id| running.contains(id)).count()
        })
    }

    fn stop_sessions<'a>(
        &'a self,
        deployment_id: &'a str,
        ids: &'a [String],
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Vec<String>> + Send + 'a>> {
        Box::pin(async move {
            let running = self.running(deployment_id);
            let mine: Vec<String> = ids.iter().filter(|id| running.contains(id)).cloned().collect();
            self.live
                .lock()
                .unwrap()
                .retain(|(d, s)| !(d == deployment_id && mine.contains(s)));
            mine
        })
    }
}

#[derive(Default)]
struct FakeTriggers {
    stopped: Mutex<Vec<String>>,
    running: Mutex<Vec<String>>,
    aborted: Mutex<Vec<String>>,
}

impl TriggerControl for FakeTriggers {
    fn stop_polling(&self, deployment_id: &str) {
        self.stopped.lock().unwrap().push(deployment_id.to_string());
    }

    fn abort_running<'a>(
        &'a self,
        deployment_id: &'a str,
        _reason: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + 'a>> {
        Box::pin(async move {
            let mut running = self.running.lock().unwrap();
            if !running.iter().any(|d| d == deployment_id) {
                return false;
            }
            running.retain(|d| d != deployment_id);
            self.aborted.lock().unwrap().push(deployment_id.to_string());
            true
        })
    }

    fn stop_polling_account(&self, deployment_id: &str, account_user_id: &str) {
        self.stopped
            .lock()
            .unwrap()
            .push(format!("{deployment_id}#{account_user_id}"));
    }

    fn abort_running_account<'a>(
        &'a self,
        _deployment_id: &'a str,
        _account_user_id: &'a str,
        _reason: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + 'a>> {
        Box::pin(async move { false })
    }
}

#[derive(Default)]
struct FakeLeases {
    stopped: Mutex<Vec<String>>,
}

impl LeaseControl for FakeLeases {
    fn stop_renewing(&self, deployment_id: &str) {
        self.stopped.lock().unwrap().push(deployment_id.to_string());
    }

    fn stop_renewing_account(&self, deployment_id: &str, account_user_id: &str) {
        self.stopped
            .lock()
            .unwrap()
            .push(format!("{deployment_id}#{account_user_id}"));
    }

    fn connection_status(&self, _deployment_id: &str) -> Option<ConnectionStatus> {
        Some(ConnectionStatus::Connected)
    }
}

/// The real clearing path minus the network: `login::logout` is what a logout runs, and it is the
/// thing that has to take the stored credential with it. Here it is replaced by the two writes it
/// ends in, so the test can assert against `InMemorySecretStore` without a server to revoke at.
struct StoreClearingLogout {
    ctx: Arc<dyn RuntimeContext>,
    calls: AtomicUsize,
}

impl AccountLogout for StoreClearingLogout {
    fn logout_account<'a>(
        &'a self,
        deployment_id: &'a str,
        user_id: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + 'a>> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            logins::forget(self.ctx.as_ref(), deployment_id, user_id).await;
            false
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
    triggers: Arc<FakeTriggers>,
    leases: Arc<FakeLeases>,
    jobs: JobStore,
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
    // The pairing rows a logout must **not** touch. Written through the real `enrollment::record`,
    // so what the test reads back afterwards is what the app would read at the next start.
    for deployment_id in [A, B] {
        let storage = ctx.storage().expect("storage");
        auth::enrollment::record(
            storage.conn(),
            &Enrollment {
                deployment_id: deployment_id.to_string(),
                device_id: DEVICE_ID.to_string(),
                account_user_id: ACCOUNT.to_string(),
                org_ids: vec!["org_a".to_string()],
                browser_key_id: BROWSER_KEY_ID.to_string(),
                browser_public_jwk: public_to_jwk(&p256::PublicKey::from(
                    browser.identity.verifying_key(),
                )),
                pairing_id: PAIRING_ID.to_string(),
                at: "2026-09-12T00:00:00Z".to_string(),
            },
        )
        .expect("record the enrolment");
    }

    let browsers = Arc::new(ApprovedBrowsers::with_entries(vec![
        browser.approval(A, BROWSER_KEY_ID, PAIRING_ID, DEVICE_ID),
        browser.approval(B, BROWSER_KEY_ID, PAIRING_ID, DEVICE_ID),
    ]));
    let backend = Arc::new(FakeBackend::default());
    let scope = Arc::new(RegistryScope::new(
        ctx.clone() as Arc<dyn RuntimeContext>,
        Arc::clone(&browsers),
    ));

    let sessions = Arc::new(FakeSessions::default());
    let triggers = Arc::new(FakeTriggers::default());
    let leases = Arc::new(FakeLeases::default());
    let jobs = JobStore::new(2);
    let statuses = Arc::new(Mutex::new(Vec::new()));

    let lifecycle = Lifecycle::new(
        ctx.clone() as Arc<dyn RuntimeContext>,
        Arc::new(PausedDeployments::new()),
        Arc::clone(&sessions) as Arc<dyn SessionControl>,
        jobs.clone(),
        Arc::new(StoreClearingLogout {
            ctx: ctx.clone() as Arc<dyn RuntimeContext>,
            calls: AtomicUsize::new(0),
        }) as Arc<dyn AccountLogout>,
        Arc::new(|| vec![A.to_string(), B.to_string()]),
    );
    lifecycle.set_triggers(Arc::clone(&triggers) as Arc<dyn TriggerControl>);
    lifecycle.set_leases(Arc::clone(&leases) as Arc<dyn LeaseControl>);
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
    lifecycle.set_loopback(
        Arc::clone(handle.transport())
            as Arc<dyn simple_issue_tracker_relay_lib::auth::lifecycle::LoopbackSessions>,
    );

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
        triggers,
        leases,
        jobs,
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
            ("X-Relay-Session", self.session_of(deployment_id)),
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
                org_id: "org_a".into(),
                workspace_id: "wks_1".into(),
                runner_id: "rnr_claude".into(),
                model: "sonnet".into(),
                mode: "default".into(),
                effort: None,
                title: Some("이슈 작업".into()),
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
                    command_id: command_id.into(),
                    client_request_id: format!("req_{command_id}"),
                    conversation_id: conversation_id.into(),
                    generation: 1,
                    issued_at_ms: 1_789_000_000_000,
                    expected_revision: None,
                    text: "계속 진행해 주세요".into(),
                    attachment_ids: None,
                    browser_tab_id: None,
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

    async fn queue_job(&self, deployment_id: &str, id: &str) {
        let mut job = Job::new(
            deployment_id.to_string(),
            "DEV-1".to_string(),
            JobMode::Execute,
            "rnr_claude".to_string(),
            "sonnet".to_string(),
        );
        job.id = id.to_string();
        job.status = JobStatus::Running;
        self.jobs.insert(job).await;
    }

    async fn cancelled(&self, id: &str) -> bool {
        self.jobs
            .cancel_flag(id)
            .await
            .map(|flag| flag.load(Ordering::SeqCst))
            .unwrap_or(false)
    }

    fn secret(&self, deployment_id: &str, name: &str) -> Option<String> {
        self.ctx
            .secret_store()
            .get(SecretScope::Deployment(deployment_id), name)
            .expect("read the secret store")
    }

    fn pairings(&self) -> Vec<String> {
        let storage = self.ctx.storage().expect("storage");
        auth::load_approved_browsers(storage.conn())
            .expect("read approved browsers")
            .into_iter()
            .map(|entry| entry.deployment_id)
            .collect()
    }

    /// Files a credential for one server the way a finished login does.
    async fn sign_in(&self, deployment_id: &str) {
        logins::remember_as(
            self.ctx.as_ref(),
            deployment_id,
            "itk_tok_secret",
            ACCOUNT.to_string(),
            "앨리스".to_string(),
            "alice@example.test".to_string(),
        )
        .await
        .expect("store the login");
        // The MCP credential a login mints. Its name is the one `Lifecycle` sweeps.
        self.ctx
            .secret_store()
            .put(
                SecretScope::Deployment(deployment_id),
                &format!("mcp-token/{ACCOUNT}"),
                "itk_mcp_secret",
            )
            .expect("store the mcp token");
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
    assert!(
        app.sessions.interrupted.lock().unwrap().is_empty(),
        "pausing interrupts nothing (design §8)"
    );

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
async fn aborting_all_work_stops_sessions_and_jobs_and_leaves_the_connections_up() {
    let app = boot().await;
    app.sessions.start(A, "s_a");
    app.sessions.start(B, "s_b");
    app.queue_job(A, "job_a").await;
    app.triggers.running.lock().unwrap().push(A.to_string());

    let report = app.lifecycle.abort_all_work().await;
    assert_eq!(report.sessions_stopped, 2);
    assert_eq!(report.jobs_cancelled, 1);
    assert_eq!(report.trigger_jobs_aborted, 1);
    assert!(app.sessions.running(A).is_empty());
    assert!(app.sessions.running(B).is_empty());
    assert!(app.cancelled("job_a").await);

    // Nothing about the connections moved: new work is still accepted, and the tray still says what
    // it said. Somebody who also wants the connection closed pauses it.
    assert_eq!(app.get(A, "/v1/conversations").await.status, 200);
    assert_ran(&app.prompt(A, CONVERSATION_A, "cmd_aaaaaaaaaaaaaaaaaaaaaa").await);
    assert!(!app.pauses.is_paused(A) && !app.pauses.is_paused(B));
    assert!(app.leases.stopped.lock().unwrap().is_empty());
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

// ---------------------------------------------------------------------------
// 로그아웃
// ---------------------------------------------------------------------------

/// Disconnecting from A: A's work, connections, credentials **and registration** end; B's
/// everything does not.
#[tokio::test]
async fn logging_out_of_one_server_ends_it_and_leaves_the_other_fully_working() {
    let app = boot().await;
    app.sign_in(A).await;
    app.sign_in(B).await;
    app.sessions.start(A, "s_a");
    app.sessions.start(B, "s_b");
    app.queue_job(A, "job_a").await;
    app.queue_job(B, "job_b").await;

    let report = app.lifecycle.logout(A).await;

    // A's work is over, and A's alone.
    assert_eq!(report.sessions_stopped, 1);
    assert!(app.sessions.running(A).is_empty());
    assert_eq!(app.sessions.running(B), vec!["s_b".to_string()]);
    assert!(app.cancelled("job_a").await);
    assert!(!app.cancelled("job_b").await, "B's job is not the user's business here");

    // A's loops are stopped.
    assert_eq!(app.leases.stopped.lock().unwrap().as_slice(), [A.to_string()]);
    assert_eq!(app.triggers.stopped.lock().unwrap().as_slice(), [A.to_string()]);

    // A's browser session is gone: the next request is a 401 and the page has to re-handshake.
    let refused = app.get(A, "/v1/conversations").await;
    assert_eq!(refused.status, 401, "the keys were agreed under a login that ended");
    assert_eq!(report.loopback_sessions_closed, 1);

    // A's credentials are gone from the store — the login token, its per-account entry, and the MCP
    // credential minted from it.
    assert_eq!(report.accounts, vec![ACCOUNT.to_string()]);
    assert_eq!(app.secret(A, NAME_LOGIN_TOKEN), None);
    assert_eq!(app.secret(A, &format!("{NAME_LOGIN_TOKEN}/{ACCOUNT}")), None);
    assert_eq!(app.secret(A, &format!("mcp-token/{ACCOUNT}")), None);
    assert!(logins::for_deployment(app.ctx.as_ref(), A).await.is_empty());

    // RLY-4-10: the pairing goes too, and this is the one row in design §8's table that the ticket
    // turned over. It used to survive, on the reasoning that a pairing is a fact about this computer
    // and that browser rather than about whoever was signed in — which was right while the app's
    // credential was a *separate* device-code login. The credential **is** the pairing now, minted
    // by `approve` and destroyed by `DELETE /api/agent/devices/:id`, so a sign-out that left the
    // pairing standing would be leaving the credential standing. The approvals hang off a live
    // enrolment (`enrollment::load_approved_browsers` joins it), so revoking the registration is
    // what takes them.
    assert_eq!(app.pairings().iter().filter(|d| *d == A).count(), 0);

    // The tray says 다시 연결 필요.
    assert_eq!(
        app.statuses.lock().unwrap().last().cloned(),
        Some((A.to_string(), ConnectionStatus::ReauthRequired))
    );

    // B is untouched in every one of those respects, including its credentials and its session.
    assert_eq!(
        app.secret(B, &format!("{NAME_LOGIN_TOKEN}/{ACCOUNT}")).as_deref(),
        Some("itk_tok_secret")
    );
    assert_eq!(
        app.secret(B, &format!("mcp-token/{ACCOUNT}")).as_deref(),
        Some("itk_mcp_secret")
    );
    assert_eq!(app.pairings().iter().filter(|d| *d == B).count(), 1);
    assert_eq!(app.get(B, "/v1/conversations").await.status, 200);
    assert_ran(&app.prompt(B, CONVERSATION_B, "cmd_aaaaaaaaaaaaaaaaaaaaaa").await);
}

/// IST-75: two accounts paired to one server. Disconnecting one ends that account's connection —
/// its sessions, loops, credentials and registration — and leaves the other one connected, its
/// browser still talking, its credentials and registration intact.
#[tokio::test]
async fn disconnecting_one_of_two_accounts_leaves_the_other_connected() {
    let app = boot().await;
    app.sign_in(A).await; // Alice, the account `boot` registered.

    // Bob pairs the same server from another browser profile: his own device and registration.
    {
        let storage = app.ctx.storage().expect("storage");
        auth::enrollment::record(
            storage.conn(),
            &Enrollment {
                deployment_id: A.to_string(),
                device_id: "dev_bob".to_string(),
                account_user_id: "u_bob".to_string(),
                org_ids: vec!["org_b".to_string()],
                browser_key_id: "brw_bob".to_string(),
                browser_public_jwk: public_to_jwk(&p256::PublicKey::from(
                    TestBrowser::new().identity.verifying_key(),
                )),
                pairing_id: "pair_bob".to_string(),
                at: "2026-09-12T00:00:01Z".to_string(),
            },
        )
        .expect("record Bob's enrolment");
    }
    logins::remember_as(
        app.ctx.as_ref(),
        A,
        "itk_bob_secret",
        "u_bob".to_string(),
        "밥".to_string(),
        "bob@example.test".to_string(),
    )
    .await
    .expect("store Bob's login");
    app.ctx
        .secret_store()
        .put(SecretScope::Deployment(A), "mcp-token/u_bob", "itk_bob_mcp")
        .expect("store Bob's mcp token");

    // One conversation each, each joined to a running session.
    for (conversation, session, account) in [
        (CONVERSATION_A, "s_alice", ACCOUNT),
        ("conv_bob_bbbbbbbbbbbbbbbbb", "s_bob", "u_bob"),
    ] {
        app.conversation(A, conversation);
        conversations::set_account(app.ctx.as_ref(), A, conversation, account).expect("account");
        conversations::set_session_id(app.ctx.as_ref(), A, conversation, session).expect("join");
        app.sessions.start(A, session);
    }

    let report = app.lifecycle.logout_account(A, "u_bob").await;

    // Bob's work and loops only.
    assert_eq!(report.accounts, vec!["u_bob".to_string()]);
    assert_eq!(report.sessions_stopped, 1);
    assert_eq!(app.sessions.running(A), vec!["s_alice".to_string()]);
    assert_eq!(app.leases.stopped.lock().unwrap().as_slice(), [format!("{A}#u_bob")]);
    assert_eq!(app.triggers.stopped.lock().unwrap().as_slice(), [format!("{A}#u_bob")]);

    // Bob's credentials are gone; Alice's are where they were.
    assert_eq!(app.secret(A, &format!("{NAME_LOGIN_TOKEN}/u_bob")), None);
    assert_eq!(app.secret(A, "mcp-token/u_bob"), None);
    assert_eq!(
        app.secret(A, &format!("{NAME_LOGIN_TOKEN}/{ACCOUNT}")).as_deref(),
        Some("itk_tok_secret")
    );
    assert_eq!(
        app.secret(A, &format!("mcp-token/{ACCOUNT}")).as_deref(),
        Some("itk_mcp_secret")
    );
    let left: Vec<String> = logins::for_deployment(app.ctx.as_ref(), A)
        .await
        .into_iter()
        .map(|l| l.user_id)
        .collect();
    assert_eq!(left, vec![ACCOUNT.to_string()]);

    // Bob's registration is revoked, Alice's and her browser approval stand.
    let storage = app.ctx.storage().expect("storage");
    let live: Vec<String> = auth::load_enrollments(storage.conn())
        .expect("enrolments")
        .into_iter()
        .filter(|row| row.deployment_id == A)
        .map(|row| row.account_user_id)
        .collect();
    drop(storage);
    assert_eq!(live, vec![ACCOUNT.to_string()]);
    assert_eq!(app.pairings().iter().filter(|d| *d == A).count(), 1);

    // Alice's browser is still connected, and the server is not "다시 인증 필요".
    assert_eq!(app.get(A, "/v1/conversations").await.status, 200);
    assert_eq!(
        app.statuses.lock().unwrap().last().cloned(),
        Some((A.to_string(), ConnectionStatus::Connected))
    );

    // Disconnecting the last account is the whole-server logout.
    let report = app.lifecycle.logout_account(A, ACCOUNT).await;
    assert_eq!(report.accounts, vec![ACCOUNT.to_string()]);
    assert_eq!(app.pairings().iter().filter(|d| *d == A).count(), 0);
    assert_eq!(
        app.statuses.lock().unwrap().last().cloned(),
        Some((A.to_string(), ConnectionStatus::ReauthRequired))
    );
}

// ---------------------------------------------------------------------------
// 기기 회수 · 임대 만료
// ---------------------------------------------------------------------------

/// A revoked device stops A's work at once and ends its connection, and B never notices.
#[tokio::test]
async fn a_revoked_device_stops_that_servers_work_immediately() {
    let app = boot().await;
    app.sign_in(A).await;
    app.sessions.start(A, "s_a");
    app.sessions.start(B, "s_b");
    app.triggers.running.lock().unwrap().push(A.to_string());

    app.lifecycle.device_revoked(A).await;

    assert!(app.sessions.running(A).is_empty());
    assert_eq!(app.sessions.running(B), vec!["s_b".to_string()]);
    assert_eq!(app.triggers.aborted.lock().unwrap().as_slice(), [A.to_string()]);
    assert_eq!(app.leases.stopped.lock().unwrap().as_slice(), [A.to_string()]);
    assert_eq!(app.secret(A, &format!("{NAME_LOGIN_TOKEN}/{ACCOUNT}")), None);
    assert_eq!(
        app.statuses.lock().unwrap().last().cloned(),
        Some((A.to_string(), ConnectionStatus::ReauthRequired))
    );
    assert_eq!(app.get(A, "/v1/conversations").await.status, 401);
    assert_eq!(app.get(B, "/v1/conversations").await.status, 200);
}

/// A lease running out interrupts that server's turns — and only that server's. Nothing is stopped,
/// signed out or paused: the next heartbeat may well restore it.
#[tokio::test]
async fn an_expired_lease_interrupts_one_server_only() {
    let app = boot().await;
    app.sessions.start(A, "s_a");
    app.sessions.start(B, "s_b");

    let interrupted = app.lifecycle.lease_expired(A).await;
    assert_eq!(interrupted, 1);
    assert_eq!(app.sessions.interrupted.lock().unwrap().as_slice(), [A.to_string()]);
    // An interrupt ends the turn, not the session: both are still in the store.
    assert_eq!(app.sessions.running(A), vec!["s_a".to_string()]);
    assert_eq!(app.sessions.running(B), vec!["s_b".to_string()]);
    assert!(app.leases.stopped.lock().unwrap().is_empty());
    assert!(app.statuses.lock().unwrap().is_empty(), "the lease loop owns the label");
    // The connection is still open — the browser can still look and still stop.
    assert_eq!(app.get(A, "/v1/conversations").await.status, 200);
}

/// IST-86-4. An app window's approval hangs off the account's registration like a paired browser's
/// does: logging out of the server takes it, and the other server's window keeps its own.
#[tokio::test]
async fn logging_out_ends_the_app_windows_of_that_server_only() {
    use simple_issue_tracker_relay_lib::transport::WindowApproval;
    let app = boot().await;
    let browsers = Arc::clone(&app.handle.transport().browsers);
    app.lifecycle.set_browsers(Arc::clone(&browsers));
    let window = TestBrowser::new();
    for (label, deployment) in [("main", A), ("server-1", B)] {
        let mut entry = window.approval(deployment, "brw_window0000000000000A", "win_x", DEVICE_ID);
        entry.account_user_id = ACCOUNT.to_string();
        browsers.approve_window(WindowApproval {
            label: label.to_string(),
            epoch: 1,
            entry,
        })
        .expect("approved");
    }

    app.lifecycle.logout(A).await;

    assert!(browsers.window_approval("main").is_none(), "A's window lost its agent");
    assert!(browsers.window_approval("server-1").is_some(), "B's window kept its own");
}

/// IST-86-4 (U3). Every deliberate ending stops the app's windows registering this computer again;
/// a lease that lapsed is not one, and the next heartbeat may restore it.
#[tokio::test]
async fn a_disconnect_or_a_revocation_stops_auto_connect_and_a_lapse_does_not() {
    use simple_issue_tracker_relay_lib::runtime::deployments::auto_connect;

    let app = boot().await;
    assert!(auto_connect(app.ctx.as_ref(), A).unwrap());
    app.lifecycle.lease_expired(A).await;
    assert!(auto_connect(app.ctx.as_ref(), A).unwrap(), "a lapse is not an ending");

    app.lifecycle.logout(A).await;
    assert!(!auto_connect(app.ctx.as_ref(), A).unwrap());
    assert!(auto_connect(app.ctx.as_ref(), B).unwrap(), "the other server is untouched");

    let app = boot().await;
    app.lifecycle.device_revoked(B).await;
    assert!(!auto_connect(app.ctx.as_ref(), B).unwrap(), "revoked on the server");

    let app = boot().await;
    app.lifecycle.org_access_lost(A).await;
    assert!(!auto_connect(app.ctx.as_ref(), A).unwrap());
}
