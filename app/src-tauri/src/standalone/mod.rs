//! The Standalone add-on (IST-86-5): the whole tracker on this computer, as a child process.
//!
//! `package` puts the server package on disk, `server` runs it and speaks the run contract, and this
//! module ties them to the app: the secret in the credential store, the server list entry, the
//! windows' login, and what the user is told when something goes wrong.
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
pub mod vc_runtime;
#[cfg(windows)]
mod vc_runtime_win;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tauri::{AppHandle, Manager};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};

use crate::runtime::{RuntimeContext, SharedRuntime};
use crate::shell::{menu, servers, window_login};
use crate::storage::secrets::SecretScope;

use package::{Layout, PackageError, Progress};
use server::{FirstRun, Ready, ServerSpec, StartError, Status, Supervisor};

/// In the vault, app scope. Generated once; the server never writes it to disk.
const JWT_SECRET_NAME: &str = "standalone-jwt-secret";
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
    /// The Microsoft runtime install in flight, if any; `runtime_installing` keeps it to one.
    runtime_installing: AtomicBool,
    runtime_progress: Mutex<Option<vc_runtime::RuntimeProgress>>,
    /// Why the runtime is still in the way. Replaced only by the next outcome.
    runtime_problem: Mutex<Option<vc_runtime::RuntimeProblem>>,
    /// Why the last install or deletion failed, for a page opened again after it. Until the next one.
    last_failure: Mutex<Option<vc_runtime::RuntimeProblem>>,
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
            runtime_installing: AtomicBool::new(false),
            runtime_progress: Mutex::new(None),
            runtime_problem: Mutex::new(None),
            last_failure: Mutex::new(None),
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

/// A fresh admin token, when `origin` is the running server's.
pub fn token_for<R: tauri::Runtime>(
    manager: &impl Manager<R>,
    origin: &str,
) -> Option<String> {
    let state = manager.try_state::<SharedStandalone>()?;
    state.supervisor.is_origin(origin).then(|| state.supervisor.sign_token())?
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
        if let Err(error) = ensure_started(&handle, None).await {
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

/// Whether launching the app brings the server up. Not a package whose first run has not happened:
/// that start is the 단독버전 page's, because it needs the name and organization asked for there.
fn starts_with_the_app(layout: &Layout) -> bool {
    layout.is_installed() && layout.is_bootstrapped()
}

/// What a start passes to the server, or why it cannot happen. The answers only ever go to the
/// first start; on a data folder that has had one they are dropped.
fn first_run_for_start(bootstrapped: bool, first_run: Option<FirstRun>) -> Result<Option<FirstRun>, StartError> {
    match (bootstrapped, first_run) {
        (true, _) => Ok(None),
        (false, Some(answers)) => Ok(Some(answers)),
        (false, None) => Err(server_error("NEEDS_FIRST_RUN", "이름과 조직 이름이 필요합니다")),
    }
}

/// Whether a package that just landed is started. Only one that already has its account, or that
/// replaced a running server; a first install stops and waits for the 시작 button.
fn starts_after_install(was_running: bool, bootstrapped: bool) -> bool {
    was_running || bootstrapped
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
        "NEEDS_FIRST_RUN" => tr(
            "처음 시작하기 전에 단독버전 페이지에서 이름과 조직 이름을 입력하세요.",
            "Enter your name and organization on the Standalone page before the first start.",
        )
        .to_string(),
        "DATA_TOO_NEW" => tr(
            "더 새 버전의 단독버전이 만든 데이터입니다. 단독버전을 업데이트한 뒤 시작하세요.",
            "This data was written by a newer Standalone version. Update Standalone, then start it.",
        )
        .to_string(),
        "PG_DLL_MISSING" => tr(
            "데이터베이스를 시작하려면 Microsoft Visual C++ 재배포 가능 패키지(x64)가 필요합니다. 단독버전 페이지에서 Microsoft 런타임 설치를 누르세요.",
            "The database needs the Microsoft Visual C++ Redistributable (x64). Press Install Microsoft runtime on the Standalone page.",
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
                if let Err(error) = ensure_started(&app, None).await {
                    alert(&app, failure_text(&error.code, &error.message));
                }
            });
        }
    });
}

/// Starts the server if it is not running and waits for it to be ready, with everything a start
/// changes outside the process: the server list entry and, when the port moved, what pointed at the
/// old one. `first_run` is what the settings window asked for, and a data folder that has not been
/// through a first run does not start without it.
pub async fn ensure_started(app: &AppHandle, first_run: Option<FirstRun>) -> Result<Ready, StartError> {
    let state = standalone(app).ok_or_else(|| server_error("BOOT_FAILED", "단독버전을 사용할 수 없습니다"))?;
    let _one_at_a_time = state.start_lock.lock().await;
    if let Some(ready) = state.supervisor.ready() {
        return Ok(ready);
    }
    if let Some(error) = state.start_refused() {
        return Err(error);
    }
    let first_run = first_run_for_start(state.layout.is_bootstrapped(), first_run)?;
    let spec = build_spec(app, &state, first_run).await?;
    let mut retries = 0;
    let ready = loop {
        match state.supervisor.start(spec.clone()).await {
            // A previous run of this app can still be shutting down: an update restarts it faster
            // than Postgres stops.
            Err(error) if error.code == "LOCKED" && retries < LOCKED_RETRIES => {
                retries += 1;
                tokio::time::sleep(LOCKED_RETRY_DELAY).await;
            }
            other => {
                if let Err(error) = &other {
                    commands::note_runtime_failure(&state, error);
                }
                break other?;
            }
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

async fn build_spec(
    app: &AppHandle,
    state: &SharedStandalone,
    first_run: Option<FirstRun>,
) -> Result<ServerSpec, StartError> {
    let layout = state.layout.clone();
    let manifest = package::installed_manifest(&layout).map_err(package_error)?;
    package::check_compatible(&manifest, env!("CARGO_PKG_VERSION")).map_err(package_error)?;
    let node = package::entry_path(&layout.package(), &manifest.entry.node).map_err(package_error)?;
    let script = package::entry_path(&layout.package(), &manifest.entry.script).map_err(package_error)?;
    // Off the runtime: the store can be a keychain that asks.
    let ctx = app
        .try_state::<SharedRuntime>()
        .map(|s| s.inner().clone())
        .ok_or_else(|| server_error("BOOT_FAILED", "앱 런타임을 사용할 수 없습니다"))?;
    let jwt_secret = tauri::async_runtime::spawn_blocking(move || jwt_secret(ctx.as_ref()))
        .await
        .map_err(|e| server_error("BOOT_FAILED", e.to_string()))??;
    Ok(ServerSpec {
        node,
        script,
        data_dir: layout.data(),
        jwt_secret,
        first_run,
        port: None,
    })
}

/// The settings form as a first run, or what is wrong with it.
pub fn first_run_from(name: &str, org_name: &str, email: Option<&str>) -> Result<FirstRun, String> {
    const MAX_CHARS: usize = 100;
    let usable = |text: &str| text.chars().count() <= MAX_CHARS && !text.chars().any(char::is_control);
    let (name, org_name) = (name.trim(), org_name.trim());
    if name.is_empty() || !usable(name) {
        return Err(tr("이름을 입력하세요 (100자 이하).", "Enter your name (100 characters or fewer).").to_string());
    }
    if org_name.is_empty() || !usable(org_name) {
        return Err(tr("조직 이름을 입력하세요 (100자 이하).", "Enter an organization name (100 characters or fewer).").to_string());
    }
    let email = email.map(str::trim).filter(|e| !e.is_empty());
    if email.is_some_and(|e| !is_email(e)) {
        return Err(tr("이메일 형식이 올바르지 않습니다.", "That email address is not valid.").to_string());
    }
    Ok(FirstRun {
        name: name.to_string(),
        org_name: org_name.to_string(),
        email: email.map(str::to_string),
        org_lang: Some(tr("ko", "en").to_string()),
    })
}

/// The same rule as `EMAIL_FORMAT` in `start.js`.
fn is_email(text: &str) -> bool {
    let Some((local, domain)) = text.split_once('@') else {
        return false;
    };
    let clean = |part: &str| !part.is_empty() && !part.contains('@') && !part.chars().any(char::is_whitespace);
    clean(local)
        && clean(domain)
        && domain
            .rsplit_once('.')
            .is_some_and(|(host, tld)| !host.is_empty() && !tld.is_empty())
}

fn jwt_secret(ctx: &dyn RuntimeContext) -> Result<String, StartError> {
    use rand_core::RngCore;
    let unavailable = |e: crate::storage::secrets::SecretError| {
        server_error(
            "PROTECTED_STORE_UNAVAILABLE",
            format!("보호 저장소를 쓸 수 없어 단독버전을 시작하지 않습니다: {e}"),
        )
    };
    if let Some(secret) = ctx.secrets().get(SecretScope::App, JWT_SECRET_NAME).map_err(unavailable)? {
        return Ok(secret);
    }
    let mut raw = [0u8; 32];
    rand_core::OsRng.fill_bytes(&mut raw);
    let secret: String = raw.iter().map(|b| format!("{b:02x}")).collect();
    ctx.secrets()
        .put(SecretScope::App, JWT_SECRET_NAME, &secret)
        .map_err(unavailable)?;
    Ok(secret)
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
                "다른 프로그램이 쓰고 있어서 단독버전 서버의 포트가 바뀌었습니다. 이전 이슈에 넣어 둔 편집기 이미지 링크는 깨질 수 있습니다.",
                "Another program was using the Standalone server's port, so it moved. Editor image links in older issues may be broken.",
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
    ensure_started(app, None).await.map(|_| ()).map_err(|error| {
        // The entry outlived its data. The page is where its first run is asked for.
        if error.code == "NEEDS_FIRST_RUN" {
            crate::open_standalone_window(app);
        }
        failure_text(&error.code, &error.message)
    })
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
    if wanted && tokio::time::timeout(RESTORE_WAIT, ensure_started(app, None)).await.is_err() {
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
    use crate::runtime::test_ctx::InMemoryRuntimeContext;

    /// Security review S-23. Leaving `Running` — a crash, a stop, a start on another port — names
    /// the origin whose window approvals end; starting, and staying on one origin, name none.
    #[test]
    fn the_origin_a_run_leaves_is_the_one_whose_windows_end() {
        let running_on = |port: u16| Status::Running { origin: format!("http://127.0.0.1:{port}"), version: "0.1.0".into() };
        let mut running = None;
        let mut step = |now: Status| origin_left(&mut running, &now);
        assert_eq!(step(Status::Starting { stage: None }), None);
        assert_eq!(step(running_on(23456)), None);
        assert_eq!(step(running_on(23456)), None, "the same run, seen again");
        assert_eq!(step(Status::Crashed { message: String::new() }), Some("http://127.0.0.1:23456".into()));
        assert_eq!(step(Status::Starting { stage: None }), None);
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

    fn layout_with(dir: &std::path::Path, installed: bool, bootstrapped: bool) -> Layout {
        let layout = Layout::new(dir.join("standalone"));
        if installed {
            std::fs::create_dir_all(layout.package()).unwrap();
            std::fs::write(layout.package().join("manifest.json"), b"{}").unwrap();
        }
        if bootstrapped {
            std::fs::create_dir_all(layout.data()).unwrap();
            std::fs::write(layout.data().join("server.json"), br#"{"bootstrapped":"2026-11-09"}"#).unwrap();
        }
        layout
    }

    #[test]
    fn launching_the_app_starts_only_a_package_that_has_had_its_first_run() {
        for (installed, bootstrapped, starts) in
            [(true, true, true), (true, false, false), (false, true, false), (false, false, false)]
        {
            let dir = tempfile::tempdir().unwrap();
            assert_eq!(starts_with_the_app(&layout_with(dir.path(), installed, bootstrapped)), starts);
        }
    }

    fn answers() -> FirstRun {
        first_run_from("이름", "조직", None).unwrap()
    }

    #[test]
    fn a_first_start_needs_the_answers_and_no_other_start_uses_them() {
        assert_eq!(first_run_for_start(false, None).unwrap_err().code, "NEEDS_FIRST_RUN");
        assert_eq!(first_run_for_start(false, Some(answers())).unwrap(), Some(answers()));
        assert_eq!(first_run_for_start(true, Some(answers())).unwrap(), None, "already set up");
        assert_eq!(first_run_for_start(true, None).unwrap(), None);
    }

    #[test]
    fn a_new_install_waits_and_an_update_comes_back_up() {
        assert!(!starts_after_install(false, false), "a first install stops for the form");
        assert!(starts_after_install(false, true), "kept data has nothing to ask");
        assert!(starts_after_install(true, true), "an update puts the server back");
    }

    #[test]
    fn the_jwt_secret_is_made_once_and_reused() {
        let ctx = InMemoryRuntimeContext::new();
        let first = jwt_secret(&ctx).unwrap();
        assert_eq!(first.len(), 64, "32 random bytes, hex");
        assert_eq!(jwt_secret(&ctx).unwrap(), first);
    }

    #[test]
    fn the_first_run_form_needs_a_name_and_an_org_and_a_real_email_if_any() {
        let ok = first_run_from(" 홍길동 ", " 우리 회사 ", Some(" hong@example.com ")).unwrap();
        assert_eq!(ok.name, "홍길동");
        assert_eq!(ok.org_name, "우리 회사");
        assert_eq!(ok.email.as_deref(), Some("hong@example.com"));
        assert!(matches!(ok.org_lang.as_deref(), Some("ko") | Some("en")));

        for blank in [None, Some(""), Some("   ")] {
            assert_eq!(first_run_from("a", "b", blank).unwrap().email, None, "{blank:?}");
        }
        assert!(first_run_from("  ", "b", None).is_err());
        assert!(first_run_from("a", "  ", None).is_err());
        assert!(first_run_from(&"가".repeat(101), "b", None).is_err());
        assert!(first_run_from("a", "b\nc", None).is_err());
        for bad in ["nope", "a@b", "@b.com", "a@.com", "a@b.", "a b@c.com", "a@b@c.com"] {
            assert!(first_run_from("a", "b", Some(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_contract_failure_tells_the_user_what_to_do_and_anything_else_keeps_its_message() {
        for code in ["LOCKED", "PORT_IN_USE", "DATA_TOO_NEW", "NEEDS_FIRST_RUN"] {
            assert_ne!(failure_text(code, "raw"), "raw", "{code}");
        }
        assert_eq!(failure_text("BOOT_FAILED", "disk on fire"), "disk on fire");
    }
}
