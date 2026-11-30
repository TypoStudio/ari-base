//! The Standalone add-on: the app's server (`server/`) on this computer, as a child process.
//!
//! `package` puts the server package on disk, `server` runs it and speaks the run contract, and this
//! module ties them to the app: the server list entry, the windows' login, and what the user is told
//! when something goes wrong.
//!
//! **When it runs.** Installed means started with the app. Starting is also what the picker asks for
//! if the user opens the entry while it is down (a crash, or 정지). There is no separate on/off
//! switch: 정지 lasts until the app next starts.
//!
//! **Trust.** The server's origin is the app's own child's `ready` line, compared exactly. It counts
//! as confirmed, and its windows get a token this app signs, only while that child is the one holding
//! the port. See `is_own_origin`.

pub mod commands;
pub mod package;
pub mod release;
pub mod server;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tauri::{AppHandle, Manager};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};

use crate::runtime::toolhost::{mcp_http, ToolError, ToolHost};
use crate::runtime::SharedRuntime;
use crate::shell::{menu, servers, window_login};

use package::{Layout, PackageError, Progress};
use server::{Audience, Ready, ServerSpec, StartError, Status, Supervisor};

/// How long the app waits for a server still shutting down (an update's restart) before giving up.
const LOCKED_RETRIES: u32 = 5;
const LOCKED_RETRY_DELAY: Duration = Duration::from_secs(2);
/// A restart usually takes a second or two; past this the saved tabs come back without it.
const RESTORE_WAIT: Duration = Duration::from_secs(20);
/// The page asks each time it opens; the release is only asked this often, unless told to.
const UPDATE_CHECK_EVERY: Duration = Duration::from_secs(3600);

pub type SharedStandalone = Arc<Standalone>;

pub struct Standalone {
    pub supervisor: Arc<Supervisor>,
    pub layout: Layout,
    /// Keeps one `ensure_started` going at a time.
    start_lock: tokio::sync::Mutex<()>,
    installing: AtomicBool,
    /// A deletion is under way. Excludes installs and starts, which `commands` holds to by claiming it.
    deleting: AtomicBool,
    progress: Mutex<Option<Progress>>,
    /// Stops a download in progress.
    cancel: Arc<AtomicBool>,
    checked: Mutex<release::Checked>,
    update_checked: Mutex<Option<Instant>>,
    /// Why the last install or deletion failed, for a page opened again after it. Until the next one.
    last_failure: Mutex<Option<commands::Failure>>,
    /// The tool host for the server's origin (plan P4 §1.3), made once per origin so its MCP
    /// session is initialised once. It holds no credential: every request asks the supervisor.
    tool_host: Mutex<Option<(String, Arc<dyn ToolHost>)>>,
}

impl Standalone {
    pub fn new(layout: Layout) -> Self {
        Standalone {
            supervisor: Arc::new(Supervisor::new()),
            layout,
            start_lock: tokio::sync::Mutex::new(()),
            installing: AtomicBool::new(false),
            deleting: AtomicBool::new(false),
            progress: Mutex::new(None),
            cancel: Arc::new(AtomicBool::new(false)),
            checked: Mutex::new(release::Checked::NotYet),
            update_checked: Mutex::new(None),
            last_failure: Mutex::new(None),
            tool_host: Mutex::new(None),
        }
    }
}

fn tr<'a>(ko: &'a str, en: &'a str) -> &'a str {
    if menu::menu_in_korean() {
        ko
    } else {
        en
    }
}

/// What the server list calls it.
pub fn entry_label() -> &'static str {
    tr("내 컴퓨터", "My Computer")
}

fn standalone(app: &AppHandle) -> Option<SharedStandalone> {
    app.try_state::<SharedStandalone>().map(|s| s.inner().clone())
}

/// The signing key the app's own updates are checked with. Absent means nothing can be verified, so
/// nothing is downloaded.
fn updater_public_key(app: &AppHandle) -> Option<String> {
    let key = app.config().plugins.0.get("updater")?.get("pubkey")?.as_str()?;
    (!key.trim().is_empty()).then(|| key.to_string())
}

fn update_check_due(last: Option<Instant>, now: Instant) -> bool {
    last.is_none_or(|at| now.duration_since(at) >= UPDATE_CHECK_EVERY)
}

/// Whether `origin` is the Standalone server this app is running right now.
pub fn is_own_origin(app: &AppHandle, origin: &str) -> bool {
    standalone(app).is_some_and(|s| s.supervisor.is_origin(origin))
}

/// Whether `origin` is the Standalone server this app is running right now, and not stopping
/// (`Supervisor::is_live_origin`). The T2 fact an app window's agent connection is decided on.
pub fn is_live_origin(app: &AppHandle, origin: &str) -> bool {
    standalone(app).is_some_and(|s| s.supervisor.is_live_origin(origin))
}

/// A fresh token for the server's pages, when `origin` is the running server's.
pub fn token_for<R: tauri::Runtime>(
    manager: &impl Manager<R>,
    origin: &str,
) -> Option<String> {
    let state = manager.try_state::<SharedStandalone>()?;
    state.supervisor.is_origin(origin).then(|| state.supervisor.sign_token(Audience::Web))?
}

/// The origin of the server this app is running now, while it runs (not starting or stopping).
pub fn live_origin(app: &AppHandle) -> Option<String> {
    let state = standalone(app)?;
    let origin = state.supervisor.ready()?.origin;
    state.supervisor.is_live_origin(&origin).then_some(origin)
}

/// The tool host of the server at `origin`, when it is the one this app is running now (plan P4
/// §1.4). Asked at every use: a stopping or stopped server gives none on the very next call.
pub fn tool_host_for(app: &AppHandle, origin: &str) -> Option<Arc<dyn ToolHost>> {
    let state = standalone(app)?;
    if !state.supervisor.is_live_origin(origin) {
        return None;
    }
    let mut held = state.tool_host.lock().ok()?;
    if let Some((for_origin, host)) = held.as_ref() {
        if for_origin == origin {
            return Some(Arc::clone(host));
        }
    }
    let host = tool_host_of(&state.supervisor, origin)?;
    *held = Some((origin.to_string(), Arc::clone(&host)));
    Some(host)
}

/// The same live, origin-bound host for headless callers that own a supervisor.
pub fn tool_host_of(supervisor: &Arc<Supervisor>, origin: &str) -> Option<Arc<dyn ToolHost>> {
    if !supervisor.is_live_origin(origin) { return None; }
    let tokens = McpTokens { supervisor: Arc::clone(supervisor), origin: origin.to_string() };
    mcp_http::host(origin, Arc::new(tokens)).ok()
}

/// The tool host's credential: a fresh `aud: mcp` token from the supervisor for every request, so
/// a 15-minute token never expires mid-conversation and a stopped server yields none.
///
/// Only while the server live **at the host's own origin** is running: a host made for one run
/// (say a call that waited minutes on its prompt) must not carry the next run's token to the old
/// port, where any process may be listening by then.
struct McpTokens {
    supervisor: Arc<Supervisor>,
    origin: String,
}

impl mcp_http::TokenSource for McpTokens {
    fn token(&self) -> futures::future::BoxFuture<'_, Result<String, ToolError>> {
        Box::pin(async move {
            if !self.supervisor.is_live_origin(&self.origin) {
                return Err(ToolError::Unavailable);
            }
            self.supervisor.sign_token(Audience::Mcp).ok_or(ToolError::Unavailable)
        })
    }
}

/// Installs the state, watches the server for the crash prompt and starts it if installed.
pub fn setup(app: &AppHandle) {
    let root = match app.path().app_data_dir() {
        Ok(dir) => dir.join("standalone"),
        Err(e) => {
            eprintln!("[standalone] 앱 데이터 폴더를 찾지 못했습니다: {e}");
            return;
        }
    };
    let state: SharedStandalone = Arc::new(Standalone::new(Layout::new(root)));
    app.manage(state.clone());

    let (handle, mut status) = (app.clone(), state.supervisor.subscribe());
    tauri::async_runtime::spawn(async move {
        let mut running = None;
        while status.changed().await.is_ok() {
            let now = status.borrow_and_update().clone();
            if let Some(origin) = origin_left(&mut running, &now) {
                crate::shell::agent_window::end_origin(&handle, &origin);
            }
            if matches!(now, Status::Crashed { .. }) {
                offer_restart(&handle);
            }
        }
    });

    if !starts_with_the_app(&state.layout) {
        return;
    }
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(error) = ensure_started(&handle).await {
            eprintln!("[standalone] 서버를 시작하지 못했습니다: {error}");
            alert(
                &handle,
                format!(
                    "{}\n\n{}",
                    tr("단독버전 서버를 시작하지 못했습니다.", "The Standalone server could not start."),
                    failure_text(&error.code, &error.message)
                ),
            );
        }
    });
}

/// The origin the server stopped being, when `now` ends a run (security review S-23): a crash, a
/// stop, or a start on another port. Its window approvals go with it — a process that takes the
/// port next is not this app's server. `running` is the origin of the run in progress.
fn origin_left(running: &mut Option<String>, now: &Status) -> Option<String> {
    let still = match now {
        Status::Running { origin, .. } => Some(origin.clone()),
        _ => None,
    };
    let left = running.take().filter(|was| still.as_ref() != Some(was));
    *running = still;
    left
}

/// Whether launching the app brings the server up: whenever a package is installed.
fn starts_with_the_app(layout: &Layout) -> bool {
    layout.is_installed()
}

/// What a boot failure means, in words a person can act on.
pub fn failure_text(code: &str, message: &str) -> String {
    match code {
        "LOCKED" => tr(
            "다른 프로그램이 단독버전 데이터 폴더를 쓰고 있습니다. 그 프로그램을 끝낸 뒤 다시 시도하세요.",
            "Another program is using the Standalone data folder. Quit it and try again.",
        )
        .to_string(),
        "PORT_IN_USE" => tr(
            "단독버전 서버의 포트를 다른 프로그램이 쓰고 있습니다. 그 프로그램을 끝낸 뒤 다시 시도하세요.",
            "Another program is using the Standalone server's port. Quit it and try again.",
        )
        .to_string(),
        // The data folder has been through a migration this package does not have.
        "DATA_TOO_NEW" => tr(
            "더 새 버전의 단독버전이 쓴 데이터입니다. 단독버전을 업데이트한 뒤 시작하세요.",
            "This data was written by a newer Standalone version. Update Standalone, then start it.",
        )
        .to_string(),
        _ => message.to_string(),
    }
}

fn alert(app: &AppHandle, body: String) {
    let app = app.clone();
    std::thread::spawn(move || {
        app.dialog()
            .message(body)
            .title(tr("단독버전", "Standalone"))
            .kind(MessageDialogKind::Warning)
            .buttons(MessageDialogButtons::Ok)
            .blocking_show();
    });
}

/// The server went away by itself. Its windows are dead until it is back, so the user is asked here
/// rather than left to find the settings window.
fn offer_restart(app: &AppHandle) {
    let handle = app.clone();
    std::thread::spawn(move || {
        let restart = handle
            .dialog()
            .message(tr(
                "단독버전 서버가 예기치 않게 종료되었습니다. 다시 시작할까요?",
                "The Standalone server stopped unexpectedly. Restart it?",
            ))
            .title(tr("단독버전", "Standalone"))
            .kind(MessageDialogKind::Warning)
            .buttons(MessageDialogButtons::OkCancelCustom(
                tr("다시 시작", "Restart").to_string(),
                tr("닫기", "Close").to_string(),
            ))
            .blocking_show();
        if restart {
            let app = handle.clone();
            tauri::async_runtime::spawn(async move {
                if let Err(error) = ensure_started(&app).await {
                    alert(&app, failure_text(&error.code, &error.message));
                }
            });
        }
    });
}

/// Starts the server if it is not running and waits for it to be ready, with everything a start
/// changes outside the process: the server list entry and, when the port moved, what pointed at the
/// old one.
pub async fn ensure_started(app: &AppHandle) -> Result<Ready, StartError> {
    let state = standalone(app).ok_or_else(|| server_error("BOOT_FAILED", "단독버전을 사용할 수 없습니다"))?;
    let _one_at_a_time = state.start_lock.lock().await;
    if let Some(ready) = state.supervisor.ready() {
        return Ok(ready);
    }
    if let Some(error) = state.start_refused() {
        return Err(error);
    }
    let spec = build_spec(&state)?;
    let mut retries = 0;
    let ready = loop {
        match state.supervisor.start(spec.clone()).await {
            // A previous run of this app can still be shutting down: an update restarts it faster
            // than the old server lets go of its lock.
            Err(error) if error.code == "LOCKED" && retries < LOCKED_RETRIES => {
                retries += 1;
                tokio::time::sleep(LOCKED_RETRY_DELAY).await;
            }
            other => break other?,
        }
    };
    after_ready(app, &ready).await;
    Ok(ready)
}

impl Standalone {
    /// Why a server may not start right now: its package or its data is being changed underneath it.
    pub(super) fn start_refused(&self) -> Option<StartError> {
        if self.installing.load(Ordering::SeqCst) {
            return Some(server_error("BUSY", tr("단독버전을 설치하는 중입니다. 끝난 뒤 다시 시도하세요.", "Standalone is being installed. Try again when it finishes.")));
        }
        if self.deleting.load(Ordering::SeqCst) {
            return Some(server_error("BUSY", tr("단독버전을 삭제하는 중입니다. 끝난 뒤 다시 시도하세요.", "Standalone is being deleted. Try again when it finishes.")));
        }
        None
    }
}

fn server_error(code: &str, message: impl Into<String>) -> StartError {
    StartError {
        code: code.to_string(),
        message: message.into(),
    }
}

fn package_error(error: PackageError) -> StartError {
    server_error(error.code(), error.to_string())
}

fn build_spec(state: &SharedStandalone) -> Result<ServerSpec, StartError> {
    let layout = state.layout.clone();
    let manifest = package::installed_manifest(&layout).map_err(package_error)?;
    package::check_compatible(&manifest, env!("CARGO_PKG_VERSION")).map_err(package_error)?;
    let node = package::entry_path(&layout.package(), &manifest.entry.node).map_err(package_error)?;
    let script = package::entry_path(&layout.package(), &manifest.entry.script).map_err(package_error)?;
    Ok(ServerSpec {
        node,
        script,
        data_dir: layout.data(),
        port: None,
    })
}

async fn after_ready(app: &AppHandle, ready: &Ready) {
    let previous = ready
        .previous_port
        .filter(|_| ready.port_changed)
        .map(|port| format!("http://127.0.0.1:{port}"));
    if let Err(e) = servers::adopt_standalone(app, &ready.origin, entry_label(), previous.as_deref()).await {
        eprintln!("[standalone] 서버 목록을 갱신하지 못했습니다: {e}");
    }
    let Some(previous) = previous else {
        return;
    };
    window_login::move_origin(&previous, &ready.origin);
    if let Some(ctx) = app.try_state::<SharedRuntime>() {
        crate::commands_settings::forget_deployment(app, ctx.inner(), &previous).await;
    }
    alert(
        app,
        format!(
            "{}\n\n{}",
            tr(
                "다른 프로그램이 쓰고 있어서 단독버전 서버의 포트가 바뀌었습니다. 이전 주소로 저장해 둔 링크는 열리지 않을 수 있습니다.",
                "Another program was using the Standalone server's port, so it moved. Links saved with the old address may not open.",
            ),
            ready.origin
        ),
    );
}

/// The picker is about to reach `url`: if that is the Standalone entry and it is down, bring it up.
/// Anything else passes through untouched.
pub async fn ensure_for_url(app: &AppHandle, url: &str) -> Result<(), String> {
    let (Some(_), Ok(origin), Ok(list)) = (standalone(app), servers::origin_of(url), servers::load(app).await) else {
        return Ok(());
    };
    if servers::standalone_origin(&list).as_deref() != Some(origin.as_str()) {
        return Ok(());
    }
    ensure_started(app)
        .await
        .map(|_| ())
        .map_err(|error| failure_text(&error.code, &error.message))
}

/// Before a saved session comes back: its Standalone tabs need the server up, and a moved port has
/// to be rewritten in the session before it is read. Only waits when the session has such a tab.
pub async fn before_restore(app: &AppHandle, session_text: &str) {
    let Some(state) = standalone(app) else {
        return;
    };
    let wanted = state.layout.is_installed()
        && servers::load(app)
            .await
            .ok()
            .and_then(|list| servers::standalone_origin(&list))
            .is_some_and(|origin| session_text.contains(&origin));
    if wanted && tokio::time::timeout(RESTORE_WAIT, ensure_started(app)).await.is_err() {
        eprintln!("[standalone] 서버를 기다리지 않고 세션을 복원합니다");
    }
}

/// The app is leaving. Blocks the exit until the server has stopped, or `Supervisor::stop` gives up.
pub fn stop_on_exit(app: &AppHandle) {
    if let Some(state) = standalone(app) {
        tauri::async_runtime::block_on(state.supervisor.stop());
    }
}

/// Removes the server's entry, its windows and its agent registration, for either deletion. Answers
/// its origin, so a data reset can also forget the tabs saved on it.
async fn detach(app: &AppHandle) -> Option<String> {
    let origin = servers::forget_standalone(app).await.ok().flatten();
    if let Some(origin) = &origin {
        let origin = origin.clone();
        for window in servers::shell_windows(app) {
            if servers::window_origin(&window).as_deref() == Some(origin.as_str()) {
                let _ = servers::disconnect(app, &window).await;
            }
        }
        if let Some(ctx) = app.try_state::<SharedRuntime>() {
            crate::commands_settings::forget_deployment(app, ctx.inner(), &origin).await;
        }
    }
    origin
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Security review S-23. Leaving `Running` — a crash, a stop, a start on another port — names
    /// the origin whose window approvals end; starting, and staying on one origin, name none.
    #[test]
    fn the_origin_a_run_leaves_is_the_one_whose_windows_end() {
        let running_on = |port: u16| Status::Running { origin: format!("http://127.0.0.1:{port}"), version: "0.1.0".into() };
        let mut running = None;
        let mut step = |now: Status| origin_left(&mut running, &now);
        assert_eq!(step(Status::Starting { stage: None, label: None }), None);
        assert_eq!(step(running_on(23456)), None);
        assert_eq!(step(running_on(23456)), None, "the same run, seen again");
        assert_eq!(step(Status::Crashed { message: String::new() }), Some("http://127.0.0.1:23456".into()));
        assert_eq!(step(Status::Starting { stage: None, label: None }), None);
        assert_eq!(step(running_on(23456)), None);
        assert_eq!(step(Status::Stopping), Some("http://127.0.0.1:23456".into()));
        assert_eq!(step(running_on(23456)), None);
        // A restart on another port seen in one step (the watch keeps only the latest status).
        assert_eq!(step(running_on(40000)), Some("http://127.0.0.1:23456".into()));
    }

    #[test]
    fn the_release_is_asked_at_most_once_an_hour() {
        let now = Instant::now();
        assert!(update_check_due(None, now), "never asked");
        assert!(!update_check_due(Some(now), now));
        assert!(!update_check_due(Some(now), now + Duration::from_secs(3599)));
        assert!(update_check_due(Some(now), now + Duration::from_secs(3600)));
    }

    #[test]
    fn launching_the_app_starts_an_installed_package() {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout::new(dir.path().join("standalone"));
        assert!(!starts_with_the_app(&layout));
        std::fs::create_dir_all(layout.package()).unwrap();
        std::fs::write(layout.package().join("manifest.json"), b"{}").unwrap();
        assert!(starts_with_the_app(&layout), "no first run to wait for");
    }

    #[test]
    fn a_contract_failure_tells_the_user_what_to_do_and_anything_else_keeps_its_message() {
        for code in ["LOCKED", "PORT_IN_USE", "DATA_TOO_NEW"] {
            assert_ne!(failure_text(code, "raw"), "raw", "{code}");
        }
        assert_eq!(failure_text("BOOT_FAILED", "disk on fire"), "disk on fire");
    }

    /// Plan P4 §8.2 rule 4: every request of the tool host carries a token signed for the MCP
    /// audience at that moment, and none once the server is gone — nor for a host whose origin is
    /// not the live run's (a restart on another port).
    #[cfg(unix)]
    #[tokio::test]
    async fn every_request_carries_a_fresh_token_for_the_mcp_audience() {
        use crate::runtime::toolhost::mcp_http::TokenSource;
        use base64::Engine as _;
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake.sh");
        let ready = r#"{"event":"ready","contract":1,"version":"0.1.0","origin":"http://127.0.0.1:23457","port":23457,"portChanged":false,"pid":1,"dataDir":"/d","logFile":"/l"}"#;
        let serves = r#"while read -r line; do case "$line" in *'"cmd":"stop"'*) echo '{"event":"stopped","reason":"stdin stop","stopMs":1}'; exit 0 ;; esac; done"#;
        std::fs::write(&script, format!("#!/bin/sh\necho '{ready}'\n{serves}\n")).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let supervisor = Arc::new(Supervisor::new());
        supervisor
            .start(ServerSpec { node: "/bin/sh".into(), script, data_dir: dir.path().join("data"), port: None })
            .await
            .unwrap();

        let claims = |token: &str| -> serde_json::Value {
            let body = token.split('.').nth(1).unwrap();
            serde_json::from_slice(&base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(body).unwrap()).unwrap()
        };
        let tokens = McpTokens { supervisor: Arc::clone(&supervisor), origin: "http://127.0.0.1:23457".into() };
        let elsewhere = McpTokens { supervisor: Arc::clone(&supervisor), origin: "http://127.0.0.1:23458".into() };
        assert_eq!(elsewhere.token().await, Err(ToolError::Unavailable), "a host of another run's origin gets nothing");
        let first = claims(&tokens.token().await.unwrap());
        tokio::time::sleep(Duration::from_millis(1100)).await;
        let second = claims(&tokens.token().await.unwrap());
        assert_eq!(first["aud"], "mcp");
        assert_eq!(second["aud"], "mcp");
        assert_ne!(first["iat"], second["iat"], "signed per request, not once");

        supervisor.stop().await;
        assert_eq!(tokens.token().await, Err(ToolError::Unavailable), "no server, no token");
    }
}
