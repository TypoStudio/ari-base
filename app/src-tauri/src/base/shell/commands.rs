// Ported from desktop/src-tauri/src/commands.rs @ 2e25a5d9
//
// The window half of that file's IPC, apart from the per-window login (`window_login.rs`). Which
// page may call which of these is decided in
// `command_names.rs`, which the capability files and `servers::server_capability` are checked
// against. The agent half is not here: the runtime has its own, newer path (`transport::*`).

use tauri::Manager;

use super::{content_filter, servers, window_login};

#[tauri::command]
pub fn app_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

#[tauri::command]
pub async fn list_servers(app: tauri::AppHandle) -> Result<Vec<servers::ServerEntry>, String> {
    servers::load(&app).await
}

#[tauri::command]
pub async fn remove_server(
    app: tauri::AppHandle,
    url: String,
) -> Result<Vec<servers::ServerEntry>, String> {
    let list = servers::remove(&app, &url).await?;
    // The server is no longer one the user chose, so its windows lose the agent (IST-86-4) and what
    // this computer granted its pages ends (S-01). Its registration stays: ending that is the
    // settings window's 연결 해제 (U8).
    if let Ok(origin) = servers::origin_of(&url) {
        if !servers::is_confirmed_origin(&list, &origin) {
            super::agent_window::end_origin(&app, &origin);
            if let Some(ctx) = app.try_state::<crate::runtime::SharedRuntime>() {
                super::login_vault::forget_origin(ctx.inner().as_ref(), &origin);
            }
        }
    }
    Ok(list)
}

/// A server picked from the list or typed in by hand starts without whatever the window held before:
/// at the login screen, or with the server's last login when it has one (IST-86-9). This is the user
/// choosing it, so its tabs waiting in the hold come back too.
#[tauri::command]
pub async fn connect_server(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    url: String,
) -> Result<String, String> {
    window_login::clear_window_token(window.label());
    let connected = servers::connect(&app, &window, &url).await?;
    servers::reopen_held(&app, &window, &servers::origin_of(&connected)?).await;
    Ok(connected)
}

/// The address the picker fills in. Not the top of `list_servers`: that can be an inherited entry.
#[tauri::command]
pub async fn server_to_prefill(app: tauri::AppHandle) -> Result<Option<String>, String> {
    let servers = servers::load(&app).await?;
    Ok(servers::prefill_address(&servers).map(str::to_string))
}

/// Why nothing remote can load in this run, for the picker to say so before anyone tries.
#[tauri::command]
pub fn content_filter_error() -> Option<String> {
    content_filter::failure()
}

#[tauri::command]
pub fn set_window_title(window: tauri::WebviewWindow, title: String) -> Result<(), String> {
    let title = title.trim();
    if title.is_empty() {
        return Ok(());
    }
    // A server's page names itself; the picker's own titles (접속 중 …) are taken as they are.
    let origin = window_login::committed_origin(window.label()).and_then(|o| tauri::Url::parse(&o).ok());
    let shown = match &origin {
        Some(origin) => {
            servers::record_page_title(window.label(), title);
            servers::window_title(window.app_handle(), window.label(), origin)
        }
        None => title.to_string(),
    };
    super::tab_icon::show_title(window.app_handle(), &window, &shown, origin.as_ref());
    Ok(())
}

#[tauri::command]
pub async fn disconnect_server(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
) -> Result<(), String> {
    servers::disconnect(&app, &window).await
}

/// The Standalone entry is brought up here when it is down: this is the picker reaching for it.
#[tauri::command]
pub async fn probe_server(_app: tauri::AppHandle, url: String) -> Result<String, String> {
    #[cfg(feature = "standalone")]
    crate::standalone::ensure_for_url(&_app, &url).await?;
    servers::resolve(&url).await
}

#[tauri::command]
pub async fn open_server_window(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    url: Option<String>,
    tabbed: Option<bool>,
) -> Result<String, String> {
    let tabbed = tabbed.unwrap_or(true);
    // A tab joins the group of the window that asked for it.
    let group = tabbed.then(|| servers::tab_group_of(&window)).flatten();
    let origin = url.as_deref().map(servers::origin_of).transpose()?;
    let label = servers::open_window(&app, url, tabbed, group).await?;
    // The user chose this address on the picker, as with `connect_server`.
    if let (Some(origin), Some(opened)) = (origin, app.get_webview_window(&label)) {
        servers::reopen_held(&app, &opened, &origin).await;
    }
    Ok(label)
}

/// Async, unlike the original: a command that builds a window on the main thread is what deadlocks
/// on WebView2, and a sync command runs there.
#[tauri::command]
pub async fn open_external_window(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    url: String,
    tabbed: Option<bool>,
) -> Result<String, String> {
    let tabbed = tabbed.unwrap_or(true);
    let group = tabbed.then(|| servers::tab_group_of(&window)).flatten();
    servers::open_external_window(&app, &url, tabbed, group)
}

#[tauri::command]
pub fn toggle_tab_overview(window: tauri::WebviewWindow) -> Result<(), String> {
    servers::toggle_tab_overview(&window)
}
