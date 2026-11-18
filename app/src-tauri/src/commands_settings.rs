//! The settings window's IPC (RLY-1-6).
//!
//! This is the **only** IPC surface the app has, and it is deliberately tiny: the settings window
//! is the one window this app ever opens, everything else runs in Rust behind the tray, and the
//! browser talks to the loopback transport rather than to Tauri. So there is no general command
//! bridge here — one command per thing the settings screen does. Three of them
//! (`triggers_*`, RLY-3-7) are here rather than on the protocol on purpose: granting a personal
//! trigger permission to run on this computer is a native decision and design §8 forbids reaching
//! it from a browser, local or relayed. The same goes for `deployments_logout` and
//! `runners_authenticate`: disconnecting this computer from a server, and signing a runner in on
//! it, are the target computer's own actions. There is deliberately **no relay protocol command**
//! for either — a page elsewhere cannot disconnect this computer. `settings_set_autostart`
//! (RLY-5-5) is in the same family: launch-at-login is a property of this computer, not of any
//! server on it.
//!
//! RLY-4-10 removed three commands that used to live here — `deployments_login_state`,
//! `deployments_login_begin` and `deployments_login_wait`. The app has no sign-in of its own any
//! more: pairing is the sign-in (see `auth::disconnect`'s header for the whole argument), so there
//! is no device code to start, nothing to wait for, and no account list separate from the server
//! list the window already shows.
//!
//! Every command answers `Result<T, IpcError>`, and [`IpcError`] is a `code` plus a Korean
//! `message`. The screen branches on the code and shows the message; it never parses the message.
//! Code comments stay English (CLAUDE.md), user-facing strings are Korean (design §1).
//!
//! **Threading.** The storage handle is a `MutexGuard` that must not be held across an `.await`,
//! so every function that touches the database does it inside a block that ends before the next
//! await point.

use serde::Serialize;
use tauri::{AppHandle, Manager, State};
use tauri_plugin_autostart::ManagerExt;

use crate::auth::disconnect::LogoutOutcome;
use crate::capabilities::{capabilities, Capabilities};
use crate::runtime::context::AppFile;
use crate::runtime::deployments::{self, DeploymentError, DeploymentRecord};
use crate::auth::browser_approval::{self, BrowserApproval, Revoked};
use crate::runtime::triggers;
use crate::runtime::{RuntimeContext, SharedRuntime};
use crate::state::{ConnectionStatus, SharedState};
use crate::transport::LocalTransportHandle;

/// What a failed command tells the window. `code` is stable and matched on; `message` is shown.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IpcError {
    pub code: String,
    pub message: String,
    /// The two halves of a `ORIGIN_MISMATCH`, so the screen can lay them out itself rather than
    /// pulling them back out of the sentence. `None` for every other code.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub typed: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub declared: Option<String>,
}

impl IpcError {
    pub(crate) fn new(code: &str, message: String) -> Self {
        IpcError {
            code: code.to_string(),
            message,
            typed: None,
            declared: None,
        }
    }
}

impl From<DeploymentError> for IpcError {
    fn from(e: DeploymentError) -> Self {
        let mut out = IpcError::new(e.code(), e.to_string());
        if let DeploymentError::OriginMismatch { typed, declared } = e {
            out.typed = Some(typed);
            out.declared = Some(declared);
        }
        out
    }
}

/// One row of the 서버 목록 table.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeploymentView {
    pub deployment_id: String,
    pub label: String,
    pub added_at: String,
    pub remote_enabled: bool,
    /// Whether this app's own windows may register this computer with the server on their own
    /// (IST-86-4, U3). 연결 해제 turns it off.
    pub auto_connect: bool,
    pub status: ConnectionStatus,
    /// The Korean wording the tray uses for the same value, so the two surfaces cannot drift.
    pub status_label: String,
    /// The accounts connected to this server (IST-75), oldest first — one per live registration.
    pub accounts: Vec<AccountView>,
}

/// One account connected to a server, as the 서버 목록 row lists it.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AccountView {
    pub user_id: String,
    /// Name, else email, else the user id — `logins::StoredLogin::label`'s fallback.
    pub label: String,
    pub email: String,
    /// The device this account's pairing registered on the server.
    pub device_id: String,
}

/// Everything the settings window shows about this machine.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsView {
    pub app_version: String,
    /// Which build of that version this is (RLY-5-82), whole — the menu bar shows a short form and
    /// this is where the rest of it lives. `None` when nothing was baked in.
    pub build_id: Option<String>,
    pub device_name: String,
    /// This installation's opaque id, from the credential store. `None` when the protected store
    /// is unavailable — there is no plaintext copy to fall back on (design §7.2).
    pub install_id: Option<String>,
    /// The loopback port the browser connects to. `None` when the listener could not bind, which
    /// the app survives (see `lib::run`).
    pub loopback_port: Option<u16>,
    /// The credential store refused the storage key. Nothing runs while this is true; the screen
    /// says so and the tray carries the same message.
    pub protected_store_unavailable: bool,
    /// Whether this app is in the OS login items (RLY-5-5). Opt-in and default off: the relay is
    /// useless while it is not running, but putting itself into the login items unasked is how an
    /// app ends up being uninstalled. `false` also covers "the platform would not tell us", which
    /// is the honest answer for the screen — the checkbox then shows unchecked and ticking it
    /// reports the real error rather than silently doing nothing.
    pub autostart: bool,
    /// How many trigger jobs this computer runs at once (IST-29), and the largest value accepted.
    pub trigger_max_concurrent: usize,
    pub trigger_max_concurrent_limit: usize,
    /// Whether the app's windows keep their logins across a restart (IST-86-4, U4).
    pub keep_window_logins: bool,
    /// Whether a launch starts in the tray with no window (`shell::start_in_tray`).
    pub start_in_tray: bool,
    /// Where the app's own updates come from, as saved. Empty is the public GitHub release.
    pub update_address: String,
    pub deployments: Vec<DeploymentView>,
}

// ---------- commands ----------

#[tauri::command]
pub fn settings_get(
    app: AppHandle,
    runtime: State<'_, SharedRuntime>,
    state: State<'_, SharedState>,
) -> Result<SettingsView, IpcError> {
    let ctx = runtime.inner().as_ref();
    let protected_store_unavailable = {
        let guard = state.0.lock().expect("state lock");
        guard.protected_store_unavailable
    };

    // Not an error when the store is down: the window's whole job at that point is to explain why
    // there is nothing in it, which it cannot do if the call fails.
    let records = if protected_store_unavailable {
        Vec::new()
    } else {
        deployments::list_deployments(ctx)?
    };
    let statuses = {
        let guard = state.0.lock().expect("state lock");
        records
            .iter()
            .map(|record| {
                guard
                    .find(&record.deployment_id)
                    .map(|d| d.status)
                    .unwrap_or(ConnectionStatus::Disconnected)
            })
            .collect::<Vec<_>>()
    };

    Ok(SettingsView {
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        build_id: crate::tray::build_id().map(|id| id.to_string()),
        device_name: read_device_name(ctx),
        install_id: ctx.storage().ok().map(|s| s.install_id().to_string()),
        loopback_port: app.try_state::<LocalTransportHandle>().map(|h| h.port()),
        protected_store_unavailable,
        autostart: autostart_enabled(&app),
        trigger_max_concurrent: triggers::max_concurrent(ctx),
        trigger_max_concurrent_limit: triggers::MAX_CONCURRENT_LIMIT,
        keep_window_logins: crate::shell::login_vault::keep_enabled(ctx),
        start_in_tray: read_start_in_tray(ctx),
        update_address: crate::updater::saved_address(ctx),
        deployments: records
            .iter()
            .zip(statuses)
            .map(|(record, status)| view(ctx, record, status))
            .collect(),
    })
}

/// Reads the login-item state. A platform that cannot answer counts as "not enabled" rather than
/// as an error: `settings_get` has a whole window to fill and one unavailable checkbox must not
/// empty it.
fn autostart_enabled(app: &AppHandle) -> bool {
    app.autolaunch().is_enabled().unwrap_or(false)
}

/// Turns launch-at-login on or off, and answers with the state actually in effect afterwards.
///
/// The answer is re-read rather than echoed back: `tauri dev` and an unbundled binary can accept
/// the call and register a path that will not exist later, and the screen must show what is true,
/// not what was asked for.
#[tauri::command]
pub fn settings_set_autostart(app: AppHandle, enabled: bool) -> Result<bool, IpcError> {
    let manager = app.autolaunch();
    let result = if enabled { manager.enable() } else { manager.disable() };
    result.map_err(|e| {
        IpcError::new(
            "AUTOSTART_UNAVAILABLE",
            format!("시작 프로그램 설정을 바꾸지 못했습니다: {e}"),
        )
    })?;
    Ok(autostart_enabled(&app))
}

/// How many trigger jobs this computer runs at once (IST-29). Answers the value saved.
///
/// Out of range is refused rather than clamped: the window shows what the user typed, and a number
/// quietly turned into another one is a setting nobody chose. The running worker reads the file on
/// every poll, so nothing has to be told about the change.
#[tauri::command]
pub fn settings_set_trigger_max_concurrent(
    runtime: State<'_, SharedRuntime>,
    value: i64,
) -> Result<usize, IpcError> {
    let limit = triggers::MAX_CONCURRENT_LIMIT;
    if value < 1 || value > limit as i64 {
        return Err(IpcError::new(
            "MAX_CONCURRENT_OUT_OF_RANGE",
            format!("동시 실행 수는 1 이상 {limit} 이하로 지정하십시오."),
        ));
    }
    let ctx = runtime.inner().as_ref();
    write_settings_key(
        ctx,
        triggers::SETTINGS_KEY,
        serde_json::json!({ triggers::MAX_CONCURRENT_KEY: value }),
    )?;
    Ok(triggers::max_concurrent(ctx))
}

/// Whether the app's windows keep their logins across a restart (IST-86-4, U4). Turning it off
/// deletes every kept login at once; the open windows stay signed in until they close.
#[tauri::command]
pub fn settings_set_keep_window_logins(
    runtime: State<'_, SharedRuntime>,
    enabled: bool,
) -> Result<bool, IpcError> {
    let ctx = runtime.inner().as_ref();
    write_settings_key(
        ctx,
        crate::shell::login_vault::SETTINGS_KEY,
        serde_json::json!({ crate::shell::login_vault::KEEP_KEY: enabled }),
    )?;
    if !enabled {
        crate::shell::login_vault::forget_all(ctx);
    }
    Ok(crate::shell::login_vault::keep_enabled(ctx))
}

/// Whether a launch starts in the tray with no window, the agent running on its own as the old relay
/// app did. Takes effect from the next launch; a login launch stays in the tray either way.
#[tauri::command]
pub fn settings_set_start_in_tray(
    runtime: State<'_, SharedRuntime>,
    enabled: bool,
) -> Result<bool, IpcError> {
    write_start_in_tray(runtime.inner().as_ref(), enabled)
}

fn read_start_in_tray(ctx: &dyn RuntimeContext) -> bool {
    crate::shell::tray_only_in(&ctx.app_file(AppFile::Settings))
}

fn write_start_in_tray(ctx: &dyn RuntimeContext, enabled: bool) -> Result<bool, IpcError> {
    write_settings_key(
        ctx,
        crate::shell::STARTUP_SETTINGS_KEY,
        serde_json::json!({ crate::shell::TRAY_ONLY_KEY: enabled }),
    )?;
    Ok(read_start_in_tray(ctx))
}

/// Where the app looks for its own updates, for an organization distributing it itself. Empty goes
/// back to GitHub. Only ever where the files come from: the bundled key still checks every update.
#[tauri::command]
pub fn settings_set_update_address(
    runtime: State<'_, SharedRuntime>,
    address: String,
) -> Result<String, IpcError> {
    save_update_address(runtime.inner().as_ref(), &address)
}

/// What the 업데이트 section shows. Read by polling; the checks run in Rust whether or not this
/// window is open.
#[tauri::command]
pub fn settings_update_status(app: AppHandle) -> crate::updater::UpdateStatusView {
    crate::updater::status_view(&app)
}

#[tauri::command]
pub fn settings_check_updates(app: AppHandle) {
    crate::updater::start_check(&app);
}

#[tauri::command]
pub fn settings_install_app_update(app: AppHandle) -> Result<(), IpcError> {
    crate::updater::start_install(&app).map_err(|message| IpcError::new("NO_APP_UPDATE", message))
}

#[tauri::command]
pub fn settings_restart_for_ui_update(app: AppHandle) -> Result<(), IpcError> {
    crate::updater::restart_for_ui(&app).map_err(|message| IpcError::new("NO_UI_UPDATE", message))
}

/// Validates and stores an update address, answering what was stored.
pub(crate) fn save_update_address(ctx: &dyn RuntimeContext, address: &str) -> Result<String, IpcError> {
    let base = crate::updater::parse_update_address(address, cfg!(debug_assertions))
        .map_err(|message| IpcError::new("INVALID_UPDATE_ADDRESS", message))?
        .unwrap_or_default();
    write_settings_key(
        ctx,
        crate::updater::SETTINGS_KEY,
        serde_json::json!({ crate::updater::ADDRESS_KEY: base }),
    )?;
    Ok(base)
}

/// The 지원 기능 table. Read-only and constant for a build — see `capabilities.rs`.
#[tauri::command]
pub fn settings_capabilities() -> Capabilities {
    capabilities()
}

/// RLY-5-6 — the 진단 numbers, one row per server.
///
/// Infallible on purpose: it reads a `Mutex<HashMap>` of integers, there is nothing in it that can
/// be unavailable, and a diagnostics call that can fail is one more thing to explain on the screen
/// where somebody has gone looking for an explanation. A machine with no servers registered gets an
/// empty list, which is the true answer.
///
/// Everything it returns is a number except the deployment origin — see `metrics.rs`. That is what
/// makes the 복사 button safe: what lands on the clipboard is what is on the screen.
#[tauri::command]
pub fn settings_metrics() -> crate::metrics::MetricsView {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    crate::metrics::registry().view(now_ms)
}

/// The app's recent `[relay] …` lines, newest last (RLY-5-16).
///
/// The window asks for these on a timer rather than being pushed to: the log is read while
/// something is stuck, which is exactly when an event round trip is the least trustworthy part of
/// the system. `limit` of 0 means everything kept.
#[tauri::command]
pub fn logs_recent(limit: Option<usize>) -> Vec<crate::logbuf::LogLine> {
    crate::logbuf::recent(limit.unwrap_or(0))
}

/// The question the confirmation window should draw, or `None` once it has been answered
/// (RLY-5-18). Polled by the window on mount.
#[tauri::command]
pub fn confirm_pending() -> Option<crate::runtime::confirm_window::ConfirmView> {
    crate::runtime::confirm_window::current()
}

/// The user's answer to that question. `approved` is the only thing a window may say — refusing by
/// closing it is handled by the window event, and neither path can produce `Unavailable`, which
/// means "nobody could be asked".
#[tauri::command]
pub fn confirm_answer(approved: bool) {
    crate::runtime::confirm_window::answer(if approved {
        crate::runtime::native::NativeDecision::Approved
    } else {
        crate::runtime::native::NativeDecision::Denied
    });
}

/// Empties the log, so a user can clear it and reproduce a problem into a clean buffer.
#[tauri::command]
pub fn logs_clear() {
    crate::logbuf::clear();
}

/// Names this machine. Shown to the user in the browser's target picker (design §2, `업무용 Mac ·
/// 원격 연결`), so it is a label and nothing more — no identity hangs off it.
#[tauri::command]
pub fn settings_set_device_name(
    runtime: State<'_, SharedRuntime>,
    state: State<'_, SharedState>,
    name: String,
) -> Result<String, IpcError> {
    let ctx = runtime.inner().as_ref();
    let trimmed = name.trim().to_string();
    write_device_name(ctx, &trimmed)?;
    {
        let mut guard = state.0.lock().expect("state lock");
        guard.device_name = trimmed.clone();
    }
    Ok(trimmed)
}

#[tauri::command]
pub async fn deployments_add(
    app: AppHandle,
    runtime: State<'_, SharedRuntime>,
    url: String,
    label: String,
) -> Result<DeploymentView, IpcError> {
    let ctx = runtime.inner().clone();
    let record = deployments::add_deployment(ctx.as_ref(), &url, &label).await?;
    refresh(&app, ctx.as_ref())?;
    Ok(view(ctx.as_ref(), &record, ConnectionStatus::Disconnected))
}

#[tauri::command]
pub async fn deployments_remove(
    app: AppHandle,
    runtime: State<'_, SharedRuntime>,
    deployment_id: String,
) -> Result<(), IpcError> {
    let ctx = runtime.inner().clone();
    // First, so a window of this server cannot register the computer again while it is going
    // (IST-86-4). It outlives the row; adding the server back is what clears it.
    deployments::set_auto_connect(ctx.as_ref(), &deployment_id, false)?;
    deployments::remove_deployment(ctx.as_ref(), &deployment_id).await?;
    // The row's cascade took the registrations and stored approvals. What is in memory goes now,
    // not at the next start: an attached window or an open browser session would keep working.
    if let Some(handle) = app.try_state::<LocalTransportHandle>() {
        let transport = handle.transport();
        crate::shell::agent_window::end_origin_on(transport, &deployment_id);
        transport.sessions.revoke_deployment(&deployment_id);
        match ctx.storage() {
            Ok(storage) => {
                if let Err(e) = crate::auth::enrollment::rebuild_registry(storage.conn(), &transport.browsers) {
                    eprintln!("[relay] 브라우저 승인 목록을 다시 읽지 못했습니다: {e}");
                }
            }
            Err(e) => eprintln!("[relay] 브라우저 승인 목록을 다시 읽지 못했습니다: {e}"),
        }
    }
    refresh(&app, ctx.as_ref())?;
    Ok(())
}

/// Removes a server's row and everything held in memory for it, without asking. `deployments_remove`
/// is the user's; this is the app noticing the Standalone server's address has gone (IST-86-5). A
/// server that never was in the list is nothing to report.
pub(crate) async fn forget_deployment(app: &AppHandle, ctx: &SharedRuntime, deployment_id: &str) {
    if deployments::remove_deployment(ctx.as_ref(), deployment_id).await.is_ok() {
        if let Some(handle) = app.try_state::<LocalTransportHandle>() {
            crate::shell::agent_window::end_origin_on(handle.transport(), deployment_id);
            handle.transport().sessions.revoke_deployment(deployment_id);
        }
        if let Err(e) = refresh(app, ctx.as_ref()) {
            eprintln!("[standalone] 서버 목록을 갱신하지 못했습니다: {}", e.message);
        }
    }
}

#[tauri::command]
pub fn deployments_set_label(
    app: AppHandle,
    runtime: State<'_, SharedRuntime>,
    deployment_id: String,
    label: String,
) -> Result<DeploymentView, IpcError> {
    let ctx = runtime.inner().as_ref();
    let record = deployments::set_label(ctx, &deployment_id, &label)?;
    refresh(&app, ctx)?;
    Ok(view(ctx, &record, current_status(&app, &deployment_id)))
}

/// Records whether this server may relay commands from other computers. Stored only — RLY-4 is
/// what makes it do anything.
///
/// Refused while more than one account is connected to the server (IST-75): the relayed loop runs
/// as one device per server, and with several accounts there is no single one to run it as.
#[tauri::command]
pub fn deployments_set_remote(
    app: AppHandle,
    runtime: State<'_, SharedRuntime>,
    deployment_id: String,
    enabled: bool,
) -> Result<DeploymentView, IpcError> {
    let ctx = runtime.inner().as_ref();
    if enabled && accounts_of(ctx, &deployment_id).len() > 1 {
        return Err(IpcError::new(
            "REMOTE_MULTI_ACCOUNT",
            "이 서버에 계정이 둘 이상 연결되어 있어 원격 접근을 켤 수 없습니다. 계정을 하나만 남긴 뒤 다시 시도하세요."
                .to_string(),
        ));
    }
    let record = deployments::set_remote_enabled(ctx, &deployment_id, enabled)?;
    Ok(view(ctx, &record, current_status(&app, &deployment_id)))
}

/// Lets this app's windows register this computer with the server on their own again, or stops
/// them (IST-86-4, U3). 연결 해제 turns it off; this is the way back.
#[tauri::command]
pub fn deployments_set_auto_connect(
    app: AppHandle,
    runtime: State<'_, SharedRuntime>,
    deployment_id: String,
    enabled: bool,
) -> Result<DeploymentView, IpcError> {
    let ctx = runtime.inner().as_ref();
    deployments::set_auto_connect(ctx, &deployment_id, enabled)?;
    let record = deployments::get_deployment(ctx, &deployment_id)?;
    Ok(view(ctx, &record, current_status(&app, &deployment_id)))
}

// ---------- 연결 일시 중지, per server (RLY-5-4) ----------

/// Pauses or resumes one server from the settings window.
///
/// Through the coordinator, so there is one idea of what is paused: `AppState` is written by the
/// coordinator's status sink, not here.
///
/// Design §8: this blocks *new* requests. Whatever is running keeps running, and the window says so
/// next to the toggle — a person who wants it to stop uses 전체 작업 중단.
#[tauri::command]
pub async fn deployments_pause(
    app: AppHandle,
    runtime: State<'_, SharedRuntime>,
    deployment_id: String,
    paused: bool,
) -> Result<DeploymentView, IpcError> {
    let ctx = runtime.inner().clone();
    // Only a registered server (D8): the list is the one place a server gets to be on.
    let record = deployments::get_deployment(ctx.as_ref(), &deployment_id)?;
    let lifecycle = app
        .try_state::<std::sync::Arc<crate::auth::Lifecycle>>()
        .map(|state| std::sync::Arc::clone(state.inner()))
        .ok_or_else(|| {
            IpcError::new(
                "RUNTIME_UNAVAILABLE",
                "일시 중지를 적용할 수 없습니다. 보호 저장소를 열 수 없을 수 있습니다.".to_string(),
            )
        })?;
    if paused {
        lifecycle.pause(&deployment_id);
    } else {
        lifecycle.resume(&deployment_id);
    }
    Ok(view(ctx.as_ref(), &record, current_status(&app, &deployment_id)))
}

/// Disconnects one account from a server, or the whole server — the window's 연결 해제.
///
/// `user_id: Some(account)` ends that account's connection only (IST-75): its work, loops,
/// credentials and registration go, and the server's other accounts stay connected. When it is the
/// server's last account this is the same as the whole-server disconnect. `None` ends every account
/// of the server. Since RLY-4-10 the credential *is* the registration,
/// so "sign this account out" and "end this account's connection of this computer" are the same act.
///
/// RLY-5-4 routes it through the lifecycle coordinator. Design §8: 해당 계정의 작업·연결·파생 자격 증명을 종료·회수하고 캐시를 비운다 — the
/// running sessions and jobs end, the loopback sessions close, the lease and trigger loops stop, the
/// credentials go, and the device registration is revoked on the server and here.
///
/// `revoked` is the honest half: the server may not be reachable, and the window then points at the
/// deployment's own 기기 목록 rather than reporting a clean disconnection.
#[tauri::command]
pub async fn deployments_logout(
    app: AppHandle,
    deployment_id: String,
    user_id: Option<String>,
) -> Result<LogoutOutcome, IpcError> {
    let lifecycle = app
        .try_state::<std::sync::Arc<crate::auth::Lifecycle>>()
        .map(|state| std::sync::Arc::clone(state.inner()));
    let Some(lifecycle) = lifecycle else {
        // No coordinator: a build whose credential store refused has no registration, no sessions
        // and no loops, so there is nothing to end and nothing to report.
        return Ok(LogoutOutcome { cleared: true, revoked: false });
    };
    let report = match user_id.as_deref() {
        Some(account) => lifecycle.logout_account(&deployment_id, account).await,
        None => lifecycle.logout(&deployment_id).await,
    };
    Ok(LogoutOutcome {
        cleared: true,
        revoked: report.revoked > 0,
    })
}

// ---------- runner login (RLY-3-8) ----------

/// Completes the sign-in an ACP runner is asking for, on the computer the runner runs on.
///
/// This is the app-side half of `authenticate_session`. The browser never drives it: design §3
/// puts a runner's own login on "대상 컴퓨터의 브라우저·네이티브 동작", and
/// `LocalRelayTransport.authenticateSession` answers `agent.target.needsTargetComputer` without
/// sending anything, so there is no relay command to bypass. The runner takes it from here — it
/// opens its own browser if that is what its provider needs — and replies to the session when it
/// is done.
#[tauri::command]
pub async fn runners_authenticate(
    app: AppHandle,
    deployment_id: String,
    session_id: String,
    method_id: String,
) -> Result<(), IpcError> {
    let backend = app
        .try_state::<std::sync::Arc<crate::runtime::commands::RuntimeBackend>>()
        .map(|state| std::sync::Arc::clone(state.inner()))
        .ok_or_else(|| {
            IpcError::new(
                "RUNTIME_UNAVAILABLE",
                "실행 중인 세션이 없습니다. 보호 저장소를 열 수 없을 수 있습니다.".to_string(),
            )
        })?;
    crate::runtime::sessions::authenticate(
        backend.sessions(),
        &deployment_id,
        &session_id,
        &method_id,
    )
    .await
    .map_err(|e| IpcError::new("RUNNER_AUTH_FAILED", e))
}

// ---------- approved browsers (RLY-4-4) ----------

/// The browsers one server has approved, revoked ones included.
///
/// Revoked rows are in the list on purpose: a user who revoked a browser by mistake needs to see
/// that it happened, and a row that simply vanishes reads the same as a browser that was never
/// there. `canReadRecords` is the other half of the honesty — a browser that has not published a
/// record agreement key receives no key envelopes, and the screen says so instead of implying that
/// approval alone opens the history.
#[tauri::command]
pub fn browsers_list(
    runtime: State<'_, SharedRuntime>,
    deployment_id: String,
) -> Result<Vec<BrowserApproval>, IpcError> {
    let storage = runtime
        .storage()
        .map_err(|e| IpcError::new("STORAGE_UNAVAILABLE", e.to_string()))?;
    browser_approval::list(storage.conn(), &deployment_id)
        .map_err(|e| IpcError::new("BROWSER_LIST_FAILED", e.to_string()))
}

/// Revokes one browser key: the native window, then the write, the session close and the rotation.
///
/// **No native window** (RLY-5-82). Design §8 keeps a decision about this computer on this
/// computer, and this command has exactly one caller: the app's own settings window, which *is*
/// this computer. No page can reach it — it is a Tauri IPC command, not a `/v1/*` route. A second
/// window carrying 허용/거부 on top of the button the user just pressed is indistinguishable from
/// the pairing approval, which is how it read: “회수 눌렀는데 왜 허용하라고 뜨지?”
///
/// What that window was for — telling the user that the loss cannot be undone (§7.2, "이미
/// 내려받은 평문·과거 키는 원격으로 회수할 수 없다") — is still owed, and the settings window
/// now says it in place: the button asks once more before it calls this.
///
/// Runs on a worker: `revoke` talks to the deployment server.
#[tauri::command]
pub async fn browsers_revoke(
    app: AppHandle,
    deployment_id: String,
    browser_key_id: String,
) -> Result<Revoked, IpcError> {
    let handle = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let runtime = handle
            .try_state::<SharedRuntime>()
            .map(|state| state.inner().clone())
            .ok_or_else(|| IpcError::new("STORAGE_UNAVAILABLE", "런타임이 준비되지 않았습니다".into()))?;
        // What the revocation costs is reported by `Revoked` once it is done — which conversations
        // rotated, how many envelopes went out — so nothing has to be counted up front.
        let remote: Option<std::sync::Arc<crate::transport::remote::RemoteLoop>>;
        // Both registries the revocation has to reach live in the transport, and the transport
        // outlives this call, so one `Arc` clone carries both.
        let transport = match handle.try_state::<LocalTransportHandle>() {
            Some(h) => std::sync::Arc::clone(h.transport()),
            None => {
                return Err(IpcError::new(
                    "BROWSER_REVOKE_FAILED",
                    "루프백 서버가 열려 있지 않습니다".into(),
                ))
            }
        };

        // The relay loop is what publishes wrapped record keys (RLY-4-4b): it holds the device
        // credential, the backoff and the one-request-per-server rule. When remote access has never
        // been switched on for this server there is no loop, and `NoRelayLoop` is the honest stand-in
        // — there is nowhere for an envelope to go, and the revocation is not made less true by that.
        let queue: &dyn browser_approval::KeyEnvelopeApi =
            match handle.try_state::<std::sync::Arc<crate::transport::remote::RemoteLoop>>() {
                Some(loop_state) => {
                    remote = Some(std::sync::Arc::clone(loop_state.inner()));
                    remote.as_deref().expect("just set")
                }
                None => &browser_approval::NoRelayLoop,
            };

        browser_approval::revoke(
            runtime.as_ref(),
            &transport.browsers,
            &transport.sessions,
            queue,
            &deployment_id,
            &browser_key_id,
        )
        .map_err(|e| IpcError::new("BROWSER_REVOKE_FAILED", e.to_string()))
    })
    .await
    .map_err(|e| IpcError::new("BROWSER_REVOKE_FAILED", e.to_string()))?
}

// ---------- helpers ----------

fn view(ctx: &dyn RuntimeContext, record: &DeploymentRecord, status: ConnectionStatus) -> DeploymentView {
    DeploymentView {
        deployment_id: record.deployment_id.clone(),
        label: record.label.clone(),
        added_at: record.added_at.clone(),
        remote_enabled: record.remote_enabled,
        auto_connect: deployments::auto_connect(ctx, &record.deployment_id).unwrap_or(false),
        status,
        status_label: status.label().to_string(),
        accounts: accounts_of(ctx, &record.deployment_id),
    }
}

/// The accounts connected to one server: its live registrations, labelled from the remembered
/// logins (IST-75). A registration with no remembered login (a server that sent no credential) is
/// still listed, under its user id.
fn accounts_of(ctx: &dyn RuntimeContext, deployment_id: &str) -> Vec<AccountView> {
    let rows = match ctx.storage() {
        Ok(storage) => crate::auth::enrollment::enrollments_of(storage.conn(), deployment_id)
            .unwrap_or_default(),
        Err(_) => return Vec::new(),
    };
    let remembered = crate::runtime::logins::remembered(ctx, deployment_id);
    rows.into_iter()
        .map(|row| {
            let login = remembered.iter().find(|l| l.user_id == row.account_user_id);
            let label = login.map(|l| l.label()).unwrap_or_default();
            AccountView {
                label: if label.is_empty() { row.account_user_id.clone() } else { label },
                email: login.map(|l| l.email.clone()).unwrap_or_default(),
                user_id: row.account_user_id,
                device_id: row.device_id,
            }
        })
        .collect()
}

fn current_status(app: &AppHandle, deployment_id: &str) -> ConnectionStatus {
    let state = app.state::<SharedState>();
    let guard = state.0.lock().expect("state lock");
    guard
        .find(deployment_id)
        .map(|d| d.status)
        .unwrap_or(ConnectionStatus::Disconnected)
}

/// Re-reads the server list into [`crate::state::AppState`].
///
/// Called after every write that changes the list, so the statuses the settings window reads cover
/// a server added since startup.
pub(crate) fn refresh(app: &AppHandle, ctx: &dyn RuntimeContext) -> Result<(), IpcError> {
    let records = deployments::list_deployments(ctx)?;
    let state = app.state::<SharedState>();
    let mut guard = state.0.lock().expect("state lock");
    guard.set_deployments(&records);
    Ok(())
}

// ---------- the device name, in settings.json ----------

/// Where the device name lives inside `AppFile::Settings`.
///
/// `settings.json` is the desktop app's file and `runtime::sessions` owns its `session` object;
/// this is a sibling key, so the two do not overlap. Reads and writes here go through the whole
/// JSON document rather than a typed struct, which is what keeps `session` intact when only the
/// name changes.
const DEVICE_KEY: &str = "device";
const NAME_KEY: &str = "name";

pub(crate) fn read_device_name(ctx: &dyn RuntimeContext) -> String {
    let path = ctx.app_file(AppFile::Settings);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return String::new();
    };
    serde_json::from_str::<serde_json::Value>(&text)
        .ok()
        .and_then(|value| {
            value
                .get(DEVICE_KEY)?
                .get(NAME_KEY)?
                .as_str()
                .map(str::to_string)
        })
        .unwrap_or_default()
}

/// Test-only door onto [`write_device_name`], so the pairing tests can set the name the way the
/// settings window does rather than writing the settings file by hand.
#[cfg(test)]
pub(crate) mod tests_support {
    use super::*;

    pub(crate) fn write_device_name(ctx: &dyn RuntimeContext, name: &str) {
        super::write_device_name(ctx, name).expect("write device name");
    }
}

fn write_device_name(ctx: &dyn RuntimeContext, name: &str) -> Result<(), IpcError> {
    write_settings_key(ctx, DEVICE_KEY, serde_json::json!({ NAME_KEY: name }))
}

/// Replaces one top-level key of `settings.json`, keeping every other key as it was.
fn write_settings_key(
    ctx: &dyn RuntimeContext,
    key: &str,
    value: serde_json::Value,
) -> Result<(), IpcError> {
    let path = ctx.app_file(AppFile::Settings);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| {
            IpcError::new(
                "SETTINGS_WRITE_FAILED",
                format!("설정을 저장하지 못했습니다: {e}"),
            )
        })?;
    }

    // Read–modify–write of the whole document: a file that cannot be parsed is replaced rather
    // than refused (a name the user typed is worth more than an unreadable file), but a file that
    // parses keeps every key this function does not own.
    let mut root = std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .filter(serde_json::Value::is_object)
        .unwrap_or_else(|| serde_json::json!({}));
    root[key] = value;

    let text = serde_json::to_string_pretty(&root).map_err(|e| {
        IpcError::new(
            "SETTINGS_WRITE_FAILED",
            format!("설정을 저장하지 못했습니다: {e}"),
        )
    })?;
    // Same write-then-rename as `sessions::save_settings`, so a crash mid-write cannot leave a
    // truncated settings file behind.
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, text.as_bytes())
        .and_then(|()| std::fs::rename(&tmp, &path))
        .map_err(|e| {
            IpcError::new(
                "SETTINGS_WRITE_FAILED",
                format!("설정을 저장하지 못했습니다: {e}"),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::test_ctx::InMemoryRuntimeContext;

    #[test]
    fn the_device_name_round_trips_without_disturbing_the_session_settings() {
        let ctx = InMemoryRuntimeContext::new();
        // `runtime::sessions` owns this key; writing the device name must not take it with it.
        ctx.write_default_cwd("/work/repo");

        assert_eq!(read_device_name(&ctx), "", "nothing written yet");
        write_device_name(&ctx, "작업용 맥북").expect("write");

        assert_eq!(read_device_name(&ctx), "작업용 맥북");
        assert_eq!(
            ctx.default_cwd("https://a.test"),
            Some(std::path::PathBuf::from("/work/repo")),
            "the session settings were overwritten"
        );
    }

    #[test]
    fn the_concurrency_limit_defaults_to_ten_and_keeps_the_other_keys() {
        let ctx = InMemoryRuntimeContext::new();
        assert_eq!(triggers::max_concurrent(&ctx), 10, "the default");

        write_device_name(&ctx, "맥미니").expect("name");
        write_settings_key(
            &ctx,
            triggers::SETTINGS_KEY,
            serde_json::json!({ triggers::MAX_CONCURRENT_KEY: 3 }),
        )
        .expect("write");
        assert_eq!(triggers::max_concurrent(&ctx), 3);
        assert_eq!(read_device_name(&ctx), "맥미니", "the device name was overwritten");

        // A file edited by hand to something the window would refuse reads as the default.
        write_settings_key(
            &ctx,
            triggers::SETTINGS_KEY,
            serde_json::json!({ triggers::MAX_CONCURRENT_KEY: 0 }),
        )
        .expect("write");
        assert_eq!(triggers::max_concurrent(&ctx), 10);
    }

    #[test]
    fn start_in_tray_round_trips_and_defaults_off() {
        let ctx = InMemoryRuntimeContext::new();
        assert!(!read_start_in_tray(&ctx));
        std::fs::write(ctx.app_file(AppFile::Settings), "{ not json").expect("write junk");
        assert!(!read_start_in_tray(&ctx));

        assert!(write_start_in_tray(&ctx, true).expect("write"));
        assert!(write_start_in_tray(&ctx, true).is_ok());
        write_device_name(&ctx, "맥미니").expect("write");
        // Another key's write keeps this one.
        assert!(read_start_in_tray(&ctx));
        assert!(!write_start_in_tray(&ctx, false).expect("write"));
    }

    #[test]
    fn an_unreadable_settings_file_does_not_block_naming_the_machine() {
        let ctx = InMemoryRuntimeContext::new();
        std::fs::write(ctx.app_file(AppFile::Settings), "{ not json").expect("write junk");

        assert_eq!(read_device_name(&ctx), "");
        write_device_name(&ctx, "맥미니").expect("write");
        assert_eq!(read_device_name(&ctx), "맥미니");
    }

    #[test]
    fn an_origin_mismatch_reaches_the_window_as_both_addresses() {
        let err: IpcError = DeploymentError::OriginMismatch {
            typed: "https://issue.example.com".into(),
            declared: "https://tracker.example.com".into(),
        }
        .into();

        assert_eq!(err.code, "ORIGIN_MISMATCH");
        assert_eq!(err.typed.as_deref(), Some("https://issue.example.com"));
        assert_eq!(err.declared.as_deref(), Some("https://tracker.example.com"));
        assert!(err.message.contains("https://tracker.example.com"));

        // Every other code carries the message alone.
        let other: IpcError = DeploymentError::RelayDisabled {
            origin: "https://a.test".into(),
        }
        .into();
        assert_eq!(other.code, "RELAY_DISABLED");
        assert!(other.typed.is_none() && other.declared.is_none());
    }
}
