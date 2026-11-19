//! The app's own windows: 메모 (notes, the one a launch opens), 대화 (agent), 설정 (settings) and
//! 활동 로그 (logs), and the runner guide (`guide`, see `runner_guide`). One of each, on a bundled page, built at runtime so the app can start with
//! nothing on screen. Asking for one that is open brings it forward; closing one hides it, because
//! the tray is the app and a hidden webview reopens instantly.
//!
//! The confirmation window is the runtime's (`runtime::confirm_window`), and the windows that show
//! servers are the `servers` module's.
//!
//! On macOS the windows are tabs (`tabs`), in two groups that never mix: the app's own screen — the
//! memo window, and the further memo windows 새 탭 opens beside it (`notes-2`, …) — and the agent
//! module's 대화 · 설정 · 활동 로그. 대화 and 설정 are always the two tabs of one window: asking for
//! either brings the other in behind it. With the `servers` module, an app window opens instead as
//! a tab of the server window the user is in, as the settings and log windows always have.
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

    /// The window a label is. A further memo tab (`notes-2`, …) is a memo window too.
    pub fn from_label(label: &str) -> Option<AppWindow> {
        if is_notes_window(label) {
            return Some(AppWindow::Notes);
        }
        AppWindow::ALL.into_iter().find(|w| w.label() == label)
    }

    /// The tab group the window is of (macOS). The runner guide is a small window in front of the
    /// others, never one of their tabs.
    #[cfg(target_os = "macos")]
    fn tab_group(self) -> Option<&'static str> {
        match self {
            AppWindow::Notes => Some(super::tabs::APP),
            AppWindow::Agent | AppWindow::Settings | AppWindow::Logs => Some(super::tabs::AGENT),
            AppWindow::Guide => None,
        }
    }

    /// 대화 and 설정 are the two tabs of one window (macOS): the other of the pair.
    #[cfg(target_os = "macos")]
    fn companion(self) -> Option<AppWindow> {
        match self {
            AppWindow::Agent => Some(AppWindow::Settings),
            AppWindow::Settings => Some(AppWindow::Agent),
            _ => None,
        }
    }

    /// What the window's tab reads (macOS): the title without the product's name.
    #[cfg(target_os = "macos")]
    fn tab_title(self) -> &'static str {
        let ko = super::menu::menu_in_korean();
        let tr = |korean: &'static str, english: &'static str| if ko { korean } else { english };
        match self {
            AppWindow::Notes => tr("메모", "Notes"),
            AppWindow::Agent => tr("대화", "Conversations"),
            AppWindow::Settings => tr("설정", "Settings"),
            AppWindow::Logs => tr("활동 로그", "Activity Log"),
            AppWindow::Guide => "",
        }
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

/// How long a closed memo tab's page keeps running, unseen, before the window is destroyed: four
/// times the pause after which the page writes what was typed (`SAVE_AFTER_MS`, 500).
const MEMO_TAB_CLOSES_AFTER: std::time::Duration = std::time::Duration::from_secs(2);

/// The most memo windows at once: the first and its further tabs.
pub const NOTES_WINDOWS_MAX: u32 = 12;

/// Whether `label` is a memo window's: the first (`notes`), or a further tab of it — `notes-2` to
/// `notes-12`, the only labels [`open_notes_tab`] makes. `capabilities/notes.json` grants the notes
/// commands to `notes` and `notes-*`; this is what holds the second to the labels made here.
pub fn is_notes_window(label: &str) -> bool {
    label == "notes"
        || label
            .strip_prefix("notes-")
            .filter(|n| !n.starts_with('0') && n.len() <= 2 && n.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|n| n.parse::<u32>().ok())
            .is_some_and(|n| (2..=NOTES_WINDOWS_MAX).contains(&n))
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

/// Tells the memo windows' pages that the notes changed other than through them — an agent's tool
/// call, or a write from another memo tab (`except`, the window that made it): a DOM event,
/// `app-notes-changed`, with nothing in it — the page reads the list again over its own commands.
/// Only to those windows' own page, as a signal is.
pub fn tell_notes_changed(app: &AppHandle, except: Option<&str>) {
    let page = format!("/{}", AppWindow::Notes.page());
    for (label, window) in app.webview_windows() {
        if is_notes_window(&label)
            && except != Some(label.as_str())
            && super::window_login::on_bundled_page_at(&label, &page)
        {
            let _ = window.eval("window.dispatchEvent(new Event('app-notes-changed'))");
        }
    }
}

/// The tab group the window `label` of kind `window` opens in (macOS): a further memo tab, the
/// group the first memo window is in — wherever that is; with `servers`, the server window the user
/// is in; otherwise the window's own group.
#[cfg(target_os = "macos")]
fn group_for(app: &AppHandle, window: AppWindow, label: &str) -> Option<String> {
    let own = window.tab_group()?;
    if label != window.label() {
        if let Some(group) = app.get_webview_window(window.label()).and_then(|w| super::tabs::group_of(app, &w)) {
            return Some(group);
        }
    }
    #[cfg(feature = "servers")]
    if let Some(group) = super::servers::tab_group_for_app_window(app) {
        return Some(group);
    }
    let _ = app;
    Some(own.to_string())
}

/// Opens `window`, or brings it forward if it is already there, and tells its page `signal`.
pub fn open(app: &AppHandle, window: AppWindow, signal: Option<Signal>) {
    show(app, window, window.label(), signal, true);
    // 대화 and 설정 are the two tabs of one window: the other comes in behind the one asked for.
    // Not while they are tabs of a server window, where each is opened on its own as before.
    #[cfg(target_os = "macos")]
    if let Some(other) = window.companion() {
        let on_screen =
            app.get_webview_window(other.label()).is_some_and(|w| super::tabs::on_screen(app, &w));
        if !on_screen && group_for(app, window, window.label()).as_deref() == window.tab_group() {
            show(app, other, other.label(), None, false);
        }
    }
}

/// 새 탭: another memo window beside the first — on macOS a tab of it. While the first is not on
/// screen (never opened, or closed) the new tab is that one coming back; at [`NOTES_WINDOWS_MAX`]
/// it is brought forward instead.
pub fn open_notes_tab(app: &AppHandle) {
    let first = AppWindow::Notes.label();
    let Some(window) = app.get_webview_window(first) else {
        return open(app, AppWindow::Notes, None);
    };
    #[cfg(target_os = "macos")]
    let on_screen = super::tabs::on_screen(app, &window);
    #[cfg(not(target_os = "macos"))]
    let on_screen = window.is_visible().unwrap_or(false);
    let free = (2..=NOTES_WINDOWS_MAX)
        .map(|n| format!("{first}-{n}"))
        .find(|label| app.get_webview_window(label).is_none());
    match free {
        Some(label) if on_screen => show(app, AppWindow::Notes, &label, None, true),
        _ => open(app, AppWindow::Notes, None),
    }
}

/// Opens the window `label` of kind `window`, or shows it if it is already there. `front` is the
/// window that was asked for; without it the window only takes its place as a tab behind (macOS).
fn show(app: &AppHandle, window: AppWindow, label: &str, signal: Option<Signal>, front: bool) {
    // The app's main windows bring the app forward, as the servers' windows do: one opened from the
    // tray would otherwise land behind whatever the user was in. The settings and log windows open
    // as they always have.
    if window.is_main() {
        super::window_opening(app);
        #[cfg(target_os = "macos")]
        super::activate_app(app);
    }
    #[cfg(target_os = "macos")]
    let group = group_for(app, window, label);
    // 대화 stands first among its tabs; every other window comes after the one it joins.
    #[cfg(target_os = "macos")]
    let join = |built: &tauri::WebviewWindow| {
        if let Some(group) = &group {
            super::tabs::join(app, built, group, window == AppWindow::Agent);
        }
    };

    if let Some(existing) = app.get_webview_window(label) {
        // Only to the window's own page: a signal carries a conversation id, which no other document
        // is given — and [`stays_on_its_page`] keeps any other document out of the window anyway.
        if let Some(signal) = &signal {
            if super::window_login::on_bundled_page_at(label, &format!("/{}", window.page())) {
                let _ = existing.eval(&signal.event);
            }
        }
        // A tab first and shown second, so a hidden window comes back as the tab it was rather than
        // as a window of its own for a moment. It may have been closed out of another group since
        // it was built, and a hidden window keeps the identifier it had. One on screen stays where
        // it is — the user may have dragged it out into a window of its own.
        #[cfg(target_os = "macos")]
        if !super::tabs::on_screen(app, &existing) {
            join(&existing);
        }
        if front {
            let _ = existing.unminimize();
            let _ = existing.show();
            let _ = existing.set_focus();
        }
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
    // A memo tab reads what its page puts in `document.title` — the open note's title.
    #[cfg(target_os = "macos")]
    let builder = if window == AppWindow::Notes {
        let handle = app.clone();
        builder.on_document_title_changed(move |tab, title| {
            super::tabs::set_tab_title(&handle, &tab, &tab_text(&title, window.tab_title()));
        })
    } else {
        builder
    };
    // A window that comes in as a tab is built unseen: it never shows as a window of its own.
    #[cfg(target_os = "macos")]
    let builder = match &group {
        Some(group) => builder.tabbing_identifier(group).visible(false),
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
    // runner guide or a further memo tab: those go, and the commit record of their page goes with
    // them — the guide so the next time it is wanted it asks afresh, the tab because 새 탭 makes
    // another. A memo tab is hidden first and goes a moment later: its page writes what was typed
    // last when it loses the window or its pause runs out (`useDraft`), and a webview destroyed at
    // once would take that write with it.
    let handle = app.clone();
    let memo_tab = label != window.label();
    let event_label = label.to_string();
    built.on_window_event(move |event| {
        let label = event_label.as_str();
        if let WindowEvent::Destroyed = event {
            if window == AppWindow::Guide || memo_tab {
                super::window_login::forget_window(label);
            }
            return;
        }
        if window == AppWindow::Guide {
            return;
        }
        if let WindowEvent::CloseRequested { api, .. } = event {
            api.prevent_close();
            if let Some(closing) = handle.get_webview_window(label) {
                let _ = closing.hide();
                if memo_tab {
                    std::thread::spawn(move || {
                        std::thread::sleep(MEMO_TAB_CLOSES_AFTER);
                        let _ = closing.destroy();
                    });
                }
            }
            super::window_hidden(&handle, label);
        }
    });

    if window.is_main() {
        super::zoom::apply(&built);
    }
    #[cfg(target_os = "macos")]
    if group.is_some() {
        super::tabs::set_tab_title(app, &built, window.tab_title());
        join(&built);
        if front {
            let _ = built.show();
        }
    }
    if front {
        let _ = built.set_focus();
    }
}

/// What a tab reads for a page's title: one line of at most sixty characters, or `otherwise` when
/// nothing is left of it.
#[cfg(any(target_os = "macos", test))]
fn tab_text(title: &str, otherwise: &str) -> String {
    let line: String = title.chars().filter(|c| !c.is_control()).take(60).collect();
    let line = line.trim();
    if line.is_empty() { otherwise.to_string() } else { line.to_string() }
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

    /// A memo tab is a memo window; nothing else that starts the same way is.
    #[test]
    fn the_memo_windows_are_the_first_and_its_numbered_tabs() {
        for label in ["notes", "notes-2", "notes-9", "notes-10", "notes-12"] {
            assert!(is_notes_window(label), "{label}");
            assert_eq!(AppWindow::from_label(label), Some(AppWindow::Notes), "{label}");
        }
        for label in ["notes-1", "notes-0", "notes-13", "notes-02", "notes-", "notes-x", "notes-2x", "notes-2-3", "notes-+2", "notes2", "Notes", "notes ", "agent-2", "settings-2", ""] {
            assert!(!is_notes_window(label), "{label:?}");
            assert_eq!(AppWindow::from_label(label), None, "{label:?}");
        }
    }

    /// The two tab groups: the app's own screen, and the agent module's windows — never one group.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_apps_screen_and_the_agent_windows_are_separate_tab_groups() {
        use crate::shell::tabs::{AGENT, APP};
        assert_ne!(APP, AGENT);
        assert_eq!(AppWindow::Notes.tab_group(), Some(APP));
        for window in [AppWindow::Agent, AppWindow::Settings, AppWindow::Logs] {
            assert_eq!(window.tab_group(), Some(AGENT), "{window:?}");
        }
        assert_eq!(AppWindow::Guide.tab_group(), None);
        assert_eq!(AppWindow::Agent.companion(), Some(AppWindow::Settings));
        assert_eq!(AppWindow::Settings.companion(), Some(AppWindow::Agent));
        for window in [AppWindow::Notes, AppWindow::Logs, AppWindow::Guide] {
            assert_eq!(window.companion(), None, "{window:?}");
        }
    }

    #[test]
    fn a_tab_reads_one_short_line_of_the_pages_title() {
        assert_eq!(tab_text("장보기", "메모"), "장보기");
        assert_eq!(tab_text("  a\nb\u{0}c  ", "메모"), "abc");
        assert_eq!(tab_text("", "메모"), "메모");
        assert_eq!(tab_text(" \n ", "메모"), "메모");
        assert_eq!(tab_text(&"가".repeat(200), "메모").chars().count(), 60);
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
