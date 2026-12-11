//! The settings window's IPC (RLY-1-6).
//!
//! This is the **only** IPC surface the app has, and it is deliberately tiny: the settings window
//! is the one window this app ever opens, everything else runs in Rust behind the tray, and the
//! browser talks to the loopback transport rather than to Tauri. So there is no general command
//! bridge here — one command per thing the settings screen does. Three of them
//! (`triggers_*`, RLY-3-7) are here rather than on the protocol on purpose: granting a personal
//! trigger permission to run on this computer is a native decision and design §8 forbids reaching
//! it from a browser, local or relayed. The same goes for `runners_authenticate`: signing a runner
//! in on this computer is the target computer's own action. There is deliberately **no relay
//! protocol command** for it. `settings_set_autostart`
//! (RLY-5-5) is in the same family: launch-at-login is a property of this computer, not of any
//! server on it.
//!
//! RLY-4-10 removed three commands that used to live here — `deployments_login_state`,
//! `deployments_login_begin` and `deployments_login_wait`. The app has no sign-in of its own any
//! more, so there is no device code to start, nothing to wait for, and no account list separate
//! from the server list the window already shows. P2 removed `deployments_add`,
//! `deployments_set_auto_connect` and `deployments_logout` with pairing: at T1/T2 there is no
//! registration to add, opt out of or end.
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

use crate::capabilities::{capabilities, Capabilities};
use crate::runtime::context::AppFile;
use crate::runtime::origins::{self, OriginError, OriginRecord};
use crate::runtime::{RuntimeContext, SharedRuntime};
use crate::state::{ConnectionStatus, SharedState};
use crate::transport::LocalTransportHandle;

/// What a failed command tells the window. `code` is stable and matched on; `message` is shown.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IpcError {
    pub code: String,
    pub message: String,
}

impl IpcError {
    pub(crate) fn new(code: &str, message: String) -> Self {
        IpcError {
            code: code.to_string(),
            message,
        }
    }
}

impl From<OriginError> for IpcError {
    fn from(e: OriginError) -> Self {
        IpcError::new(e.code(), e.to_string())
    }
}

/// One row of the 서버 목록 table.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeploymentView {
    pub deployment_id: String,
    pub label: String,
    pub added_at: String,
    pub status: ConnectionStatus,
    /// The Korean wording the tray uses for the same value, so the two surfaces cannot drift.
    pub status_label: String,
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
        origins::list(ctx)?
    };
    let statuses = {
        let guard = state.0.lock().expect("state lock");
        records
            .iter()
            .map(|record| {
                guard
                    .find(&record.origin)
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
        keep_window_logins: keep_window_logins(ctx),
        start_in_tray: read_start_in_tray(ctx),
        update_address: crate::updater::saved_address(ctx),
        deployments: records
            .iter()
            .zip(statuses)
            .map(|(record, status)| view(record, status))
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

/// Whether server windows keep their logins (`shell::login_vault`). A build without the `servers`
/// module has no window logins, so none are kept.
fn keep_window_logins(_ctx: &dyn RuntimeContext) -> bool {
    #[cfg(feature = "servers")]
    return crate::shell::login_vault::keep_enabled(_ctx);
    #[cfg(not(feature = "servers"))]
    false
}

/// Whether the app's windows keep their logins across a restart (IST-86-4, U4). Turning it off
/// deletes every kept login at once; the open windows stay signed in until they close. Without the
/// `servers` module there is nothing to keep: the answer is `false` and nothing is written.
#[tauri::command]
pub fn settings_set_keep_window_logins(
    runtime: State<'_, SharedRuntime>,
    enabled: bool,
) -> Result<bool, IpcError> {
    let ctx = runtime.inner().as_ref();
    #[cfg(not(feature = "servers"))]
    {
        let _ = (ctx, enabled);
        Ok(false)
    }
    #[cfg(feature = "servers")]
    {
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
}

/// Whether a launch starts in the tray with no window, the agent running on its own as the old relay
/// app did. Takes effect from the next launch; a login launch stays in the tray either way. Read
/// only in a build with a tray (`shell::start_in_tray`); the screen offers it only there.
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
/// (RLY-5-18). Polled by the window on mount. Refused from any window but `confirm` (S-30).
#[tauri::command]
pub fn confirm_pending(
    window: tauri::WebviewWindow,
) -> Result<Option<crate::runtime::confirm_window::ConfirmView>, String> {
    crate::runtime::confirm_window::current_for(window.label())
}

/// The user's answer to that question. `approved` is the only thing a window may say — refusing by
/// closing it is handled by the window event, and neither path can produce `Unavailable`, which
/// means "nobody could be asked". `id` names the question the window drew, and only that question
/// is answered; any window but `confirm` is refused (S-30).
#[tauri::command]
pub fn confirm_answer(window: tauri::WebviewWindow, id: u64, approved: bool) -> Result<(), String> {
    crate::runtime::confirm_window::answer_from(
        window.label(),
        id,
        if approved {
            crate::runtime::native::NativeDecision::Approved
        } else {
            crate::runtime::native::NativeDecision::Denied
        },
    )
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
pub async fn deployments_remove(
    app: AppHandle,
    runtime: State<'_, SharedRuntime>,
    deployment_id: String,
) -> Result<(), IpcError> {
    let ctx = runtime.inner().clone();
    origins::remove(ctx.as_ref(), &deployment_id).await?;
    // The row's cascade took the stored rows. What is in memory goes now, not at the next start:
    // an attached window or an open browser session would keep working, and so would what this
    // computer granted the origin's pages (S-01).
    if let Some(lifecycle) = app.try_state::<std::sync::Arc<crate::auth::Lifecycle>>() {
        lifecycle.origin_removed(&deployment_id);
    }
    if let Some(handle) = app.try_state::<LocalTransportHandle>() {
        let transport = handle.transport();
        crate::shell::agent_window::end_origin_on(transport, &deployment_id);
        transport.sessions.revoke_deployment(&deployment_id);
    }
    // What the app's feature holds for that server beyond the rows (T3, `shell::server_trust`).
    if let Some(server) = crate::feature::app().server_trust {
        server.origin_removed(&app, &deployment_id);
    }
    refresh(&app, ctx.as_ref())?;
    Ok(())
}

/// 대화 기록 지우기 (design §10 Q19): every conversation of one origin, with its messages,
/// attachments, permission prompts, command records and session, and nothing else of the origin.
/// What the settings window offers for the app's own origin, which `deployments_remove` refuses.
/// Answers how many conversations went.
#[tauri::command]
pub async fn deployments_clear_history(
    app: AppHandle,
    runtime: State<'_, SharedRuntime>,
    deployment_id: String,
) -> Result<usize, IpcError> {
    origins::get(runtime.inner().as_ref(), &deployment_id)?;
    let backend = app
        .try_state::<std::sync::Arc<crate::runtime::commands::RuntimeBackend>>()
        .map(|state| std::sync::Arc::clone(state.inner()))
        .ok_or_else(|| {
            IpcError::new(
                "RUNTIME_UNAVAILABLE",
                "실행 중인 런타임이 없습니다. 보호 저장소를 열 수 없을 수 있습니다.".to_string(),
            )
        })?;
    backend
        .clear_conversations(&deployment_id)
        .await
        .map_err(|message| IpcError::new("STORAGE_UNAVAILABLE", message))
}

/// Removes a server's row and everything held in memory for it, without asking. `deployments_remove`
/// is the user's; this is the app noticing the Standalone server's address has gone (IST-86-5). A
/// server that never was in the list is nothing to report.
#[cfg(feature = "standalone")]
pub(crate) async fn forget_deployment(app: &AppHandle, ctx: &SharedRuntime, deployment_id: &str) {
    if origins::remove(ctx.as_ref(), deployment_id).await.is_ok() {
        if let Some(lifecycle) = app.try_state::<std::sync::Arc<crate::auth::Lifecycle>>() {
            lifecycle.origin_removed(deployment_id);
        }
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
    let record = origins::set_label(ctx, &deployment_id, &label)?;
    refresh(&app, ctx)?;
    Ok(view(&record, current_status(&app, &deployment_id)))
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
    let record = origins::get(ctx.as_ref(), &deployment_id)?;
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
    Ok(view(&record, current_status(&app, &deployment_id)))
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

// ---------- accounts (plan P4 §5.3) ----------
//
// The only writers of a managed account: this window's commands, never a protocol command (a page
// sees `accounts: native`, and `runners.update` / `runners.remove` refuse a managed account). The
// work is in `runtime::accounts::manage`; these hand it the runtime and the window.

/// The event a sign-in's lines reach the window that asked on. Sent to that window only.
pub const ACCOUNT_SIGN_IN_EVENT: &str = "accounts-sign-in";

impl From<crate::runtime::accounts::manage::AccountError> for IpcError {
    fn from(e: crate::runtime::accounts::manage::AccountError) -> Self {
        use crate::runtime::accounts::manage::AccountError;
        // The operator's detail stays in this computer's log; the window gets the sentence.
        if matches!(e, AccountError::Failed(_) | AccountError::Runner(_)) {
            eprintln!("[relay] 계정 작업 실패: {e:?}");
        }
        IpcError::new(e.code(), e.message())
    }
}

fn runtime_of(app: &AppHandle) -> Result<SharedRuntime, IpcError> {
    app.try_state::<SharedRuntime>()
        .map(|state| std::sync::Arc::clone(state.inner()))
        .ok_or_else(|| {
            IpcError::new(
                "RUNTIME_UNAVAILABLE",
                "앱이 아직 준비되지 않았습니다. 보호 저장소를 열 수 없을 수 있습니다.".to_string(),
            )
        })
}

/// S-01: what this computer granted for a runner names the runner as it was when asked, so an
/// edit here — of what it runs with or as — ends its grants on every origin, as `runners.update`
/// and `runners.remove` do (`Elevations::end_runner`). Its name, prices and model list are not
/// what it runs as.
fn runner_changed(app: &AppHandle, id: &str) {
    if let Some(core) = app.try_state::<LocalTransportHandle>().and_then(|h| h.transport().core().cloned()) {
        core.elevations().end_runner(id);
    }
}

/// Adds an account: `{ provider, name, endpoint?, credential? }` → the account's runner row (the
/// protocol's projection: billing derived, no secret). A CLI provider is a managed account with
/// its own directory; without a credential it needs the provider's sign-in, which ships off.
#[tauri::command]
pub async fn accounts_add(
    app: AppHandle,
    input: crate::runtime::accounts::manage::AddAccount,
) -> Result<serde_json::Value, IpcError> {
    let runtime = runtime_of(&app)?;
    let runner = crate::runtime::accounts::manage::add(&runtime, input).await?;
    let runner = crate::runtime::accounts::manage::fill_models(runtime.as_ref(), runner).await;
    Ok(crate::runtime::accounts::manage::view(&runner))
}

/// Runs the account's CLI sign-in. Its output reaches the calling window as `accounts-sign-in`
/// events `{ accountId, state: running | done | failed, text }`; answers whether it is signed in.
#[tauri::command]
pub async fn accounts_sign_in(
    app: AppHandle,
    window: tauri::WebviewWindow,
    id: String,
) -> Result<bool, IpcError> {
    use tauri::Emitter;
    let runtime = runtime_of(&app)?;
    let label = window.label().to_string();
    let mut sink = move |event: crate::runtime::accounts::manage::SignInEvent| {
        let _ = window.emit_to(tauri::EventTarget::labeled(label.clone()), ACCOUNT_SIGN_IN_EVENT, event);
    };
    let signed_in = crate::runtime::accounts::manage::sign_in(runtime.as_ref(), &id, &mut sink).await?;
    runner_changed(&app, &id);
    Ok(signed_in)
}

/// Stops the running sign-in of that account. Answers whether one was running.
#[tauri::command]
pub fn accounts_cancel_sign_in(id: String) -> bool {
    crate::runtime::accounts::manage::cancel_sign_in(&id)
}

/// Reads whether the account is signed in (from its CLI), and answers its row with `signedIn`.
#[tauri::command]
pub async fn accounts_status(app: AppHandle, id: String) -> Result<serde_json::Value, IpcError> {
    let runtime = runtime_of(&app)?;
    crate::runtime::accounts::manage::status(runtime.as_ref(), &id).await?;
    crate::runtime::accounts::quota::refresh(runtime.as_ref(), &id).await;
    let runner = crate::runtime::runners::find(runtime.as_ref(), &id)
        .await
        .map_err(crate::runtime::accounts::manage::AccountError::from)?;
    Ok(crate::runtime::accounts::manage::view(&runner))
}

/// Replaces an HTTP account's key without changing its other settings; never returns the key.
#[tauri::command]
pub async fn accounts_set_credential(app: AppHandle, id: String, credential: String) -> Result<serde_json::Value, IpcError> {
    let runtime = runtime_of(&app)?;
    let runner = crate::runtime::accounts::manage::set_credential(runtime.as_ref(), &id, &credential).await?;
    runner_changed(&app, &id);
    Ok(crate::runtime::accounts::manage::view(&runner))
}

/// Changes only the user-visible account label; identity, authentication and environment stay.
#[tauri::command]
pub async fn accounts_set_name(app: AppHandle, id: String, name: String) -> Result<serde_json::Value, IpcError> {
    let runtime=runtime_of(&app)?;
    let runner=crate::runtime::accounts::manage::set_name(runtime.as_ref(),&id,&name).await?;
    Ok(crate::runtime::accounts::manage::view(&runner))
}

/// Removes an account: a managed one is signed out and its directory deleted.
#[tauri::command]
pub async fn accounts_remove(app: AppHandle, id: String) -> Result<(), IpcError> {
    let runtime = runtime_of(&app)?;
    crate::runtime::accounts::manage::remove(runtime.as_ref(), &id).await?;
    runner_changed(&app, &id);
    Ok(())
}

/// `tools: "on" | "off"` for an account → its row.
#[tauri::command]
pub async fn accounts_set_tools(
    app: AppHandle,
    id: String,
    tools: crate::runtime::accounts::model::Tools,
) -> Result<serde_json::Value, IpcError> {
    let runtime = runtime_of(&app)?;
    let runner = crate::runtime::accounts::manage::set_tools(runtime.as_ref(), &id, tools).await?;
    runner_changed(&app, &id);
    Ok(crate::runtime::accounts::manage::view(&runner))
}

/// `prices: { [model]: { inPerMTok, outPerMTok } }` (US dollars per million tokens) → its row.
#[tauri::command]
pub async fn accounts_set_prices(
    app: AppHandle,
    id: String,
    prices: std::collections::BTreeMap<String, crate::runtime::accounts::model::Price>,
) -> Result<serde_json::Value, IpcError> {
    let runtime = runtime_of(&app)?;
    let runner = crate::runtime::accounts::manage::set_prices(runtime.as_ref(), &id, prices).await?;
    Ok(crate::runtime::accounts::manage::view(&runner))
}

/// The models an account could be asked for → `["sonnet", …]` (its server's list, its CLI's answer,
/// the documented aliases). Empty when nothing can be asked.
#[tauri::command]
pub async fn accounts_models(app: AppHandle, id: String) -> Result<Vec<String>, IpcError> {
    let runtime = runtime_of(&app)?;
    Ok(crate::runtime::accounts::manage::models(runtime.as_ref(), &id).await?)
}

/// `models: ["sonnet", …]` — the models an account offers to conversations, the whole list → its row.
#[tauri::command]
pub async fn accounts_set_models(
    app: AppHandle,
    id: String,
    models: Vec<String>,
) -> Result<serde_json::Value, IpcError> {
    let runtime = runtime_of(&app)?;
    let runner = crate::runtime::accounts::manage::set_models(runtime.as_ref(), &id, models).await?;
    Ok(crate::runtime::accounts::manage::view(&runner))
}

/// Defaults for new conversations. Omitted model preserves it; blank clears it.
#[tauri::command]
pub async fn accounts_set_defaults(
    app: AppHandle,
    id: String,
    effort: Option<String>,
    mode: Option<String>,
    model: Option<String>,
) -> Result<serde_json::Value, IpcError> {
    let runtime = runtime_of(&app)?;
    let runner = crate::runtime::accounts::manage::set_defaults_with_model(runtime.as_ref(), &id, effort, mode, model).await?;
    runner_changed(&app, &id);
    Ok(crate::runtime::accounts::manage::view(&runner))
}

/// Settings-editor environment entries, including the actual values. Other account projections remain masked.
#[tauri::command]
pub async fn accounts_env(app: AppHandle, id: String) -> Result<Vec<crate::runtime::accounts::manage::EnvEntry>, IpcError> {
    let runtime = runtime_of(&app)?;
    Ok(crate::runtime::accounts::manage::env_names(runtime.as_ref(), &id).await?)
}

/// `env: [{ name, value? }]` — a CLI account's whole environment; an entry without a value keeps
/// the stored one. Answers nothing; the dedicated editor reads values through `accounts_env`.
#[tauri::command]
pub async fn accounts_set_env(
    app: AppHandle,
    id: String,
    env: Vec<crate::runtime::accounts::manage::EnvEntry>,
) -> Result<(), IpcError> {
    let runtime = runtime_of(&app)?;
    crate::runtime::accounts::manage::set_env(&runtime, &id, env).await?;
    runner_changed(&app, &id);
    Ok(())
}

/// Checks that an account answers → `{ ok, detail }`, the detail being what its program said.
#[tauri::command]
pub async fn accounts_test(app: AppHandle, id: String) -> Result<serde_json::Value, IpcError> {
    let runtime = runtime_of(&app)?;
    let (ok, detail) = crate::runtime::accounts::manage::test(runtime.as_ref(), &id).await?;
    Ok(serde_json::json!({ "ok": ok, "detail": detail }))
}

/// `range: { from, to }` (milliseconds) → `[{ accountId, model, day, records, input, output,
/// cacheRead, cacheWrite, costUsd? }]`, one row per account, model and UTC day (plan P4 §5.6).
#[tauri::command]
pub async fn accounts_usage(
    app: AppHandle,
    range: crate::runtime::usage::UsageRange,
) -> Result<Vec<crate::runtime::usage::UsageSum>, IpcError> {
    let runtime = runtime_of(&app)?;
    crate::runtime::usage::sums(runtime.as_ref(), range)
        .await
        .map_err(|message| IpcError::new("USAGE_UNAVAILABLE", message))
}

// ---------- helpers ----------

fn view(record: &OriginRecord, status: ConnectionStatus) -> DeploymentView {
    DeploymentView {
        deployment_id: record.origin.clone(),
        label: record.label.clone(),
        added_at: record.added_at.clone(),
        status,
        status_label: status.label().to_string(),
    }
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
    let records = origins::list(ctx)?;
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
}
