//! The app's windows. Every build has its own (`app_windows`: the app's feature's, 대화, 설정, 활동
//! 로그) on bundled pages; a launch, the tray's 창 열기, a Dock click and a second launch open the
//! feature's window.
//!
//! The `servers` module (Cargo feature, `brand.json` `modules`) adds what IST-86-3 ported from the old
//! desktop shell: a server picker, one window or tab per server, external pages, the saved session
//! and deep links (`servers`, `commands`, `tab_icon`, `login_vault`). Those windows load remote web
//! code, so what reaches the rest of the app from them is decided in one place — see
//! `crate::command_names` and `servers::server_capability`. With the module a launch also brings the
//! saved server windows back.
//!
//! Closing the last window leaves the app running: in the Dock, or with `brand.json` `tray` in the
//! tray ([`keeps_running`]).

pub mod agent_window;
pub mod app_windows;
#[cfg(feature = "servers")]
pub mod commands;
pub mod content_filter;
#[cfg(feature = "servers")]
pub mod login_vault;
pub mod menu;
pub mod notice;
#[cfg(test)]
pub(crate) mod page_tests;
pub mod pages;
#[cfg(all(test, feature = "servers"))]
mod picker_tests;
pub mod placement;
pub mod claude_code_setup;
pub mod runner_guide;
pub mod server_trust;
#[cfg(feature = "servers")]
pub mod servers;
#[cfg(feature = "servers")]
pub mod tab_icon;
#[cfg(target_os = "macos")]
pub mod tabs;
pub mod window_login;
pub mod zoom;

use std::path::{Path, PathBuf};
#[cfg(feature = "servers")]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(feature = "servers")]
use std::sync::Mutex;
#[cfg(feature = "servers")]
use std::time::{Duration, Instant};

use tauri::{AppHandle, Manager, RunEvent, WindowEvent};
#[cfg(feature = "servers")]
use tauri_plugin_window_state::{AppHandleExt, StateFlags};

use app_windows::AppWindow;

/// What a login launch passes (`tauri_plugin_autostart`). A launch the user asked for opens a window;
/// one the OS started on their behalf stays in the tray.
pub const BACKGROUND_ARG: &str = "--background";

/// The settings-file key for starting every launch in the tray, as a login launch does: the agent
/// runs with no window, the way the old relay app was used. Default off. Settings screen label:
/// 시작할 때 창 없이.
pub const STARTUP_SETTINGS_KEY: &str = "startup";
pub const TRAY_ONLY_KEY: &str = "trayOnly";
/// Left in the data folder by a restart that happened with a window on screen, and consumed by the
/// next launch, so 다시 시작 or an app update brings the window back even with tray-only on.
const REOPEN_MARK: &str = "reopen-window";

/// Whether a launch should stay in the tray even without `BACKGROUND_ARG`. Asking for a window
/// afterwards (tray, Dock, a second launch) still opens one. Takes the data folder rather than the
/// runtime context so `setup` can decide before the store is opened. Never without a tray
/// (`tray::ENABLED`): a stored setting from such a build is ignored, and a launch opens the window.
pub fn start_in_tray(data_dir: &Path) -> bool {
    crate::tray::ENABLED
        && tray_only_in(&crate::runtime::context::app_file_path(
        data_dir,
        &crate::runtime::context::AppFile::Settings,
    ))
}

/// The same read, given the settings file itself.
pub fn tray_only_in(settings_file: &Path) -> bool {
    std::fs::read_to_string(settings_file)
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|v| v.get(STARTUP_SETTINGS_KEY)?.get(TRAY_ONLY_KEY)?.as_bool())
        .unwrap_or(false)
}

/// Called right before the app restarts itself. A restart the user started from a window should
/// come back with one, which tray-only would otherwise swallow.
pub fn mark_reopen_after_restart<R: tauri::Runtime>(app: &AppHandle<R>) {
    let any_visible = app
        .webview_windows()
        .values()
        .any(|w| w.is_visible().unwrap_or(false));
    if !any_visible {
        return;
    }
    if let Ok(dir) = app.path().app_data_dir() {
        let _ = std::fs::write(dir.join(crate::storage::DATA_SUBDIR).join(REOPEN_MARK), b"");
    }
}

/// Reads and removes the mark `mark_reopen_after_restart` left.
pub fn take_reopen_mark(data_dir: &Path) -> bool {
    std::fs::remove_file(data_dir.join(REOPEN_MARK)).is_ok()
}

/// The capability files of the optional modules this build carries, as text. They live in
/// `modules/<module>/capabilities/`, outside the folder tauri-build reads, because their permissions
/// exist only in a build with the module: `setup` grants these before any window opens, and the ACL
/// tests add the same ones to the authority they resolve against. A module that is off is in neither.
/// The built-in model's file (`modules/localmodel/`) is in every build: it is no longer optional.
pub fn module_capabilities() -> Vec<String> {
    #[allow(unused_mut)]
    let mut list: Vec<String> = Vec::new();
    #[cfg(feature = "servers")]
    list.extend(
        [
            include_str!("../../../modules/servers/capabilities/shell-picker.json"),
            include_str!("../../../modules/servers/capabilities/bundled-opener.json"),
            include_str!("../../../modules/servers/capabilities/agent-local.json"),
            include_str!("../../../modules/servers/capabilities/ui-boot.json"),
        ]
        .map(str::to_string),
    );
    // The app feature's external-window commands, when it has any (none by default: S-27).
    #[cfg(feature = "servers")]
    list.extend(servers::external_capability().map(|capability| capability.to_string()));
    #[cfg(feature = "standalone")]
    list.extend(
        [
            include_str!("../../../modules/standalone/capabilities/standalone.json"),
            include_str!("../../../modules/standalone/capabilities/standalone-entry.json"),
        ]
        .map(str::to_string),
    );
    list.push(include_str!("../../../modules/localmodel/capabilities/localmodel.json").to_string());
    list
}

/// The `<scheme>://open?url=…` deep link (`brand.json` `deepLinkScheme`).
pub const OPEN_ACTION: &str = "open";

/// The window files the old desktop wrote at the root of the bundle folder, read and kept up as they
/// are. Everything else it left there stays untouched, and the agent's own data is under
/// `storage::DATA_SUBDIR`.
pub const SERVERS_FILE: &str = "servers.json";
pub const SESSION_FILE: &str = "session.json";
pub const ZOOM_FILE: &str = "zoom.json";
/// This app's own: the tabs of a saved session waiting for the user to connect to their server, so
/// that `session.json` can be overwritten without losing them. See `servers::secure_saved_session`.
pub const HELD_FILE: &str = "session-held.json";

fn window_file_in(root: &Path, name: &str) -> PathBuf {
    root.join(name)
}

fn window_file(app: &AppHandle, name: &str) -> Result<PathBuf, String> {
    let root = app
        .path()
        .app_config_dir()
        .map_err(|e| format!("app_config_dir lookup failed: {e}"))?;
    std::fs::create_dir_all(&root).map_err(|e| format!("create_dir_all {root:?}: {e}"))?;
    Ok(window_file_in(&root, name))
}

/// Server addresses the shell has connected to, most recent first.
/// Kept outside the webview so signing out never clears the list.
#[cfg(feature = "servers")]
pub fn servers_path(app: &AppHandle) -> Result<PathBuf, String> {
    window_file(app, SERVERS_FILE)
}

/// Which servers were open in which windows, so a restart comes back to the same set.
#[cfg(feature = "servers")]
pub fn session_path(app: &AppHandle) -> Result<PathBuf, String> {
    window_file(app, SESSION_FILE)
}

/// Saved tabs waiting for their server to be confirmed.
#[cfg(feature = "servers")]
pub fn held_path(app: &AppHandle) -> Result<PathBuf, String> {
    window_file(app, HELD_FILE)
}

/// The page zoom level shared by every window.
pub fn zoom_path(app: &AppHandle) -> Result<PathBuf, String> {
    window_file(app, ZOOM_FILE)
}

/// Throttles the window-state save on move and resize.
#[cfg(feature = "servers")]
pub struct WindowStateLastSave(Mutex<Instant>);

#[cfg(feature = "servers")]
impl WindowStateLastSave {
    pub fn new() -> Self {
        WindowStateLastSave(Mutex::new(Instant::now() - Duration::from_secs(1)))
    }
}

#[cfg(feature = "servers")]
impl Default for WindowStateLastSave {
    fn default() -> Self {
        Self::new()
    }
}

/// Flipped once the saved windows are back. A deep link that starts the app arrives before
/// that, and acting on it first would leave the restore to open a second window on the same server.
#[cfg(feature = "servers")]
pub struct SessionRestored(tokio::sync::watch::Sender<bool>);

#[cfg(feature = "servers")]
impl SessionRestored {
    pub fn new() -> Self {
        SessionRestored(tokio::sync::watch::channel(true).0)
    }
}

#[cfg(feature = "servers")]
impl Default for SessionRestored {
    fn default() -> Self {
        Self::new()
    }
}

/// The macOS activation policy: Regular while one of the app's main windows is on screen — the
/// feature's and agent windows, and with `servers` a server window — Accessory otherwise.
///
/// An Accessory app has no Dock icon and no menu bar, which is what a tray app wants and what makes
/// every shortcut unreachable in a window app. Regular for as long as such a window is up gives back
/// the Dock icon, the menu bar and Cmd+Tab; when the last one goes, the app returns to being a
/// menu-bar item. The settings and log windows do not count: those are the tray's own screens, and
/// they have always opened in Accessory mode. Only with a tray (`tray::ENABLED`): without one the
/// app stays Regular, because the Dock icon is then the only way back to it.
#[cfg(target_os = "macos")]
fn set_activation_policy(app: &AppHandle, policy: tauri::ActivationPolicy) {
    if let Err(e) = app.set_activation_policy(policy) {
        eprintln!("[shell] 활성화 정책을 바꾸지 못했습니다: {e}");
    }
}

/// A main window is about to exist.
pub fn window_opening(_app: &AppHandle) {
    #[cfg(target_os = "macos")]
    set_activation_policy(_app, tauri::ActivationPolicy::Regular);
}

/// Whether `label` is one of the windows that keep the app Regular (see `set_activation_policy`).
pub(crate) fn is_main_window(label: &str) -> bool {
    AppWindow::from_label(label).is_some_and(AppWindow::is_main) || is_shell_window(label)
}

/// `leaving` has gone, or is hidden. It may still be listed at this point, so it is left out by name;
/// a hidden app window is not on screen, so only those on screen count — a tab behind another too.
fn window_gone(_app: &AppHandle, _leaving: &str) {
    #[cfg(target_os = "macos")]
    if crate::tray::ENABLED
        && !_app.webview_windows().iter().any(|(label, window)| {
        label != _leaving
            && is_main_window(label)
            && (is_shell_window(label) || tabs::on_screen(_app, window))
    }) {
        set_activation_policy(_app, tauri::ActivationPolicy::Accessory);
    }
}

/// An app window was closed, which hides it (`app_windows`).
pub(crate) fn window_hidden(app: &AppHandle, label: &str) {
    if is_main_window(label) {
        window_gone(app, label);
    }
}

/// A window of the `servers` module: a server window or an external one. None in a build without it.
pub fn is_shell_window(_label: &str) -> bool {
    #[cfg(feature = "servers")]
    return servers::is_shell_window(_label);
    #[cfg(not(feature = "servers"))]
    false
}

/// Brings an app that was only a menu-bar item to the front. Without this a window opened from the
/// tray lands behind whatever the user was in, because showing a window does not activate its app.
#[cfg(target_os = "macos")]
pub(crate) fn activate_app(app: &AppHandle) {
    let _ = app.run_on_main_thread(|| unsafe {
        let nsapp: *mut objc2::runtime::AnyObject =
            objc2::msg_send![objc2::class!(NSApplication), sharedApplication];
        let _: () = objc2::msg_send![nsapp, activateIgnoringOtherApps: true];
    });
}

/// 전체 작업 중단 — the app menu's and the tray's. Design §8's separate item: every running session
/// ends, and no connection is paused or signed out. Nothing is asked first — the whole point of the
/// item is that somebody wants it to stop now.
pub fn stop_all_work(app: &AppHandle) {
    // `None` on a run whose credential store refused: there is no storage, no session store and
    // nothing to stop. Said rather than pretending the action happened.
    let Some(lifecycle) = app
        .try_state::<std::sync::Arc<crate::auth::Lifecycle>>()
        .map(|state| std::sync::Arc::clone(state.inner()))
    else {
        eprintln!("[relay] 중단할 런타임이 없습니다");
        return;
    };
    tauri::async_runtime::spawn(async move {
        let report = lifecycle.abort_all_work().await;
        // The work the app's feature runs outside any conversation turn.
        let feature_work = match crate::feature::app().protocol {
            Some(feature) => feature.stop_all_work().await,
            None => 0,
        };
        eprintln!("[relay] 전체 작업 중단: 세션 {}, 작업 {feature_work}", report.sessions_stopped);
    });
}

/// Whether the app refuses an exit request (`RunEvent::ExitRequested`). Only one with no code is: the
/// last window closing. Quit — the app menu's, ⌘Q, the tray's 종료 — calls `app.exit`, which carries a
/// code. The app stays in the tray with one, and on macOS in the Dock without; elsewhere, with no
/// tray, nothing would be left to come back to, so it ends.
pub fn keeps_running(code: Option<i32>) -> bool {
    code.is_none() && (crate::tray::ENABLED || cfg!(target_os = "macos"))
}

/// Someone asked for the window while the content filter was still compiling.
#[cfg(feature = "servers")]
static OPEN_WHEN_SETTLED: AtomicBool = AtomicBool::new(false);

/// brand.json `launch` is `"servers"`: opening the app opens the server windows alone (`build.rs`
/// refuses it without the `servers` module).
#[cfg(feature = "servers")]
pub(crate) const LAUNCH_SERVERS: bool = !env!("BRAND_LAUNCH_SERVERS").is_empty();

/// What a launch, the tray's 창 열기, a click on the Dock icon and a second launch all mean: the app's
/// feature's window, and with `servers` the saved server windows too when none is up yet — or, when
/// the product launches into its servers (brand.json `launch`), the server windows alone: the one up,
/// else the saved session, else the picker.
pub fn open_app(app: &AppHandle) {
    #[cfg(feature = "servers")]
    {
        let (servers, feature) =
            opens(LAUNCH_SERVERS, || servers::front_server_window(app).is_none() && servers::has_saved_session(app));
        if servers {
            open_main_window(app);
        }
        if !feature {
            return;
        }
    }
    app_windows::open(app, AppWindow::App, None);
}

/// What [`open_app`] opens: (the server windows, the feature's window). `restore` says whether a saved
/// session is waiting with no server window up; it is read only when the feature's window opens.
#[cfg(feature = "servers")]
fn opens(launch_servers: bool, restore: impl FnOnce() -> bool) -> (bool, bool) {
    if launch_servers {
        (true, false)
    } else {
        (restore(), true)
    }
}

/// Opens the server windows: the one already there, or a new main window on the picker and the saved
/// session. What the tray's 서버 목록 means, the menu's 서버 선택 화면 asked from no server window,
/// and part of [`open_app`].
#[cfg(feature = "servers")]
pub fn open_main_window(app: &AppHandle) {
    #[cfg(target_os = "macos")]
    activate_app(app);

    // No window can be built yet: it would keep a configuration without the rule list for good. This
    // runs on the main thread, which must not wait, so the filter's callback comes back here. A link
    // arriving meanwhile waits for the session that is about to be restored.
    if content_filter::is_pending() {
        OPEN_WHEN_SETTLED.store(true, Ordering::SeqCst);
        app.state::<SessionRestored>().0.send_replace(false);
        return;
    }

    if let Some(window) = servers::front_server_window(app) {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
        return;
    }

    // A link arriving from here on waits for the windows it may belong in. Before the window, so a
    // caller that finds the restore already under way has something to wait on.
    app.state::<SessionRestored>().0.send_replace(false);
    servers::begin_restore();
    if let Err(e) = servers::build_shell_window(
        app,
        servers::MAIN_LABEL,
        tauri::WebviewUrl::App(servers::PICKER_PAGE.into()),
        servers::DEFAULT_TITLE,
        false,
        None,
    ) {
        eprintln!("[shell] 창을 열지 못했습니다: {e}");
        servers::end_restore();
        app.state::<SessionRestored>().0.send_replace(true);
        return;
    }

    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(e) = servers::restore_session(&handle).await {
            eprintln!("[shell] 세션 복원 실패: {e}");
        }
        servers::end_restore();
        // Releases any deep link that arrived while this was still running.
        handle.state::<SessionRestored>().0.send_replace(true);
        // A window left hidden would look like the app never started, so give the restored page a
        // moment and then reveal whatever is there.
        tokio::time::sleep(Duration::from_secs(3)).await;
        if let Some(window) = handle.get_webview_window(servers::MAIN_LABEL) {
            let _ = window.show();
        }
    });
}

/// Brings the saved session back if nothing has yet, and waits until it is back. What a path to a
/// server window goes through, because a window opened on its own would have its saves overwrite the
/// session with that one window. The timeout is only so a restore that never finishes cannot swallow
/// whoever is waiting.
#[cfg(feature = "servers")]
pub async fn ensure_session_restored(app: &AppHandle) {
    if servers::needs_restore(app) {
        open_main_window(app);
    }
    let mut restored = app.state::<SessionRestored>().0.subscribe();
    let _ = tokio::time::timeout(Duration::from_secs(15), restored.wait_for(|done| *done)).await;
}

/// One `<scheme>://open?url=…` link.
#[cfg(feature = "servers")]
pub fn route_open_link(app: &AppHandle, link: &str) {
    let Some(target) = servers::deep_link_target(link) else {
        eprintln!("[shell] 링크에 열 주소가 없습니다");
        return;
    };
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        // Before anything is raised: a page on somebody else's site does not get to bring up a window
        // by naming a server the user has not connected to here.
        if let Err(e) = servers::link_target(&app, &target).await {
            eprintln!("[shell] 링크 열기 실패: {e}");
            return;
        }
        // The link may be what started the app, or arrive with only the tray up, in which case the
        // saved windows are on their way back or have yet to start, and the one this belongs in does
        // not exist yet.
        ensure_session_restored(&app).await;
        if let Err(e) = servers::open_deep_link(&app, &target).await {
            eprintln!("[shell] 링크 열기 실패: {e}");
        }
    });
}

/// Everything the shell needs from `setup`. `background` is a launch that stays in the tray.
pub fn setup(app: &AppHandle, background: bool) {
    #[cfg(feature = "servers")]
    servers::remember_app_handle(app.clone());
    // Before any window is on screen, so the first paint is already at the right size.
    zoom::restore(app);
    #[cfg(all(target_os = "macos", feature = "servers"))]
    {
        let ko = menu::menu_in_korean();
        let tr = |korean: &'static str, english: &'static str| if ko { korean } else { english };
        servers::set_titlebar_labels(tr("뒤로", "Back"), tr("새로고침", "Reload"), tr("새 탭", "New Tab"));
        servers::install_tab_key_monitor(app.clone());
        // Right-clicking a tab: AppKit has no hook for adding to the menu it would show, so the
        // shell puts up its own. The labels come from here to keep every menu string together.
        servers::install_tab_context_menu(
            app.clone(),
            servers::TabMenuLabels {
                new_tab: tr("새 탭", "New Tab"),
                duplicate: tr("탭 복제", "Duplicate Tab"),
                duplicate_in_window: tr("탭을 새 창으로 복제", "Duplicate Tab in New Window"),
                close: tr("탭 닫기", "Close Tab"),
            },
        );
    }
    menu::install(app);
    if !background {
        open_app(app);
        // In front of the main window, once probing has said no runner is usable.
        runner_guide::at_launch(app);
    }
    // Last: `open_main_window` above has to find it pending. A failure is said in the log here and on
    // the picker, which still opens. Only the server windows are built with the filter.
    #[cfg(feature = "servers")]
    content_filter::start(app, |app| {
        if let Some(reason) = content_filter::failure() {
            eprintln!("[shell] {reason}");
        }
        if OPEN_WHEN_SETTLED.swap(false, Ordering::SeqCst) {
            open_main_window(app);
        }
    });
}

/// The windows whose commits `window_login` is told about: the windows that take the agent — agent,
/// settings, the feature's, chat — and with `servers` the shell's, and the runner guide, whose own
/// commands answer only their committed page. The agent commands open only for a window whose committed document is a
/// bundled page, so without this they never would there. Not the confirmation or log window:
/// neither holds a command that asks.
pub(crate) fn tracks_commits(label: &str) -> bool {
    is_shell_window(label)
        || matches!(
            AppWindow::from_label(label),
            Some(AppWindow::App | AppWindow::Agent | AppWindow::Settings | AppWindow::Guide | AppWindow::Chat)
        )
}

/// Windows start hidden and are revealed by the first page worth showing.
pub fn on_page_load(webview: &tauri::Webview, payload: &tauri::webview::PageLoadPayload<'_>) {
    let window = webview.window();
    let label = window.label().to_string();
    if !tracks_commits(&label) {
        return;
    }
    // `Started` is wry's didCommitNavigation (ContentLoading on Windows): the one moment a window's
    // document is known to have changed, as opposed to its URL, which moves ahead of it.
    let started = matches!(payload.event(), tauri::webview::PageLoadEvent::Started);
    if started {
        window_login::record_commit(&label, payload.url(), pages::is_picker_url(payload.url()));
    } else {
        app_windows::chat_page_loaded(webview);
    }
    // The app's own windows set their own titles and visibility.
    #[cfg(feature = "servers")]
    on_shell_page_load(webview, payload, &label, started);
}

/// The rest of [`on_page_load`], for a server or external window.
#[cfg(feature = "servers")]
fn on_shell_page_load(webview: &tauri::Webview, payload: &tauri::webview::PageLoadPayload<'_>, label: &str, started: bool) {
    let window = webview.window();
    let label = label.to_string();
    if !servers::is_shell_window(&label) {
        return;
    }
    servers::mark_loaded(&label);
    if started {
        servers::clear_page_title(&label);
    }

    // The tab bar a restored session brings with it is in place by now, and the page it would
    // otherwise cut the top off of is the one that just loaded.
    #[cfg(target_os = "macos")]
    servers::fit_all_web_content(window.app_handle());

    let Ok(url) = webview.url() else { return };
    let on_picker = servers::is_picker_url(&url);

    // Name the window after the page it is now on. `connect` already does this, but the picker's
    // connecting spinner keeps ticking until the webview is torn down, so its last tick could land
    // afterwards and leave the tab reading "접속 중 …" forever. A site that sets its own title — our
    // own web app does, via `set_window_title` — is kept across this document's later load events,
    // which can arrive after it has booted; an external site keeps the host.
    let title = if on_picker {
        servers::app_page_title(&url)
    } else {
        servers::window_title(window.app_handle(), &label, &url)
    };
    if let Some(shell) = window.app_handle().get_webview_window(&label) {
        tab_icon::show_title(window.app_handle(), &shell, &title, (!on_picker).then_some(&url));
    }

    if saves_session_on_load(&label, payload.event(), on_picker) {
        let app = window.app_handle().clone();
        tauri::async_runtime::spawn(async move {
            if let Err(e) = servers::save_session(&app).await {
                eprintln!("[shell] 세션 저장 실패: {e}");
            }
        });
    }

    // When a saved session is about to replace the picker, that first load is skipped so the picker
    // is never seen — decided from the URL in hand rather than a flag set during setup, which the
    // page load can beat.
    let waiting_for_restore = on_picker
        && label == servers::MAIN_LABEL
        && content_filter::failure().is_none()
        && servers::has_saved_session(window.app_handle());
    if waiting_for_restore {
        return;
    }

    if servers::first_show(&label) {
        let _ = window.show();
        // A restored session's tabs open while the main window is still hidden, with nothing to join.
        #[cfg(target_os = "macos")]
        if let Some(window) = webview.app_handle().get_webview_window(&label) {
            servers::join_tab_group(webview.app_handle(), &window);
        }
        // AppKit may only add its tab commands once a window is actually on screen.
        #[cfg(target_os = "macos")]
        servers::strip_appkit_tab_menu_items();
    }
}

/// Whether a finished page load should record the session. `connect` saves as it navigates, but the
/// window still reports the picker (or nothing) at that point, so that save leaves the window out —
/// a server picked on the picker was missing from `session.json` until something else saved, and a
/// crash in between lost it. Its first server page is where it can be recorded. A no-op while the
/// session is frozen, which covers the loads a restore brings with it.
#[cfg(feature = "servers")]
fn saves_session_on_load(
    label: &str,
    event: tauri::webview::PageLoadEvent,
    on_picker: bool,
) -> bool {
    servers::is_server_window(label)
        && event == tauri::webview::PageLoadEvent::Finished
        && !on_picker
}

pub fn on_window_event(_window: &tauri::Window, _event: &WindowEvent) {
    #[cfg(feature = "servers")]
    on_shell_window_event(_window, _event);
}

/// [`on_window_event`] for a server or external window.
#[cfg(feature = "servers")]
fn on_shell_window_event(window: &tauri::Window, event: &WindowEvent) {
    let label = window.label();
    if !servers::is_shell_window(label) {
        return;
    }
    let app = window.app_handle();

    // By the time the last server window is destroyed the session would be saved as an empty list.
    // Capture it here, while the window still exists and still knows its page, and stop later saves
    // from overwriting it. This is what the next 창 열기 or launch comes back to.
    if matches!(event, WindowEvent::CloseRequested { .. })
        && servers::is_server_window(label)
        && !servers::is_session_frozen()
        && app
            .webview_windows()
            .keys()
            .filter(|label| servers::is_server_window(label))
            .count()
            <= 1
    {
        if let Err(e) = servers::save_session_blocking(app) {
            eprintln!("[shell] 세션 저장 실패: {e}");
        }
        servers::freeze_session();
    }

    if matches!(event, WindowEvent::Destroyed) {
        // A window the user closed takes its kept login with it; one that goes because the app is
        // quitting, or because it was the last window, is part of the saved session (IST-86-4).
        if let Some(ctx) = app.try_state::<crate::runtime::SharedRuntime>() {
            login_vault::release(ctx.inner().as_ref(), label, !servers::is_session_frozen());
        }
        // Labels are reused once a window is gone.
        servers::forget_window(label);
        window_gone(app, label);
        // Closing the second-to-last tab takes the tab bar with it, handing the rest of the group
        // back the height it was using.
        #[cfg(target_os = "macos")]
        servers::fit_all_web_content(app);
        // A no-op once frozen: windows are destroyed one at a time, and the last save would record
        // an empty session.
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            if let Err(e) = servers::save_session(&app).await {
                eprintln!("[shell] 세션 저장 실패: {e}");
            }
        });
        return;
    }

    if matches!(event, WindowEvent::Focused(true)) {
        servers::record_focus(label);
        // AppKit only adds its own tab commands once a tab bar exists, which happens well after
        // startup. Sweeping on focus catches them before the menu can be opened. Tabs dragged out,
        // windows merged: it also rearranges tab groups without telling anyone, and every
        // rearrangement moves a tab bar.
        #[cfg(target_os = "macos")]
        {
            servers::fit_all_web_content(app);
            servers::strip_appkit_tab_menu_items();
        }
    }

    if matches!(event, WindowEvent::Moved(_) | WindowEvent::Resized(_)) {
        let state = app.state::<WindowStateLastSave>();
        let mut last = state.0.lock().expect("WindowStateLastSave poisoned");
        if last.elapsed() >= Duration::from_millis(500) {
            *last = Instant::now();
            let _ = app.save_window_state(StateFlags::all());
        }
    }
}

/// The shell's part of the app's run loop.
pub fn on_run_event(_app: &AppHandle, event: &RunEvent) {
    #[cfg(feature = "servers")]
    let app = _app;
    match event {
        // `code` is None only when the windows ran out, which leaves the app up (`keeps_running`):
        // the close handler has already kept the session, and there is nothing left here to read it
        // from. A code is Quit; capture the session while the windows still exist and still know
        // which page each one is on — in-app navigation never went through `connect`, so the entry
        // written back then points at the server's front page.
        #[cfg(feature = "servers")]
        RunEvent::ExitRequested { code: Some(_), .. } | RunEvent::Exit => {
            if let Err(e) = servers::save_session_blocking(app) {
                eprintln!("[shell] 세션 저장 실패: {e}");
            }
            servers::freeze_session();
        }
        // The windows ran out and the app ends with them (no tray, not macOS): the close handler kept
        // the session, and `Exit` must not write the empty list over it.
        #[cfg(feature = "servers")]
        RunEvent::ExitRequested { code: None, .. } if !keeps_running(None) => servers::freeze_session(),
        // A click on the Dock icon, or launching the app again from Finder while it is a menu-bar
        // item. With a main window already up, macOS's own answer — bring it forward — is the right
        // one; the settings or log window alone is not the app's window.
        #[cfg(target_os = "macos")]
        RunEvent::Reopen {
            has_visible_windows,
            ..
        } => {
            let any_main_window = _app
                .webview_windows()
                .iter()
                .any(|(label, window)| is_main_window(label) && window.is_visible().unwrap_or(false));
            if !*has_visible_windows || !any_main_window {
                open_app(_app);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A product that launches into its servers opens them alone, whatever is up; otherwise the
    /// feature's window, with the saved server windows when they are waiting.
    #[cfg(feature = "servers")]
    #[test]
    fn opening_the_app_follows_the_launch_choice() {
        assert_eq!(opens(true, || panic!("not read")), (true, false));
        assert_eq!(opens(false, || true), (true, true));
        assert_eq!(opens(false, || false), (false, true));
    }

    /// Quit carries a code and is never refused; the last window closing has none and leaves the app
    /// up where it has somewhere to be — the tray, or the Dock on macOS.
    #[test]
    fn quit_always_exits_and_the_last_window_closing_does_not() {
        assert!(!keeps_running(Some(0)), "Quit (app.exit(0))");
        assert!(!keeps_running(Some(1)));
        assert_eq!(keeps_running(None), crate::tray::ENABLED || cfg!(target_os = "macos"));
    }

    /// Without a tray a stored "start in the tray" is ignored: there would be nothing to start in.
    #[test]
    fn without_a_tray_a_launch_never_stays_in_it() {
        let dir = tempfile::tempdir().expect("temp dir");
        let file = crate::runtime::context::app_file_path(dir.path(), &crate::runtime::context::AppFile::Settings);
        std::fs::create_dir_all(file.parent().expect("parent")).expect("dir");
        std::fs::write(&file, r#"{"startup":{"trayOnly":true}}"#).expect("settings");
        assert!(tray_only_in(&file));
        assert_eq!(start_in_tray(dir.path()), crate::tray::ENABLED);
    }

    /// Window files sit at the root of the bundle folder, where the old desktop kept them, and not
    /// with the agent's data.
    #[test]
    fn window_files_are_at_the_bundle_root() {
        let root = Path::new("/bundle");
        for name in [SERVERS_FILE, SESSION_FILE, ZOOM_FILE, HELD_FILE] {
            let path = window_file_in(root, name);
            assert_eq!(path, root.join(name));
            assert!(!path.starts_with(root.join(crate::storage::DATA_SUBDIR)));
        }
    }

    /// `send`, in the original, updates nothing once the last receiver has gone — which is every
    /// time here, the one from `channel` being dropped on the spot. A link arriving after the
    /// restore then sat out the whole timeout.
    #[cfg(feature = "servers")]
    #[test]
    fn the_restore_flag_holds_its_value_with_no_receiver_around() {
        let restored = SessionRestored::new();
        assert!(*restored.0.borrow(), "a launch with no window has nothing to wait for");
        restored.0.send_replace(false);
        assert!(!*restored.0.subscribe().borrow());
        restored.0.send_replace(true);
        assert!(*restored.0.subscribe().borrow());
    }

    /// A server window that has finished loading a server page is recorded; the picker, a load
    /// still under way, and windows that are not part of the session are not.
    #[cfg(feature = "servers")]
    #[test]
    fn a_server_page_finishing_its_load_saves_the_session() {
        use tauri::webview::PageLoadEvent::{Finished, Started};
        assert!(saves_session_on_load(servers::MAIN_LABEL, Finished, false));
        assert!(saves_session_on_load("server-2", Finished, false));
        assert!(!saves_session_on_load("server-2", Started, false));
        assert!(!saves_session_on_load(servers::MAIN_LABEL, Finished, true));
        assert!(!saves_session_on_load("ext-1", Finished, false));
    }
}
