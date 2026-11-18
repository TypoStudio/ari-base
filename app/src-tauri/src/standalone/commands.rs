//! The Standalone commands (IST-86-5). `standalone_*` belong to the 단독버전 page alone
//! (`command_names::STANDALONE_PAGE`), which runs in the same windows as the picker: local documents
//! only, by the capability and by `window_login`'s gate. `standalone_renew_login` is the one a server window may call, and
//! only its own committed document, only on the app's own server.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager};
use tauri_plugin_opener::OpenerExt;

use crate::commands_settings::IpcError;
use crate::shell::servers;
use crate::shell::window_login::CommittedDocument;

use super::package::{self, PackageError, Progress};
use super::release::{self, Job, Release, ReleaseInfo};
use super::server::{FirstRun, Status};
use super::server::StartError;
use super::vc_runtime::{self, InstallerSteps, RuntimeError, RuntimeProblem, RuntimeProgress};
use super::{ensure_started, standalone, SharedStandalone, Standalone};

/// One view of the 단독버전 page. Polled while it is open.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StandaloneView {
    pub installed: bool,
    pub version: Option<String>,
    pub status: Status,
    /// Set while unpacking; the install itself answers once it is done.
    pub installing: bool,
    pub progress: Option<Progress>,
    pub package_dir: String,
    pub data_dir: String,
    pub data_exists: bool,
    /// A first run has finished on the data folder. Until it has, the section asks for the account.
    pub bootstrapped: bool,
    /// A debug build, where a local package file may be installed. Never with a release build: that
    /// path has no signature to check.
    pub local_install: bool,
    /// What the release location last said, against what is installed.
    pub release: ReleaseInfo,
    /// The Microsoft runtime install in flight, if any.
    pub runtime_install: Option<RuntimeProgress>,
    /// Why the Microsoft runtime is still in the way, until an outcome says otherwise.
    pub runtime_problem: Option<RuntimeProblem>,
    /// A deletion is under way, whichever page or window asked for it.
    pub deleting: bool,
    /// Why the last install or deletion failed, in the same shape, until the next one.
    pub last_failure: Option<RuntimeProblem>,
    /// This computer's database needs that runtime, so the page carries its notice.
    pub microsoft_runtime: bool,
}

/// Holds one of the two exclusion flags, and lets go of it on every way out of a command.
#[must_use]
struct Claim<'a>(&'a AtomicBool);

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// Takes the install, unless one is running or a deletion holds the folders. Each side sets its own
/// flag before reading the other's, so two beginning at the same moment cannot both go ahead.
fn claim_install(state: &Standalone) -> Result<Claim<'_>, IpcError> {
    if state.installing.swap(true, Ordering::SeqCst) {
        return Err(IpcError::new("BUSY", "이미 설치 중입니다".to_string()));
    }
    let claim = Claim(&state.installing);
    if state.deleting.load(Ordering::SeqCst) {
        return Err(IpcError::new("BUSY", "삭제 중에는 설치할 수 없습니다".to_string()));
    }
    *state.last_failure.lock().expect("standalone lock") = None;
    Ok(claim)
}

fn claim_delete(state: &Standalone) -> Result<Claim<'_>, IpcError> {
    if state.deleting.swap(true, Ordering::SeqCst) {
        return Err(IpcError::new("BUSY", "이미 삭제 중입니다".to_string()));
    }
    let claim = Claim(&state.deleting);
    if state.installing.load(Ordering::SeqCst) {
        return Err(IpcError::new("BUSY", "설치 중에는 삭제할 수 없습니다".to_string()));
    }
    *state.last_failure.lock().expect("standalone lock") = None;
    Ok(claim)
}

/// Keeps an install's or deletion's failure for the page, which may have been left and come back to.
/// A refusal and the user's own cancel are answers to the press itself, not failures to report later.
fn remember_failure<T>(state: &Standalone, result: Result<T, IpcError>) -> Result<T, IpcError> {
    if let Err(error) = &result {
        if !matches!(error.code.as_str(), "BUSY" | "CANCELLED") {
            *state.last_failure.lock().expect("standalone lock") =
                Some(RuntimeProblem { code: error.code.clone(), detail: error.message.clone() });
        }
    }
    result
}

fn package_error(error: PackageError) -> IpcError {
    IpcError::new(error.code(), error.to_string())
}

/// The account and org the 단독버전 page asks for before a first start.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FirstRunForm {
    name: String,
    org_name: String,
    #[serde(default)]
    email: Option<String>,
}

fn validated(form: Option<FirstRunForm>) -> Result<Option<FirstRun>, IpcError> {
    form.map(|f| {
        super::first_run_from(&f.name, &f.org_name, f.email.as_deref())
            .map_err(|message| IpcError::new("INVALID_FIRST_RUN", message))
    })
    .transpose()
}

fn state_of(app: &AppHandle) -> Result<SharedStandalone, IpcError> {
    standalone(app).ok_or_else(|| IpcError::new("UNAVAILABLE", "단독버전을 사용할 수 없습니다".to_string()))
}

pub(super) fn view_of(state: &SharedStandalone) -> StandaloneView {
    let manifest = package::installed_manifest(&state.layout).ok();
    let version = manifest.map(|m| m.version);
    let release = release::release_info(
        &state.checked.lock().expect("standalone lock"),
        version.as_deref(),
        env!("CARGO_PKG_VERSION"),
    );
    StandaloneView {
        installed: state.layout.is_installed(),
        version,
        status: match state.supervisor.status() {
            Status::Failed { code, message } => Status::Failed {
                message: super::failure_text(&code, &message),
                code,
            },
            other => other,
        },
        installing: state.installing.load(Ordering::SeqCst),
        progress: *state.progress.lock().expect("standalone lock"),
        package_dir: state.layout.package().display().to_string(),
        data_dir: state.layout.data().display().to_string(),
        data_exists: state.layout.data().exists(),
        bootstrapped: state.layout.is_bootstrapped(),
        local_install: cfg!(debug_assertions),
        release,
        runtime_install: *state.runtime_progress.lock().expect("standalone lock"),
        runtime_problem: state.runtime_problem.lock().expect("standalone lock").clone(),
        deleting: state.deleting.load(Ordering::SeqCst),
        last_failure: state.last_failure.lock().expect("standalone lock").clone(),
        microsoft_runtime: cfg!(windows),
    }
}

#[tauri::command]
pub fn standalone_status(app: AppHandle) -> Result<StandaloneView, IpcError> {
    Ok(view_of(&state_of(&app)?))
}

/// What the picker's 내 컴퓨터 card shows, in the page's order of precedence.
fn card_state(installed: bool, bootstrapped: bool, installing: bool, deleting: bool, status: &Status) -> &'static str {
    match status {
        _ if deleting => "deleting",
        _ if installing => "installing",
        _ if !installed => "notInstalled",
        Status::Starting { .. } => "starting",
        Status::Stopping => "stopping",
        _ if !bootstrapped => "setup",
        Status::Running { .. } => "running",
        Status::Failed { .. } | Status::Crashed { .. } => "error",
        Status::Stopped => "stopped",
    }
}

/// The picker's card. A state and nothing else: this page shows no path or address from here.
#[tauri::command]
pub fn standalone_card_state(app: AppHandle) -> Result<&'static str, String> {
    let state = standalone(&app).ok_or("단독버전을 사용할 수 없습니다")?;
    Ok(card_state(
        state.layout.is_installed(),
        state.layout.is_bootstrapped(),
        state.installing.load(Ordering::SeqCst),
        state.deleting.load(Ordering::SeqCst),
        &state.supervisor.status(),
    ))
}

/// The picker's way to the 단독버전 page, in the window it is showing in.
#[tauri::command]
pub async fn open_standalone_page(window: tauri::WebviewWindow) -> Result<(), String> {
    servers::show_standalone_page(&window)
}

/// 내 컴퓨터 열기: connects this window, the way choosing a server in the picker does. From the
/// settings window, which never loads a server, it opens in a server window instead.
#[tauri::command]
pub async fn standalone_open_server(app: AppHandle, window: tauri::WebviewWindow) -> Result<(), IpcError> {
    let state = state_of(&app)?;
    let ready = state
        .supervisor
        .ready()
        .ok_or_else(|| IpcError::new("NOT_RUNNING", "단독버전 서버가 실행 중이 아닙니다".to_string()))?;
    let window = if window.label() == crate::SETTINGS_LABEL {
        servers::show_server_from_settings(&app, &ready.origin)
            .await
            .map_err(|e| IpcError::new("OPEN_FAILED", e))?
    } else {
        crate::shell::window_login::clear_window_token(window.label());
        servers::connect(&app, &window, &ready.origin)
            .await
            .map_err(|e| IpcError::new("OPEN_FAILED", e))?;
        window
    };
    servers::reopen_held(&app, &window, &ready.origin).await;
    Ok(())
}

/// Shows the data folder in Finder or Explorer. Takes no path: the page can only ever ask for this one.
#[tauri::command]
pub fn standalone_reveal_data(app: AppHandle) -> Result<(), IpcError> {
    app.opener()
        .reveal_item_in_dir(state_of(&app)?.layout.data())
        .map_err(|e| IpcError::new("REVEAL_FAILED", e.to_string()))
}

/// The installed package's programs, for asking them about the runtime.
fn package_entry(state: &SharedStandalone) -> Option<(PathBuf, PathBuf)> {
    let manifest = package::installed_manifest(&state.layout).ok()?;
    let node = package::entry_path(&state.layout.package(), &manifest.entry.node).ok()?;
    let script = package::entry_path(&state.layout.package(), &manifest.entry.script).ok()?;
    Some((node, script))
}

/// What a 다시 확인 found. A missing answer leaves the reason on the card; a clear one takes it down.
pub(super) fn note_runtime_check(state: &Standalone, missing: bool) {
    if !missing {
        *state.runtime_problem.lock().expect("standalone lock") = None;
    }
}

/// A start that failed on the runtime after the step said it was there: the last line of defence.
pub(super) fn note_runtime_failure(state: &Standalone, error: &StartError) {
    if error.code == "PG_DLL_MISSING" {
        *state.runtime_problem.lock().expect("standalone lock") =
            Some(RuntimeProblem { code: error.code.clone(), detail: String::new() });
    }
}

/// The page's 다시 확인: whether the Microsoft runtime is what stands between this computer and a
/// start. Only Windows has the question.
#[tauri::command]
pub async fn standalone_check_runtime(app: AppHandle) -> Result<bool, IpcError> {
    let state = state_of(&app)?;
    if !cfg!(windows) {
        return Ok(false);
    }
    let Some((node, script)) = package_entry(&state) else {
        return Ok(false);
    };
    let missing = vc_runtime::package_says_missing(&node, &script, &super::server::INHERITED_ENV).await;
    note_runtime_check(&state, missing);
    Ok(missing)
}

/// The retry card's Microsoft 런타임 설치: the same step, asked again.
#[tauri::command]
pub async fn standalone_install_runtime(app: AppHandle) -> Result<StandaloneView, IpcError> {
    let state = state_of(&app)?;
    runtime_step(&state).await;
    Ok(view_of(&state))
}

/// One run of the runtime step, its outcome left where the page's poll reads it. True when nothing
/// stands in the way of a start. Another step already running has not settled anything: false.
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) async fn settle_runtime<S>(state: &Standalone, steps: Result<S, RuntimeError>) -> bool
where
    S: InstallerSteps + Sync,
{
    if state.runtime_installing.swap(true, Ordering::SeqCst) {
        return false;
    }
    let outcome = match steps {
        Ok(steps) => {
            let report = |p| *state.runtime_progress.lock().expect("standalone lock") = Some(p);
            vc_runtime::ensure(&steps, &vc_runtime::download_dir(state.layout.root()), &report).await
        }
        Err(error) => Err(error),
    };
    let problem = vc_runtime::problem_of(&outcome);
    let ready = problem.is_none();
    // In this order, so no poll sees neither the step nor its outcome.
    *state.runtime_problem.lock().expect("standalone lock") = problem;
    *state.runtime_progress.lock().expect("standalone lock") = None;
    state.runtime_installing.store(false, Ordering::SeqCst);
    ready
}

#[cfg(not(windows))]
async fn runtime_step(_: &SharedStandalone) -> bool {
    true
}

#[cfg(windows)]
async fn runtime_step(state: &SharedStandalone) -> bool {
    let steps = package_entry(state)
        .ok_or_else(|| RuntimeError::Other("package not installed".to_string()))
        .and_then(|(node, script)| vc_runtime::WindowsSteps::new(node, script, &super::server::INHERITED_ENV));
    settle_runtime(state, steps).await
}

/// One install as the page sees it: the package, then the runtime it needs, with `installing` held
/// across both so the page stays on its progress. The second value is whether the runtime lets a
/// start go ahead; a package that did not land has not asked it.
pub(super) async fn package_then_runtime<T, E>(
    state: &Standalone,
    package: impl Future<Output = Result<T, E>>,
    runtime: impl Future<Output = bool>,
) -> (Result<T, E>, bool) {
    let result = package.await;
    *state.progress.lock().expect("standalone lock") = None;
    let ready = if result.is_ok() { runtime.await } else { true };
    state.installing.store(false, Ordering::SeqCst);
    (result, ready)
}

/// Opens one of two fixed Microsoft pages in the browser. Takes a name rather than an address: the
/// page can only ever ask for these.
#[tauri::command]
pub fn standalone_open_runtime_link(app: AppHandle, link: String) -> Result<(), IpcError> {
    let url = match link.as_str() {
        "license" => vc_runtime::LICENSE_URL,
        "download" => vc_runtime::DOWNLOAD_URL,
        other => return Err(IpcError::new("UNKNOWN_LINK", other.to_string())),
    };
    app.opener().open_url(url, None::<&str>).map_err(|e| IpcError::new("OPEN_FAILED", e.to_string()))
}

/// Asks the release what is newest. When the page opens that is at most hourly; `force` is its
/// 다시 확인 button. A failed check is an answer on the page, not an error.
#[tauri::command]
pub async fn standalone_check_update(app: AppHandle, force: bool) -> Result<StandaloneView, IpcError> {
    let state = state_of(&app)?;
    let due = {
        let mut checked = state.update_checked.lock().expect("standalone lock");
        let due = force || super::update_check_due(*checked, Instant::now());
        if due {
            *checked = Some(Instant::now());
        }
        due
    };
    if due {
        let found = match Release::new(&release::release_base()) {
            Ok(source) => release::check(&source).await,
            Err(_) => release::Checked::Failed,
        };
        *state.checked.lock().expect("standalone lock") = found;
    }
    Ok(view_of(&state))
}

/// Gets the newest package from the release, for a first install or an update. A running server is
/// stopped only once the download has been verified, and brought back whatever happens after that.
#[tauri::command]
pub async fn standalone_install_latest(app: AppHandle) -> Result<StandaloneView, IpcError> {
    let state = state_of(&app)?;
    let result = install_latest(&app, &state).await;
    remember_failure(&state, result)
}

async fn install_latest(app: &AppHandle, state: &SharedStandalone) -> Result<StandaloneView, IpcError> {
    let public_key = super::updater_public_key(app).ok_or_else(|| package_error(PackageError::SignatureMissing))?;
    let source = Release::new(&release::release_base()).map_err(package_error)?;
    let claim = claim_install(state)?;
    state.cancel.store(false, Ordering::SeqCst);
    let was_running = state.supervisor.ready().is_some();
    let reporter = state.clone();
    let job = Job {
        layout: state.layout.clone(),
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        public_key,
        progress: Arc::new(move |p| *reporter.progress.lock().expect("standalone lock") = Some(p)),
        cancel: state.cancel.clone(),
    };
    let supervisor = state.supervisor.clone();
    let (result, runtime_ready) = package_then_runtime(
        state,
        release::install_latest(&source, &job, async move { supervisor.stop().await }),
        runtime_step(state),
    )
    .await;
    // Released by `package_then_runtime`, at the moment the page needs it. A later drop could clear
    // the flag of an install begun since.
    std::mem::forget(claim);

    if runtime_ready && (was_running || (result.is_ok() && super::starts_after_install(false, state.layout.is_bootstrapped()))) {
        if let Err(error) = ensure_started(app, None).await {
            eprintln!("[standalone] 설치 후 시작 실패: {error}");
        }
    }
    result.map_err(package_error)?;
    // The manifest returned is the archive's own, which has no notes.
    if let found @ release::Checked::Found(_) = release::check(&source).await {
        *state.checked.lock().expect("standalone lock") = found;
    }
    Ok(view_of(state))
}

/// Stops the download in progress; the install answers with `CANCELLED`.
#[tauri::command]
pub fn standalone_cancel_install(app: AppHandle) -> Result<(), IpcError> {
    state_of(&app)?.cancel.store(true, Ordering::SeqCst);
    Ok(())
}

/// The `.json` beside an archive: same name, without `.tar.xz`.
fn manifest_beside(archive: &Path) -> PathBuf {
    let name = archive.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let stem = name.strip_suffix(".tar.xz").unwrap_or(&name);
    archive.with_file_name(format!("{stem}.json"))
}

/// Installs from a local package file, in debug builds only: it has no signature to check. Stops a
/// running server, unpacks, and starts the new one if its data has had a first run; otherwise it
/// waits for the 시작 button. A failed start is the view's status rather than an error here.
#[tauri::command]
pub async fn standalone_install(
    app: AppHandle,
    archive_path: String,
    manifest_path: Option<String>,
) -> Result<StandaloneView, IpcError> {
    if !cfg!(debug_assertions) {
        return Err(IpcError::new("LOCAL_INSTALL_DISABLED", "이 빌드에서는 파일로 설치할 수 없습니다".to_string()));
    }
    let state = state_of(&app)?;
    let result = install_file(&app, &state, archive_path, manifest_path).await;
    remember_failure(&state, result)
}

async fn install_file(
    app: &AppHandle,
    state: &SharedStandalone,
    archive_path: String,
    manifest_path: Option<String>,
) -> Result<StandaloneView, IpcError> {
    let archive = PathBuf::from(archive_path.trim());
    let manifest = manifest_path
        .map(PathBuf::from)
        .unwrap_or_else(|| manifest_beside(&archive));
    let claim = claim_install(state)?;
    state.supervisor.stop().await;

    let worker = state.clone();
    let unpack = async move {
        tauri::async_runtime::spawn_blocking(move || {
            package::install(&archive, &manifest, &worker.layout, env!("CARGO_PKG_VERSION"), &|p| {
                *worker.progress.lock().expect("standalone lock") = Some(p);
            })
        })
        .await
        .map_err(|e| IpcError::new("UNPACK_FAILED", e.to_string()))?
        .map_err(package_error)
    };
    let (result, runtime_ready) = package_then_runtime(state, unpack, runtime_step(state)).await;
    std::mem::forget(claim); // released above, as in `install_latest`
    result?;
    if runtime_ready && super::starts_after_install(false, state.layout.is_bootstrapped()) {
        if let Err(error) = ensure_started(app, None).await {
            eprintln!("[standalone] 설치 후 시작 실패: {error}");
        }
    }
    Ok(view_of(state))
}

/// Stops the server for a deletion, including one that was past `ensure_started`'s check when the
/// deletion was claimed: it holds the start lock, so waiting for that lock waits it out.
async fn stop_for_delete(state: &SharedStandalone) {
    state.supervisor.stop().await;
    drop(state.start_lock.lock().await);
    state.supervisor.stop().await;
}

/// 데이터 삭제(초기화): everything the data folder holds and everything that pointed at it. The
/// package stays, so the page is back at the first-run form.
///
/// The signing secret goes too. Nothing it signed means anything once the accounts are gone, and
/// the next start makes a new one.
#[tauri::command]
pub async fn standalone_delete_data(app: AppHandle) -> Result<StandaloneView, IpcError> {
    let state = state_of(&app)?;
    let result = delete_data(&app, &state).await;
    remember_failure(&state, result)
}

async fn delete_data(app: &AppHandle, state: &SharedStandalone) -> Result<StandaloneView, IpcError> {
    let claim = claim_delete(state)?;
    stop_for_delete(state).await;
    if let Some(origin) = super::detach(app).await {
        if let Err(e) = crate::shell::servers::forget_saved_tabs(app, &origin).await {
            eprintln!("[standalone] 저장된 탭을 정리하지 못했습니다: {e}");
        }
    }
    let layout = state.layout.clone();
    tauri::async_runtime::spawn_blocking(move || package::delete_data(&layout))
        .await
        .map_err(|e| IpcError::new("UNPACK_FAILED", e.to_string()))?
        .map_err(package_error)?;
    if let Some(ctx) = app.try_state::<crate::runtime::SharedRuntime>() {
        let _ = ctx
            .inner()
            .secrets()
            .delete(crate::storage::secrets::SecretScope::App, super::JWT_SECRET_NAME);
    }
    drop(claim);
    Ok(view_of(state))
}

/// 패키지 삭제: the server program goes, the data stays and is picked up again by the next install.
#[tauri::command]
pub async fn standalone_delete_package(app: AppHandle) -> Result<StandaloneView, IpcError> {
    let state = state_of(&app)?;
    let result = delete_package(&app, &state).await;
    remember_failure(&state, result)
}

async fn delete_package(app: &AppHandle, state: &SharedStandalone) -> Result<StandaloneView, IpcError> {
    let claim = claim_delete(state)?;
    stop_for_delete(state).await;
    super::detach(app).await;
    let layout = state.layout.clone();
    tauri::async_runtime::spawn_blocking(move || package::delete_package(&layout))
        .await
        .map_err(|e| IpcError::new("UNPACK_FAILED", e.to_string()))?
        .map_err(package_error)?;
    drop(claim);
    Ok(view_of(state))
}

/// Starts it from the 단독버전 page, including after a crash.
#[tauri::command]
pub async fn standalone_start(
    app: AppHandle,
    first_run: Option<FirstRunForm>,
) -> Result<StandaloneView, IpcError> {
    let state = state_of(&app)?;
    let first_run = validated(first_run)?;
    if let Some(error) = state.start_refused() {
        return Err(IpcError::new(&error.code, error.message));
    }
    *state.last_failure.lock().expect("standalone lock") = None;
    // What the 시작 button's notice is for: a package already on disk has not been through the
    // install's own step, and a runtime can be removed later.
    if state.supervisor.ready().is_none() && !runtime_step(&state).await {
        return Ok(view_of(&state));
    }
    if let Err(error) = ensure_started(&app, first_run).await {
        return Err(IpcError::new(&error.code, super::failure_text(&error.code, &error.message)));
    }
    Ok(view_of(&state))
}

#[tauri::command]
pub async fn standalone_stop(app: AppHandle) -> Result<StandaloneView, IpcError> {
    let state = state_of(&app)?;
    state.supervisor.stop().await;
    Ok(view_of(&state))
}

/// A new token after the server refused this window's (`TOKEN_REVOKED`), from the server itself: the
/// app's copy of `tokenVersion` is stale at that point. The page stores it with `save_auth_token`.
#[tauri::command]
pub async fn standalone_renew_login(
    window: tauri::WebviewWindow,
    document: CommittedDocument,
) -> Result<String, String> {
    let state = window
        .try_state::<SharedStandalone>()
        .map(|s| s.inner().clone())
        .ok_or("단독버전을 사용할 수 없습니다")?;
    if !state.supervisor.is_origin(&document.origin) {
        return Err("단독버전 서버의 창이 아닙니다".to_string());
    }
    state.supervisor.request_admin_token().await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_card_follows_the_install_and_the_server() {
        let running = Status::Running { origin: "o".into(), version: "v".into() };
        let failed = Status::Failed { code: "c".into(), message: "m".into() };
        let crashed = Status::Crashed { message: "m".into() };
        assert_eq!(card_state(true, true, false, true, &running), "deleting", "whatever else it was doing");
        assert_eq!(card_state(false, false, false, false, &Status::Stopped), "notInstalled");
        assert_eq!(card_state(false, true, false, false, &Status::Stopped), "notInstalled", "kept data");
        assert_eq!(card_state(false, false, true, false, &Status::Stopped), "installing");
        assert_eq!(card_state(true, true, true, false, &running), "installing", "an update in progress");
        assert_eq!(card_state(true, false, false, false, &Status::Stopped), "setup");
        assert_eq!(card_state(true, false, false, false, &failed), "setup", "a first start that failed asks again");
        assert_eq!(card_state(true, false, false, false, &Status::Starting { stage: None }), "starting", "the first start itself");
        let staged = Status::Starting { stage: Some("db-start".into()) };
        assert_eq!(card_state(true, true, false, false, &staged), "starting", "a stage changes nothing here");
        assert_eq!(card_state(true, true, false, false, &Status::Stopping), "stopping");
        assert_eq!(card_state(true, true, false, false, &running), "running");
        assert_eq!(card_state(true, true, false, false, &Status::Stopped), "stopped");
        assert_eq!(card_state(true, true, false, false, &failed), "error");
        assert_eq!(card_state(true, true, false, false, &crashed), "error");
    }

    fn state_in(dir: &Path) -> SharedStandalone {
        Arc::new(Standalone::new(super::super::package::Layout::new(dir.join("standalone"))))
    }

    #[test]
    fn a_deletion_excludes_installs_starts_and_other_deletions() {
        let dir = tempfile::tempdir().unwrap();
        let state = state_in(dir.path());
        assert_eq!(state.start_refused(), None);
        {
            let _claim = claim_delete(&state).unwrap();
            assert!(view_of(&state).deleting, "what a page opened again reads");
            assert_eq!(state.start_refused().map(|e| e.code).as_deref(), Some("BUSY"), "시작 during a delete");
            assert_eq!(claim_install(&state).err().map(|e| e.code).as_deref(), Some("BUSY"));
            assert!(!state.installing.load(Ordering::SeqCst), "a refused install leaves nothing behind");
            assert_eq!(claim_delete(&state).err().map(|e| e.code).as_deref(), Some("BUSY"));
        }
        assert!(!view_of(&state).deleting, "every way out lets go");
        assert_eq!(state.start_refused(), None);
    }

    #[test]
    fn an_install_excludes_a_deletion() {
        let dir = tempfile::tempdir().unwrap();
        let state = state_in(dir.path());
        let claim = claim_install(&state).unwrap();
        assert_eq!(claim_delete(&state).err().map(|e| e.code).as_deref(), Some("BUSY"));
        assert!(!view_of(&state).deleting, "a refused deletion leaves nothing behind");
        assert_eq!(state.start_refused().map(|e| e.code).as_deref(), Some("BUSY"));
        drop(claim);
        assert!(claim_delete(&state).is_ok());
    }

    #[test]
    fn a_failed_deletion_lets_go_and_stays_on_the_page() {
        let dir = tempfile::tempdir().unwrap();
        let state = state_in(dir.path());
        let failed = (|| -> Result<(), IpcError> {
            let _claim = claim_delete(&state)?;
            Err(IpcError::new("UNPACK_FAILED", "disk".to_string()))
        })();
        assert!(remember_failure(&state, failed).is_err());
        let view = view_of(&state);
        assert!(!view.deleting);
        assert_eq!(view.last_failure.map(|p| (p.code, p.detail)), Some(("UNPACK_FAILED".to_string(), "disk".to_string())));
        assert!(view_of(&state).last_failure.is_some(), "every poll, so it survives leaving the page");
        let _ = claim_install(&state).unwrap();
        assert_eq!(view_of(&state).last_failure, None, "until the next attempt");
    }

    #[test]
    fn a_refusal_or_a_cancel_is_not_kept_as_a_failure() {
        let dir = tempfile::tempdir().unwrap();
        let state = state_in(dir.path());
        for code in ["BUSY", "CANCELLED"] {
            let _ = remember_failure::<()>(&state, Err(IpcError::new(code, "x".to_string())));
            assert_eq!(view_of(&state).last_failure, None, "{code}");
        }
    }

    #[test]
    fn the_manifest_is_found_beside_the_archive() {
        assert_eq!(
            manifest_beside(Path::new("/tmp/out/pkg-0.1.0-darwin-arm64.tar.xz")),
            Path::new("/tmp/out/pkg-0.1.0-darwin-arm64.json")
        );
    }
}
