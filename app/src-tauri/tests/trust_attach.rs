//! P2. Who gets this computer's agent: the trust decision (T1, T2) from a window's commit to a sealed
//! command, through the pieces the three agent commands are made of — `window_login::record_commit` →
//! `agent_document` → `agent_window::decide` → `attach_window` → `frame_allowed` →
//! `transport::local::relay_from_window`. These stand in for the design's manual check until the
//! chat screen exists (T1 in P6, T2 in P7).
//!
//! The Standalone server is a `/bin/sh` script speaking the run contract's stdout and stdin lines,
//! started by the real `Supervisor`; its `ready` line is the one the current `Ready` parses.
//!
//! Commits go through the same hook the app installs (`lib.rs`: `window_login::on_document_gone` →
//! `agent_window::end_window`), on every transport a test started. Labels are unique per test, since
//! `window_login` is process-wide.

#![cfg(unix)]

mod common;

#[cfg(feature = "standalone")]
use std::os::unix::fs::PermissionsExt;
use std::sync::{Arc, Mutex, OnceLock};
#[cfg(feature = "standalone")]
use std::time::Duration;

use common::{open_sealed, FrameSpec, Reply, TestBrowser};

use ari_base_lib::transport::session::SESSION_HEADER;
use ari_base_lib::crypto::keys::public_to_jwk;
use ari_base_lib::crypto::session::SessionKeys;
use ari_base_lib::runtime::commands::{
    BackendFuture, BackendRequest, CommandBackend, CommandCore, RegistryScope, ScopeCheck,
};
use ari_base_lib::runtime::context::RuntimeContext;
use ari_base_lib::runtime::origins::{self, BUNDLED_ORIGIN};
use ari_base_lib::runtime::test_ctx::InMemoryRuntimeContext;
use ari_base_lib::shell::agent_window::{
    self, attach_window, decide, frame_allowed, Refusal, Trust, WindowPairing,
};
use ari_base_lib::shell::window_login::{agent_document, record_commit, on_bundled_page};
#[cfg(feature = "standalone")]
use ari_base_lib::standalone::server::{ServerSpec, Status, Supervisor};
use ari_base_lib::transport::local::{relay_from_window, LocalTransport};
use ari_base_lib::transport::{
    ApprovedBrowsers, InMemoryHost, LocalTransportConfig, LocalTransportHandle, TransportHost,
    WindowApproval,
};
use tauri::Url;

const BUNDLED_PAGE: &str = "tauri://localhost/agent.html";
/// Windows that take the agent at T1, one per test: server windows where the `servers` module is on,
/// as these tests were written, and the app's own windows in a build without it. The agent, settings
/// and chat windows take it, so without `servers` the tests take [`one_at_a_time`] to keep their
/// commits apart.
#[cfg(feature = "servers")]
const T1_WINDOWS: [&str; 3] = ["server-701", "server-703", "server-704"];
#[cfg(not(feature = "servers"))]
const T1_WINDOWS: [&str; 3] = ["agent", "settings", "chat"];

/// Held by each test that commits into a `T1_WINDOWS` window.
fn one_at_a_time() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}
/// What a T1 window sent to someone else's server is refused with: not trusted in a server window,
/// and not a window that shows servers at all without that module.
#[cfg(feature = "servers")]
const ON_ANOTHER_SERVER: Refusal = Refusal::NotTrusted;
#[cfg(not(feature = "servers"))]
const ON_ANOTHER_SERVER: Refusal = Refusal::NotServerWindow;
const BROWSER_KEY: &str = "brw_trust0000000000000000";
const CLIENT_REQUEST_ID: &str = "req_8Tdjvus_SJ8G80rLWleiEA";

// ---------------------------------------------------------------------------
// The app under test
// ---------------------------------------------------------------------------

/// A backend that runs nothing and remembers who asked for what.
#[derive(Default)]
struct RecordingBackend {
    ran: Mutex<Vec<(String, String)>>,
    /// The account each command's sending key acts as (`BackendRequest::principal`).
    principals: Mutex<Vec<Option<String>>>,
}

impl RecordingBackend {
    /// `(origin, command type)` per command that reached it. (v1 recorded the account too; protocol
    /// v2 has one account, `LOCAL_ACCOUNT`, and no per-request field for it — plan P3 §2.6.)
    fn ran(&self) -> Vec<(String, String)> {
        self.ran.lock().unwrap().clone()
    }
}

impl CommandBackend for RecordingBackend {
    fn run<'a>(&'a self, request: BackendRequest) -> BackendFuture<'a, Result<serde_json::Value, String>> {
        Box::pin(async move {
            self.ran.lock().unwrap().push((
                request.deployment_id.clone(),
                request.command.type_name().to_string(),
            ));
            self.principals.lock().unwrap().push(request.principal.clone());
            Ok(serde_json::json!({ "ran": request.command.type_name() }))
        })
    }
}

/// Every transport a test started, for the document-gone hook.
fn transports() -> &'static Mutex<Vec<Arc<LocalTransport>>> {
    static ALL: OnceLock<Mutex<Vec<Arc<LocalTransport>>>> = OnceLock::new();
    ALL.get_or_init(Default::default)
}

/// What `lib.rs` wires: a document that is gone takes its window's approval and sessions with it.
fn install_document_gone_hook() {
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(|| {
        ari_base_lib::shell::window_login::on_document_gone(|label| {
            for transport in transports().lock().unwrap().iter() {
                agent_window::end_window(transport, label);
            }
        });
    });
}

struct App {
    ctx: Arc<InMemoryRuntimeContext>,
    browsers: Arc<ApprovedBrowsers>,
    handle: LocalTransportHandle,
    backend: Arc<RecordingBackend>,
    device_public: p256::ecdsa::VerifyingKey,
}

impl App {
    /// An empty store (no server registered), the loopback listener with this install's identity,
    /// and the command core over the scope the app runs.
    fn boot() -> App {
        App::boot_on(InMemoryHost::new())
    }

    /// [`boot`](App::boot) with the guard told what `lib.rs` tells it: a session is served while its
    /// deployment is the bundled pseudo-origin or `supervisor`'s running origin.
    #[cfg(feature = "standalone")]
    fn boot_live(supervisor: &Arc<Supervisor>) -> App {
        let supervisor = Arc::clone(supervisor);
        App::boot_on(InMemoryHost::new().with_standalone_liveness(Arc::new(move |origin: &str| {
            supervisor.is_live_origin(origin)
        })))
    }

    fn boot_on(host: InMemoryHost) -> App {
        install_document_gone_hook();
        let ctx = Arc::new(InMemoryRuntimeContext::new());
        let browsers = Arc::new(ApprovedBrowsers::new());
        let backend = Arc::new(RecordingBackend::default());
        let scope = Arc::new(RegistryScope::new(
            ctx.clone() as Arc<dyn RuntimeContext>,
            Arc::clone(&browsers),
        ));
        let core = Arc::new(CommandCore::new(
            ctx.clone() as Arc<dyn RuntimeContext>,
            scope as Arc<dyn ScopeCheck>,
            backend.clone() as Arc<dyn CommandBackend>,
        ));
        let handle = ari_base_lib::transport::start(
            LocalTransportConfig {
                port: 0,
                bind_v6: false,
                long_poll_ms: 300,
                ..LocalTransportConfig::default()
            },
            Arc::new(host) as Arc<dyn TransportHost>,
            Arc::clone(&browsers),
        )
        .expect("start the loopback transport");
        let device_public = common::install_device_identity(&handle);
        assert!(handle.attach_core(core));
        transports().lock().unwrap().push(Arc::clone(handle.transport()));
        App { ctx, browsers, handle, backend, device_public }
    }

    fn transport(&self) -> &LocalTransport {
        self.handle.transport()
    }

    /// `agent_window_attach`, for the document the gate stamps now: `decide` on what the window
    /// system says, then `attach_window`.
    fn attach(
        &self,
        label: &str,
        own_standalone: bool,
        browser: &TestBrowser,
    ) -> Result<((String, u64), WindowPairing), Refusal> {
        let document = agent_document(label).ok_or(Refusal::NotServerWindow)?;
        let trust = decide(label, &document, on_bundled_page(label), own_standalone, false)?;
        let pairing = attach_window(
            self.transport(),
            self.ctx.as_ref(),
            label,
            &document,
            trust,
            None,
            BROWSER_KEY,
            &browser.identity_jwk(),
        )?;
        Ok((document, pairing))
    }

    /// `agent_loopback_frame`: `frame_allowed` for the stamped document, then the relay.
    async fn frame(
        &self,
        label: &str,
        document: &(String, u64),
        own_standalone: bool,
        method: &str,
        path: &str,
        session: &str,
        body: Option<String>,
    ) -> Result<Reply, Refusal> {
        frame_allowed(self.transport(), label, document, on_bundled_page(label), own_standalone, None)?;
        let reply = relay_from_window(
            Arc::clone(self.handle.transport()),
            &document.0,
            method,
            path,
            &[
                (SESSION_HEADER.to_string(), session.to_string()),
                ("Content-Type".to_string(), "application/json".to_string()),
            ],
            body,
        )
        .await
        .expect("relayed");
        Ok(Reply { status: reply.status, headers: Vec::new(), body: reply.body })
    }

    /// `GET /v1/capabilities` on the loopback socket itself, as a page served from `origin` sends it.
    #[cfg(feature = "standalone")]
    async fn direct(&self, origin: &str, session: &str) -> u16 {
        let port = self.handle.transport().guard.config().port;
        common::send(port, "GET", "/v1/capabilities", &common::json_headers(origin, Some(session)), None)
            .await
            .status
    }

    fn deployment_row(&self, origin: &str) -> Option<origins::OriginRecord> {
        origins::get(self.ctx.as_ref(), origin).ok()
    }
}

fn commit(label: &str, url: &str) {
    let url = Url::parse(url).unwrap();
    record_commit(label, &url, ari_base_lib::shell::pages::is_picker_url(&url));
}

/// A sealed `conversation.start` for `pairing`, as the page sends it.
fn start_frame(app: &App, pairing: &WindowPairing, browser: &TestBrowser, keys: &SessionKeys, conversation: &str) -> String {
    let command_id = "cmd_zGXqvyeSkOnjFVYyQRmpxw";
    let spec = FrameSpec::new(
        &pairing.deployment_id,
        &pairing.browser_key_id,
        &pairing.device_id,
        conversation,
        command_id,
        CLIENT_REQUEST_ID,
        1,
        app.handle.transport().host.now_ms(),
    );
    let inner = serde_json::json!({
        "type": "conversation.start",
        "commandId": command_id,
        "clientRequestId": CLIENT_REQUEST_ID,
        "conversationId": conversation,
        "generation": 1,
        "issuedAtMs": 1,
        "expectedRevision": null,
        "workspaceId": "wks_1",
        "runnerId": "rnr_claude",
        "model": "sonnet",
        "mode": "default",
        "title": "토큰 만료 재로그인",
    });
    serde_json::to_string(&common::seal(&spec, keys, &browser.identity, &inner)).unwrap()
}

// ---------------------------------------------------------------------------
// The Standalone server
// ---------------------------------------------------------------------------

/// `/bin/sh` speaking the run contract: the `ready` line the current `Ready` parses, on `port`, then
/// stdin until `stop`, which it takes a moment over so a test can see the stop under way.
#[cfg(feature = "standalone")]
fn fake_standalone(dir: &std::path::Path, port: u16) -> ServerSpec {
    let ready = format!(
        r#"{{"event":"ready","contract":1,"version":"0.1.0","origin":"http://127.0.0.1:{port}","port":{port},"portChanged":false,"pid":1,"dataDir":"/d","logFile":"/l"}}"#
    );
    let script = dir.join("standalone.sh");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\necho '{ready}'\nwhile read -r line; do\n  case \"$line\" in\n    *'\"cmd\":\"stop\"'*) sleep 1; echo '{{\"event\":\"stopped\"}}'; exit 0 ;;\n  esac\ndone\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    ServerSpec {
        node: "/bin/sh".into(),
        script,
        data_dir: dir.join("data"),
        port: None,
    }
}

#[cfg(feature = "standalone")]
async fn live_standalone(dir: &std::path::Path, port: u16) -> (Arc<Supervisor>, String) {
    let supervisor = Arc::new(Supervisor::new());
    let ready = supervisor.start(fake_standalone(dir, port)).await.expect("the child is ready");
    assert_eq!(ready.origin, format!("http://127.0.0.1:{port}"));
    assert!(supervisor.is_live_origin(&ready.origin));
    (supervisor, ready.origin)
}

// ---------------------------------------------------------------------------
// End to end
// ---------------------------------------------------------------------------

/// T1: the app's own page in a server window attaches with no server, no registration and no
/// question, opens a session through the window relay, and a sealed `conversation.start` reaches
/// the backend under the pseudo-origin.
#[tokio::test]
async fn a_bundled_page_attaches_at_t1_and_opens_a_session_through_the_window_relay() {
    let app = App::boot();
    let browser = TestBrowser::new();
    let _serial = one_at_a_time();
    let label = T1_WINDOWS[0];
    commit(label, BUNDLED_PAGE);

    let (document, pairing) = app.attach(label, false, &browser).expect("attached at T1");
    assert_eq!(document.0, BUNDLED_ORIGIN);
    assert_eq!(pairing.deployment_id, BUNDLED_ORIGIN);
    assert_eq!(pairing.loopback_port, app.handle.port());
    assert_eq!(pairing.device_public_jwk, public_to_jwk(&p256::PublicKey::from(&app.device_public)));
    assert_eq!(app.browsers.window_approval(label).map(|w| w.epoch), Some(document.1));
    let row = app.deployment_row(BUNDLED_ORIGIN).expect("the pseudo-origin has its row");
    assert_eq!(row.label, env!("BRAND_PRODUCT_NAME"));

    frame_allowed(app.transport(), label, &document, on_bundled_page(label), false, None).expect("frames may go");
    let (session, keys) = common::open_session_over_relay(
        &app.handle,
        &browser,
        BUNDLED_ORIGIN,
        BROWSER_KEY,
        &pairing.pairing_id,
    )
    .await;

    let conversation = "conv_t1t1t1t1t1t1t1t1t1t1t1";
    let body = start_frame(&app, &pairing, &browser, &keys, conversation);
    let reply = app
        .frame(label, &document, false, "POST", &format!("/v1/conversations/{conversation}/commands"), &session, Some(body))
        .await
        .expect("the frame is allowed");
    let event = open_sealed(&keys, &reply);
    assert_eq!(event["type"], "command.completed", "{event}");
    assert_eq!(
        app.backend.ran(),
        vec![(BUNDLED_ORIGIN.to_string(), "conversation.start".to_string())]
    );
}

/// T2: a server window on the live Standalone child's `ready.origin` attaches, opens a session
/// through the relay, and its `conversation.start` reaches the backend under that origin.
#[cfg(feature = "standalone")]
#[tokio::test]
async fn a_window_on_the_live_standalone_origin_attaches_at_t2_and_opens_a_session_through_the_window_relay() {
    let dir = tempfile::tempdir().unwrap();
    let (supervisor, origin) = live_standalone(dir.path(), 23471).await;
    let app = App::boot();
    let browser = TestBrowser::new();
    let label = "server-702";
    commit(label, &format!("{origin}/acme/issues"));

    let own = supervisor.is_live_origin(&origin);
    let (document, pairing) = app.attach(label, own, &browser).expect("attached at T2");
    assert_eq!(document.0, origin);
    assert_eq!(pairing.deployment_id, origin);
    let row = app.deployment_row(&origin).expect("the child's origin has its row");
    assert_eq!(row.label, ari_base_lib::standalone::entry_label());

    let (session, keys) =
        common::open_session_over_relay(&app.handle, &browser, &origin, BROWSER_KEY, &pairing.pairing_id).await;
    let conversation = "conv_t2t2t2t2t2t2t2t2t2t2t2";
    let body = start_frame(&app, &pairing, &browser, &keys, conversation);
    let own = supervisor.is_live_origin(&origin);
    let reply = app
        .frame(label, &document, own, "POST", &format!("/v1/conversations/{conversation}/commands"), &session, Some(body))
        .await
        .expect("the frame is allowed");
    assert_eq!(open_sealed(&keys, &reply)["type"], "command.completed");
    assert_eq!(
        app.backend.ran(),
        vec![(origin.clone(), "conversation.start".to_string())]
    );
    supervisor.stop().await;
}

// ---------------------------------------------------------------------------
// Refusals
// ---------------------------------------------------------------------------

/// A bundled page that navigates to a server: the commit ends its approval and sessions, the old
/// document's frames are refused, and the window on the server is not T1.
#[tokio::test]
async fn a_bundled_window_that_navigates_to_a_server_loses_its_approval() {
    let app = App::boot();
    let browser = TestBrowser::new();
    let _serial = one_at_a_time();
    let label = T1_WINDOWS[1];
    commit(label, BUNDLED_PAGE);
    let (document, pairing) = app.attach(label, false, &browser).expect("attached at T1");
    let (session, _keys) =
        common::open_session_over_relay(&app.handle, &browser, BUNDLED_ORIGIN, BROWSER_KEY, &pairing.pairing_id).await;
    let reply = app.frame(label, &document, false, "GET", "/v1/capabilities", &session, None).await.unwrap();
    assert_eq!(reply.status, 200, "{}", reply.body);

    commit(label, "https://issue.example.com/acme");
    assert!(app.browsers.window_approval(label).is_none(), "the approval went with the document");
    assert_eq!(
        app.frame(label, &document, false, "GET", "/v1/capabilities", &session, None).await.err(),
        Some(Refusal::DocumentChanged)
    );
    // And the session itself is gone, whatever reaches the port.
    let direct = relay_from_window(
        Arc::clone(app.handle.transport()),
        BUNDLED_ORIGIN,
        "GET",
        "/v1/capabilities",
        &[(SESSION_HEADER.to_string(), session.clone())],
        None,
    )
    .await
    .unwrap();
    assert_ne!(direct.status, 200);

    // Attaching again from the server's page is not T1, and the old document cannot attach.
    let now = agent_document(label).unwrap();
    assert_eq!(now.0, "https://issue.example.com");
    assert_eq!(decide(label, &now, on_bundled_page(label), false, false), Err(ON_ANOTHER_SERVER));
    assert_eq!(decide(label, &document, on_bundled_page(label), false, false), Err(Refusal::NotServerWindow));
    assert_eq!(app.attach(label, false, &TestBrowser::new()).err(), Some(ON_ANOTHER_SERVER));
    assert_eq!(
        attach_window(app.transport(), app.ctx.as_ref(), label, &document, Trust::Bundled, None, BROWSER_KEY, &browser.identity_jwk())
            .err(),
        Some(Refusal::DocumentChanged)
    );
    assert!(app.browsers.window_approval(label).is_none());
}

/// An attach that read the document before a reload is refused and leaves nothing behind.
#[tokio::test]
async fn an_attach_for_an_earlier_document_is_refused() {
    let app = App::boot();
    let browser = TestBrowser::new();
    let _serial = one_at_a_time();
    let label = T1_WINDOWS[2];
    commit(label, BUNDLED_PAGE);
    let earlier = agent_document(label).unwrap();
    let trust = decide(label, &earlier, on_bundled_page(label), false, false).unwrap();
    commit(label, BUNDLED_PAGE);
    assert_ne!(agent_document(label), Some(earlier.clone()), "a reload is a new document");

    assert_eq!(
        attach_window(app.transport(), app.ctx.as_ref(), label, &earlier, trust, None, BROWSER_KEY, &browser.identity_jwk())
            .err(),
        Some(Refusal::DocumentChanged)
    );
    assert!(app.browsers.window_approval(label).is_none(), "nothing installed");
    assert_eq!(app.browsers.window_count(), 0);
    assert_eq!(
        frame_allowed(app.transport(), label, &earlier, on_bundled_page(label), false, None),
        Err(Refusal::DocumentChanged)
    );
}

/// With the Standalone child running, any other origin is refused: an https server, and a loopback
/// origin on another port. An approval made for one some other way still relays nothing.
#[cfg(feature = "standalone")]
#[tokio::test]
async fn an_origin_that_is_not_the_standalone_child_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let (supervisor, origin) = live_standalone(dir.path(), 23472).await;
    let app = App::boot();
    let browser = TestBrowser::new();

    for (label, url) in [
        ("server-705", "https://issue.example.com/acme"),
        ("server-706", "http://127.0.0.1:23473/acme"),
        ("server-707", "http://localhost:23472/acme"),
    ] {
        commit(label, url);
        let document = agent_document(label).unwrap();
        assert_ne!(document.0, origin);
        let own = supervisor.is_live_origin(&document.0);
        assert!(!own, "{url}");
        assert_eq!(decide(label, &document, on_bundled_page(label), own, false), Err(Refusal::NotTrusted), "{url}");
        assert_eq!(app.attach(label, own, &browser).err(), Some(Refusal::NotTrusted), "{url}");
        assert!(app.deployment_row(&document.0).is_none(), "{url}: no row");

        app.browsers
            .approve_window(WindowApproval {
                label: label.to_string(),
                epoch: document.1,
                entry: browser.approval(&document.0, BROWSER_KEY, "win_x", "dev_x"),
            })
            .unwrap();
        assert_eq!(
            frame_allowed(app.transport(), label, &document, on_bundled_page(label), own, None),
            Err(Refusal::NotTrusted),
            "{url}: checked on every frame"
        );
    }
    supervisor.stop().await;
}

/// The child stopping — under way, then done — refuses a new attach and the next frame of a session
/// that was open.
#[cfg(feature = "standalone")]
#[tokio::test]
async fn when_the_standalone_child_is_gone_its_window_cannot_attach_or_relay() {
    let dir = tempfile::tempdir().unwrap();
    let (supervisor, origin) = live_standalone(dir.path(), 23474).await;
    let app = App::boot_live(&supervisor);
    let browser = TestBrowser::new();
    let label = "server-708";
    commit(label, &origin);
    let (document, pairing) = app.attach(label, supervisor.is_live_origin(&origin), &browser).expect("T2");
    let (session, _keys) =
        common::open_session_over_relay(&app.handle, &browser, &origin, BROWSER_KEY, &pairing.pairing_id).await;
    let own = supervisor.is_live_origin(&origin);
    let reply = app.frame(label, &document, own, "GET", "/v1/capabilities", &session, None).await.unwrap();
    assert_eq!(reply.status, 200, "{}", reply.body);
    assert_eq!(app.direct(&origin, &session).await, 200, "a T2 page may also use the socket itself");

    // The stop is under way: the child still holds its origin, and is already nobody's to attach to.
    let mut status = supervisor.subscribe();
    let stopping = {
        let supervisor = Arc::clone(&supervisor);
        tokio::spawn(async move { supervisor.stop().await })
    };
    tokio::time::timeout(Duration::from_secs(5), status.wait_for(|s| matches!(s, Status::Stopping)))
        .await
        .unwrap()
        .unwrap();
    assert!(supervisor.is_origin(&origin), "the process is still there");
    let own = supervisor.is_live_origin(&origin);
    assert!(!own);
    assert_eq!(decide(label, &document, on_bundled_page(label), own, false), Err(Refusal::NotTrusted));
    assert_eq!(
        app.frame(label, &document, own, "GET", "/v1/capabilities", &session, None).await.err(),
        Some(Refusal::NotTrusted)
    );
    assert_eq!(app.direct(&origin, &session).await, 403, "nor on the socket");

    stopping.await.unwrap();
    assert_eq!(supervisor.status(), Status::Stopped);
    let own = supervisor.is_live_origin(&origin);
    assert!(!own);
    assert_eq!(app.attach(label, own, &TestBrowser::new()).err(), Some(Refusal::NotTrusted));
    assert_eq!(
        app.frame(label, &document, own, "GET", "/v1/capabilities", &session, None).await.err(),
        Some(Refusal::NotTrusted),
        "the open session's next frame"
    );
    assert_eq!(app.direct(&origin, &session).await, 403, "the open session's next request on the socket");
}

/// P2 verify T-2. A T2 page is an `http://127.0.0.1` page, so it can reach the loopback socket
/// directly, not only through the window relay `frame_allowed` guards. The socket refuses the open
/// session as soon as the child stops — the guard asks the same liveness `lib.rs` wires
/// (`transport::deployment_live`), on every request — with no `end_origin` having run.
#[cfg(feature = "standalone")]
#[tokio::test]
async fn the_socket_refuses_a_standalone_session_once_the_child_stops_without_end_origin() {
    let dir = tempfile::tempdir().unwrap();
    let (supervisor, origin) = live_standalone(dir.path(), 23491).await;
    let app = App::boot_live(&supervisor);
    let browser = TestBrowser::new();
    let label = "server-791";
    commit(label, &origin);
    let (document, pairing) = app.attach(label, supervisor.is_live_origin(&origin), &browser).expect("T2");
    let (session, _keys) =
        common::open_session_over_relay(&app.handle, &browser, &origin, BROWSER_KEY, &pairing.pairing_id).await;
    assert_eq!(app.direct(&origin, &session).await, 200);
    supervisor.stop().await;
    let own = supervisor.is_live_origin(&origin);
    assert!(!own);
    assert_eq!(
        app.frame(label, &document, own, "GET", "/v1/capabilities", &session, None).await.err(),
        Some(Refusal::NotTrusted),
        "the relay refuses"
    );
    assert!(app.browsers.window_approval(label).is_some(), "nothing called end_origin");
    assert_eq!(app.direct(&origin, &session).await, 403, "the direct socket refuses too");
    // The app's own page is not a Standalone origin and keeps its sessions.
    assert!(ari_base_lib::transport::deployment_live(BUNDLED_ORIGIN, &|_: &str| false, &|_: &str| false));
}

/// P2 verify T-1. `http://tauri.localhost` is where WebView2 (Windows) serves the bundle; on macOS
/// and Linux the bundle is `tauri://localhost` and `http://tauri.localhost` is a network host.
#[test]
fn http_tauri_localhost_is_the_bundle_only_on_windows() {
    let url = Url::parse("http://tauri.localhost/agent.html").unwrap();
    let bundled = ari_base_lib::shell::pages::is_bundled_page(&url);
    assert_eq!(bundled, cfg!(windows));
    assert!(ari_base_lib::shell::pages::is_bundled_page(&Url::parse(BUNDLED_PAGE).unwrap()));
}

/// T1 and T2 answer the page in the shape it keeps as `PairedDevice`, from the same device.
#[cfg(feature = "standalone")]
#[tokio::test]
async fn the_attach_answer_has_the_same_shape_at_both_levels() {
    let dir = tempfile::tempdir().unwrap();
    let (supervisor, origin) = live_standalone(dir.path(), 23475).await;
    let app = App::boot();

    commit("server-709", BUNDLED_PAGE);
    let (_, bundled) = app.attach("server-709", false, &TestBrowser::new()).unwrap();
    commit("server-710", &origin);
    let (_, standalone) = app.attach("server-710", supervisor.is_live_origin(&origin), &TestBrowser::new()).unwrap();

    let keys = |pairing: &WindowPairing| {
        let value = serde_json::to_value(pairing).unwrap();
        let mut keys: Vec<String> = value.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        keys
    };
    let expected = ["browserKeyId", "deploymentId", "deviceId", "devicePublicJwk", "loopbackPort", "pairingId"];
    assert_eq!(keys(&bundled), expected);
    assert_eq!(keys(&standalone), expected);
    assert_eq!(bundled.device_id, standalone.device_id, "one install, one device");
    assert!(bundled.device_id.starts_with("dev_") && bundled.device_id.len() == 26);
    assert!(bundled.pairing_id.starts_with("win_") && standalone.pairing_id.starts_with("win_"));
    assert_ne!(bundled.pairing_id, standalone.pairing_id);
    supervisor.stop().await;
}

/// The runner guide, confirmation, log and external windows take no agent, whatever page is in them — and an
/// approval made for one some other way relays nothing.
#[tokio::test]
async fn a_bundled_page_in_a_window_that_takes_no_agent_is_refused() {
    let app = App::boot();
    let browser = TestBrowser::new();
    for label in ["guide", "confirm", "logs", "ext-1"] {
        commit(label, BUNDLED_PAGE);
        assert!(on_bundled_page(label), "{label}");
        let document = agent_document(label).unwrap();
        assert_eq!(document.0, BUNDLED_ORIGIN);
        assert_eq!(decide(label, &document, true, false, false), Err(Refusal::NotServerWindow), "{label}");
        assert_eq!(app.attach(label, false, &browser).err(), Some(Refusal::NotServerWindow), "{label}");

        app.browsers
            .approve_window(WindowApproval {
                label: label.to_string(),
                epoch: document.1,
                entry: browser.approval(BUNDLED_ORIGIN, &format!("brw_{label}"), "win_x", "dev_x"),
            })
            .unwrap();
        assert_eq!(
            frame_allowed(app.transport(), label, &document, true, false, None),
            Err(Refusal::NotServerWindow),
            "{label}: checked on every frame"
        );
    }
    assert!(app.deployment_row(BUNDLED_ORIGIN).is_none(), "nothing was attached");
}

/// The small chat window the app's feature opens takes the agent at T1 as the feature's window does —
/// on a bundled page, committed in its own window and no other.
#[test]
fn the_chat_window_takes_the_agent_on_a_bundled_page_only() {
    let _one = one_at_a_time();
    let label = "chat";
    commit(label, "tauri://localhost/chat.html");
    let document = agent_document(label).unwrap();
    assert_eq!(document.0, BUNDLED_ORIGIN);
    assert_eq!(decide(label, &document, true, false, false), Ok(Trust::Bundled));
    assert_eq!(decide(label, &document, false, false, false), Err(Refusal::NotServerWindow));
    assert_eq!(decide("chat-2", &document, true, false, false), Err(Refusal::NotServerWindow));
    ari_base_lib::shell::window_login::forget_window(label);
}


// ---------------------------------------------------------------------------
// T3: a server the app's feature trusts, through a fake provider
// ---------------------------------------------------------------------------

/// The app's feature's rules for other servers (`shell::server_trust::ServerTrust`), reduced to the
/// part the base asks on every frame and every command: which `(origin, account)` connections stand.
/// The network half (`status`, `attach`, `enroll`, `retry`) is the provider's own and is not run here.
#[cfg(feature = "servers")]
mod fake_servers {
    use std::collections::HashSet;
    use std::sync::{Arc, Mutex};

    use ari_base_lib::runtime::toolhost::ToolHost;
    use ari_base_lib::shell::server_trust::{Answer, ServerGrant, ServerStep, ServerTrust, ServerWindow};
    use tauri::AppHandle;

    #[derive(Default)]
    pub struct FakeServers {
        pub held: Mutex<HashSet<(String, String)>>,
    }

    impl FakeServers {
        pub fn hold(&self, origin: &str, principal: &str) {
            self.held.lock().unwrap().insert((origin.into(), principal.into()));
        }
        pub fn drop_connection(&self, origin: &str, principal: &str) {
            self.held.lock().unwrap().remove(&(origin.to_string(), principal.to_string()));
        }
        fn manages(&self, origin: &str) -> bool {
            self.held.lock().unwrap().iter().any(|(o, _)| o == origin)
        }
    }

    impl ServerTrust for FakeServers {
        fn status<'a>(&'a self, _window: ServerWindow<'a>) -> Answer<'a, ServerStep> {
            Box::pin(async { Err("not_in_this_test") })
        }
        fn attach<'a>(&'a self, _window: ServerWindow<'a>) -> Answer<'a, ServerGrant> {
            Box::pin(async { Err("not_in_this_test") })
        }
        fn enroll<'a>(&'a self, _window: ServerWindow<'a>, _request: serde_json::Value) -> Answer<'a, serde_json::Value> {
            Box::pin(async { Err("not_in_this_test") })
        }
        fn retry<'a>(&'a self, _window: ServerWindow<'a>) -> Answer<'a, bool> {
            Box::pin(async { Ok(false) })
        }
        fn holds(&self, origin: &str, principal: &str) -> bool {
            self.held.lock().unwrap().contains(&(origin.to_string(), principal.to_string()))
        }
        fn live(&self, origin: &str) -> bool {
            self.manages(origin)
        }
        fn active(&self, origin: &str, principal: Option<&str>) -> bool {
            !self.manages(origin) || principal.is_some_and(|p| self.holds(origin, p))
        }
        fn tool_host(&self, _app: &AppHandle, _origin: &str) -> Option<Arc<dyn ToolHost>> {
            None
        }
        fn origin_removed(&self, _app: &AppHandle, _origin: &str) {}
    }
}

/// T3: a server window on a secure origin is trusted only on the feature's word that it holds the
/// window's account's connection; it attaches as that account, with the device id the server knows,
/// and every frame asks again — when the connection ends, the next frame is refused, and ending the
/// account's windows takes their approval.
#[cfg(feature = "servers")]
#[tokio::test]
async fn a_server_window_the_feature_holds_attaches_as_its_account_until_the_connection_ends() {
    use ari_base_lib::shell::server_trust::{ServerGrant, ServerTrust};
    let _one = one_at_a_time();
    const ORIGIN: &str = "https://servers.example.com";
    const ACCOUNT: &str = "account-a";
    let app = App::boot();
    let servers = fake_servers::FakeServers::default();
    let browser = TestBrowser::new();
    let label = "server-751";
    commit(label, &format!("{ORIGIN}/workspace"));
    let document = agent_document(label).expect("a server document");

    // Not held: refused, at attach and on a frame.
    assert_eq!(decide(label, &document, false, false, false), Err(Refusal::NotTrusted));
    assert_eq!(
        frame_allowed(app.transport(), label, &document, false, false, Some(&servers as &dyn ServerTrust)),
        Err(Refusal::NotTrusted)
    );

    // Held: T3, and only with the grant that names the account.
    servers.hold(ORIGIN, ACCOUNT);
    assert_eq!(decide(label, &document, false, false, true), Ok(Trust::Server));
    assert_eq!(
        attach_window(app.transport(), app.ctx.as_ref(), label, &document, Trust::Server, None, BROWSER_KEY, &browser.identity_jwk()).err(),
        Some(Refusal::NotTrusted),
        "T3 without the feature's grant"
    );
    let grant = ServerGrant { device_id: "dev_serverIssuedDeviceId00".into(), principal: ACCOUNT.into() };
    let pairing = attach_window(app.transport(), app.ctx.as_ref(), label, &document, Trust::Server, Some(&grant), BROWSER_KEY, &browser.identity_jwk())
        .expect("attached at T3");
    assert_eq!(pairing.device_id, grant.device_id, "the device id the server knows");
    let approval = app.browsers.window_approval(label).expect("approved");
    assert_eq!(approval.entry.principal, ACCOUNT);
    assert_eq!(app.deployment_row(ORIGIN).map(|r| r.trust_kind), Some(origins::TrustKind::Server));

    // A session and a start, recorded as the window's account.
    let (session, keys) = common::open_session_over_relay(&app.handle, &browser, ORIGIN, BROWSER_KEY, &pairing.pairing_id).await;
    frame_allowed(app.transport(), label, &document, false, false, Some(&servers)).expect("held: frames may go");
    let reply = relay_from_window(
        Arc::clone(app.handle.transport()),
        ORIGIN,
        "POST",
        "/v1/conversations/conv_serverWindowServerWin/commands",
        &[
            (SESSION_HEADER.to_string(), session.clone()),
            ("Content-Type".to_string(), "application/json".to_string()),
        ],
        Some(start_frame(&app, &pairing, &browser, &keys, "conv_serverWindowServerWin")),
    )
    .await
    .expect("relayed");
    let reply = Reply { status: reply.status, headers: Vec::new(), body: reply.body };
    assert_eq!(open_sealed(&keys, &reply)["type"], "command.completed");
    assert_eq!(*app.backend.principals.lock().unwrap(), vec![Some(ACCOUNT.to_string())]);

    // The connection ends: the next frame is refused, and the account's windows go.
    servers.drop_connection(ORIGIN, ACCOUNT);
    assert_eq!(frame_allowed(app.transport(), label, &document, false, false, Some(&servers)), Err(Refusal::NotTrusted));
    agent_window::end_principal_on(app.transport(), ORIGIN, ACCOUNT);
    assert!(app.browsers.window_approval(label).is_none());
    ari_base_lib::shell::window_login::forget_window(label);
}

/// A feature's grant that names no account, a blank one, or the app's own (`LOCAL_ACCOUNT`) is
/// refused: such a window would read every conversation that records no account as its own
/// (security review M3).
#[cfg(feature = "servers")]
#[tokio::test]
async fn a_grant_must_name_a_server_account() {
    use ari_base_lib::shell::server_trust::ServerGrant;
    let _one = one_at_a_time();
    const ORIGIN: &str = "https://servers-local.example.com";
    let app = App::boot();
    let browser = TestBrowser::new();
    let label = "server-752";
    commit(label, &format!("{ORIGIN}/workspace"));
    let document = agent_document(label).expect("a server document");
    for principal in ["", "  ", origins::LOCAL_ACCOUNT] {
        let grant = ServerGrant { device_id: "dev_serverIssuedDeviceId00".into(), principal: principal.into() };
        assert_eq!(
            attach_window(app.transport(), app.ctx.as_ref(), label, &document, Trust::Server, Some(&grant), BROWSER_KEY, &browser.identity_jwk()).err(),
            Some(Refusal::NotTrusted),
            "{principal:?}"
        );
    }
    assert!(app.browsers.window_approval(label).is_none());
    ari_base_lib::shell::window_login::forget_window(label);
}

/// A grant is for a T3 window only: a bundled window handed one is refused, and so is T1 for a
/// window that is not on a bundled page.
#[cfg(feature = "servers")]
#[tokio::test]
async fn a_grant_belongs_to_a_t3_window_only() {
    use ari_base_lib::shell::server_trust::ServerGrant;
    let _one = one_at_a_time();
    let app = App::boot();
    let browser = TestBrowser::new();
    let label = T1_WINDOWS[0];
    commit(label, BUNDLED_PAGE);
    let document = agent_document(label).unwrap();
    let grant = ServerGrant { device_id: "dev_serverIssuedDeviceId00".into(), principal: "account-a".into() };
    assert_eq!(
        attach_window(app.transport(), app.ctx.as_ref(), label, &document, Trust::Bundled, Some(&grant), BROWSER_KEY, &browser.identity_jwk()).err(),
        Some(Refusal::NotTrusted)
    );
    assert!(app.browsers.window_approval(label).is_none(), "nothing installed");
    let pairing = attach_window(app.transport(), app.ctx.as_ref(), label, &document, Trust::Bundled, None, BROWSER_KEY, &browser.identity_jwk())
        .expect("T1 as the app's own account");
    assert_eq!(app.browsers.window_approval(label).unwrap().entry.principal, origins::LOCAL_ACCOUNT);
    assert_ne!(pairing.device_id, grant.device_id);
    ari_base_lib::shell::window_login::forget_window(label);
}

/// The lease gate a feature with servers installs (`ServerLeaseGate`): new work on a server it
/// manages needs that account's own connection, and an origin it does not manage is not its to stop.
/// The guard serves an origin the feature holds a connection to, and the app's own origin always.
#[cfg(feature = "servers")]
#[test]
fn the_features_lease_answers_per_account_and_the_guard_serves_what_it_holds() {
    use ari_base_lib::auth::LeaseGate;
    use ari_base_lib::shell::server_trust::{ServerLeaseGate, ServerTrust};
    const ORIGIN: &str = "https://servers.example.com";
    let servers: &'static fake_servers::FakeServers = Box::leak(Box::default());
    servers.hold(ORIGIN, "account-a");
    let gate = ServerLeaseGate(servers);
    assert!(gate.is_active(ORIGIN, Some("account-a")));
    assert!(!gate.is_active(ORIGIN, Some("account-b")), "another account's connection does not count");
    assert!(!gate.is_active(ORIGIN, None));
    assert!(gate.is_active(BUNDLED_ORIGIN, Some(origins::LOCAL_ACCOUNT)), "not the feature's origin");

    let live = |origin: &str| ari_base_lib::transport::deployment_live(origin, &|_: &str| false, &|o: &str| servers.live(o));
    assert!(live(ORIGIN));
    assert!(live(BUNDLED_ORIGIN));
    assert!(!live("https://other.example.com"));
}
