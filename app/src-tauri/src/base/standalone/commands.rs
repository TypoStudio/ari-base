//! The Standalone commands. `standalone_*` belong to the 단독버전 page alone
//! (`command_names::STANDALONE_PAGE`), which runs in the same windows as the picker: local documents
//! only, by the capability and by `window_login`'s gate. `standalone_renew_login` is the one a server window may call, and
//! only its own committed document, only on the app's own server.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

use serde::Serialize;
use tauri::{AppHandle, Manager};
use tauri_plugin_opener::OpenerExt;

use crate::commands_settings::IpcError;
use crate::shell::servers;
use crate::shell::window_login::{self, CommittedDocument, TokenRecord};

use super::package::{self, PackageError, Progress};
use super::release::{self, Job, Release, ReleaseInfo};
use super::server::{Audience, Status};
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
    /// A debug build, where a local package file may be installed. Never with a release build: that
    /// path has no signature to check.
    pub local_install: bool,
    /// What the release location last said, against what is installed.
    pub release: ReleaseInfo,
    /// A deletion is under way, whichever page or window asked for it.
    pub deleting: bool,
    /// Why the last install or deletion failed, in the same shape, until the next one.
    pub last_failure: Option<Failure>,
}

/// Why an install or deletion failed: its error code and message.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Failure {
    pub code: String,
    pub detail: String,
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
                Some(Failure { code: error.code.clone(), detail: error.message.clone() });
        }
    }
    result
}

fn package_error(error: PackageError) -> IpcError {
    IpcError::new(error.code(), error.to_string())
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
        local_install: cfg!(debug_assertions),
        release,
        deleting: state.deleting.load(Ordering::SeqCst),
        last_failure: state.last_failure.lock().expect("standalone lock").clone(),
    }
}

#[tauri::command]
pub fn standalone_status(app: AppHandle) -> Result<StandaloneView, IpcError> {
    Ok(view_of(&state_of(&app)?))
}

/// What the picker's 내 컴퓨터 card shows, in the page's order of precedence.
fn card_state(installed: bool, installing: bool, deleting: bool, status: &Status) -> &'static str {
    match status {
        _ if deleting => "deleting",
        _ if installing => "installing",
        _ if !installed => "notInstalled",
        Status::Starting { .. } => "starting",
        Status::Stopping => "stopping",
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
        floor: release::built_in_floor(),
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        public_key,
        progress: Arc::new(move |p| *reporter.progress.lock().expect("standalone lock") = Some(p)),
        cancel: state.cancel.clone(),
    };
    let supervisor = state.supervisor.clone();
    let result = release::install_latest(&source, &job, async move { supervisor.stop().await }).await;
    *state.progress.lock().expect("standalone lock") = None;
    // Before the start below, which refuses while installing.
    drop(claim);

    // A new package starts; a failed one brings back the server it would have replaced.
    if was_running || result.is_ok() {
        if let Err(error) = ensure_started(app).await {
            eprintln!("[standalone] 설치 후 시작 실패: {error}");
        }
    }
    result.map_err(package_error)?;
    // The manifest returned is the archive's own, which has no changelog.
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
/// running server, unpacks, and starts the new one. A failed start is the view's status rather than
/// an error here.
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
    let result = tauri::async_runtime::spawn_blocking(move || {
        package::install(&archive, &manifest, &worker.layout, env!("CARGO_PKG_VERSION"), &|p| {
            *worker.progress.lock().expect("standalone lock") = Some(p);
        })
    })
    .await
    .map_err(|e| IpcError::new("UNPACK_FAILED", e.to_string()))
    .and_then(|unpacked| unpacked.map_err(package_error));
    *state.progress.lock().expect("standalone lock") = None;
    drop(claim); // before the start, as in `install_latest`
    result?;
    if let Err(error) = ensure_started(app).await {
        eprintln!("[standalone] 설치 후 시작 실패: {error}");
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
/// package stays, and the next start begins with empty data.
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
pub async fn standalone_start(app: AppHandle) -> Result<StandaloneView, IpcError> {
    let state = state_of(&app)?;
    if let Some(error) = state.start_refused() {
        return Err(IpcError::new(&error.code, error.message));
    }
    *state.last_failure.lock().expect("standalone lock") = None;
    if let Err(error) = ensure_started(&app).await {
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

/// A new token after the server refused this window's (a 401: tokens live minutes, and a restart
/// changes the secret). Signed here, for the committed document's origin only while that is the
/// running server. Filed as the window's login before it is handed back, so the page's
/// `save_auth_token` of it finds nothing changed and the window's agent connection stays.
#[tauri::command]
pub async fn standalone_renew_login(
    window: tauri::WebviewWindow,
    document: CommittedDocument,
) -> Result<String, String> {
    let state = window
        .try_state::<SharedStandalone>()
        .map(|s| s.inner().clone())
        .ok_or("단독버전을 사용할 수 없습니다")?;
    renew_login(&state.supervisor, window.label(), document.origin)
}

fn renew_login(supervisor: &super::server::Supervisor, label: &str, origin: String) -> Result<String, String> {
    if !supervisor.is_origin(&origin) {
        return Err("단독버전 서버의 창이 아닙니다".to_string());
    }
    let token = supervisor.sign_token(Audience::Web).ok_or("단독버전 서버가 실행 중이 아닙니다")?;
    window_login::set_window_token(label, TokenRecord { token: token.clone(), origin });
    Ok(token)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_card_follows_the_install_and_the_server() {
        let running = Status::Running { origin: "o".into(), version: "v".into() };
        let failed = Status::Failed { code: "c".into(), message: "m".into() };
        let crashed = Status::Crashed { message: "m".into() };
        assert_eq!(card_state(true, false, true, &running), "deleting", "whatever else it was doing");
        assert_eq!(card_state(false, false, false, &Status::Stopped), "notInstalled");
        assert_eq!(card_state(false, true, false, &Status::Stopped), "installing");
        assert_eq!(card_state(true, true, false, &running), "installing", "an update in progress");
        assert_eq!(card_state(true, false, false, &Status::Starting { stage: None, label: None }), "starting", "the first start itself");
        let staged = Status::Starting { stage: Some("data-init".into()), label: None };
        assert_eq!(card_state(true, false, false, &staged), "starting", "a stage changes nothing here");
        assert_eq!(card_state(true, false, false, &Status::Stopping), "stopping");
        assert_eq!(card_state(true, false, false, &running), "running");
        assert_eq!(card_state(true, false, false, &Status::Stopped), "stopped", "installed and never started: no setup step");
        assert_eq!(card_state(true, false, false, &failed), "error");
        assert_eq!(card_state(true, false, false, &crashed), "error");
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

    /// A renewal is signed only for the running server's own origin, and is filed as the window's
    /// login first, so the page saving it changes nothing and ends no agent connection.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_renewal_is_for_the_running_servers_window_only_and_is_filed_first() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake.sh");
        std::fs::write(
            &script,
            "#!/bin/sh\necho '{\"event\":\"ready\",\"contract\":1,\"version\":\"0.2.0\",\"origin\":\"http://127.0.0.1:23457\",\"port\":23457,\"pid\":1,\"dataDir\":\"/d\"}'\nwhile read -r line; do case \"$line\" in *stop*) exit 0 ;; esac; done\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let supervisor = Arc::new(super::super::server::Supervisor::new());
        let label = "server-renew-test";
        let origin = "http://127.0.0.1:23457".to_string();
        assert!(renew_login(&supervisor, label, origin.clone()).is_err(), "nothing running");

        let spec = super::super::server::ServerSpec { node: "/bin/sh".into(), script, data_dir: dir.path().join("data"), port: None };
        supervisor.start(spec).await.unwrap();
        assert!(renew_login(&supervisor, label, "http://127.0.0.1:1".into()).is_err(), "another origin");
        assert_eq!(window_login::window_token_record(label), None, "and nothing filed for it");

        let token = renew_login(&supervisor, label, origin.clone()).unwrap();
        assert_eq!(window_login::window_token_record(label), Some(TokenRecord { token, origin }));
        supervisor.stop().await;
        window_login::clear_window_token(label);
    }

    #[test]
    fn the_manifest_is_found_beside_the_archive() {
        assert_eq!(
            manifest_beside(Path::new("/tmp/out/pkg-0.1.0-darwin-arm64.tar.xz")),
            Path::new("/tmp/out/pkg-0.1.0-darwin-arm64.json")
        );
    }
}
