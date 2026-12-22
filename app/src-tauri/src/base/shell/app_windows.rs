//! The app's own windows: the app's feature's (`feature`, the one a launch opens), 대화 (agent),
//! 설정 (settings) and 활동 로그 (logs), the runner guide (`guide`, see `runner_guide`) and the small
//! chats the feature's page opens (`chat-<subject hash>`, see [`open_chat_window`]). On bundled pages,
//! built at runtime so the app can start with nothing on screen. Asking for one that is open brings it forward; closing one hides it, because
//! the app outlives its windows (in the Dock, or the tray) and a hidden webview reopens instantly.
//!
//! The confirmation window is the runtime's (`runtime::confirm_window`), and the windows that show
//! servers are the `servers` module's.
//!
//! On macOS the windows are tabs (`tabs`), in two groups that never mix: the app's own screen — the
//! feature's window, and the further ones 새 탭 opens beside it (`<label>-2`, …) — and the agent
//! module's 대화 · 설정 · 활동 로그. 대화 and 설정 are always the two tabs of one window: asking for
//! either brings the other in behind it. With the `servers` module, an app window opens instead as
//! a tab of the server window the user is in, as the settings and log windows always have.
//!
//! What a page may ask for is `open_app_window` (`command_names::APP_NAV`): a window by name, the
//! settings window's accounts section, or the agent window focused on one conversation. The chat
//! window's page may ask its own window for a little more height as its message box grows
//! ([`chat_window_grow`], `command_names::CHAT_WINDOW`). The request
//! reaches the page as a value Rust wrote — an init script on creation, an event once it is open —
//! never as a URL, so no page decides what another one loads.

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder, WindowEvent};

use crate::feature;
use crate::runtime::protocol::{ConversationContext, Instructions};

const PRODUCT: &str = env!("BRAND_PRODUCT_NAME");

/// One of the app's own windows. The label is the page's name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppWindow {
    /// The app's feature's window (`feature::AppFeature`): the one a launch opens, and the further
    /// ones beside it.
    App,
    Agent,
    Settings,
    Logs,
    /// The runner guide: a small window of its own over the app's main window while no runner is
    /// usable (`shell::runner_guide`). Closing it closes it, rather than hiding it.
    Guide,
    /// The small chat the feature's page opens: a window of its own that can be moved off the app's
    /// window, one per subject, opened by the feature's window (`open_chat_window`). Closing it closes
    /// it.
    Chat,
}

impl AppWindow {
    pub const ALL: [AppWindow; 6] =
        [AppWindow::App, AppWindow::Agent, AppWindow::Settings, AppWindow::Logs, AppWindow::Guide, AppWindow::Chat];

    pub fn label(self) -> &'static str {
        match self {
            AppWindow::App => feature::app().label,
            AppWindow::Agent => "agent",
            AppWindow::Settings => crate::SETTINGS_LABEL,
            AppWindow::Logs => crate::LOGS_LABEL,
            AppWindow::Guide => super::runner_guide::LABEL,
            AppWindow::Chat => "chat",
        }
    }

    /// The window a label is. A further window of the feature (`<label>-2`, …) is its window too.
    pub fn from_label(label: &str) -> Option<AppWindow> {
        if feature::app().is_window(label) {
            return Some(AppWindow::App);
        }
        if is_chat_label(label) { return Some(AppWindow::Chat); }
        AppWindow::ALL.into_iter().find(|w| w.label() == label)
    }

    /// The tab group the window is of (macOS). The runner guide and the chat are small windows in
    /// front of the others, never one of their tabs.
    #[cfg(target_os = "macos")]
    fn tab_group(self) -> Option<&'static str> {
        match self {
            AppWindow::App => Some(super::tabs::APP),
            AppWindow::Agent | AppWindow::Settings | AppWindow::Logs => Some(super::tabs::AGENT),
            AppWindow::Guide | AppWindow::Chat => None,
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
            AppWindow::App => feature::app().name.get(),
            AppWindow::Agent => tr("대화", "Conversations"),
            AppWindow::Settings => tr("설정", "Settings"),
            AppWindow::Logs => tr("활동 로그", "Activity Log"),
            AppWindow::Guide | AppWindow::Chat => "",
        }
    }

    fn page(self) -> String {
        format!("{}.html", self.label())
    }

    fn title(self) -> String {
        let ko = super::menu::menu_in_korean();
        let tr = |korean: &'static str, english: &'static str| if ko { korean } else { english };
        match self {
            AppWindow::App => format!("{PRODUCT} — {}", feature::app().name.get()),
            AppWindow::Agent => format!("{PRODUCT} — {}", tr("대화", "Conversations")),
            // The settings and log windows' titles as they were.
            AppWindow::Settings => format!("{PRODUCT} 설정"),
            AppWindow::Logs => format!("{PRODUCT} — 활동 로그"),
            AppWindow::Guide => format!("{PRODUCT} — {}", tr("AI 에이전트 준비", "Set up an AI agent")),
            AppWindow::Chat => format!("{PRODUCT} — {}", tr("대화", "Chat")),
        }
    }

    /// Inner size and minimum size, logical.
    fn size(self) -> ((f64, f64), (f64, f64)) {
        match self {
            AppWindow::App => (feature::app().size, feature::app().min_size),
            AppWindow::Agent => ((1100.0, 720.0), (720.0, 480.0)),
            // Wide enough for the side menu next to the server table's eight columns.
            AppWindow::Settings => ((1100.0, 700.0), (820.0, 480.0)),
            // Wider than tall: log lines are long and are read in sequence.
            AppWindow::Logs => ((980.0, 560.0), (560.0, 320.0)),
            // The built-in model, what was found, and Claude Code's install or sign-in with its command,
            // one card under another.
            AppWindow::Guide => ((600.0, 720.0), (480.0, 480.0)),
            // A conversation beside what it is about: narrow and tall.
            AppWindow::Chat => (CHAT_SIZE, (340.0, 380.0)),
        }
    }

    /// The windows that are the app rather than its tray screens: while one is on screen the app has
    /// a Dock icon and a menu bar (`shell::window_opening`). The settings and log windows have always
    /// opened without changing that.
    pub fn is_main(self) -> bool {
        matches!(self, AppWindow::App | AppWindow::Agent)
    }

    /// The windows that take the app's one zoom level (`shell::zoom`): the feature's, and the agent
    /// module's three — 대화, 설정, 활동 로그 are tabs of one window (macOS), and one tab must not read
    /// at another size than the tab beside it. The runner guide and the chat keep 100%: each is a
    /// small window sized to what it holds.
    pub fn zooms(self) -> bool {
        matches!(self, AppWindow::App | AppWindow::Agent | AppWindow::Settings | AppWindow::Logs)
    }
}

/// The chat window's inner size, logical.
const CHAT_SIZE: (f64, f64) = (420.0, 600.0);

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

    /// The chat window, asked to take `chat` — already checked by [`ChatRequest::parse`]. The request
    /// is JSON, and a quote in it is free text from the feature's page: besides what JSON escapes, `<`
    /// and the two line separators are written as escapes, so the text is inert wherever it lands.
    fn chat(chat: &ChatRequest) -> Signal {
        let json = inert_json(chat);
        Signal {
            init: format!("window.__APP_CHAT__ = {json};"),
            // Left on the window too: a page that is starting reads it there when it is ready to.
            event: format!("window.__APP_CHAT__ = {json}; window.dispatchEvent(new CustomEvent('app-chat', {{ detail: window.__APP_CHAT__ }}))"),
        }
    }

    /// The open chat window, told that `chat` is its subject's conversation now (`retarget`): an
    /// event only, marked `retarget: true` — the page takes it only while it shows the same subject,
    /// so it is not left on the window for a page that is starting.
    fn chat_retarget(chat: &ChatRequest) -> String {
        let mut value = serde_json::to_value(chat).unwrap_or(serde_json::Value::Null);
        if let Some(object) = value.as_object_mut() {
            object.insert("retarget".into(), true.into());
        }
        let json = inert_json(&value);
        format!("window.dispatchEvent(new CustomEvent('app-chat', {{ detail: {json} }}))")
    }
}

/// `value` as JSON that stays a value wherever it is put in script: besides what JSON escapes, `<`
/// and the two line separators are written as escapes.
fn inert_json(value: &impl Serialize) -> String {
    serde_json::to_string(value)
        .unwrap_or_else(|_| "null".into())
        .replace('<', "\\u003c")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

/// A small conversation window is keyed by its subject; changing that subject's conversation
/// keeps its window, while another subject gets a separate window.
fn chat_label(chat: &ChatRequest) -> String {
    use sha2::{Digest,Sha256};
    let identity = match &chat.context {
        Some(subject) => format!("subject:{}\0{}",subject.kind,subject.id),
        None => format!("conversation:{}",chat.id),
    };
    let digest=Sha256::digest(identity.as_bytes());
    format!("chat-{}",digest[..16].iter().map(|byte|format!("{byte:02x}")).collect::<String>())
}

pub fn is_chat_label(label: &str) -> bool {
    label=="chat" || label.strip_prefix("chat-").is_some_and(|suffix|suffix.len()==32 && suffix.bytes().all(|b|b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
}

/// What the feature's window asks the chat window to do (`open_chat_window`): the conversation to
/// hold, which the feature's page names once per thing it is about and keeps with it, and what to
/// start it with. The chat page starts the conversation on the first message, so the work on one
/// thing goes on in one conversation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChatRequest {
    /// The conversation's id, a `conv_` id.
    pub id: String,
    /// 1 to 512 characters, no control character.
    pub title: String,
    /// The `conversation.start` context. `meta` is not accepted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<ConversationContext>,
    /// At most 32 KiB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<Instructions>,
    /// The `conversation.start` work folder, a `wks_` id — one the page reads in this origin's list;
    /// the start checks again that it is this origin's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    /// A passage of what the chat is about: any text, at most 8 KiB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quote: Option<String>,
}

pub const BAD_CHAT: &str = "invalid_chat";
pub const CHAT_QUOTE_MAX_BYTES: usize = 8 * 1024;

impl ChatRequest {
    /// The request a page sent, checked: the error says `invalid_chat` and why, and never what the
    /// page's text was.
    pub fn parse(value: serde_json::Value) -> Result<ChatRequest, String> {
        let bad = |why: &str| format!("{BAD_CHAT}: {why}");
        let chat: ChatRequest = serde_json::from_value(value).map_err(|e| bad(&e.to_string()))?;
        if !is_conversation_id(&chat.id) {
            return Err(bad("`id` is not a conversation id"));
        }
        if !(1..=crate::runtime::protocol::START_TITLE_MAX_CHARS).contains(&chat.title.chars().count())
            || chat.title.chars().any(char::is_control)
        {
            return Err(bad("`title` must be 1 to 512 characters with no control character"));
        }
        if chat.context.as_ref().is_some_and(|c| c.meta.is_some()) {
            return Err(bad("`context.meta` is not accepted"));
        }
        if chat.workspace_id.as_deref().is_some_and(|w| crate::runtime::ids::WorkspaceId::parse(w).is_err()) {
            return Err(bad("`workspaceId` is not a workspace id"));
        }
        if chat.quote.as_ref().is_some_and(|q| q.len() > CHAT_QUOTE_MAX_BYTES) {
            return Err(bad("`quote` is longer than 8 KiB"));
        }
        Ok(chat)
    }
}

fn is_conversation_id(id: &str) -> bool {
    id.starts_with("conv_") && crate::runtime::ids::ConversationId::parse(id).is_ok()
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
        "agent" => AppWindow::Agent,
        "settings" => AppWindow::Settings,
        "guide" => AppWindow::Guide,
        app if app == feature::app().label => AppWindow::App,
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
            if is_conversation_id(id) =>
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

/// What [`open_chat_window`] does with a checked call.
#[derive(Debug, PartialEq, Eq)]
enum ChatDelivery {
    /// Opens the chat window on the call, or points the open one at it and brings it forward.
    Open,
    /// Hands the call to the open window's page and nothing else: not shown, not focused.
    Retarget,
    /// Nothing: a retarget with no chat window — none is made for it.
    Nothing,
}

fn chat_delivery(retarget: bool, window_is_open: bool) -> ChatDelivery {
    match (retarget, window_is_open) {
        (false, _) => ChatDelivery::Open,
        (true, true) => ChatDelivery::Retarget,
        (true, false) => ChatDelivery::Nothing,
    }
}

/// Opens the chat window on `chat`, or points the one that is open at it, from the feature's page
/// (`command_names::CHAT_NAV`). Refused as `invalid_chat` before any window is touched. A new chat
/// window opens beside the feature's window that asked.
///
/// `retarget`: the subject's conversation changed (its work folder was set or changed): an open
/// chat window is told, and takes it if it shows that subject; no window is opened, shown or
/// focused for it. A window whose page has not committed yet is not told — it starts from the call
/// that opened it.
#[tauri::command]
pub async fn open_chat_window(
    app: AppHandle,
    window: WebviewWindow,
    chat: serde_json::Value,
    retarget: Option<bool>,
) -> Result<(), String> {
    let chat = ChatRequest::parse(chat)?;
    let label = chat_label(&chat);
    let label=label.as_str();
    let open = app.get_webview_window(label);
    match chat_delivery(retarget.unwrap_or(false), open.is_some()) {
        ChatDelivery::Open => {
            let at = if open.is_some() { None } else { place_beside(&window) };
            show(&app, AppWindow::Chat, label, Some(Signal::chat(&chat)), true, at);
        }
        ChatDelivery::Retarget => {
            if let Some(open) = open {
                deliver_chat_retarget(&open,label,&chat);
            }
        }
        ChatDelivery::Nothing => {}
    }
    Ok(())
}

/// Retarget the matching window only; a not-yet-loaded page receives its latest subject state.
fn deliver_chat_retarget(window: &WebviewWindow,label:&str,chat:&ChatRequest) {
    if super::window_login::on_bundled_page_at(label,super::window_login::CHAT_PAGE) {
        let _=window.eval(&Signal::chat_retarget(chat));
    } else {
        pending_chat().insert(label.into(),Signal::chat(chat).event);
    }
}

/// The call a chat window could not be handed because its page was still on its way: the last one.
fn pending_chat() -> std::sync::MutexGuard<'static, std::collections::HashMap<String,String>> {
    static PENDING: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<String,String>>> = std::sync::LazyLock::new(||std::sync::Mutex::new(std::collections::HashMap::new()));
    PENDING.lock().unwrap_or_else(|e| e.into_inner())
}

/// Deliver only the request waiting for this particular conversation window.
pub fn chat_page_loaded(webview: &tauri::Webview) {
    let window=webview.window();
    let label=window.label();
    if !is_chat_label(label) { return; }
    let waiting=pending_chat().remove(label);
    if let Some(script)=waiting {
        if super::window_login::on_bundled_page_at(label,super::window_login::CHAT_PAGE) { let _=webview.eval(&script); }
    }
}

/// A rectangle in physical pixels: x, y, width, height.
type Rect = (i64, i64, i64, i64);

/// Where a window of `size` goes beside `caller`: against its right edge and level with its top,
/// pulled back to lie within `area`, the screen's work area. Where there is no room beside it the
/// window overlaps the caller's right side rather than leave the screen.
fn beside((cx, cy, cw, _): Rect, (ax, ay, aw, ah): Rect, (w, h): (i64, i64)) -> (i64, i64) {
    let x = (cx + cw).min(ax + aw - w).max(ax);
    let y = cy.min(ay + ah - h).max(ay);
    (x, y)
}

/// The logical position for the chat window opened from `caller`, if the caller's place is known.
fn place_beside(caller: &WebviewWindow) -> Option<(f64, f64)> {
    let position = caller.outer_position().ok()?;
    let size = caller.outer_size().ok()?;
    let monitor = caller.current_monitor().ok()??;
    let area = monitor.work_area();
    let scale = caller.scale_factor().ok().filter(|s| *s > 0.0)?;
    let (x, y) = beside(
        (position.x as i64, position.y as i64, size.width as i64, size.height as i64),
        (area.position.x as i64, area.position.y as i64, area.size.width as i64, area.size.height as i64),
        ((CHAT_SIZE.0 * scale) as i64, (CHAT_SIZE.1 * scale) as i64),
    );
    Some((x as f64 / scale, y as f64 / scale))
}

/// The most the chat page may add to its window's height: two lines of its message box, 22 px each,
/// logical (`MINI_GROW_MAX` in `@ari/agent-ui`).
pub const CHAT_GROW_MAX: f64 = 44.0;
pub const BAD_GROW: &str = "invalid_grow";

/// What the chat page's growth has added to the chat window's height, logical: what it takes back.
fn chat_grown() -> std::sync::MutexGuard<'static, std::collections::HashMap<String,f64>> {
    static GROWN: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<String,f64>>> = std::sync::LazyLock::new(||std::sync::Mutex::new(std::collections::HashMap::new()));
    GROWN.lock().unwrap_or_else(|e| e.into_inner())
}

/// What the chat page may ask its window to have added: 0 to [`CHAT_GROW_MAX`], nothing else.
fn grow_asked(extra: f64) -> Result<f64, &'static str> {
    if extra.is_finite() && (0.0..=CHAT_GROW_MAX).contains(&extra) { Ok(extra) } else { Err(BAD_GROW) }
}

/// How much the chat window's height changes, logical, for a page that wants `want` added where
/// `grown` is added already, and what is added after it: the difference, but no lower than the
/// screen's work area lets the bottom edge go (`room`, the window grows downwards) and no shorter
/// than its minimum height (`above_min`). Relative to the window as it is, so a size the user gave
/// it by hand is kept. Growth counts what it got; a shrink leaves `want` added, whatever it could
/// give back — the rest is the user's own size, or the minimum, and is not taken from later growth.
fn grow_step(want: f64, grown: f64, room: f64, above_min: f64) -> (f64, f64) {
    let delta = want - grown;
    if delta > 0.0 {
        let delta = delta.min(room.max(0.0));
        (delta, grown + delta)
    } else {
        (delta.max(-above_min.max(0.0)), want)
    }
}

/// The chat page's message box takes `extra` logical px more than at rest, for the lines of its
/// text (`command_names::CHAT_WINDOW`): the chat window grows by what that adds to what it added
/// before, or gives it back — 0 to [`CHAT_GROW_MAX`], anything else refused as `invalid_grow`. On
/// the chat window alone, whoever asks; nothing for one that is maximized or full screen, which the
/// user sized — and what is counted as added stays, as the frame it comes back to still has it —
/// or at the screen's bottom edge beyond what is left of it.
#[tauri::command]
pub fn chat_window_grow(window: WebviewWindow, extra: f64) -> Result<(), String> {
    let extra = grow_asked(extra).map_err(str::to_string)?;
    if !is_chat_label(window.label()) { return Err(BAD_GROW.into()); }
    if window.is_maximized().unwrap_or(true) || window.is_fullscreen().unwrap_or(true) {
        return Ok(());
    }
    let (Ok(scale), Ok(inner), Ok(position), Ok(outer), Ok(Some(monitor))) =
        (window.scale_factor(), window.inner_size(), window.outer_position(), window.outer_size(), window.current_monitor())
    else {
        return Ok(());
    };
    if scale <= 0.0 {
        return Ok(());
    }
    let area = monitor.work_area();
    let bottom = position.y as f64 + outer.height as f64;
    let room = (area.position.y as f64 + area.size.height as f64 - bottom) / scale;
    let size = inner.to_logical::<f64>(scale);
    let min_height = AppWindow::Chat.size().1 .1;
    let mut growth = chat_grown();
    let grown=growth.entry(window.label().to_string()).or_insert(0.0);
    let (delta, next) = grow_step(extra, *grown, room, size.height - min_height);
    if delta == 0.0 || window.set_size(tauri::LogicalSize::new(size.width, size.height + delta)).is_ok() {
        *grown = next;
    }
    Ok(())
}

/// Tells the feature's windows' pages `event`, a DOM event with nothing in it — for one, that what
/// they show changed other than through them (an agent's tool call, or a write from another of its
/// windows: `except`, the window that made it). Only to those windows' own page, as a signal is.
/// `event` is the feature's own name for it, a word of lowercase letters and hyphens.
pub fn tell_app_windows(app: &AppHandle, except: Option<&str>, event: &str) {
    if !event.bytes().all(|b| b.is_ascii_lowercase() || b == b'-') {
        return;
    }
    let page = feature::app().page_path();
    for (label, window) in app.webview_windows() {
        if feature::app().is_window(&label)
            && except != Some(label.as_str())
            && super::window_login::on_bundled_page_at(&label, &page)
        {
            let _ = window.eval(format!("window.dispatchEvent(new Event('{event}'))"));
        }
    }
}

/// The tab group the window `label` of kind `window` opens in (macOS): a further window of the
/// feature, the group its first window is in — wherever that is; with `servers`, the server window the user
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
    show(app, window, window.label(), signal, true, None);
    // 대화 and 설정 are the two tabs of one window: the other comes in behind the one asked for.
    // Not while they are tabs of a server window, where each is opened on its own as before.
    #[cfg(target_os = "macos")]
    if let Some(other) = window.companion() {
        let on_screen =
            app.get_webview_window(other.label()).is_some_and(|w| super::tabs::on_screen(app, &w));
        if !on_screen && group_for(app, window, window.label()).as_deref() == window.tab_group() {
            show(app, other, other.label(), None, false, None);
        }
    }
}

/// 새 탭: another window of the feature beside the first — on macOS a tab of it. While the first is
/// not on screen (never opened, or closed) the new tab is that one coming back; at the feature's
/// `max_windows` it is brought forward instead.
pub fn open_app_tab(app: &AppHandle) {
    let f = feature::app();
    let Some(window) = app.get_webview_window(f.label) else {
        return open(app, AppWindow::App, None);
    };
    #[cfg(target_os = "macos")]
    let on_screen = super::tabs::on_screen(app, &window);
    #[cfg(not(target_os = "macos"))]
    let on_screen = window.is_visible().unwrap_or(false);
    let free = (2..=f.max_windows)
        .map(|n| f.window_label(n))
        .find(|label| app.get_webview_window(label).is_none());
    match free {
        Some(label) if on_screen => show(app, AppWindow::App, &label, None, true, None),
        _ => open(app, AppWindow::App, None),
    }
}

/// Opens the window `label` of kind `window`, or shows it if it is already there. `front` is the
/// window that was asked for; without it the window only takes its place as a tab behind (macOS).
/// `at` is where a window that is built goes, logical; the window system places it otherwise.
fn show(app: &AppHandle, window: AppWindow, label: &str, signal: Option<Signal>, front: bool, at: Option<(f64, f64)>) {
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
            } else if window == AppWindow::Chat {
                // A chat window that is being built: its page has not committed, so nothing can be
                // handed to it yet. The call waits for the page ([`chat_page_loaded`]).
                pending_chat().insert(label.into(),signal.event.clone());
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

    // A chat window built anew starts from its own call (the initialization script): one left
    // waiting for a window that is gone is not this one's.
    if window == AppWindow::Chat {
        pending_chat().remove(label);
        // Nor has its page grown it yet.
        chat_grown().remove(label);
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
    let builder = match at {
        Some((x, y)) => builder.position(x, y),
        None => builder,
    };
    // A tab of the feature reads what its page puts in `document.title`, if the feature says so.
    #[cfg(target_os = "macos")]
    let builder = if window == AppWindow::App && feature::app().tab_reads_page_title {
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

    // Closing hides rather than quits — the app outlives its windows — and keeps the webview warm. Not the
    // runner guide, the chat or a further tab of the feature: those go, and the commit record of their
    // page goes with them — the guide and the chat so the next time one is wanted it asks afresh, the
    // tab because 새 탭 makes another. A further tab is hidden first and goes a moment later (the
    // feature's `closes_after`): its page may still write what it holds when it loses the window, and
    // a webview destroyed at once would take that write with it.
    let handle = app.clone();
    let further_tab = label != window.label();
    let event_label = label.to_string();
    built.on_window_event(move |event| {
        let label = event_label.as_str();
        if let WindowEvent::Destroyed = event {
            if window == AppWindow::Chat { pending_chat().remove(label); chat_grown().remove(label); }
            if matches!(window, AppWindow::Guide | AppWindow::Chat) || further_tab {
                super::window_login::forget_window(label);
            }
            return;
        }
        if matches!(window, AppWindow::Guide | AppWindow::Chat) {
            return;
        }
        if let WindowEvent::CloseRequested { api, .. } = event {
            api.prevent_close();
            if let Some(closing) = handle.get_webview_window(label) {
                let _ = closing.hide();
                if further_tab {
                    let after = feature::app().closes_after;
                    std::thread::spawn(move || {
                        std::thread::sleep(after);
                        let _ = closing.destroy();
                    });
                }
            }
            super::window_hidden(&handle, label);
        }
    });

    if window.zooms() {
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
    fn a_page_may_open_the_features_agent_settings_and_guide_windows_and_nothing_else() {
        let app = feature::app().label;
        assert_eq!(request(app, None, None), Ok((AppWindow::App, None)));
        assert_eq!(request("agent", None, None), Ok((AppWindow::Agent, None)));
        assert_eq!(request("settings", None, None), Ok((AppWindow::Settings, None)));
        assert_eq!(request("guide", None, None), Ok((AppWindow::Guide, None)));
        for bad in ["logs", "confirm", "main", "server-1", "ext-1", "home", "standalone", "", "Guide", "guide.html", "runner-guide", "chat", "Chat", "chat.html"] {
            assert_eq!(request(bad, None, None), Err(BAD_WINDOW), "{bad:?}");
        }
        for bad in [
            app.to_ascii_uppercase(),
            format!("{app}.html"),
            format!(" {app}"),
            format!("{app}\0"),
            format!("../{app}"),
            feature::app().window_label(2),
        ] {
            assert_eq!(request(&bad, None, None), Err(BAD_WINDOW), "{bad:?}");
        }
    }

    #[test]
    fn only_the_settings_window_takes_a_section_and_only_accounts() {
        assert_eq!(request("settings", Some("accounts"), None), Ok((AppWindow::Settings, Some(Signal::show_accounts()))));
        for (window, section) in [("settings", "update"), ("settings", "Accounts"), ("settings", ""), (feature::app().label, "accounts"), ("agent", "accounts"), ("guide", "accounts")] {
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
        for window in [feature::app().label, "settings", "guide"] {
            assert_eq!(request(window, None, Some(id)), Err(BAD_CONVERSATION), "{window}");
        }
        assert_eq!(request("agent", Some("accounts"), Some(id)), Err(BAD_SECTION), "a section first");
    }

    /// A further window of the feature is its window; nothing else that starts the same way is
    /// (`feature::AppFeature::is_window` holds the label pattern itself).
    #[test]
    fn the_features_windows_are_the_first_and_its_numbered_tabs() {
        let f = feature::app();
        let mut labels = vec![f.label.to_string()];
        labels.extend((2..=f.max_windows).map(|n| f.window_label(n)));
        for label in &labels {
            assert_eq!(AppWindow::from_label(label), Some(AppWindow::App), "{label}");
        }
        for label in [f.window_label(1), f.window_label(f.max_windows + 1), format!("{}-02", f.label), format!("{}-x", f.label), format!("{}2", f.label), "agent-2".into(), "settings-2".into(), String::new()] {
            assert_eq!(AppWindow::from_label(&label), None, "{label:?}");
        }
    }

    /// The two tab groups: the app's own screen, and the agent module's windows — never one group.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_apps_screen_and_the_agent_windows_are_separate_tab_groups() {
        use crate::shell::tabs::{AGENT, APP};
        assert_ne!(APP, AGENT);
        assert_eq!(AppWindow::App.tab_group(), Some(APP));
        for window in [AppWindow::Agent, AppWindow::Settings, AppWindow::Logs] {
            assert_eq!(window.tab_group(), Some(AGENT), "{window:?}");
        }
        assert_eq!(AppWindow::Guide.tab_group(), None);
        assert_eq!(AppWindow::Chat.tab_group(), None);
        assert_eq!(AppWindow::Agent.companion(), Some(AppWindow::Settings));
        assert_eq!(AppWindow::Settings.companion(), Some(AppWindow::Agent));
        for window in [AppWindow::App, AppWindow::Logs, AppWindow::Guide, AppWindow::Chat] {
            assert_eq!(window.companion(), None, "{window:?}");
        }
    }

    /// 대화, 설정 and 활동 로그 are tabs of one window: all three take the app's zoom with the feature's
    /// window, though only two of them are main windows.
    #[test]
    fn the_agent_modules_tabs_zoom_together() {
        for window in [AppWindow::App, AppWindow::Agent, AppWindow::Settings, AppWindow::Logs] {
            assert!(window.zooms(), "{window:?}");
        }
        assert!(!AppWindow::Guide.zooms());
        assert!(!AppWindow::Settings.is_main() && !AppWindow::Logs.is_main(), "zooming does not make them main");
    }

    /// The chat window is one window of its own: its own page, never a tab or a main window, and not
    /// one `open_app_window` opens — only `open_chat_window` does.
    #[test]
    fn the_chat_window_is_a_small_window_of_its_own() {
        assert_eq!(AppWindow::Chat.label(), "chat");
        assert_eq!(AppWindow::Chat.page(), "chat.html");
        assert_eq!(AppWindow::from_label("chat"), Some(AppWindow::Chat));
        assert!(!AppWindow::Chat.is_main());
        assert!(!AppWindow::Chat.zooms());
        let (size, min) = AppWindow::Chat.size();
        assert_eq!((size, min), ((420.0, 600.0), (340.0, 380.0)));
        assert!(AppWindow::from_label("chat-2").is_none());
        assert!(crate::shell::agent_window::decide("chat", &(crate::runtime::origins::BUNDLED_ORIGIN.into(), 1), true, false, false).is_ok());
    }

    const CONV: &str = "conv_eBDSuDrJ2V6vMAmsykyHJg";

    fn chat_json(extra: serde_json::Value) -> serde_json::Value {
        let mut value = serde_json::json!({ "id": CONV, "title": "장보기" });
        value.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        value
    }

    #[test]
    fn a_chat_request_is_checked_before_anything_is_opened() {
        let chat = ChatRequest::parse(serde_json::json!({ "id": CONV, "title": "장보기" })).unwrap();
        assert_eq!(chat, ChatRequest { id: CONV.into(), title: "장보기".into(), context: None, instructions: None, workspace_id: None, quote: None });
        let full = ChatRequest::parse(chat_json(serde_json::json!({
            "context": { "kind": "card", "id": "card_0123456789abcdef", "title": "장보기" },
            "instructions": "Edit the card.",
            "workspaceId": "wks_oLu9IDck7nxUjxSfg4LWRQ",
            "quote": "line one\nline two\t\"x\"",
        })))
        .unwrap();
        assert_eq!(full.context.as_ref().unwrap().kind, "card");
        assert_eq!(full.workspace_id.as_deref(), Some("wks_oLu9IDck7nxUjxSfg4LWRQ"));
        assert_eq!(full.instructions.as_ref().unwrap().as_str(), "Edit the card.");
        assert!(ChatRequest::parse(chat_json(serde_json::json!({ "quote": "가".repeat(2730) }))).is_ok(), "8190 bytes");
        assert!(ChatRequest::parse(chat_json(serde_json::json!({ "instructions": "x".repeat(32 * 1024) }))).is_ok());

        for (why, bad) in [
            ("a message id", serde_json::json!({ "id": "cmd_eBDSuDrJ2V6vMAmsykyHJg", "title": "t" })),
            ("a quoted id", serde_json::json!({ "id": "conv_a\"; alert(1); \"", "title": "t" })),
            ("no id", serde_json::json!({ "title": "t" })),
            ("no title", serde_json::json!({ "id": CONV })),
            ("an empty title", serde_json::json!({ "id": CONV, "title": "" })),
            ("a long title", serde_json::json!({ "id": CONV, "title": "가".repeat(513) })),
            ("a control character in the title", serde_json::json!({ "id": CONV, "title": "a\nb" })),
            ("an unknown field", chat_json(serde_json::json!({ "folder": "x" }))),
            ("a snake-case workspace id", chat_json(serde_json::json!({ "workspace_id": "wks_a" }))),
            ("a workspace id that is not one", chat_json(serde_json::json!({ "workspaceId": "conv_eBDSuDrJ2V6vMAmsykyHJg" }))),
            ("a malformed workspace id", chat_json(serde_json::json!({ "workspaceId": "wks_a\"; alert(1); \"" }))),
            ("an empty workspace id", chat_json(serde_json::json!({ "workspaceId": "" }))),
            ("a workspace id path", chat_json(serde_json::json!({ "workspaceId": "wks_../x" }))),
            ("a workspace id that is not text", chat_json(serde_json::json!({ "workspaceId": 1 }))),
            ("an unknown context field", chat_json(serde_json::json!({ "context": { "kind": "card", "id": "n", "x": 1 } }))),
            ("a bad context kind", chat_json(serde_json::json!({ "context": { "kind": "no te", "id": "n" } }))),
            ("context meta", chat_json(serde_json::json!({ "context": { "kind": "card", "id": "n", "meta": {} } }))),
            ("long instructions", chat_json(serde_json::json!({ "instructions": "x".repeat(32 * 1024 + 1) }))),
            ("a long quote", chat_json(serde_json::json!({ "quote": "x".repeat(8 * 1024 + 1) }))),
            ("a quote that is not text", chat_json(serde_json::json!({ "quote": 1 }))),
            ("not an object", serde_json::json!("conv_x")),
        ] {
            let e = ChatRequest::parse(bad).unwrap_err();
            assert!(e.starts_with("invalid_chat: "), "{why}: {e}");
        }
    }

    /// The request goes into script as JSON: absent options are left out, and a quote with quotes,
    /// line breaks, markup or the line separators is still only a string there.
    #[test]
    fn the_chat_signal_carries_the_request_as_inert_json() {
        let plain = Signal::chat(&ChatRequest::parse(serde_json::json!({ "id": CONV, "title": "장보기" })).unwrap());
        assert_eq!(plain.init, format!("window.__APP_CHAT__ = {{\"id\":\"{CONV}\",\"title\":\"장보기\"}};"));
        assert_eq!(
            plain.event,
            format!("window.__APP_CHAT__ = {{\"id\":\"{CONV}\",\"title\":\"장보기\"}}; window.dispatchEvent(new CustomEvent('app-chat', {{ detail: window.__APP_CHAT__ }}))")
        );

        let quote = "say \"hi\"; '</script><script>alert(1)</script>'\nnext\\ \u{2028} \u{2029} end";
        let chat = ChatRequest::parse(chat_json(serde_json::json!({
            "quote": quote,
            "context": { "kind": "card", "id": "card_1", "title": "<b>" },
            "instructions": "i",
            "workspaceId": "wks_a",
        })))
        .unwrap();
        let signal = Signal::chat(&chat);
        for text in [&signal.init, &signal.event] {
            assert!(!text.contains('<') && !text.contains('\u{2028}') && !text.contains('\u{2029}'), "{text}");
            assert!(!text.contains('\n'), "{text}");
        }
        // What the page reads back is exactly what was sent.
        let json = signal.init.strip_prefix("window.__APP_CHAT__ = ").unwrap().strip_suffix(';').unwrap();
        let back: serde_json::Value = serde_json::from_str(json).unwrap();
        assert_eq!(back["quote"], quote);
        assert_eq!(back["context"]["title"], "<b>");
        assert_eq!(back["instructions"], "i");
        assert_eq!(back["workspaceId"], "wks_a");
        assert!(signal.event.starts_with(&format!("window.__APP_CHAT__ = {json}; ")));
    }

    /// A retarget never makes, shows or focuses a window: with none open nothing happens, with one
    /// open the call is handed to its page as an event marked `retarget`, left nowhere else.
    #[test]
    fn a_retarget_opens_nothing_and_only_tells_an_open_chat_window() {
        assert_eq!(chat_delivery(true, false), ChatDelivery::Nothing);
        assert_eq!(chat_delivery(true, true), ChatDelivery::Retarget);
        assert_eq!(chat_delivery(false, false), ChatDelivery::Open);
        assert_eq!(chat_delivery(false, true), ChatDelivery::Open);

        let chat = ChatRequest::parse(chat_json(serde_json::json!({
            "context": { "kind": "card", "id": "card_1" },
            "workspaceId": "wks_a",
            "quote": "</script>\u{2028}",
        })))
        .unwrap();
        let script = Signal::chat_retarget(&chat);
        assert!(!script.contains("__APP_CHAT__"), "{script}");
        assert!(!script.contains('<') && !script.contains('\u{2028}'), "{script}");
        let json = script
            .strip_prefix("window.dispatchEvent(new CustomEvent('app-chat', { detail: ")
            .and_then(|s| s.strip_suffix(" }))"))
            .unwrap();
        let back: serde_json::Value = serde_json::from_str(json).unwrap();
        assert_eq!(back["retarget"], true);
        assert_eq!(back["id"], CONV);
        assert_eq!(back["workspaceId"], "wks_a");
        assert_eq!(back["quote"], "</script>\u{2028}");
    }

    #[test]
    fn the_chat_window_goes_beside_the_window_that_asked_and_stays_on_screen() {
        let area = (0, 25, 1920, 1055);
        let size = (420, 600);
        // Room on the right: against the asking window's right edge, level with its top.
        assert_eq!(beside((100, 100, 960, 680), area, size), (1060, 100));
        // No room: pulled back inside the screen's right edge.
        assert_eq!(beside((900, 100, 1000, 680), area, size), (1500, 100));
        // Too low: lifted so its bottom edge is on the screen.
        assert_eq!(beside((100, 900, 960, 680), area, size), (1060, 480));
        // Above the work area: brought down to it.
        assert_eq!(beside((100, -50, 960, 680), area, size), (1060, 25));
    }

    /// The chat window grows with its message box by what the page adds, gives back only that, and
    /// stops at the screen's bottom edge and at its own minimum height.
    #[test]
    fn the_chat_window_grows_by_what_the_page_adds_within_the_screen() {
        // Two lines more, then one fewer, then none: the window follows.
        assert_eq!(grow_step(44.0, 0.0, 300.0, 220.0), (44.0, 44.0));
        assert_eq!(grow_step(22.0, 44.0, 256.0, 264.0), (-22.0, 22.0));
        assert_eq!(grow_step(0.0, 22.0, 278.0, 242.0), (-22.0, 0.0));
        assert_eq!(grow_step(22.0, 22.0, 278.0, 242.0), (0.0, 22.0));
        // At the screen's bottom edge: only what is left, and nothing past it — taken back as such.
        assert_eq!(grow_step(44.0, 0.0, 10.0, 220.0), (10.0, 10.0));
        assert_eq!(grow_step(44.0, 0.0, 0.0, 220.0), (0.0, 0.0));
        assert_eq!(grow_step(44.0, 0.0, -30.0, 220.0), (0.0, 0.0));
        assert_eq!(grow_step(0.0, 10.0, 0.0, 230.0), (-10.0, 0.0));
        // Made small by hand: never below the minimum height, and what could not be given back is
        // not owed — the next two lines grow the window by two lines.
        let (delta, grown) = grow_step(0.0, 44.0, 300.0, 20.0);
        assert_eq!((delta, grown), (-20.0, 0.0));
        assert_eq!(grow_step(44.0, grown, 300.0, 0.0), (44.0, 44.0));
        assert_eq!(grow_step(0.0, 44.0, 300.0, -5.0), (0.0, 0.0));
        assert_eq!(grow_step(22.0, 44.0, 300.0, 0.0), (0.0, 22.0));
        assert_eq!(grow_step(44.0, 22.0, 300.0, 0.0), (22.0, 44.0));
        assert_eq!(CHAT_GROW_MAX, 44.0);
    }

    /// The page asks for a small extra height and nothing else: never a size of its own choosing.
    #[test]
    fn the_chat_page_may_ask_for_two_lines_more_at_most() {
        for ok in [0.0, 0.5, 22.0, 44.0] {
            assert_eq!(grow_asked(ok), Ok(ok));
        }
        for bad in [-0.1, -22.0, 44.01, 45.0, 1e9, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(grow_asked(bad), Err(BAD_GROW), "{bad}");
        }
    }

    #[test]
    fn chat_windows_reuse_the_subject_and_separate_other_subjects() {
        let make=|id:&str,subject:&str|ChatRequest::parse(serde_json::json!({"id":id,"title":"Subject","context":{"kind":"record","id":subject}})).unwrap();
        let a=make(CONV,"subject_a");
        let changed=make("conv_new","subject_a");
        let b=make(CONV,"subject_b");
        assert_eq!(chat_label(&a),chat_label(&changed));
        assert_ne!(chat_label(&a),chat_label(&b));
        assert!(is_chat_label(&chat_label(&a)));
        assert_eq!(AppWindow::from_label(&chat_label(&a)),Some(AppWindow::Chat));
        for bad in ["chat-2","chat-","chat-nope","chat-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"] { assert!(!is_chat_label(bad)); }
        let label_a=chat_label(&a);
        let label_b=chat_label(&b);
        pending_chat().insert(label_a.clone(),"first".into());
        pending_chat().insert(label_b.clone(),"second".into());
        assert_eq!(pending_chat().remove(&label_a).as_deref(),Some("first"));
        assert_eq!(pending_chat().remove(&label_b).as_deref(),Some("second"));
        chat_grown().insert(label_a.clone(),22.0);
        chat_grown().insert(label_b.clone(),44.0);
        assert_eq!(chat_grown().remove(&label_a),Some(22.0));
        assert_eq!(chat_grown().remove(&label_b),Some(44.0));
    }

    #[test]
    fn a_tab_reads_one_short_line_of_the_pages_title() {
        assert_eq!(tab_text("장보기", "보드"), "장보기");
        assert_eq!(tab_text("  a\nb\u{0}c  ", "보드"), "abc");
        assert_eq!(tab_text("", "보드"), "보드");
        assert_eq!(tab_text(" \n ", "보드"), "보드");
        assert_eq!(tab_text(&"가".repeat(200), "보드").chars().count(), 60);
    }

    #[test]
    fn every_app_window_is_its_own_page_and_a_bundled_one() {
        for window in AppWindow::ALL {
            assert_eq!(AppWindow::from_label(window.label()), Some(window));
            let page = format!("/{}", window.page());
            assert!(crate::ui_update::pages().contains(&page), "{page}");
        }
        assert_eq!(AppWindow::from_label("confirm"), None);
        assert_eq!(AppWindow::from_label("main"), None);
    }
}

/// A document a conversation's agent wrote, as it is on this computer now, for the panel beside
/// the conversation: a Markdown or text file inside the folder that conversation works in, and
/// nothing else (`toolhost::folder::conversation_document`). For the bundled conversation and
/// feature windows only (the gate), and only for the app's own conversations.
#[tauri::command]
pub async fn conversation_document(app: AppHandle, conversation_id: String, path: String) -> Result<crate::runtime::toolhost::folder::Document, String> {
    let runtime = app.try_state::<crate::runtime::SharedRuntime>().ok_or("unavailable")?;
    crate::runtime::toolhost::folder::conversation_document(runtime.inner().as_ref(), crate::runtime::origins::BUNDLED_ORIGIN, &conversation_id, &path)
        .await
        .map_err(str::to_string)
}

/// Feature metadata bridge for the bundled conversation and feature windows only.
#[tauri::command]
pub fn subject_chat(app: AppHandle, subject: feature::SubjectRef, update: Option<feature::SubjectChatChange>) -> Result<feature::SubjectChat,String> {
    let handler=feature::app().subject_chat.ok_or("subject_unsupported")?;
    let runtime=app.try_state::<crate::runtime::SharedRuntime>().ok_or("unavailable")?;
    let storage=runtime.storage().map_err(|_|"unavailable")?;
    let result=handler(&storage,&subject,update.as_ref())?;
    if update.is_some() {
        use rusqlite::OptionalExtension;
        let workspace_id=storage.conn().query_row(
            "SELECT workspace_id FROM workspaces WHERE origin=?1 AND key=?2 AND root_blob IS NOT NULL",
            rusqlite::params![crate::runtime::origins::BUNDLED_ORIGIN,result.workspace_key],|row|row.get::<_,String>(0)
        ).optional();
        if let (Some(id),Ok(workspace_id))=(&result.chat_id,workspace_id) {
            if let Ok(request)=ChatRequest::parse(serde_json::json!({
                "id":id,"title":result.title,
                "context":{"kind":subject.kind,"id":subject.id,"title":result.title},
                "instructions":result.instructions,"workspaceId":workspace_id
            })) {
            let label=chat_label(&request);
            if let Some(open)=app.get_webview_window(&label) {
                deliver_chat_retarget(&open,&label,&request);
            }
            }
        }
    }
    Ok(result)
}
