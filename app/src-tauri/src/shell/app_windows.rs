//! The app's own windows: 메모 (notes, the one a launch opens), 대화 (agent), 설정 (settings) and
//! 활동 로그 (logs), and the runner guide (`guide`, see `runner_guide`). One of each, on a bundled page, built at runtime so the app can start with
//! nothing on screen. Asking for one that is open brings it forward; closing one hides it, because
//! the tray is the app and a hidden webview reopens instantly.
//!
//! The confirmation window is the runtime's (`runtime::confirm_window`), and the windows that show
//! servers are the `servers` module's. With that module, an app window opens as a tab of the window
//! the user is in, as the settings and log windows always have.
//!
//! What a page may ask for is `open_app_window` (`command_names::APP_NAV`): a window by name, the
//! settings window's accounts section, or the agent window focused on one conversation. The request
//! reaches the page as a value Rust wrote — an init script on creation, an event once it is open —
//! never as a URL, so no page decides what another one loads.

use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder, WindowEvent};

const PRODUCT: &str = env!("BRAND_PRODUCT_NAME");

/// One of the app's own windows. The label is the page's name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppWindow {
    Notes,
    Agent,
    Settings,
    Logs,
    /// The runner guide: a small window of its own over the app's main window while no runner is
    /// usable (`shell::runner_guide`). Closing it closes it, rather than hiding it.
    Guide,
}

impl AppWindow {
    pub const ALL: [AppWindow; 5] =
        [AppWindow::Notes, AppWindow::Agent, AppWindow::Settings, AppWindow::Logs, AppWindow::Guide];

    pub fn label(self) -> &'static str {
        match self {
            AppWindow::Notes => "notes",
            AppWindow::Agent => "agent",
            AppWindow::Settings => crate::SETTINGS_LABEL,
            AppWindow::Logs => crate::LOGS_LABEL,
            AppWindow::Guide => super::runner_guide::LABEL,
        }
    }

    pub fn from_label(label: &str) -> Option<AppWindow> {
        AppWindow::ALL.into_iter().find(|w| w.label() == label)
    }

    fn page(self) -> String {
        format!("{}.html", self.label())
    }

    fn title(self) -> String {
        let ko = super::menu::menu_in_korean();
        let tr = |korean: &'static str, english: &'static str| if ko { korean } else { english };
        match self {
            AppWindow::Notes => format!("{PRODUCT} — {}", tr("메모", "Notes")),
            AppWindow::Agent => format!("{PRODUCT} — {}", tr("대화", "Conversations")),
            // The settings and log windows' titles as they were.
            AppWindow::Settings => format!("{PRODUCT} 설정"),
            AppWindow::Logs => format!("{PRODUCT} — 활동 로그"),
            AppWindow::Guide => format!("{PRODUCT} — {}", tr("에이전트 연결", "Set up a runner")),
        }
    }

    /// Inner size and minimum size, logical.
    fn size(self) -> ((f64, f64), (f64, f64)) {
        match self {
            AppWindow::Notes => ((960.0, 680.0), (560.0, 420.0)),
            AppWindow::Agent => ((1100.0, 720.0), (720.0, 480.0)),
            // Wide enough for the side menu next to the server table's eight columns.
            AppWindow::Settings => ((1100.0, 700.0), (820.0, 480.0)),
            // Wider than tall: log lines are long and are read in sequence.
            AppWindow::Logs => ((980.0, 560.0), (560.0, 320.0)),
            // A few sentences and two buttons.
            AppWindow::Guide => ((520.0, 400.0), (440.0, 340.0)),
        }
    }

    /// The windows that are the app rather than its tray screens: while one is on screen the app has
    /// a Dock icon and a menu bar (`shell::window_opening`). The settings and log windows have always
    /// opened without changing that.
    pub fn is_main(self) -> bool {
        matches!(self, AppWindow::Notes | AppWindow::Agent)
    }
}

/// What a page is told when it is opened for something: `init` runs before the page's own script
/// on creation, `event` is dispatched to the page when the window is already open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Signal {
    init: String,
    event: String,
}

impl Signal {
    /// The settings window on its 업데이트 section.
    pub fn show_updates() -> Signal {
        Signal {
            init: "window.__APP_SHOW_UPDATES__ = true;".into(),
            event: "window.dispatchEvent(new Event('app-show-updates'))".into(),
        }
    }

    /// The settings window on its accounts section.
    pub fn show_accounts() -> Signal {
        Signal {
            init: "window.__APP_SHOW_ACCOUNTS__ = true;".into(),
            event: "window.dispatchEvent(new Event('app-show-accounts'))".into(),
        }
    }

    /// The agent window, asked to select `id` — already checked by [`request`]. Written as a JSON
    /// string, so nothing in it is ever read as script.
    fn focus_conversation(id: &str) -> Signal {
        let id = serde_json::Value::from(id).to_string();
        Signal {
            init: format!("window.__APP_FOCUS_CONVERSATION__ = {id};"),
            event: format!("window.dispatchEvent(new CustomEvent('app-focus-conversation', {{ detail: {id} }}))"),
        }
    }
}

/// Why `open_app_window` refused. The strings are the page's.
pub const BAD_WINDOW: &str = "invalid_window";
pub const BAD_SECTION: &str = "invalid_section";
pub const BAD_CONVERSATION: &str = "invalid_conversation";

/// What a page asked for, checked: a window a page may open (not the log window, which only the menu
/// and tray open; the runner guide, which the agent window opens when a conversation is asked for
/// with no runner to hold it), a section only of the settings window and only `accounts`, and a conversation only
/// of the agent window and only as a `conv_` id.
pub fn request(
    window: &str,
    section: Option<&str>,
    conversation_id: Option<&str>,
) -> Result<(AppWindow, Option<Signal>), &'static str> {
    let window = match window {
        "notes" => AppWindow::Notes,
        "agent" => AppWindow::Agent,
        "settings" => AppWindow::Settings,
        "guide" => AppWindow::Guide,
        _ => return Err(BAD_WINDOW),
    };
    let section = match (window, section) {
        (_, None) => None,
        (AppWindow::Settings, Some("accounts")) => Some(Signal::show_accounts()),
        _ => return Err(BAD_SECTION),
    };
    let focus = match (window, conversation_id) {
        (_, None) => None,
        (AppWindow::Agent, Some(id))
            if id.starts_with("conv_") && crate::runtime::ids::ConversationId::parse(id).is_ok() =>
        {
            Some(Signal::focus_conversation(id))
        }
        _ => return Err(BAD_CONVERSATION),
    };
    Ok((window, section.or(focus)))
}

/// Opens one of the app's windows from a page of the app's own (`command_names::APP_NAV`).
#[tauri::command]
pub async fn open_app_window(
    app: AppHandle,
    window: String,
    section: Option<String>,
    conversation_id: Option<String>,
) -> Result<(), String> {
    let (window, signal) =
        request(&window, section.as_deref(), conversation_id.as_deref()).map_err(str::to_string)?;
    open(&app, window, signal);
    Ok(())
}

/// Tells the memo window's page that the notes changed other than through it (an agent's tool call):
/// a DOM event, `app-notes-changed`, with nothing in it — the page reads the list again over its own
/// commands. Only to that window's own page, as a signal is.
pub fn tell_notes_changed(app: &AppHandle) {
    let label = AppWindow::Notes.label();
    if let Some(window) = app.get_webview_window(label) {
        if super::window_login::on_bundled_page_at(label, &format!("/{}", AppWindow::Notes.page())) {
            let _ = window.eval("window.dispatchEvent(new Event('app-notes-changed'))");
        }
    }
}

/// Opens `window`, or brings it forward if it is already there, and tells its page `signal`.
pub fn open(app: &AppHandle, window: AppWindow, signal: Option<Signal>) {
    let label = window.label();
    // The app's main windows bring the app forward, as the servers' windows do: one opened from the
    // tray would otherwise land behind whatever the user was in. The settings and log windows open
    // as they always have.
    if window.is_main() {
        super::window_opening(app);
        #[cfg(target_os = "macos")]
        super::activate_app(app);
    }
    // A tab of the window the user is in. With none on screen it opens on its own.
    // Not the runner guide: it is a small window in front of the others, never one of their tabs.
    #[cfg(all(target_os = "macos", feature = "servers"))]
    let group = (window != AppWindow::Guide).then(|| super::servers::tab_group_for_app_window(app)).flatten();

    if let Some(existing) = app.get_webview_window(label) {
        // Only to the window's own page: a signal carries a conversation id, which no other document
        // is given — and [`stays_on_its_page`] keeps any other document out of the window anyway.
        if let Some(signal) = &signal {
            if super::window_login::on_bundled_page_at(label, &format!("/{}", window.page())) {
                let _ = existing.eval(&signal.event);
            }
        }
        let _ = existing.unminimize();
        let _ = existing.show();
        #[cfg(all(target_os = "macos", feature = "servers"))]
        if let Some(group) = group {
            super::servers::join_app_window_to_group(app, &existing, group);
        }
        let _ = existing.set_focus();
        return;
    }

    let ((width, height), (min_width, min_height)) = window.size();
    let builder = WebviewWindowBuilder::new(app, label, WebviewUrl::App(window.page().into()))
        .initialization_script(signal.as_ref().map(|s| s.init.as_str()).unwrap_or(""))
        .title(window.title())
        // The window shows its own page and nothing else: a link the page failed to hand to the
        // system browser, or anything else that would load a document in place, is refused here.
        // These windows are built without `content_filter`, so this is also what keeps a remote page
        // (and an `xn--` host, see `content_filter.rs`) out of them.
        .on_navigation(move |url| stays_on_its_page(window, url))
        .inner_size(width, height)
        .min_inner_size(min_width, min_height)
        .resizable(true);
    #[cfg(all(target_os = "macos", feature = "servers"))]
    let builder = match &group {
        Some(group) => builder.tabbing_identifier(group),
        None => builder,
    };
    let built = match builder.build() {
        Ok(built) => built,
        Err(e) => {
            eprintln!("[shell] {label} 창을 열지 못했습니다: {e}");
            return;
        }
    };

    // Closing hides rather than quits — the tray is the app — and keeps the webview warm. Not the
    // runner guide: it goes, so the next time it is wanted it asks afresh, and the commit record of
    // its page goes with it.
    let handle = app.clone();
    built.on_window_event(move |event| {
        if window == AppWindow::Guide {
            if let WindowEvent::Destroyed = event {
                super::window_login::forget_window(label);
            }
            return;
        }
        if let WindowEvent::CloseRequested { api, .. } = event {
            api.prevent_close();
            if let Some(window) = handle.get_webview_window(label) {
                let _ = window.hide();
            }
            super::window_hidden(&handle, label);
        }
    });

    if window.is_main() {
        super::zoom::apply(&built);
    }
    #[cfg(all(target_os = "macos", feature = "servers"))]
    if group.is_some() {
        super::servers::join_tab_group(app, &built);
    }
    let _ = built.set_focus();
}

/// Whether `window` may load `url`: its own bundled page, exactly (`pages::is_bundled_page` — no
/// query, fragment or credentials), and no other.
fn stays_on_its_page(window: AppWindow, url: &tauri::Url) -> bool {
    super::pages::is_bundled_page(url) && url.path() == format!("/{}", window.page())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each app window keeps its own page: not another bundled page, not the page with a query, not
    /// a remote document, not a blank or `blob:` one.
    #[test]
    fn an_app_window_navigates_to_its_own_page_only() {
        let url = |s: &str| tauri::Url::parse(s).unwrap();
        for window in AppWindow::ALL {
            let own = format!("tauri://localhost/{}", window.page());
            assert!(stays_on_its_page(window, &url(&own)), "{own}");
            for other in AppWindow::ALL.iter().filter(|w| **w != window) {
                assert!(!stays_on_its_page(window, &url(&format!("tauri://localhost/{}", other.page()))), "{:?} → {:?}", window, other);
            }
            for bad in [
                format!("{own}?x=1"),
                format!("{own}#x"),
                format!("https://evil.example.net/{}", window.page()),
                "https://xn--80ak6aa92e.com/".to_string(),
                "about:blank".to_string(),
                "blob:tauri://localhost/1f6c0c5e".to_string(),
            ] {
                assert!(!stays_on_its_page(window, &url(&bad)), "{bad}");
            }
        }
    }

    #[test]
    fn a_page_may_open_the_notes_agent_settings_and_guide_windows_and_nothing_else() {
        assert_eq!(request("notes", None, None), Ok((AppWindow::Notes, None)));
        assert_eq!(request("agent", None, None), Ok((AppWindow::Agent, None)));
        assert_eq!(request("settings", None, None), Ok((AppWindow::Settings, None)));
        assert_eq!(request("guide", None, None), Ok((AppWindow::Guide, None)));
        for bad in ["logs", "confirm", "main", "server-1", "ext-1", "home", "standalone", "Notes", "notes.html", "", " notes", "notes\0", "../notes", "Guide", "guide.html", "runner-guide"] {
            assert_eq!(request(bad, None, None), Err(BAD_WINDOW), "{bad:?}");
        }
    }

    #[test]
    fn only_the_settings_window_takes_a_section_and_only_accounts() {
        assert_eq!(request("settings", Some("accounts"), None), Ok((AppWindow::Settings, Some(Signal::show_accounts()))));
        for (window, section) in [("settings", "update"), ("settings", "Accounts"), ("settings", ""), ("notes", "accounts"), ("agent", "accounts"), ("guide", "accounts")] {
            assert_eq!(request(window, Some(section), None), Err(BAD_SECTION), "{window} {section:?}");
        }
    }

    /// The id goes into script, so anything but a conversation id is refused before it gets there,
    /// and what is let through is written as a JSON string.
    #[test]
    fn only_the_agent_window_takes_a_conversation_and_only_a_conversation_id() {
        let id = "conv_eBDSuDrJ2V6vMAmsykyHJg";
        let (window, signal) = request("agent", None, Some(id)).unwrap();
        assert_eq!(window, AppWindow::Agent);
        let signal = signal.unwrap();
        assert_eq!(signal.init, format!("window.__APP_FOCUS_CONVERSATION__ = \"{id}\";"));
        assert_eq!(signal.event, format!("window.dispatchEvent(new CustomEvent('app-focus-conversation', {{ detail: \"{id}\" }}))"));
        for bad in [
            "-",
            "",
            "conv_",
            "cmd_eBDSuDrJ2V6vMAmsykyHJg",
            "conv_a\"; alert(1); \"",
            "conv_a'+alert(1)+'",
            "conv_a</script>",
            "conv_a b",
            "conv_a\n",
            "conv_a\u{2028}",
        ] {
            assert_eq!(request("agent", None, Some(bad)), Err(BAD_CONVERSATION), "{bad:?}");
        }
        for window in ["notes", "settings", "guide"] {
            assert_eq!(request(window, None, Some(id)), Err(BAD_CONVERSATION), "{window}");
        }
        assert_eq!(request("agent", Some("accounts"), Some(id)), Err(BAD_SECTION), "a section first");
    }

    #[test]
    fn every_app_window_is_its_own_page_and_a_bundled_one() {
        for window in AppWindow::ALL {
            assert_eq!(AppWindow::from_label(window.label()), Some(window));
            let page = format!("/{}", window.page());
            assert!(crate::ui_update::PAGES.contains(&page.as_str()), "{page}");
        }
        assert_eq!(AppWindow::from_label("confirm"), None);
        assert_eq!(AppWindow::from_label("main"), None);
    }
}
