// Ported from desktop/src-tauri/src/servers.rs @ 2e25a5d9
//
// Server address book and shell windows — the web app origins this app may load, and the windows
// that show them.
//
// The app bundles no web app: a window starts on a local picker (`home.html`) and is pointed at
// whichever server the user chooses. Addresses live in `<bundle dir>/servers.json` rather than in
// webview storage, so signing out — which drops that origin's storage — never loses the list.
//
// What the port changed, and why:
// - This process also runs the settings, confirmation and log windows, so everything here that
//   walks "the windows" walks the shell's only (`shell_windows`). The original owned every window
//   in its process.
// - Logins stay out of files. `session.json` carries no account or token, and an old file's are
//   ignored rather than read; the old desktop's credentials are not this app's to use (design §2).
// - An origin gets IPC without being asked for only if the user has connected to it in this app. The
//   original also granted it to whatever URL a window happened to be on when a session was saved or
//   a tab duplicated, which let a page a link had wandered off to pick up IPC on the next launch,
//   and it trusted every address in the list it inherited. See `restorable`, `duplicate`,
//   `ServerEntry::confirmed`.
//   Tabs that wait on that are kept in a file of their own rather than lost when the session is next
//   saved, and come back when their server does. See `secure_saved_session`, `reopen_held`.
// - Every window is built with `content_filter`'s filter, and none before the filter exists.
// - A bare address only falls back to plain http on a loopback or private host. See
//   `may_fall_back_to_http`.
// - What a remote page may call is a fixed list rather than "everything but the address book".
//   See `server_capability`.
// - Closing the last window no longer ends the process, so the session is frozen rather than the
//   app marked as shutting down. See `freeze_session`.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tauri::{Manager, Url};
use tauri_plugin_opener::OpenerExt;

use super::content_filter;
// The app's own pages are told apart in `pages`, which every build has; named here as they always were.
pub use super::pages::{is_bundled_page, is_picker_url};
use super::window_login::{self, TokenRecord};
use crate::command_names;

/// Keep the picker short; older entries fall off the end.
pub const MAX_ENTRIES: usize = 10;

/// The label of the window a launch opens. Restoring a session puts its first entry here.
pub const MAIN_LABEL: &str = "main";
/// Label prefix for the windows opened after the first one.
pub const EXTRA_WINDOW_PREFIX: &str = "server-";
/// Label prefix for windows showing an external link. Deliberately outside the window patterns of
/// the server capabilities, so a third-party page is granted nothing.
pub const EXTERNAL_WINDOW_PREFIX: &str = "ext-";
/// Shared by every shell window so macOS tabs them together.
pub const TABBING_IDENTIFIER: &str = env!("BRAND_TABBING_ID");
/// Title for a window that is not connected to anything.
pub const DEFAULT_TITLE: &str = env!("BRAND_PRODUCT_NAME");
/// The server picker, a second page of the bundle that also serves the settings window.
pub const PICKER_PAGE: &str = "home.html";
/// The 단독버전 page, another of the app's own pages that shares the picker's windows.
pub const STANDALONE_PAGE: &str = "standalone.html";

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ServerEntry {
    pub url: String,
    /// Epoch millis of the last successful connect — drives the recent-first order.
    pub last_used_at: i64,
    /// Whether the user connected to it in this app. The old desktop's list is read as it is, and
    /// nothing in it says who chose an address: an entry could have been put there by a link. So an
    /// inherited entry stays on the picker but is given nothing automatically — no restored session
    /// and no deep link — until the user connects to it here. The old desktop ignores this field,
    /// so the file stays readable by it.
    #[serde(default)]
    pub confirmed: bool,
    /// What the tab is called while its page has not named itself, and beside the page's name after
    /// that (IST-86-4). Nothing sets it yet; the standalone server's entry will (IST-86-5). The old
    /// desktop ignores this field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// This app's own Standalone server (IST-86-5). There is at most one such entry; the app adds and
    /// moves it, and the picker does not offer to remove it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub standalone: bool,
}

#[derive(Serialize, Deserialize, Default)]
struct ServersFile {
    #[serde(default)]
    schema_version: u32,
    #[serde(default)]
    servers: Vec<ServerEntry>,
}

/// Accepts what a user would actually type — `issue.example.com`, `http://localhost:5173/` —
/// and returns the origin to load. A missing scheme means https.
pub fn normalize(input: &str) -> Result<String, String> {
    let raw = input.trim();
    if raw.is_empty() {
        return Err("서버 주소를 입력하세요".to_string());
    }
    let with_scheme = if raw.contains("://") {
        raw.to_string()
    } else {
        format!("https://{raw}")
    };
    let url = Url::parse(&with_scheme).map_err(|e| format!("주소를 해석할 수 없습니다: {e}"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("http 또는 https 주소만 사용할 수 있습니다".to_string());
    }
    if url.host_str().unwrap_or_default().is_empty() {
        return Err("호스트가 없는 주소입니다".to_string());
    }
    Ok(url.as_str().trim_end_matches('/').to_string())
}

/// The origin of an address a user typed or the picker holds.
pub fn origin_of(input: &str) -> Result<String, String> {
    let normalized = normalize(input)?;
    let url = Url::parse(&normalized).map_err(|e| format!("주소를 해석할 수 없습니다: {e}"))?;
    Ok(url.origin().ascii_serialization())
}

/// Whether a URL is the app's own 단독버전 page.
pub fn is_standalone_page(url: &Url) -> bool {
    is_bundled_page(url) && url.path() == format!("/{STANDALONE_PAGE}")
}

/// Whether a followed link may take over the main window. The picker has nothing worth keeping; the
/// 단독버전 page may be half-way through its form or an install.
fn link_may_replace(url: Option<&Url>) -> bool {
    url.is_none_or(|url| is_picker_url(url) && !is_standalone_page(url))
}

/// The title of a window showing one of the app's own pages.
pub fn app_page_title(url: &Url) -> String {
    if !is_standalone_page(url) {
        return DEFAULT_TITLE.to_string();
    }
    let title = if super::menu::menu_in_korean() { "단독버전" } else { "Standalone" };
    title.to_string()
}

/// How long to wait for a server to answer before declaring it unreachable.
const PROBE_TIMEOUT: Duration = Duration::from_secs(6);

/// Work out which URL actually answers, so the webview is never sent to a dead address — a failed
/// navigation leaves a blank window with no way back to the picker.
///
/// A typed-out address usually has no scheme, and assuming https breaks a plain-http server on this
/// machine or the local network (`localhost:5173`). So there https is tried first and http second.
/// Anywhere else a failed https is a failure, however it failed: whoever can block port 443 on the
/// way could otherwise have the app silently connect to their own plain-http page and grant it IPC.
/// An explicit scheme is honoured and only checked for reachability. Any HTTP status counts as
/// reachable — a 404 still proves something is listening.
pub async fn resolve(input: &str) -> Result<String, String> {
    let raw = input.trim();
    if raw.is_empty() {
        return Err("서버 주소를 입력하세요".to_string());
    }
    let candidates = probe_candidates(raw)?;

    let client = crate::http::builder()
        .timeout(PROBE_TIMEOUT)
        .build()
        .map_err(|e| format!("probe client: {e}"))?;
    let mut last_error = String::new();
    for candidate in &candidates {
        match client.get(candidate).send().await {
            Ok(_) => return Ok(candidate.clone()),
            Err(e) => last_error = e.to_string(),
        }
    }
    let hint = if !raw.contains("://") && candidates.len() == 1 {
        " 암호화하지 않은 서버라면 http:// 를 붙여 입력해 주세요."
    } else {
        ""
    };
    Err(format!(
        "서버에 연결할 수 없습니다: {} ({last_error}).{hint}",
        candidates.join(", ")
    ))
}

fn probe_candidates(raw: &str) -> Result<Vec<String>, String> {
    let explicit = raw.contains("://");
    let first = normalize(raw)?;
    let url = Url::parse(&first).map_err(|e| format!("주소를 해석할 수 없습니다: {e}"))?;
    // Before any request goes out. Such a host can fail the probe first, and the user then reads a
    // connection error instead of why the app will not open it — `connect` would refuse it anyway.
    if content_filter::blocks_host(&url) {
        return Err(content_filter::blocked_host_message(&url));
    }
    if explicit {
        return Ok(vec![first]);
    }
    if may_fall_back_to_http(&url) {
        Ok(vec![first, normalize(&format!("http://{raw}"))?])
    } else {
        Ok(vec![first])
    }
}

/// Whether a bare address may be retried over plain http: loopback and private addresses, as parsed
/// — so `10.0.0.1.evil.com` and `localhost@evil.com` are the public names they are. A name other
/// than `localhost` says nothing about where it resolves, so it has to spell `http://` out.
fn may_fall_back_to_http(url: &Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(name)) => name == "localhost" || name.ends_with(".localhost"),
        Some(url::Host::Ipv4(ip)) => is_local_ipv4(ip),
        Some(url::Host::Ipv6(ip)) => match ip.to_ipv4_mapped() {
            Some(mapped) => is_local_ipv4(mapped),
            // Loopback, unique local (fc00::/7), link-local (fe80::/10).
            None => {
                ip.is_loopback()
                    || ip.segments()[0] & 0xfe00 == 0xfc00
                    || ip.segments()[0] & 0xffc0 == 0xfe80
            }
        },
        None => false,
    }
}

fn is_local_ipv4(ip: std::net::Ipv4Addr) -> bool {
    ip.is_loopback() || ip.is_private() || ip.is_link_local()
}

/// The address book from a `servers.json`, most recent first.
fn parse_servers(text: &str) -> Result<Vec<ServerEntry>, String> {
    let file: ServersFile =
        serde_json::from_str(text).map_err(|e| format!("parse servers.json: {e}"))?;
    let mut servers = file.servers;
    servers.sort_by(|a, b| b.last_used_at.cmp(&a.last_used_at));
    Ok(servers)
}

fn serialize_servers(servers: &[ServerEntry]) -> Result<String, String> {
    let file = ServersFile {
        schema_version: 1,
        servers: servers.to_vec(),
    };
    serde_json::to_string_pretty(&file).map_err(|e| format!("serialize servers: {e}"))
}

async fn read_servers(path: &Path) -> Result<Vec<ServerEntry>, String> {
    if !path.exists() {
        return Ok(vec![]);
    }
    let text = tokio::fs::read_to_string(path)
        .await
        .map_err(|e| format!("read {path:?}: {e}"))?;
    parse_servers(&text)
}

pub async fn load(app: &tauri::AppHandle) -> Result<Vec<ServerEntry>, String> {
    read_servers(&super::servers_path(app)?).await
}

async fn save(app: &tauri::AppHandle, servers: &[ServerEntry]) -> Result<(), String> {
    let path = super::servers_path(app)?;
    write_atomic(&path, serialize_servers(servers)?.as_bytes()).await
}

/// The list after a successful connect: the address moved to the front, capped at MAX_ENTRIES.
fn touched(mut list: Vec<ServerEntry>, url: &str, now: i64) -> Vec<ServerEntry> {
    match list.iter().position(|s| s.url == url) {
        Some(idx) => list[idx].last_used_at = now,
        None => list.push(ServerEntry {
            url: url.to_string(),
            last_used_at: now,
            confirmed: true,
            label: None,
            standalone: false,
        }),
    }
    if let Some(entry) = list.iter_mut().find(|s| s.url == url) {
        entry.confirmed = true;
    }
    list.sort_by(|a, b| b.last_used_at.cmp(&a.last_used_at));
    list.truncate(MAX_ENTRIES);
    list
}

/// Record a successful connect, which is also what confirms an address: every path into `connect`
/// is either the user choosing it on the picker or has already checked that it is confirmed.
pub async fn touch(app: &tauri::AppHandle, url: &str) -> Result<Vec<ServerEntry>, String> {
    let now = chrono::Utc::now().timestamp_millis();
    let list = touched(load(app).await?, url, now);
    save(app, &list).await?;
    Ok(list)
}

pub async fn remove(app: &tauri::AppHandle, url: &str) -> Result<Vec<ServerEntry>, String> {
    let mut list = load(app).await?;
    list.retain(|s| s.url != url || s.standalone);
    save(app, &list).await?;
    Ok(list)
}

/// The list with the Standalone server's entry at `origin`, replacing any entry it had elsewhere.
/// Confirmed, because the app made this server and its account itself.
#[cfg(feature = "standalone")]
fn with_standalone(mut list: Vec<ServerEntry>, origin: &str, label: &str, now: i64) -> Vec<ServerEntry> {
    let last_used_at = list
        .iter()
        .find(|s| s.standalone)
        .map(|s| s.last_used_at)
        .unwrap_or(now);
    list.retain(|s| !s.standalone && s.url != origin);
    list.push(ServerEntry {
        url: origin.to_string(),
        last_used_at,
        confirmed: true,
        label: Some(label.to_string()),
        standalone: true,
    });
    list.sort_by(|a, b| b.last_used_at.cmp(&a.last_used_at));
    list
}

/// The origin of the Standalone server's entry.
#[cfg(feature = "standalone")]
pub fn standalone_origin(servers: &[ServerEntry]) -> Option<String> {
    servers.iter().find(|s| s.standalone).map(|s| s.url.clone())
}

/// `url` if it is on `old`, moved onto `new`.
#[cfg(feature = "standalone")]
fn moved_url(url: &str, old: &str, new: &str) -> Option<String> {
    let rest = url.strip_prefix(old)?;
    (rest.is_empty() || rest.starts_with(['/', '?', '#'])).then(|| format!("{new}{rest}"))
}

#[cfg(feature = "standalone")]
fn moved_session(mut entries: Vec<SessionEntry>, old: &str, new: &str) -> Vec<SessionEntry> {
    for entry in &mut entries {
        if let Some(url) = moved_url(&entry.url, old, new) {
            entry.url = url;
        }
    }
    entries
}

/// Moves a saved session file from one origin to another. A file that does not exist or parse is
/// left for the restore to judge, which already has to.
#[cfg(feature = "standalone")]
async fn move_session_file(path: &Path, old: &str, new: &str) -> Result<(), String> {
    let Ok(text) = tokio::fs::read_to_string(path).await else {
        return Ok(());
    };
    let Ok(entries) = parse_session(&text) else {
        return Ok(());
    };
    let moved = moved_session(entries.clone(), old, new);
    if moved == entries {
        return Ok(());
    }
    let text = serde_json::to_string_pretty(&moved).map_err(|e| format!("serialize session: {e}"))?;
    write_atomic(path, text.as_bytes()).await
}

#[cfg(feature = "standalone")]
fn without_origin(entries: Vec<SessionEntry>, origin: &str) -> Vec<SessionEntry> {
    entries
        .into_iter()
        .filter(|entry| entry_origin(entry).as_deref() != Some(origin))
        .collect()
}

/// Drops one origin's tabs from a saved session file. Same tolerance as `move_session_file`.
#[cfg(feature = "standalone")]
async fn drop_origin_from_session_file(path: &Path, origin: &str) -> Result<(), String> {
    let Ok(text) = tokio::fs::read_to_string(path).await else {
        return Ok(());
    };
    let Ok(entries) = parse_session(&text) else {
        return Ok(());
    };
    let kept = without_origin(entries.clone(), origin);
    if kept == entries {
        return Ok(());
    }
    let text = serde_json::to_string_pretty(&kept).map_err(|e| format!("serialize session: {e}"))?;
    write_atomic(path, text.as_bytes()).await
}

/// The Standalone server's data is gone, so nothing saved may reopen a tab on it.
#[cfg(feature = "standalone")]
pub async fn forget_saved_tabs(app: &tauri::AppHandle, origin: &str) -> Result<(), String> {
    drop_origin_from_session_file(&super::session_path(app)?, origin).await?;
    let _guard = HOLD_LOCK.lock().await;
    drop_origin_from_session_file(&super::held_path(app)?, origin).await
}

/// Files the Standalone server's address, called whenever it comes up. `previous` is the origin it
/// moved from: a tab saved there comes back on the new one.
#[cfg(feature = "standalone")]
pub async fn adopt_standalone(
    app: &tauri::AppHandle,
    origin: &str,
    label: &str,
    previous: Option<&str>,
) -> Result<(), String> {
    let now = chrono::Utc::now().timestamp_millis();
    save(app, &with_standalone(load(app).await?, origin, label, now)).await?;
    if let Some(previous) = previous {
        move_session_file(&super::session_path(app)?, previous, origin).await?;
        let _guard = HOLD_LOCK.lock().await;
        move_session_file(&super::held_path(app)?, previous, origin).await?;
    }
    Ok(())
}

/// Removes the Standalone entry, answering its origin. For uninstalling.
#[cfg(feature = "standalone")]
pub async fn forget_standalone(app: &tauri::AppHandle) -> Result<Option<String>, String> {
    let mut list = load(app).await?;
    let origin = standalone_origin(&list);
    list.retain(|s| !s.standalone);
    save(app, &list).await?;
    Ok(origin)
}

/// Whether `origin` is one the user connected to themselves, in this app.
pub(crate) fn is_confirmed_origin(servers: &[ServerEntry], origin: &str) -> bool {
    servers.iter().filter(|entry| entry.confirmed).any(|entry| {
        Url::parse(&entry.url)
            .map(|u| u.origin().ascii_serialization() == origin)
            .unwrap_or(false)
    })
}

/// [`is_confirmed_origin`] against the address book on disk now, for a synchronous caller.
pub(crate) fn is_confirmed_now(app: &tauri::AppHandle, origin: &str) -> bool {
    super::servers_path(app)
        .ok()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|text| parse_servers(&text).ok())
        .is_some_and(|list| is_confirmed_origin(&list, origin))
}

/// The display label of `origin`'s entry, if it has one.
fn label_of(servers: &[ServerEntry], origin: &str) -> Option<String> {
    servers
        .iter()
        .find(|entry| {
            Url::parse(&entry.url)
                .map(|u| u.origin().ascii_serialization() == origin)
                .unwrap_or(false)
        })
        .and_then(|entry| entry.label.as_deref())
        .map(str::trim)
        .filter(|label| !label.is_empty())
        .map(str::to_string)
}

/// A tab's title. The page's name when it has given one, with the entry's label in front so a
/// labelled server stays identifiable once a page is signed in; the label alone before that; and
/// the host for a server with neither. Label first because a tab that runs out of room cuts the end.
fn compose_title(page: Option<&str>, label: Option<&str>, host: Option<&str>) -> String {
    match (page, label) {
        (Some(page), Some(label)) => format!("{label} · {page}"),
        (Some(page), None) => page.to_string(),
        (None, Some(label)) => label.to_string(),
        (None, None) => host.unwrap_or(DEFAULT_TITLE).to_string(),
    }
}

/// What each window's current page has called itself. Cleared at every commit: a title belongs to
/// the document that set it.
fn page_titles() -> &'static Mutex<HashMap<String, String>> {
    static TITLES: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    TITLES.get_or_init(Default::default)
}

pub fn clear_page_title(label: &str) {
    if let Ok(mut map) = page_titles().lock() {
        map.remove(label);
    }
}

/// Records the name `label`'s page gave itself.
pub fn record_page_title(label: &str, title: &str) {
    if let Ok(mut map) = page_titles().lock() {
        map.insert(label.to_string(), title.to_string());
    }
}

/// The title of window `label` showing `url`, from the address book on disk now.
pub fn window_title(app: &tauri::AppHandle, label: &str, url: &Url) -> String {
    // An external window shows somebody else's page: an entry's label and a page's own claim are
    // for the app's server windows only.
    let page = is_server_window(label)
        .then(|| page_titles().lock().ok()?.get(label).cloned())
        .flatten();
    let entry_label = is_server_window(label)
        .then(|| {
            let text = super::servers_path(app).ok().and_then(|p| std::fs::read_to_string(p).ok())?;
            label_of(&parse_servers(&text).ok()?, &url.origin().ascii_serialization())
        })
        .flatten();
    compose_title(page.as_deref(), entry_label.as_deref(), url.host_str())
}

/// The address the picker fills in, so that signing back in is just Enter: the most recent confirmed
/// one, and never an inherited one. Enter on a prefilled address is a habit rather than a decision,
/// and it would confirm whatever the old list happened to have on top.
pub fn prefill_address(servers: &[ServerEntry]) -> Option<&str> {
    servers
        .iter()
        // Not 내 컴퓨터: that has its own card, and this box is for connecting to another server.
        .find(|entry| entry.confirmed && !entry.standalone)
        .map(|entry| entry.url.as_str())
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SessionEntry {
    pub url: String,
    /// Whether it was a tab of the previous window rather than a window of its own.
    pub tabbed: bool,
    /// The one that was in front. Restoring opens them in order, so without this the last tab
    /// opened ends up selected instead of the one that was being used.
    #[serde(default)]
    pub active: bool,
    /// Where this tab's login is kept (`login_vault`, IST-86-4): an opaque reference, never the
    /// token. The old desktop ignores unknown fields.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login_ref: Option<String>,
}

/// The kept login an entry refers to, as the record its window is opened with. Only for a page of
/// the origin the login was saved under — `login_vault::load` checks that too.
fn kept_login(app: &tauri::AppHandle, entry: &SessionEntry) -> Option<TokenRecord> {
    let login_ref = entry.login_ref.as_deref()?;
    let origin = entry_origin(entry)?;
    let ctx = app.try_state::<crate::runtime::SharedRuntime>()?;
    let ctx = ctx.inner().as_ref();
    if !super::login_vault::keep_enabled(ctx) {
        return None;
    }
    let token = super::login_vault::load(ctx.secrets(), &origin, login_ref, ctx.now_ms())?;
    Some(TokenRecord { token, origin })
}

/// Binds a restored window to the slot its login came from, so the next save keeps the same one.
fn adopt_kept_login(label: &str, entry: &SessionEntry, record: &TokenRecord) {
    if let Some(login_ref) = entry.login_ref.as_deref() {
        super::login_vault::adopt(label, &record.origin, login_ref, &record.token);
    }
}

/// Deletes the kept logins neither the session being restored nor the hold refers to.
fn sweep_kept_logins(app: &tauri::AppHandle, entries: &[SessionEntry], held: &[SessionEntry]) {
    let Some(ctx) = app.try_state::<crate::runtime::SharedRuntime>() else {
        return;
    };
    let keep: Vec<super::login_vault::IndexEntry> = entries
        .iter()
        .chain(held.iter())
        .filter_map(|entry| {
            Some(super::login_vault::IndexEntry {
                origin: entry_origin(entry)?,
                login_ref: entry.login_ref.clone()?,
            })
        })
        .collect();
    super::login_vault::sweep(ctx.inner().secrets(), &keep, None);
}

/// The entries of a `session.json`. The old desktop also wrote `userId`, `tokenSavedAt` and, before
/// that, `token`: unknown fields are dropped here, so those are never read and go on the next save.
fn parse_session(text: &str) -> Result<Vec<SessionEntry>, String> {
    serde_json::from_str(text).map_err(|e| format!("parse session.json: {e}"))
}

/// The origin of a page a window could be sent back to. None for an address that does not parse and
/// for the picker's own URL, which sessions saved under `tauri dev` carry and which reconnecting
/// would write into the address book.
fn entry_origin(entry: &SessionEntry) -> Option<String> {
    let url = Url::parse(&entry.url).ok()?;
    (!is_picker_url(&url)).then(|| url.origin().ascii_serialization())
}

/// What of a saved session may come back now, and what has to wait.
///
/// Pages of confirmed servers come back. Connecting grants IPC, and a URL in the session file is only
/// where a window last was — a link in a page can take a window to a third party, and restoring that
/// as-is would hand it the bridge on the next launch. So every other page waits, in the hold, until
/// the user connects to its server themselves. `held` is what is in the hold already: an entry whose
/// server has been confirmed since comes back with the rest, after the session's own.
fn partition_session(
    session: Vec<SessionEntry>,
    held: &[SessionEntry],
    servers: &[ServerEntry],
) -> (Vec<SessionEntry>, Vec<SessionEntry>) {
    let confirmed = |entry: &SessionEntry| {
        entry_origin(entry).is_some_and(|origin| is_confirmed_origin(servers, &origin))
    };
    let (mut restore, waiting): (Vec<_>, Vec<_>) = session
        .into_iter()
        .filter(|entry| entry_origin(entry).is_some())
        .partition(|entry| confirmed(entry));
    for entry in held.iter().filter(|entry| confirmed(entry)) {
        if !restore.iter().any(|kept| kept.url == entry.url) {
            restore.push(entry.clone());
        }
    }
    (restore, waiting)
}

/// `existing` with `added` and without `removed`. The only thing that takes an entry out is its page
/// having been reopened: a smaller session never makes a smaller hold.
fn adjusted_hold(
    existing: &[SessionEntry],
    added: Vec<SessionEntry>,
    removed: &[String],
) -> Vec<SessionEntry> {
    let mut hold: Vec<SessionEntry> = existing
        .iter()
        .filter(|entry| !removed.contains(&entry.url))
        .cloned()
        .collect();
    for entry in added {
        if !hold.iter().any(|kept| kept.url == entry.url) {
            hold.push(entry);
        }
    }
    hold
}

/// The hold's entries for exactly this origin, and nobody else's.
fn held_for_origin(held: &[SessionEntry], origin: &str) -> Vec<SessionEntry> {
    held.iter()
        .filter(|entry| entry_origin(entry).as_deref() == Some(origin))
        .cloned()
        .collect()
}

/// Serialises every read-modify-write of the hold.
static HOLD_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// A missing hold is an empty one. An unreadable one is an error rather than an empty one: treating
/// it as empty is how it would come to be overwritten with less.
async fn read_hold(path: &Path) -> Result<Vec<SessionEntry>, String> {
    match tokio::fs::read_to_string(path).await {
        Ok(text) => {
            serde_json::from_str(&text).map_err(|e| format!("parse {path:?}: {e}"))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(format!("read {path:?}: {e}")),
    }
}

/// Reads the hold, applies the change and writes it back if there is one.
async fn adjust_hold(
    path: &Path,
    added: Vec<SessionEntry>,
    removed: &[String],
) -> Result<(), String> {
    let _guard = HOLD_LOCK.lock().await;
    let existing = read_hold(path).await?;
    let next = adjusted_hold(&existing, added, removed);
    if next == existing {
        return Ok(());
    }
    let text = serde_json::to_string_pretty(&next).map_err(|e| format!("serialize hold: {e}"))?;
    write_atomic(path, text.as_bytes()).await
}

/// Makes `session.json` safe to overwrite: whatever in it cannot come back now is in the hold first.
/// Returns what can. An error means the hold could not be trusted or written, and the caller must
/// leave the session frozen, so that the file stays as the only copy.
///
/// A `session.json` that does not parse has nothing in it to keep and is left to be overwritten, as
/// it always was: stopping saves over it would end session restore for good.
async fn secure_saved_session(
    session_path: &Path,
    hold_path: &Path,
    servers: &[ServerEntry],
) -> Result<Vec<SessionEntry>, String> {
    let session = match tokio::fs::read_to_string(session_path).await {
        Ok(text) => parse_session(&text).unwrap_or_else(|e| {
            eprintln!("[shell] {e}");
            Vec::new()
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(format!("read {session_path:?}: {e}")),
    };
    let held = {
        let _guard = HOLD_LOCK.lock().await;
        read_hold(hold_path).await?
    };
    let (restore, waiting) = partition_session(session, &held, servers);
    adjust_hold(hold_path, waiting, &[]).await?;
    Ok(restore)
}

/// Whether nothing may overwrite `session.json`.
///
/// Windows are destroyed one by one when the last one closes or the app quits, and a save triggered
/// on the way would see an empty list and wipe the session that should come back. Closing the last
/// window no longer ends the process, so unlike the original's one-way "shutting down" flag this is
/// lifted again.
///
/// Only a finished restore lifts it, which is what keeps `session.json` from being lost: whatever a
/// save would overwrite has by then either been reopened or gone into the hold. It starts set, and a
/// window asked for before any of that has happened brings the session back first — see
/// `needs_restore`.
static SESSION_FROZEN: AtomicBool = AtomicBool::new(true);
/// A restore holds the freeze until it is done. Each window it brings back saves as it connects, and
/// a save at that point sees only the windows that have got that far, overwriting the very file
/// being restored and telling the first page load there is no session left to wait for.
static RESTORING: AtomicBool = AtomicBool::new(false);
/// `secure_saved_session` has succeeded since the last freeze. Without it the session stays frozen:
/// if the hold cannot be written, or the filter failed and nothing was read at all, `session.json` is
/// the only copy of what should come back.
static SESSION_SECURED: AtomicBool = AtomicBool::new(false);

pub fn freeze_session() {
    SESSION_FROZEN.store(true, Ordering::SeqCst);
    SESSION_SECURED.store(false, Ordering::SeqCst);
}

pub fn begin_restore() {
    RESTORING.store(true, Ordering::SeqCst);
}

pub fn end_restore() {
    RESTORING.store(false, Ordering::SeqCst);
    if SESSION_SECURED.load(Ordering::SeqCst) {
        SESSION_FROZEN.store(false, Ordering::SeqCst);
    }
}

/// Whether the session is waiting to be brought back. Not if the filter failed: nothing can come back
/// then, and the picker has to be able to open.
fn restore_pending() -> bool {
    is_session_frozen() && !RESTORING.load(Ordering::SeqCst) && content_filter::failure().is_none()
}

/// Whether a window opening now would be the first since the session was frozen, in which case the
/// saved session has to come back first. Opening it on its own would start saves that overwrite the
/// session with that one window, and later requests for a window would find one and restore nothing.
/// Windows already up mean there has been a restore, even one that left the session frozen.
pub fn needs_restore(app: &tauri::AppHandle) -> bool {
    restore_pending() && front_server_window(app).is_none()
}

pub fn is_session_frozen() -> bool {
    SESSION_FROZEN.load(Ordering::SeqCst)
}

/// Whether there is a session to restore. Decides if the main window stays hidden through its
/// first page load, which would otherwise flash the picker.
pub fn has_saved_session(app: &tauri::AppHandle) -> bool {
    let read = |path: Result<std::path::PathBuf, String>| {
        path.ok().and_then(|p| std::fs::read_to_string(p).ok())
    };
    let session = read(super::session_path(app))
        .and_then(|text| parse_session(&text).ok())
        .unwrap_or_default();
    let held = read(super::held_path(app))
        .and_then(|text| parse_session(&text).ok())
        .unwrap_or_default();
    let servers = read(super::servers_path(app))
        .and_then(|text| parse_servers(&text).ok())
        .unwrap_or_default();
    !partition_session(session, &held, &servers).0.is_empty()
}

/// Record the servers currently open. Called whenever a window connects, disconnects or closes, so
/// whatever is on screen at quit time is what comes back.
pub async fn save_session(app: &tauri::AppHandle) -> Result<(), String> {
    if is_session_frozen() {
        return Ok(());
    }
    let entries = session_entries(app);
    let path = super::session_path(app)?;
    let text =
        serde_json::to_string_pretty(&entries).map_err(|e| format!("serialize session: {e}"))?;
    write_atomic(&path, text.as_bytes()).await
}

/// The same, without awaiting. Window-close and app-exit handlers run on the event loop, where
/// blocking on the async runtime is not safe to assume.
pub fn save_session_blocking(app: &tauri::AppHandle) -> Result<(), String> {
    if is_session_frozen() {
        return Ok(());
    }
    let entries = session_entries(app);
    let path = super::session_path(app)?;
    let text =
        serde_json::to_string_pretty(&entries).map_err(|e| format!("serialize session: {e}"))?;
    std::fs::write(&path, text).map_err(|e| format!("write {path:?}: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

/// Windows whose webview has loaded a page. Until then it has no URL, and asking for one panics
/// inside wry rather than returning an error — and the release profile aborts on panic, which here
/// would take the running agents down with the window.
fn loaded_windows() -> &'static Mutex<HashSet<String>> {
    static LOADED: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    LOADED.get_or_init(|| Mutex::new(HashSet::new()))
}

pub fn mark_loaded(label: &str) {
    if let Ok(mut set) = loaded_windows().lock() {
        set.insert(label.to_string());
    }
}

fn has_loaded(label: &str) -> bool {
    loaded_windows()
        .lock()
        .map(|set| set.contains(label))
        .unwrap_or(false)
}

/// The URL a window is on, or None while its webview has none to report.
pub fn loaded_url(window: &tauri::WebviewWindow) -> Option<Url> {
    if !has_loaded(window.label()) {
        return None;
    }
    with_window(window, |w| w.url().ok()).flatten()
}

/// Windows already revealed once. Later page loads must not undo an app the user has hidden.
fn shown_windows() -> &'static Mutex<HashSet<String>> {
    static SHOWN: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    SHOWN.get_or_init(|| Mutex::new(HashSet::new()))
}

/// True the first time it is asked about a window.
pub fn first_show(label: &str) -> bool {
    shown_windows()
        .lock()
        .map(|mut set| set.insert(label.to_string()))
        .unwrap_or(false)
}

/// The window the user was last in. `is_focused` cannot answer that here: the app is usually in the
/// background by the time it is asked — quitting from the tray, a link followed from another app.
fn last_focused() -> &'static Mutex<Option<String>> {
    static LAST_FOCUSED: Mutex<Option<String>> = Mutex::new(None);
    &LAST_FOCUSED
}

pub fn record_focus(label: &str) {
    if let Ok(mut last) = last_focused().lock() {
        *last = Some(label.to_string());
    }
}

pub fn is_last_focused(label: &str) -> bool {
    last_focused()
        .lock()
        .map(|last| last.as_deref() == Some(label))
        .unwrap_or(false)
}

/// Labels are handed out again once a window is gone, so nothing recorded about one may outlive it:
/// a stale "loaded" asks a fresh webview for a URL it does not have yet, and a stale "tabbed" leaves
/// a standalone window unplaced.
pub fn forget_window(label: &str) {
    for set in [loaded_windows(), shown_windows(), tabbed_windows()] {
        if let Ok(mut set) = set.lock() {
            set.remove(label);
        }
    }
    if let Ok(mut last) = last_focused().lock() {
        if last.as_deref() == Some(label) {
            *last = None;
        }
    }
    clear_page_title(label);
    window_login::forget_window(label);
}

/// A window that shows servers: the first one or one opened after it. Not the settings, confirmation
/// and log windows this process also runs, and not an external page.
pub fn is_server_window(label: &str) -> bool {
    label == MAIN_LABEL || label.starts_with(EXTRA_WINDOW_PREFIX)
}

/// Whether this window is showing an external link rather than a server. Such windows have no IPC,
/// are not part of the saved session, and the menus that act on a server
/// skip them.
pub fn is_external_window(label: &str) -> bool {
    label.starts_with(EXTERNAL_WINDOW_PREFIX)
}

/// Every window this module owns.
pub fn is_shell_window(label: &str) -> bool {
    is_server_window(label) || is_external_window(label)
}

/// The windows the shell owns. The settings, confirmation and log windows must never be swept up in
/// what the shell does to "all windows": merged into a tab group, zoomed, or given a stale title.
pub fn shell_windows(app: &tauri::AppHandle) -> Vec<tauri::WebviewWindow> {
    app.webview_windows()
        .into_iter()
        .filter(|(label, _)| is_shell_window(label))
        .map(|(_, window)| window)
        .collect()
}

/// The shell window with keyboard focus. get_focused_window is behind Tauri's `unstable` feature, so
/// each one is asked. None while another of this app's windows has it.
pub fn focused_shell_window(app: &tauri::AppHandle) -> Option<tauri::WebviewWindow> {
    shell_windows(app)
        .into_iter()
        .find(|w| w.is_focused().unwrap_or(false))
}

/// Where to send someone asking for "the app's window": the one they were last in.
pub fn front_server_window(app: &tauri::AppHandle) -> Option<tauri::WebviewWindow> {
    let mut windows: Vec<tauri::WebviewWindow> = shell_windows(app)
        .into_iter()
        .filter(|w| is_server_window(w.label()))
        .collect();
    windows.sort_by_key(|w| {
        (
            !is_last_focused(w.label()),
            w.label() != MAIN_LABEL,
            w.label().to_string(),
        )
    });
    windows.into_iter().next()
}

fn session_entries(app: &tauri::AppHandle) -> Vec<SessionEntry> {
    let mut windows: Vec<tauri::WebviewWindow> = shell_windows(app)
        .into_iter()
        .filter(|w| is_server_window(w.label()))
        .collect();
    // "main" first, then server-1, server-2 … which is the order they are reopened in.
    windows.sort_by_key(|w| (w.label() != MAIN_LABEL, w.label().to_string()));

    windows
        .iter()
        .filter_map(|window| {
            let url = loaded_url(window)?;
            // A window still showing the picker has nothing to restore.
            if is_picker_url(&url) {
                return None;
            }
            // The window's login, kept in the vault under a reference (IST-86-4). Only a login of
            // the page's own origin: a window a link took elsewhere has none to keep.
            let origin = url.origin().ascii_serialization();
            let login_ref = window_login::window_token_record(window.label())
                .filter(|record| record.origin == origin)
                // Not the Standalone server's: its windows are given a token each run.
                .filter(|_| !window_login::is_own_standalone(app, &origin))
                .and_then(|record| {
                    let ctx = app.try_state::<crate::runtime::SharedRuntime>()?;
                    super::login_vault::keep_window_login(
                        ctx.inner().as_ref(),
                        window.label(),
                        &origin,
                        &record.token,
                    )
                });
            Some(SessionEntry {
                // The whole URL, not just the origin: a restart should come back to the page
                // that was open, not to each server's front door.
                url: url.as_str().to_string(),
                tabbed: opened_as_tab(window.label()),
                active: is_last_focused(window.label()),
                login_ref,
            })
        })
        .collect()
}

/// Reopen the servers from the last run. The first goes into the main window; the rest get their
/// own window or tab, matching how they were arranged before. A page that will not reopen goes into
/// the hold, because the saves that start after this would otherwise lose it.
pub async fn restore_session(app: &tauri::AppHandle) -> Result<(), String> {
    // Failed closed: the windows stay on the picker, which says why, and the file stays for later.
    if let Err(e) = content_filter::ready().await {
        eprintln!("[shell] 세션을 복원하지 않습니다: {e}");
        return Ok(());
    }
    let hold_path = super::held_path(app)?;
    // Before reading the session for real: a moved Standalone port rewrites it.
    #[cfg(feature = "standalone")]
    if let Ok(text) = tokio::fs::read_to_string(super::session_path(app)?).await {
        crate::standalone::before_restore(app, &text).await;
    }
    let entries =
        secure_saved_session(&super::session_path(app)?, &hold_path, &load(app).await?).await?;
    SESSION_SECURED.store(true, Ordering::SeqCst);
    {
        let _guard = HOLD_LOCK.lock().await;
        let held = read_hold(&hold_path).await.unwrap_or_default();
        sweep_kept_logins(app, &entries, &held);
    }
    // Navigating takes the picker with it, and a downloaded page that has not reported by then would
    // be counted as one that does not start.
    if !entries.is_empty() {
        crate::ui_update::wait_for_first_page(app).await;
    }

    let mut main_free = true;
    let mut front: Option<String> = None;
    let mut reopened: Vec<String> = Vec::new();
    let mut failed: Vec<SessionEntry> = Vec::new();
    for entry in entries {
        let login = kept_login(app, &entry);
        let result = match (main_free, app.get_webview_window(MAIN_LABEL)) {
            (true, Some(window)) => {
                if let Some(record) = &login {
                    window_login::set_window_token(MAIN_LABEL, record.clone());
                }
                connect(app, &window, &entry.url)
                    .await
                    .map(|_| MAIN_LABEL.to_string())
            }
            _ => {
                open_window_with_token(app, Some(entry.url.clone()), entry.tabbed, login.clone(), None)
                    .await
            }
        };
        if let (Ok(label), Some(record)) = (&result, &login) {
            adopt_kept_login(label, &entry, record);
        }
        match result {
            Ok(label) => {
                main_free = main_free && label != MAIN_LABEL;
                // The one that was in front wins; otherwise the first, so something sensible is
                // selected for a session saved before this was recorded.
                if entry.active || front.is_none() {
                    front = Some(label);
                }
                reopened.push(entry.url);
            }
            Err(e) => {
                eprintln!("[shell] 탭을 복원하지 못해 보관합니다: {e}");
                failed.push(entry);
            }
        }
    }
    if let Err(e) = adjust_hold(&hold_path, failed, &reopened).await {
        eprintln!("[shell] 보관된 탭을 정리하지 못했습니다: {e}");
    }

    // Select it last: every window opened after it would have taken the front otherwise.
    if let Some(label) = front {
        if let Some(window) = app.get_webview_window(&label) {
            let _ = window.set_focus();
        }
    }
    Ok(())
}

/// Windows that opened as a tab of an existing window. macOS gives them the host window's frame,
/// so the startup placement logic must leave them alone — sizing one moves the whole tab group.
fn tabbed_windows() -> &'static Mutex<HashSet<String>> {
    static TABBED: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    TABBED.get_or_init(|| Mutex::new(HashSet::new()))
}

/// Whether this window joined an existing window's tabs rather than standing alone.
pub fn opened_as_tab(label: &str) -> bool {
    tabbed_windows()
        .lock()
        .map(|s| s.contains(label))
        .unwrap_or(false)
}

/// Origins already granted IPC access this run. `add_capability` is additive, so re-granting
/// the same origin after a disconnect/reconnect round trip would stack duplicates.
fn granted() -> &'static Mutex<HashSet<String>> {
    static GRANTED: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    GRANTED.get_or_init(|| Mutex::new(HashSet::new()))
}

/// The origin of `url` as a URLPattern, the language a capability's `remote.urls` is read in.
///
/// Anything that language reads as syntax is escaped, for two reasons. A host is the user's to type,
/// and one the pattern cannot compile panics inside Tauri — which the release profile turns into an
/// abort, taking the running agents with it. An IPv6 address does that: `[::1]` reads as a group
/// with no name. And a `*` left as it is would grant more than the origin asked for.
fn origin_pattern(url: &Url) -> String {
    let host: String = url
        .host_str()
        .unwrap_or_default()
        .chars()
        .flat_map(|c| {
            let syntax = matches!(c, ':' | '*' | '?' | '+' | '(' | ')' | '{' | '}' | '\\');
            syntax.then_some('\\').into_iter().chain(std::iter::once(c))
        })
        .collect();
    let port = url.port().map(|p| format!(":{p}")).unwrap_or_default();
    format!("{}://{host}{port}", url.scheme())
}

/// The capability a connected server's pages run under. This is the whole of what remote code can
/// reach in this app, so it is written out rather than derived, and it deliberately has no group
/// permission in it: `core:default` would hand a remote page the tray and the app menu, reading
/// image files by path, and `event:emit` into the app's own windows.
///
/// - No `core:event:*`: a listener with the `Any` target hears every event the app emits, whichever
///   window it was addressed to, and nothing this app emits is meant for a remote page — the
///   runtime's events do not travel over Tauri's event system at all (`runtime/events.rs`). The
///   site widget's notice was the one that did, and it went in P1 (security review S-27).
/// - `opener:allow-open-url`: the system browser, for http(s) and mail links. No paths.
/// - The app commands in `command_names::CONNECTED_SERVER`, all about the caller's own window.
/// The capability of the app feature's external-window commands (`feature::AppFeature::external_commands`),
/// or none when it has none — then an external window keeps no IPC at all (S-27). Remote pages of
/// any site, in external windows only, and only the commands this build registered (S-57). Granted
/// once at startup (`shell::module_capabilities`); the gate holds each call to the window's
/// committed document and its own origin (`window_login::passes_gate_for`).
pub fn external_capability() -> Option<serde_json::Value> {
    // Only the command-name file's `EXTERNAL_COMMANDS` this build registered (`build.rs`) — never a
    // command of the feature's own page or of the server windows, even if `AppFeature` lists one
    // there by mistake (second security review L7).
    let registered_for_external: Vec<&str> = env!("ARI_FEATURE_EXTERNAL_COMMANDS").split(',').collect();
    let permissions: Vec<serde_json::Value> = crate::feature::app()
        .external_commands
        .iter()
        .filter(|c| registered_for_external.contains(c) && !command_names::ALL.contains(c))
        .map(|c| serde_json::Value::from(command_names::permission_of(c)))
        .collect();
    if permissions.is_empty() {
        return None;
    }
    Some(serde_json::json!({
        "identifier": "external-feature",
        "description": "The app feature's commands for a page in an external window",
        "windows": [format!("{EXTERNAL_WINDOW_PREFIX}*")],
        "local": false,
        "remote": { "urls": ["https://*:*", "http://*:*"] },
        "permissions": permissions
    }))
}

pub fn server_capability(url: &Url) -> serde_json::Value {
    let origin = url.origin().ascii_serialization();
    let pattern = origin_pattern(url);
    let mut permissions: Vec<serde_json::Value> = vec![
        serde_json::json!({
            "identifier": "opener:allow-open-url",
            "allow": [
                { "url": "https://*" },
                { "url": "http://*" },
                { "url": "mailto:*" }
            ]
        }),
    ];
    // Autogenerated permission names are kebab-case (`set_window_title` → `allow-set-window-title`).
    // Only the commands this build registers: `standalone_renew_login` is the `standalone` module's.
    // A runtime grant is not checked against the generated permissions, so naming an absent
    // command's here would not fail — it would grant whatever later took that name.
    let registered = command_names::this_build();
    permissions.extend(
        command_names::CONNECTED_SERVER
            .iter()
            .filter(|c| registered.contains(c))
            .map(|c| serde_json::Value::from(command_names::permission_of(c))),
    );
    // The feature's own server-window commands (`feature::AppFeature::server_commands`), held to the
    // committed document's origin by `window_login::passes_gate` as the gated ones above are — and,
    // like them, only those this build registered (`build.rs` names them in `ARI_FEATURE_COMMANDS`).
    let registered_by_the_feature: Vec<&str> = env!("ARI_FEATURE_COMMANDS").split(',').collect();
    permissions.extend(
        crate::feature::app()
            .server_commands
            .iter()
            .filter(|c| registered_by_the_feature.contains(c))
            .map(|c| serde_json::Value::from(command_names::permission_of(c))),
    );

    serde_json::json!({
        "identifier": format!("server-{}", origin.replace([':', '/', '.', '[', ']'], "-")),
        "description": format!("What a page of the connected server {origin} may call"),
        "windows": [MAIN_LABEL, format!("{EXTRA_WINDOW_PREFIX}*")],
        // Remote pages only. Capabilities apply to local pages too unless told otherwise, and the
        // picker has its own list.
        "local": false,
        "remote": { "urls": [pattern, format!("{pattern}/*")] },
        "permissions": permissions
    })
}

/// Let the chosen origin reach the window commands. Capabilities are static in tauri.conf.json, but
/// the server is only known at runtime, so the grant is scoped to exactly this origin instead of
/// opening the app to every remote page it might ever navigate to.
///
/// Every caller of `connect` has either the user's own choice in hand (the picker) or has checked
/// the address is confirmed first (a restored session, a deep link, a duplicated tab).
pub fn grant_ipc(app: &tauri::AppHandle, url: &Url) -> Result<(), String> {
    let origin = url.origin().ascii_serialization();
    {
        let mut set = granted().lock().map_err(|_| "granted origins poisoned".to_string())?;
        if !set.insert(origin.clone()) {
            return Ok(());
        }
    }
    app.add_capability(server_capability(url).to_string())
        .map_err(|e| format!("capability 등록 실패 ({origin}): {e}"))
}

/// Whether this thread may talk to the window system.
///
/// AppKit answers only on the main thread. Commands run on tokio workers, so anything that reads or
/// drives a window has to be handed over — a webview navigated from a worker while the main thread
/// was inside WebKit is what aborted the app on sign-out.
#[cfg(target_os = "macos")]
fn on_ui_thread() -> bool {
    unsafe {
        let is_main: objc2::runtime::Bool =
            objc2::msg_send![objc2::class!(NSThread), isMainThread];
        is_main.as_bool()
    }
}

/// Elsewhere the runtime does its own marshalling, so the call goes straight through.
#[cfg(not(target_os = "macos"))]
fn on_ui_thread() -> bool {
    true
}

/// Run `f` against `window` on the thread the window system expects, and wait for its answer.
/// Already on that thread, it is simply called. None when the main thread could not be reached.
pub fn with_window<T, F>(window: &tauri::WebviewWindow, f: F) -> Option<T>
where
    F: FnOnce(&tauri::WebviewWindow) -> T + Send + 'static,
    T: Send + 'static,
{
    if on_ui_thread() {
        return Some(f(window));
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let handed = window.clone();
    window
        .run_on_main_thread(move || {
            let _ = tx.send(f(&handed));
        })
        .ok()?;
    rx.recv().ok()
}

/// The tab group a window belongs to, as AppKit's tabbing identifier.
///
/// A new window given the same identifier joins that group. Without asking, every tab would carry
/// the shell's one shared identifier and land in whichever group was created first — so a window
/// standing on its own could never gain a tab of its own, and a duplicate made from it appeared
/// back in the original window.
#[cfg(target_os = "macos")]
pub fn tab_group_of(window: &tauri::WebviewWindow) -> Option<String> {
    with_window(window, tab_group_of_here).flatten()
}

/// The reading itself, once the caller is on the thread AppKit answers on.
#[cfg(target_os = "macos")]
fn tab_group_of_here(window: &tauri::WebviewWindow) -> Option<String> {
    use objc2::runtime::AnyObject;

    ns_window_tab_group(window.ns_window().ok()? as *mut AnyObject)
}

/// An `NSWindow`'s tabbing identifier.
#[cfg(target_os = "macos")]
fn ns_window_tab_group(ns_window: *mut objc2::runtime::AnyObject) -> Option<String> {
    use objc2::runtime::AnyObject;

    if ns_window.is_null() {
        return None;
    }
    unsafe {
        let identifier: *mut AnyObject = objc2::msg_send![ns_window, tabbingIdentifier];
        if identifier.is_null() {
            return None;
        }
        ns_string_to_owned(identifier)
    }
}

/// Makes `window` a tab of the visible window sharing its tabbing identifier, if there is one.
///
/// A shared identifier alone only tabs windows when the system preference "Prefer tabs" says so, and
/// a new tab has to be a tab whatever that preference is. Already in the group, it is left where it
/// is. Returns whether the window has a group to be in. Runs on the main thread.
#[cfg(target_os = "macos")]
pub fn join_tab_group(app: &tauri::AppHandle, window: &tauri::WebviewWindow) -> bool {
    let app = app.clone();
    with_window(window, move |window| join_tab_group_here(&app, window)).unwrap_or(false)
}

#[cfg(target_os = "macos")]
fn join_tab_group_here(app: &tauri::AppHandle, window: &tauri::WebviewWindow) -> bool {
    use objc2::runtime::{AnyObject, Bool};

    let Some(group) = tab_group_of_here(window) else {
        return false;
    };
    let Ok(ns_window) = window.ns_window() else {
        return false;
    };
    let ns_window = ns_window as *mut AnyObject;
    // Beside the tab in front when that is in this group; otherwise any window showing it.
    let host = app
        .webview_windows()
        .into_values()
        .filter(|other| other.label() != window.label())
        .filter(|other| other.is_visible().unwrap_or(false))
        .filter(|other| tab_group_of_here(other).as_deref() == Some(group.as_str()))
        .max_by_key(|other| other.is_focused().unwrap_or(false));
    let Some(host) = host else {
        return false;
    };
    let Ok(host) = host.ns_window() else {
        return false;
    };
    let host = host as *mut AnyObject;
    unsafe {
        let tabs: *mut AnyObject = objc2::msg_send![host, tabbedWindows];
        if !tabs.is_null() {
            let joined: Bool = objc2::msg_send![tabs, containsObject: ns_window];
            if joined.as_bool() {
                return true;
            }
        }
        // NSWindowAbove: the new tab goes right after the host's, the way "New Tab" does elsewhere.
        let _: () = objc2::msg_send![host, addTabbedWindow: ns_window, ordered: 1isize];
        let nil: *mut AnyObject = std::ptr::null_mut();
        let _: () = objc2::msg_send![ns_window, makeKeyAndOrderFront: nil];
    }
    true
}

/// The window whose tab group a tab command applies to. Unlike `focused_shell_window` this counts the
/// settings and 활동 로그 windows, which may be tabs like the others.
#[cfg(target_os = "macos")]
pub fn focused_tab_window(app: &tauri::AppHandle) -> Option<tauri::WebviewWindow> {
    app.webview_windows()
        .into_iter()
        .filter(|(label, _)| is_shell_window(label) || super::app_windows::AppWindow::from_label(label).is_some())
        .map(|(_, window)| window)
        .find(|window| window.is_focused().unwrap_or(false))
}

/// The tab group the settings or 활동 로그 window should join: the window the user is in, else the
/// last one they were in. None with no shell window on screen, when it opens as a window of its own.
#[cfg(target_os = "macos")]
pub fn tab_group_for_app_window(app: &tauri::AppHandle) -> Option<String> {
    focused_shell_window(app)
        .or_else(|| front_server_window(app))
        .or_else(|| shell_windows(app).into_iter().next())
        .filter(|window| window.is_visible().unwrap_or(false))
        .as_ref()
        .and_then(tab_group_of)
}

/// Whether a window is showing a tab bar — that is, whether it shares a group with another window.
#[cfg(target_os = "macos")]
pub fn is_tabbed(window: &tauri::WebviewWindow) -> bool {
    with_window(window, is_tabbed_here).unwrap_or(false)
}

/// The reading itself, once the caller is on the thread AppKit answers on.
#[cfg(target_os = "macos")]
fn is_tabbed_here(window: &tauri::WebviewWindow) -> bool {
    use objc2::runtime::AnyObject;

    let Ok(handle) = window.ns_window() else {
        return false;
    };
    let ns_window = handle as *mut AnyObject;
    if ns_window.is_null() {
        return false;
    }
    unsafe {
        // nil when the window stands alone; otherwise every window in the group, this one included.
        let tabs: *mut AnyObject = objc2::msg_send![ns_window, tabbedWindows];
        if tabs.is_null() {
            return false;
        }
        let count: usize = objc2::msg_send![tabs, count];
        count > 1
    }
}

/// Window tabbing is a macOS feature, so elsewhere there is no group to join.
#[cfg(not(target_os = "macos"))]
pub fn tab_group_of(_window: &tauri::WebviewWindow) -> Option<String> {
    None
}

/// Whether a window may be sent to this address at all, once the filter has an answer.
async fn connectable(input: &str) -> Result<(String, Url), String> {
    let normalized = normalize(input)?;
    let parsed = Url::parse(&normalized).map_err(|e| format!("주소를 해석할 수 없습니다: {e}"))?;
    if content_filter::blocks_host(&parsed) {
        return Err(content_filter::blocked_host_message(&parsed));
    }
    content_filter::ready().await?;
    Ok((normalized, parsed))
}

/// Point `window` at `url` after recording it and granting it IPC access.
/// Each window connects independently, which is what lets several servers be open at once.
pub async fn connect(
    app: &tauri::AppHandle,
    window: &tauri::WebviewWindow,
    input: &str,
) -> Result<String, String> {
    let (normalized, parsed) = connectable(input).await?;
    // The address book lists servers, so it records the origin even when a deep link is opened.
    touch(app, &parsed.origin().ascii_serialization()).await?;
    // Non-fatal: the page still loads, only the window commands stay unavailable to it.
    if let Err(e) = grant_ipc(app, &parsed) {
        eprintln!("[shell] {e}");
    }
    // The title is what the macOS Window menu lists; identical titles would make it useless.
    clear_page_title(window.label());
    let title = window_title(app, window.label(), &parsed);
    let target = parsed.clone();
    with_window(window, move |w| w.navigate(target))
        .ok_or_else(|| "웹뷰를 조작할 수 없습니다".to_string())?
        .map_err(|e| format!("웹뷰 이동 실패: {e}"))?;
    super::tab_icon::show_title(app, window, &title, Some(&parsed));
    // WebView2 resets the zoom factor when the origin changes, and the picker and the server are
    // different origins.
    super::zoom::apply(window);
    // Record the new arrangement so a restart comes back to it.
    if let Err(e) = save_session(app).await {
        eprintln!("[shell] 세션 저장 실패: {e}");
    }
    Ok(normalized)
}

/// The user has just connected `window` to `origin`, which is what confirms it: its tabs waiting in
/// the hold come back beside it, and leave the hold. Only this origin's, so nothing else gets IPC from
/// this. A page that will not reopen stays held. Each comes back at the address it was on, with its
/// kept login when it has one (`login_vault`, IST-86-4).
pub async fn reopen_held(app: &tauri::AppHandle, window: &tauri::WebviewWindow, origin: &str) {
    let Ok(hold_path) = super::held_path(app) else {
        return;
    };
    let held = {
        let _guard = HOLD_LOCK.lock().await;
        read_hold(&hold_path).await
    };
    let entries = match held {
        Ok(held) => held_for_origin(&held, origin),
        Err(e) => {
            eprintln!("[shell] 보관된 탭을 읽지 못했습니다: {e}");
            return;
        }
    };
    if entries.is_empty() {
        return;
    }
    let group = tab_group_of(window);
    let mut front: Option<String> = None;
    let mut reopened: Vec<String> = Vec::new();
    for entry in entries {
        let tab_group = if entry.tabbed { group.clone() } else { None };
        // Its server is confirmed again, so its kept login may come back with it (IST-86-4).
        let login = kept_login(app, &entry);
        match open_window_with_token(app, Some(entry.url.clone()), entry.tabbed, login.clone(), tab_group).await {
            Ok(label) => {
                if let Some(record) = &login {
                    adopt_kept_login(&label, &entry, record);
                }
                if entry.active {
                    front = Some(label);
                }
                reopened.push(entry.url);
            }
            Err(e) => eprintln!("[shell] 보관된 탭을 다시 열지 못했습니다: {e}"),
        }
    }
    if let Err(e) = adjust_hold(&hold_path, Vec::new(), &reopened).await {
        eprintln!("[shell] 보관된 탭을 정리하지 못했습니다: {e}");
    }
    // The tab that was in front, or else the one the user just connected.
    let focus = front.and_then(|label| app.get_webview_window(&label));
    let _ = focus.as_ref().unwrap_or(window).set_focus();
}

/// The picker's address. Worked out rather than remembered from the first load: a window restored
/// straight onto a server may never report the picker it started on.
#[cfg(target_os = "macos")]
fn picker_url(app: &tauri::AppHandle) -> Result<Url, String> {
    let dev = tauri::is_dev()
        .then(|| app.config().build.dev_url.clone())
        .flatten();
    let base = match dev {
        Some(url) => url,
        None => Url::parse("tauri://localhost").map_err(|e| e.to_string())?,
    };
    base.join(PICKER_PAGE).map_err(|e| e.to_string())
}

/// Return one window to the picker. Other windows keep their sessions, and the saved address list
/// is deliberately left alone.
pub async fn disconnect(
    app: &tauri::AppHandle,
    window: &tauri::WebviewWindow,
) -> Result<(), String> {
    // The window is leaving its server, so its login goes with it. Kept, it would be offered back
    // to whatever this window connects to next.
    window_login::clear_window_token(window.label());
    if let Some(ctx) = app.try_state::<crate::runtime::SharedRuntime>() {
        super::login_vault::release(ctx.inner().as_ref(), window.label(), true);
    }
    // macOS navigates the window back to the picker, which keeps its place in the tab group.
    #[cfg(target_os = "macos")]
    {
        let home = picker_url(app)?;
        with_window(window, move |w| w.navigate(home))
            .ok_or_else(|| "웹뷰를 조작할 수 없습니다".to_string())?
            .map_err(|e| format!("웹뷰 이동 실패: {e}"))?;
        super::tab_icon::show_title(app, window, DEFAULT_TITLE, None);
    }

    // Elsewhere a fresh window replaces it: on Windows the app's own protocol
    // (`http://tauri.localhost`) does not load again once the webview has been on a remote origin,
    // so navigating back left a blank white page. A new window always loads the picker.
    #[cfg(not(target_os = "macos"))]
    {
        open_window(app, None, false, None).await?;
        let _ = window.close();
    }
    // The window list changed; the close handler also saves, this covers the ordering.
    if let Err(e) = save_session(app).await {
        eprintln!("[shell] 세션 저장 실패: {e}");
    }
    Ok(())
}

/// Sends a window that is on one of the app's own pages to the 단독버전 page. Never a window on a
/// server: on Windows the app's own protocol does not load again once a webview has been remote (see
/// `disconnect`), and a server's work should not be navigated away from.
#[cfg(feature = "standalone")]
pub fn show_standalone_page(window: &tauri::WebviewWindow) -> Result<(), String> {
    let here = loaded_url(window)
        .filter(is_bundled_page)
        .ok_or_else(|| "이 창은 앱의 페이지를 보여 주고 있지 않습니다".to_string())?;
    let target = here.join(STANDALONE_PAGE).map_err(|e| e.to_string())?;
    with_window(window, move |w| w.navigate(target))
        .ok_or_else(|| "웹뷰를 조작할 수 없습니다".to_string())?
        .map_err(|e| format!("웹뷰 이동 실패: {e}"))
}

/// The menu's and a link's way to the 단독버전 page. The window already on it, else one on the
/// picker, else a new one: never a second copy beside a window that could show it.
#[cfg(feature = "standalone")]
pub async fn open_standalone_page(app: &tauri::AppHandle) -> Result<(), String> {
    if needs_restore(app) {
        super::ensure_session_restored(app).await;
    }
    let mut windows: Vec<tauri::WebviewWindow> = shell_windows(app)
        .into_iter()
        .filter(|w| is_server_window(w.label()))
        .collect();
    windows.sort_by_key(|w| (!is_last_focused(w.label()), w.label() != MAIN_LABEL, w.label().to_string()));
    let on_app_page = |w: &tauri::WebviewWindow| loaded_url(w).filter(is_bundled_page);
    let reveal = |window: &tauri::WebviewWindow| {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    };
    if let Some(window) = windows.iter().find(|w| on_app_page(w).is_some_and(|url| is_standalone_page(&url))) {
        reveal(window);
        return Ok(());
    }
    if let Some(window) = windows.iter().find(|w| on_app_page(w).is_some()) {
        show_standalone_page(window)?;
        reveal(window);
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    let group = tab_group_for_app_window(app);
    #[cfg(not(target_os = "macos"))]
    let group: Option<String> = None;
    let label = next_label(app, EXTRA_WINDOW_PREFIX)?;
    let window = build_shell_window(
        app,
        &label,
        tauri::WebviewUrl::App(STANDALONE_PAGE.into()),
        DEFAULT_TITLE,
        group.is_some(),
        group.as_deref(),
    )?;
    reveal(&window);
    Ok(())
}

/// 내 컴퓨터 열기 from the settings window's 단독버전 card (IST-86-5). That window loads no server, so
/// `origin` goes where any server would: a window already on it, else one on the picker, else a new
/// tab beside the front window. The saved windows come back first, so a window brought up by the
/// restore is used rather than left on the picker beside a new one.
#[cfg(feature = "standalone")]
pub async fn show_server_from_settings(
    app: &tauri::AppHandle,
    origin: &str,
) -> Result<tauri::WebviewWindow, String> {
    if needs_restore(app) {
        super::ensure_session_restored(app).await;
    }
    let mut windows: Vec<tauri::WebviewWindow> = shell_windows(app)
        .into_iter()
        .filter(|w| is_server_window(w.label()))
        .collect();
    windows.sort_by_key(|w| (!is_last_focused(w.label()), w.label() != MAIN_LABEL, w.label().to_string()));
    let window = if let Some(window) = windows.iter().find(|w| window_origin(w).as_deref() == Some(origin)) {
        window.clone()
    } else if let Some(window) = windows.iter().find(|w| link_may_replace(loaded_url(w).as_ref())) {
        window_login::clear_window_token(window.label());
        connect(app, window, origin).await?;
        window.clone()
    } else {
        let group = front_server_window(app).and_then(|w| tab_group_of(&w));
        let label = open_window(app, Some(origin.to_string()), group.is_some(), group).await?;
        app.get_webview_window(&label)
            .ok_or_else(|| format!("창을 찾을 수 없습니다: {label}"))?
    };
    let _ = window.unminimize();
    let _ = window.show();
    let _ = window.set_focus();
    Ok(window)
}

/// Whether a link may be followed: its address and origin, or why not. Asked again before a window is
/// raised for it, so a link to a server the user has not chosen does not get to bring the app up.
pub async fn link_target(
    app: &tauri::AppHandle,
    target: &str,
) -> Result<(String, String), String> {
    let normalized = normalize(target)?;
    let origin = Url::parse(&normalized)
        .map_err(|e| format!("주소를 해석할 수 없습니다: {e}"))?
        .origin()
        .ascii_serialization();
    if !is_confirmed_origin(&load(app).await?, &origin) {
        return Err(format!("이 앱에서 접속한 적 없는 서버라 링크를 열지 않았습니다: {origin}"));
    }
    Ok((normalized, origin))
}

/// The target of a `<scheme>://open?url=…` link.
///
/// A link in another app can only reach the shell through this scheme: real universal links would
/// need an Apple team ID and an MSIX package, and this build has neither.
pub fn deep_link_target(link: &str) -> Option<String> {
    Url::parse(link)
        .ok()?
        .query_pairs()
        .find(|(key, _)| key == "url")
        .map(|(_, value)| value.into_owned())
}

/// Show `target` in the shell, in answer to an `open` deep link.
///
/// Only confirmed servers are followed. That is what the user has connected to themselves, and an
/// origin taken from a link is chosen by whoever wrote the link — honouring one would hand it the
/// bridge that `connect` grants.
pub async fn open_deep_link(app: &tauri::AppHandle, target: &str) -> Result<(), String> {
    let (normalized, origin) = link_target(app, target).await?;

    // A tab already on that server is where the link belongs: following one should move the page
    // the user is looking at, not pile up a tab per link. Several can be on the same server, so
    // the one in front wins — it is the one they were last reading.
    let mut on_server: Vec<tauri::WebviewWindow> = shell_windows(app)
        .into_iter()
        .filter(|w| is_server_window(w.label()))
        .filter(|w| window_origin(w).as_deref() == Some(origin.as_str()))
        .collect();
    on_server.sort_by_key(|w| {
        (
            !is_last_focused(w.label()),
            // "main" first, then server-1, server-2 …, so the choice is stable across links.
            w.label() != MAIN_LABEL,
            w.label().to_string(),
        )
    });
    let window = on_server
        .into_iter()
        .next()
        // Otherwise the picker, which has nothing worth keeping.
        .or_else(|| {
            app.get_webview_window(MAIN_LABEL)
                .filter(|w| link_may_replace(loaded_url(w).as_ref()))
        });

    let window = match window {
        Some(window) => {
            connect(app, &window, &normalized).await?;
            window
        }
        None => {
            // Nothing on that server yet. Join the front window's tabs rather than opening a
            // window of its own, so the link lands beside what is already open.
            let group = front_server_window(app).and_then(|w| tab_group_of(&w));
            let label = open_window(app, Some(normalized), group.is_some(), group).await?;
            app.get_webview_window(&label)
                .ok_or_else(|| format!("창을 찾을 수 없습니다: {label}"))?
        }
    };
    // Started by the link, the app is behind whatever the user clicked in, and its first window
    // begins hidden until a page is ready.
    let _ = window.show();
    let _ = window.unminimize();
    let _ = window.set_focus();
    Ok(())
}

/// Show `target` without moving a page the user is working in, in answer to a link someone else's
/// page may have made: a server window already on that address's origin and path, or the picker,
/// takes it; otherwise it opens in a new tab beside the front window. Only confirmed servers, as
/// for [`open_deep_link`]. Answers the label of the window it is shown in.
pub async fn open_link_beside(app: &tauri::AppHandle, target: &str) -> Result<String, String> {
    let (normalized, origin) = link_target(app, target).await?;
    let path = Url::parse(&normalized).map(|u| u.path().to_string()).unwrap_or_default();
    let reusable = shell_windows(app)
        .into_iter()
        .filter(|w| is_server_window(w.label()))
        .find(|w| loaded_url(w).is_some_and(|u| u.origin().ascii_serialization() == origin && u.path() == path))
        .or_else(|| app.get_webview_window(MAIN_LABEL).filter(|w| link_may_replace(loaded_url(w).as_ref())));
    let window = match reusable {
        Some(window) => {
            connect(app, &window, &normalized).await?;
            window
        }
        None => {
            let group = front_server_window(app).and_then(|w| tab_group_of(&w));
            let label = open_window(app, Some(normalized), group.is_some(), group).await?;
            app.get_webview_window(&label)
                .ok_or_else(|| format!("창을 찾을 수 없습니다: {label}"))?
        }
    };
    let _ = window.show();
    let _ = window.unminimize();
    let _ = window.set_focus();
    Ok(window.label().to_string())
}

/// The server a window is showing, or None while it is on the picker.
pub fn window_origin(window: &tauri::WebviewWindow) -> Option<String> {
    loaded_url(window)
        .filter(|url| !is_picker_url(url))
        .map(|url| url.origin().ascii_serialization())
}

/// Open another shell window, optionally connected to `url` straight away. `tabbed` decides whether
/// macOS makes it a tab of the existing window or a window of its own. Sessions are per-window
/// because the webview keeps its own storage per window, so two windows can hold two logins.
pub async fn open_window(
    app: &tauri::AppHandle,
    url: Option<String>,
    tabbed: bool,
    group: Option<String>,
) -> Result<String, String> {
    open_window_with_token(app, url, tabbed, None, group).await
}

/// The same, starting out signed in. Tab duplication passes a token: the label is claimed and the
/// login attached to it before the window exists, so the page cannot boot and ask for it first.
pub async fn open_window_with_token(
    app: &tauri::AppHandle,
    url: Option<String>,
    tabbed: bool,
    token: Option<TokenRecord>,
    group: Option<String>,
) -> Result<String, String> {
    // The first window since the session was frozen: what was saved comes back before anything can
    // overwrite it. Asked for with no address, the main window that brings up is the answer.
    if needs_restore(app) {
        super::ensure_session_restored(app).await;
        if url.is_none() {
            return Ok(MAIN_LABEL.to_string());
        }
    }
    // Before there is a window to leave stranded on the picker. With no address it may open even if
    // the filter failed: the picker is what says so.
    match &url {
        Some(url) => {
            connectable(url).await?;
        }
        None => {
            let _ = content_filter::ready().await;
        }
    }
    let label = next_label(app, EXTRA_WINDOW_PREFIX)?;
    if let Some(record) = token {
        window_login::set_window_token(&label, record);
    }
    let window = build_shell_window(
        app,
        &label,
        tauri::WebviewUrl::App(PICKER_PAGE.into()),
        DEFAULT_TITLE,
        tabbed,
        group.as_deref(),
    )?;

    if let Some(url) = url {
        connect(app, &window, &url).await?;
    }
    Ok(label)
}

/// Open another window showing what `window` is showing — a tab of the same group, or one of its
/// own. The duplicate continues the session it was made from: the copy is of what is on screen, and
/// being dropped at the login page is not that.
///
/// A window a link has taken off its server is duplicated as what it now is, an external page:
/// going through `connect` would add that page's origin to the address book, confirmed, and grant it
/// IPC.
pub fn duplicate(app: &tauri::AppHandle, window: &tauri::WebviewWindow, tabbed: bool) {
    let label = window.label().to_string();
    let Some(url) = loaded_url(window) else {
        return;
    };
    // Nothing to copy: the picker is where a window goes when it is not showing a server.
    if is_picker_url(&url) {
        return;
    }
    // The duplicate belongs beside the tab it came from, so it joins that window's group rather
    // than the shell's shared one.
    let group = if tabbed { tab_group_of(window) } else { None };
    let token = window_login::window_token_record(&label);
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let origin = url.origin().ascii_serialization();
        let known = load(&app)
            .await
            .map(|servers| is_confirmed_origin(&servers, &origin))
            .unwrap_or(false);
        let result = if is_external_window(&label) || !known {
            open_external_window(&app, url.as_str(), tabbed, group).map(|_| ())
        } else {
            open_window_with_token(&app, Some(url.to_string()), tabbed, token, group)
                .await
                .map(|_| ())
        };
        if let Err(e) = result {
            eprintln!("[shell] 탭 복제 실패: {e}");
        }
    });
}

/// Open a link from the web app inside the shell rather than handing it to the system browser.
/// Only http(s) is accepted — any other scheme belongs to the OS, not to a webview. A host the filter
/// would block goes to the system browser instead, where it is an ordinary page, and there is no
/// window label to return.
pub fn open_external_window(
    app: &tauri::AppHandle,
    url: &str,
    tabbed: bool,
    group: Option<String>,
) -> Result<String, String> {
    let parsed = Url::parse(url).map_err(|e| format!("주소를 해석할 수 없습니다: {e}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("http 또는 https 링크만 앱 안에서 열 수 있습니다".to_string());
    }
    if content_filter::blocks_host(&parsed) {
        app.opener()
            .open_url(parsed.as_str(), None::<&str>)
            .map_err(|e| format!("링크를 열 수 없습니다: {e}"))?;
        return Ok(String::new());
    }
    content_filter::check()?;
    let label = next_label(app, EXTERNAL_WINDOW_PREFIX)?;
    // The page is loaded straight into the new window: unlike a server window there is no picker
    // to show first, and no `connect` — an external site gets no IPC and is not saved as a session.
    build_shell_window(
        app,
        &label,
        tauri::WebviewUrl::External(parsed.clone()),
        parsed.host_str().unwrap_or(DEFAULT_TITLE),
        tabbed,
        group.as_deref(),
    )?;
    Ok(label)
}

/// The first free label with this prefix. Labels must be unique for the lifetime of the app, so
/// one is reused only once its window is gone.
fn next_label(app: &tauri::AppHandle, prefix: &str) -> Result<String, String> {
    (1..)
        .map(|n| format!("{prefix}{n}"))
        .find(|candidate| app.get_webview_window(candidate).is_none())
        .ok_or_else(|| "창 라벨을 만들 수 없습니다".to_string())
}

/// Shared geometry, tabbing and filter setup for every window the shell opens.
///
/// All of it on the main thread on macOS: a `WKWebViewConfiguration` may be created nowhere else and
/// is not `Send`, so handing the builder over is the way to keep one builder for every caller.
pub fn build_shell_window(
    app: &tauri::AppHandle,
    label: &str,
    url: tauri::WebviewUrl,
    title: &str,
    tabbed: bool,
    group: Option<&str>,
) -> Result<tauri::WebviewWindow, String> {
    #[cfg(target_os = "macos")]
    if !on_ui_thread() {
        let (tx, rx) = std::sync::mpsc::channel();
        let (handle, label, title, group) = (
            app.clone(),
            label.to_string(),
            title.to_string(),
            group.map(str::to_string),
        );
        app.run_on_main_thread(move || {
            let built = build_shell_window_here(&handle, &label, url, &title, tabbed, group.as_deref());
            let _ = tx.send(built);
        })
        .map_err(|e| format!("창을 열 수 없습니다: {e}"))?;
        return rx.recv().map_err(|e| format!("창을 열 수 없습니다: {e}"))?;
    }
    build_shell_window_here(app, label, url, title, tabbed, group)
}

fn build_shell_window_here(
    app: &tauri::AppHandle,
    label: &str,
    url: tauri::WebviewUrl,
    title: &str,
    tabbed: bool,
    group: Option<&str>,
) -> Result<tauri::WebviewWindow, String> {
    #[cfg(target_os = "macos")]
    let configuration = {
        let mtm = objc2::MainThreadMarker::new().ok_or("메인 스레드가 아닙니다")?;
        let configuration = content_filter::window_configuration(mtm)?;
        // Failed closed: with no list, a window may only ever show the local picker.
        if configuration.is_none() && !matches!(url, tauri::WebviewUrl::App(_)) {
            return Err(content_filter::failure().unwrap_or_default());
        }
        configuration
    };
    if tabbed {
        if let Ok(mut set) = tabbed_windows().lock() {
            set.insert(label.to_string());
        }
    }
    // Before the window, so it is not created behind an app that cannot be switched to.
    super::window_opening(app);

    // A page handed to the builder starts loading before the filter can go on, and a redirect from it
    // gets past: a 302 to an `xn--` host aborted the app on WebView2 157. So a window starts blank and
    // goes to its page once the filter is on. The picker is the app's own and needs none of this.
    #[cfg(windows)]
    let (url, first_page) = match url {
        tauri::WebviewUrl::External(page) => {
            let blank = Url::parse("about:blank").map_err(|e| e.to_string())?;
            (tauri::WebviewUrl::External(blank), Some(page))
        }
        other => (other, None),
    };

    let mut builder = tauri::WebviewWindowBuilder::new(app, label, url)
        .title(title)
        .inner_size(1280.0, 800.0)
        .min_inner_size(640.0, 480.0)
        // The first window stays hidden so a restored session can navigate it before anything is
        // drawn — otherwise the picker flashes up and is replaced a moment later. `on_page_load`
        // reveals it.
        .visible(label != MAIN_LABEL)
        // The webview's native drag-drop handler swallows drag events before the page sees them,
        // which kills every HTML5 drag in the app (sidebar menu order, project order, doc tree).
        // Nothing here listens for native file drops, so turning it off costs nothing.
        .disable_drag_drop_handler()
        .resizable(true);

    // Window tabbing is a macOS feature; elsewhere `tabbed` has no effect and every window stands
    // alone. Sharing an identifier is what makes macOS open this as a tab of the existing window,
    // and a unique one keeps it separate — the difference between "new tab" and "new window" once
    // the system preference has tabbing on.
    #[cfg(target_os = "macos")]
    {
        // Before the first load, or the list does not cover it.
        if let Some(configuration) = configuration {
            builder = builder.with_webview_configuration(configuration);
        }
        let identifier = if label == MAIN_LABEL {
            // What a restore's tabs fall back to joining.
            TABBING_IDENTIFIER.to_string()
        } else if tabbed {
            // The group the caller named — the window the tab was asked for, normally. Falling back
            // to the shared one covers a restore, which rebuilds a single group from scratch.
            group.unwrap_or(TABBING_IDENTIFIER).to_string()
        } else {
            format!("{TABBING_IDENTIFIER}-{label}")
        };
        builder = builder.tabbing_identifier(&identifier);
    }
    // macOS has one menu bar for the app (`menu::install`). Elsewhere a menu belongs to a window; the
    // other windows get the app-wide one `menu::install` sets, and the shell's are given theirs here.
    #[cfg(not(target_os = "macos"))]
    {
        let _ = group;
        match super::menu::build_menu(app) {
            Ok(menu) => builder = builder.menu(menu),
            Err(e) => eprintln!("[shell] 메뉴를 만들 수 없습니다: {e}"),
        }
    }

    let window = builder
        .build()
        .map_err(|e| format!("창을 열 수 없습니다: {e}"))?;
    #[cfg(target_os = "macos")]
    {
        // Added to the window class, so a second call is a no-op. The class methods first: the
        // titlebar buttons target them.
        install_tab_actions(&window);
        install_titlebar_buttons(&window);
        if tabbed {
            let _ = join_tab_group_here(app, &window);
        }
    }
    // Not fatal: without it `window.close()` leaves an empty frame, which the user can still close.
    #[cfg(windows)]
    if let Err(e) = close_with_page(&window) {
        eprintln!("[shell] {e}");
    }
    #[cfg(windows)]
    if let Err(e) = content_filter::attach(&window).and_then(|()| match first_page {
        Some(page) => window.navigate(page).map_err(|e| format!("웹뷰 이동 실패: {e}")),
        None => Ok(()),
    }) {
        let _ = window.destroy();
        return Err(e);
    }
    // Zoom is a property of the webview, and a fresh one starts at 100% however the rest of the
    // app is set.
    super::zoom::apply(&window);
    Ok(window)
}

/// A page calling `window.close()` closes its whole window.
///
/// wry answers WebView2's WindowCloseRequested by destroying the webview's own child HWND only, which
/// left an empty frame behind. Each shell window holds exactly one page — a server, or an external
/// page such as a sign-in popup that closes itself when done — so the page asking to go is the window
/// asking to go. Through `close` rather than `destroy`, so the close handler's session save runs as it
/// does for any other close. macOS needs nothing: WKWebView ignores the call there (wry implements no
/// `webViewDidClose:`), so no frame is left empty.
#[cfg(windows)]
fn close_with_page(window: &tauri::WebviewWindow) -> Result<(), String> {
    use webview2_com::WindowCloseRequestedEventHandler;

    let (tx, rx) = std::sync::mpsc::channel();
    let target = window.clone();
    window
        .with_webview(move |webview| {
            let handler = WindowCloseRequestedEventHandler::create(Box::new(move |_, _| {
                // Handed to a worker: this runs inside WebView2's callback on the main thread, and a
                // close from a worker is queued to the event loop instead of re-entering it here.
                let target = target.clone();
                tauri::async_runtime::spawn(async move {
                    let _ = target.close();
                });
                Ok(())
            }));
            let mut token = 0;
            // SAFETY: on the main thread, where `with_webview` runs this.
            let attached = unsafe {
                webview
                    .controller()
                    .CoreWebView2()
                    .and_then(|core| core.add_WindowCloseRequested(&handler, &mut token))
            };
            let _ = tx.send(attached.map_err(|e| e.to_string()));
        })
        .map_err(|e| format!("창 닫기 처리를 붙이지 못했습니다: {e}"))?;
    rx.recv()
        .map_err(|e| format!("창 닫기 처리를 붙이지 못했습니다: {e}"))?
        .map_err(|e| format!("창 닫기 처리를 붙이지 못했습니다: {e}"))
}

async fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    // A per-write temp name. With a fixed one, two saves that overlap — restoring a session
    // connects several servers in a row, and each records an address — race: the first rename
    // takes the shared temp file away and the second fails with "No such file or directory".
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let unique = SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("json.{}.{unique}.tmp", std::process::id()));
    tokio::fs::write(&tmp, bytes)
        .await
        .map_err(|e| format!("write {tmp:?}: {e}"))?;
    tokio::fs::rename(&tmp, path)
        .await
        .map_err(|e| format!("rename {tmp:?} -> {path:?}: {e}"))?;
    // Owner-only: page addresses are nobody else's business.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = tokio::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).await;
    }
    Ok(())
}


/// The running app. AppKit calls the tab bar's "+" through a plain Objective-C method, which
/// carries no context of its own, so the handle is kept here for it to find.
static APP_HANDLE: OnceLock<tauri::AppHandle> = OnceLock::new();

pub fn remember_app_handle(app: tauri::AppHandle) {
    let _ = APP_HANDLE.set(app);
}

/// Teach the window class the actions the tab bar needs.
///
/// `newWindowForTab:` is what puts the "+" button there at all — AppKit offers that affordance only
/// to windows that respond to the selector, and tao's window class does not implement it. The other
/// two back the tab context menu: a menu item acts on its target, so making the tab's own window
/// the target is what lets the menu duplicate the tab that was clicked rather than the one in
/// front. All three are added to the class, so one call covers every window.
#[cfg(target_os = "macos")]
pub fn install_tab_actions(window: &tauri::WebviewWindow) {
    use objc2::runtime::{AnyClass, AnyObject, Imp, Sel};

    extern "C-unwind" fn new_window_for_tab(
        this: *mut AnyObject,
        _cmd: Sel,
        _sender: *mut AnyObject,
    ) {
        let Some(app) = APP_HANDLE.get().cloned() else {
            return;
        };
        // The same thing Cmd+T does: a tab of this window's group, since the button is on its bar.
        let group = ns_window_tab_group(this);
        tauri::async_runtime::spawn(async move {
            if let Err(e) = open_window(&app, None, true, group).await {
                eprintln!("[shell] 새 탭 열기 실패: {e}");
            }
        });
    }

    extern "C-unwind" fn duplicate_tab(this: *mut AnyObject, _cmd: Sel, _sender: *mut AnyObject) {
        duplicate_ns_window(this, true);
    }

    extern "C-unwind" fn duplicate_tab_in_window(
        this: *mut AnyObject,
        _cmd: Sel,
        _sender: *mut AnyObject,
    ) {
        duplicate_ns_window(this, false);
    }

    extern "C-unwind" fn go_back(this: *mut AnyObject, _cmd: Sel, _sender: *mut AnyObject) {
        let Some(app) = APP_HANDLE.get().cloned() else {
            return;
        };
        let Some(window) = window_for_ns_window(&app, this) else {
            return;
        };
        // The page's own history, the same thing the trackpad swipe walks — the web app is a single
        // page whose routing lives there, so the webview's own back would leave it behind.
        if let Err(e) = window.eval("history.back()") {
            eprintln!("[shell] 뒤로 가기 실패: {e}");
        }
    }

    extern "C-unwind" fn reload(this: *mut AnyObject, _cmd: Sel, _sender: *mut AnyObject) {
        let Some(app) = APP_HANDLE.get().cloned() else {
            return;
        };
        let Some(window) = window_for_ns_window(&app, this) else {
            return;
        };
        if let Err(e) = window.reload() {
            eprintln!("[shell] 새로고침 실패: {e}");
        }
    }

    let Ok(ns_window) = window.ns_window() else {
        eprintln!("[shell] 탭 동작을 붙일 수 없습니다: 창 핸들 없음");
        return;
    };
    unsafe {
        // `-class`, not `object_getClass`: window state is observed, so the runtime has swizzled in
        // a KVO subclass (`NSKVONotifying_TaoWindow`). A method added there is not picked up —
        // `respondsToSelector:` kept answering false — while `-class` sees past it to `TaoWindow`,
        // which the KVO subclass inherits from.
        let class: *const AnyClass = objc2::msg_send![ns_window as *mut AnyObject, class];
        if class.is_null() {
            return;
        }
        // A second call is a no-op: the runtime refuses to replace a method that already exists.
        // Signature `v@:@` — returns void, takes the usual self/_cmd plus the sender.
        for (selector, function) in [
            (
                objc2::sel!(newWindowForTab:),
                new_window_for_tab as extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject),
            ),
            (objc2::sel!(shellDuplicateTab:), duplicate_tab),
            (objc2::sel!(shellDuplicateTabInWindow:), duplicate_tab_in_window),
            (objc2::sel!(shellGoBack:), go_back),
            (objc2::sel!(shellReload:), reload),
        ] {
            let imp: Imp = std::mem::transmute(function);
            objc2::ffi::class_addMethod(class.cast_mut(), selector, imp, c"v@:@".as_ptr());
        }
    }
}

/// The shell window wrapping an `NSWindow`, or None for a window the shell does not own.
#[cfg(target_os = "macos")]
fn window_for_ns_window(
    app: &tauri::AppHandle,
    ns_window: *mut objc2::runtime::AnyObject,
) -> Option<tauri::WebviewWindow> {
    shell_windows(app).into_iter().find(|w| {
        w.ns_window()
            .map(|handle| handle as *mut objc2::runtime::AnyObject == ns_window)
            .unwrap_or(false)
    })
}

/// Duplicate whichever shell window an `NSWindow` belongs to. The bridge from an AppKit action,
/// which knows only its target, back to the shell.
#[cfg(target_os = "macos")]
fn duplicate_ns_window(ns_window: *mut objc2::runtime::AnyObject, tabbed: bool) {
    let Some(app) = APP_HANDLE.get().cloned() else {
        return;
    };
    let Some(window) = window_for_ns_window(&app, ns_window) else {
        return;
    };
    duplicate(&app, &window, tabbed);
}

/// Labels for the tab context menu. Built by the menu builder so that every string the user reads
/// is translated in the one place.
#[cfg(target_os = "macos")]
pub struct TabMenuLabels {
    pub new_tab: &'static str,
    pub duplicate: &'static str,
    pub duplicate_in_window: &'static str,
    pub close: &'static str,
}

/// Put our own menu up when a tab in the tab bar is right-clicked.
///
/// AppKit's tab bar is private and offers no hook for adding an item to the menu it would show, so
/// the click is taken before it gets there. The view under the pointer says which tab was hit and
/// every item is targeted at that tab's own window, so the menu acts on the tab that was clicked
/// rather than on whichever one happens to be in front. Anything the tab strip does not explain —
/// the "+" button, a right-click elsewhere in the titlebar — is passed through untouched.
#[cfg(target_os = "macos")]
pub fn install_tab_context_menu(app: tauri::AppHandle, labels: TabMenuLabels) {
    use block2::RcBlock;
    use objc2::runtime::AnyObject;
    use objc2_foundation::NSPoint;

    /// NSEventMaskRightMouseDown — 1 << NSEventTypeRightMouseDown.
    const RIGHT_MOUSE_DOWN_MASK: u64 = 1 << 3;

    let handler = RcBlock::new(move |event: *mut AnyObject| -> *mut AnyObject {
        unsafe {
            let ns_window: *mut AnyObject = objc2::msg_send![event, window];
            if ns_window.is_null() || window_for_ns_window(&app, ns_window).is_none() {
                return event;
            }
            // One tab means no tab bar, so there is nothing to have clicked.
            let group: *mut AnyObject = objc2::msg_send![ns_window, tabGroup];
            if group.is_null() {
                return event;
            }
            let windows: *mut AnyObject = objc2::msg_send![group, windows];
            let tab_count: usize = objc2::msg_send![windows, count];
            if tab_count < 2 {
                return event;
            }

            let content: *mut AnyObject = objc2::msg_send![ns_window, contentView];
            if content.is_null() {
                return event;
            }
            // The window's root view. Its coordinate space is the window's, which is the space
            // both `locationInWindow` and `hitTest:` are expressed in.
            let root: *mut AnyObject = objc2::msg_send![content, superview];
            if root.is_null() {
                return event;
            }
            let point: NSPoint = objc2::msg_send![event, locationInWindow];
            let hit: *mut AnyObject = objc2::msg_send![root, hitTest: point];
            let Some(bar) = tab_bar_at(hit) else {
                return event;
            };
            let Some(index) = tab_at(bar, point, tab_count) else {
                return event;
            };
            let target: *mut AnyObject = objc2::msg_send![windows, objectAtIndex: index];
            if target.is_null() {
                return event;
            }

            // AppKit's own menu for this click, with our items added to it. Asking the tab bar for
            // it keeps 탭 닫기 · 다른 탭 닫기 · 새로운 윈도우로 탭 이동 · 모든 탭 보기 exactly as
            // they were — there is no hook for adding to that menu, but there is one for getting it.
            let menu: *mut AnyObject = objc2::msg_send![bar, menuForEvent: event];
            let item_count: usize = if menu.is_null() {
                0
            } else {
                objc2::msg_send![menu, numberOfItems]
            };
            let (menu, owned) = if item_count > 0 {
                add_duplicate_items(menu, &labels, target);
                (menu, false)
            } else {
                // Nothing to build on — a menu of our own is better than no menu at all.
                (build_tab_menu(&labels, target), true)
            };
            let _: () = objc2::msg_send![
                objc2::class!(NSMenu),
                popUpContextMenu: menu,
                withEvent: event,
                forView: hit
            ];
            if owned {
                let _: () = objc2::msg_send![menu, release];
            }
            std::ptr::null_mut()
        }
    });

    unsafe {
        let _: *mut AnyObject = objc2::msg_send![
            objc2::class!(NSEvent),
            addLocalMonitorForEventsMatchingMask: RIGHT_MOUSE_DOWN_MASK,
            handler: &*handler
        ];
    }
}

/// The tab bar a right-click landed on, or None when it landed elsewhere. The view hit is the tab
/// bar itself: as of macOS 26 the tabs are drawn rather than built out of subviews, so there is no
/// per-tab view to find.
#[cfg(target_os = "macos")]
unsafe fn tab_bar_at(hit: *mut objc2::runtime::AnyObject) -> Option<*mut objc2::runtime::AnyObject> {
    let mut view = hit;
    for _ in 0..8 {
        if view.is_null() {
            return None;
        }
        // Matched on the name because the class is private; a miss leaves the click alone.
        if class_name(view).contains("TabBar") {
            return Some(view);
        }
        view = objc2::msg_send![view, superview];
    }
    None
}

/// Which tab was clicked, as an index into `NSWindowTabGroup.windows`.
///
/// The tabs divide the track evenly, so the x of the click is enough. Everything outside the track
/// — the "+" button beyond its right edge, the inset on either side — is not a tab, and returning
/// None there leaves the click to AppKit rather than acting on a guess.
#[cfg(target_os = "macos")]
unsafe fn tab_at(
    bar: *mut objc2::runtime::AnyObject,
    point: objc2_foundation::NSPoint,
    tab_count: usize,
) -> Option<usize> {
    use objc2::runtime::AnyObject;
    use objc2_foundation::{NSPoint, NSRect};

    if tab_count == 0 {
        return None;
    }
    let track = {
        let subviews: *mut AnyObject = objc2::msg_send![bar, subviews];
        let count: usize = objc2::msg_send![subviews, count];
        let mut found: Option<NSRect> = None;
        for i in 0..count {
            let sub: *mut AnyObject = objc2::msg_send![subviews, objectAtIndex: i];
            if class_name(sub).contains("TrackView") {
                found = Some(objc2::msg_send![sub, frame]);
                break;
            }
        }
        // Without a track view the whole bar is the strip, which is what older layouts looked like.
        match found {
            Some(frame) => frame,
            None => objc2::msg_send![bar, bounds],
        }
    };
    if track.size.width <= 0.0 {
        return None;
    }

    let local: NSPoint =
        objc2::msg_send![bar, convertPoint: point, fromView: std::ptr::null_mut::<AnyObject>()];
    let offset = local.x - track.origin.x;
    if offset < 0.0 || offset >= track.size.width {
        return None;
    }
    let index = (offset / (track.size.width / tab_count as f64)) as usize;
    Some(index.min(tab_count - 1))
}

/// Add the duplicate commands to a menu AppKit built, aimed at the clicked tab's window.
///
/// Ours are stripped off the end first: the menu may well be the same object as last time, and its
/// targets would then still point at whichever tab was clicked before.
#[cfg(target_os = "macos")]
unsafe fn add_duplicate_items(
    menu: *mut objc2::runtime::AnyObject,
    labels: &TabMenuLabels,
    target: *mut objc2::runtime::AnyObject,
) {
    use objc2::runtime::{AnyObject, Bool};

    loop {
        let count: isize = objc2::msg_send![menu, numberOfItems];
        if count == 0 {
            break;
        }
        let last: *mut AnyObject = objc2::msg_send![menu, itemAtIndex: count - 1];
        let tag: isize = objc2::msg_send![last, tag];
        let separator: Bool = objc2::msg_send![last, isSeparatorItem];
        // The separator goes too — we are the only thing that puts one at the very end.
        if tag != OUR_MENU_ITEM_TAG && !separator.as_bool() {
            break;
        }
        let _: () = objc2::msg_send![menu, removeItemAtIndex: count - 1];
    }

    let separator: *mut AnyObject = objc2::msg_send![objc2::class!(NSMenuItem), separatorItem];
    let _: () = objc2::msg_send![menu, addItem: separator];
    for (title, action, symbol) in duplicate_commands(labels) {
        let item = build_menu_item(title, action, symbol, target);
        let _: () = objc2::msg_send![item, setTag: OUR_MENU_ITEM_TAG];
        let _: () = objc2::msg_send![menu, addItem: item];
        // The menu holds it now; this drops the reference `alloc` handed over.
        let _: () = objc2::msg_send![item, release];
    }
}

/// One menu item, aimed at `target` and carrying `symbol` if the system has it. Returned with a
/// reference the caller owns.
#[cfg(target_os = "macos")]
unsafe fn build_menu_item(
    title: &str,
    action: objc2::runtime::Sel,
    symbol: &str,
    target: *mut objc2::runtime::AnyObject,
) -> *mut objc2::runtime::AnyObject {
    use objc2::runtime::AnyObject;
    use objc2_foundation::NSString;

    let title = NSString::from_str(title);
    let empty = NSString::from_str("");
    let item: *mut AnyObject = objc2::msg_send![objc2::class!(NSMenuItem), alloc];
    let item: *mut AnyObject = objc2::msg_send![
        item,
        initWithTitle: &*title,
        action: action,
        keyEquivalent: &*empty
    ];
    let _: () = objc2::msg_send![item, setTarget: target];
    let image = symbol_image(symbol);
    if !image.is_null() {
        let _: () = objc2::msg_send![item, setImage: image];
    }
    item
}

/// Give the shell's own menu items the icons macOS puts on the standard ones.
///
/// From macOS 26 AppKit draws a symbol beside the items it owns — 윈도우 닫기 among them — and an
/// item with no image sits at a different indent, so a menu holding both does not line up. Tauri's
/// menu builder cannot set one, so they go on afterwards, matched by the titles the shell gave
/// them. An unknown title or a system too old for symbols simply leaves the item as it was.
#[cfg(target_os = "macos")]
pub fn apply_menu_symbols(symbols: &[(&str, &str)]) {
    let owned: Vec<(String, String)> = symbols
        .iter()
        .map(|(title, symbol)| (title.to_string(), symbol.to_string()))
        .collect();
    let _ = MENU_SYMBOLS.set(owned);
    refresh_menu_symbols();
}

/// The table, kept so that items AppKit adds after startup — 탭 막대 가리기 appears only once the
/// windows are tabbable — are caught the next time a menu opens.
#[cfg(target_os = "macos")]
static MENU_SYMBOLS: OnceLock<Vec<(String, String)>> = OnceLock::new();

/// Apply the remembered table again. Cheap enough for every menu opening: a few dozen items, each
/// either already carrying its image or getting it now.
#[cfg(target_os = "macos")]
pub fn refresh_menu_symbols() {
    use objc2::runtime::AnyObject;

    let Some(symbols) = MENU_SYMBOLS.get() else {
        return;
    };
    let symbols: Vec<(&str, &str)> = symbols
        .iter()
        .map(|(title, symbol)| (title.as_str(), symbol.as_str()))
        .collect();
    unsafe {
        let nsapp: *mut AnyObject =
            objc2::msg_send![objc2::class!(NSApplication), sharedApplication];
        let menu: *mut AnyObject = objc2::msg_send![nsapp, mainMenu];
        if menu.is_null() {
            return;
        }
        apply_menu_symbols_to(menu, &symbols, 0);
    }
}

#[cfg(target_os = "macos")]
unsafe fn apply_menu_symbols_to(
    menu: *mut objc2::runtime::AnyObject,
    symbols: &[(&str, &str)],
    depth: usize,
) {
    use objc2::runtime::AnyObject;

    // The menu bar, its submenus and the one submenu nested inside them (탭 선택).
    if depth > 3 {
        return;
    }
    let count: isize = objc2::msg_send![menu, numberOfItems];
    for index in 0..count {
        let item: *mut AnyObject = objc2::msg_send![menu, itemAtIndex: index];
        if item.is_null() {
            continue;
        }
        let title: *mut AnyObject = objc2::msg_send![item, title];
        let symbol = ns_string_to_owned(title).and_then(|title| {
            symbols
                .iter()
                .find(|(name, _)| *name == title)
                .map(|(_, symbol)| *symbol)
        });
        if let Some(symbol) = symbol {
            let image = symbol_image(symbol);
            if !image.is_null() {
                let _: () = objc2::msg_send![item, setImage: image];
            }
        }
        // Below the menu bar itself, an item left without any image sits at a different indent from
        // the ones beside it — AppKit's own 탭 막대 가리기 among them. An empty image of the right
        // size buys the indent without drawing anything.
        if depth > 0 {
            pad_menu_item(item);
        }
        let submenu: *mut AnyObject = objc2::msg_send![item, submenu];
        if !submenu.is_null() {
            apply_menu_symbols_to(submenu, symbols, depth + 1);
        }
    }
}

/// Give an item that has no icon the space one would take, so it lines up with the items that do.
/// Separators and items that already carry an image are left alone.
#[cfg(target_os = "macos")]
unsafe fn pad_menu_item(item: *mut objc2::runtime::AnyObject) {
    use objc2::runtime::{AnyObject, Bool};
    use objc2_foundation::NSSize;

    let separator: Bool = objc2::msg_send![item, isSeparatorItem];
    if separator.as_bool() {
        return;
    }
    let existing: *mut AnyObject = objc2::msg_send![item, image];
    if !existing.is_null() {
        return;
    }
    // AppKit's menu search field is an item drawing its own view. It has no icon column to line up
    // with and no business being given an image.
    let view: *mut AnyObject = objc2::msg_send![item, view];
    if !view.is_null() {
        return;
    }
    // The size AppKit draws a menu symbol at; an image with nothing in it reserves exactly that.
    let image: *mut AnyObject = objc2::msg_send![objc2::class!(NSImage), alloc];
    let image: *mut AnyObject = objc2::msg_send![image, initWithSize: NSSize::new(16.0, 16.0)];
    if image.is_null() {
        return;
    }
    let _: () = objc2::msg_send![item, setImage: image];
    // The item holds it now; this drops the reference `alloc` handed over.
    let _: () = objc2::msg_send![image, release];
}

/// An `NSString` as a Rust string, or None when there is nothing to read.
#[cfg(target_os = "macos")]
unsafe fn ns_string_to_owned(string: *mut objc2::runtime::AnyObject) -> Option<String> {
    if string.is_null() {
        return None;
    }
    let utf8: *const std::ffi::c_char = objc2::msg_send![string, UTF8String];
    if utf8.is_null() {
        return None;
    }
    Some(
        std::ffi::CStr::from_ptr(utf8)
            .to_string_lossy()
            .into_owned(),
    )
}

/// An SF Symbol for a menu item, or null when the system has none to give.
///
/// The icon is not decoration: AppKit's own items carry one, and an item without an image sits at a
/// different indent, so ours would not line up with the menu they are added to.
/// `imageWithSystemSymbolName:` arrived in macOS 11, and the app still declares 10.15 — an older
/// system simply gets the plain item back.
#[cfg(target_os = "macos")]
unsafe fn symbol_image(name: &str) -> *mut objc2::runtime::AnyObject {
    use objc2::runtime::{AnyObject, Bool};
    use objc2_foundation::NSString;

    let class = objc2::class!(NSImage);
    let selector = objc2::sel!(imageWithSystemSymbolName:accessibilityDescription:);
    let responds: Bool = objc2::msg_send![class, respondsToSelector: selector];
    if !responds.as_bool() {
        return std::ptr::null_mut();
    }
    let name = NSString::from_str(name);
    let nil = std::ptr::null_mut::<AnyObject>();
    objc2::msg_send![class, imageWithSystemSymbolName: &*name, accessibilityDescription: nil]
}

/// The commands the shell adds to the tab menu: title, action, and the symbol that keeps them
/// aligned with AppKit's own items.
#[cfg(target_os = "macos")]
fn duplicate_commands(labels: &TabMenuLabels) -> [(&'static str, objc2::runtime::Sel, &'static str); 2] {
    [
        (
            labels.duplicate,
            objc2::sel!(shellDuplicateTab:),
            "plus.square.on.square",
        ),
        (
            labels.duplicate_in_window,
            objc2::sel!(shellDuplicateTabInWindow:),
            "macwindow.badge.plus",
        ),
    ]
}

/// Marks the items the shell added, so a menu reused for the next click can be cleaned of them.
#[cfg(target_os = "macos")]
const OUR_MENU_ITEM_TAG: isize = 0x5344_5450;

/// The menu itself, every item aimed at the clicked tab's window. Returned with a reference the
/// caller owns.
#[cfg(target_os = "macos")]
unsafe fn build_tab_menu(
    labels: &TabMenuLabels,
    target: *mut objc2::runtime::AnyObject,
) -> *mut objc2::runtime::AnyObject {
    use objc2::runtime::{AnyObject, Sel};
    use objc2_foundation::NSString;

    let empty = NSString::from_str("");
    let menu: *mut AnyObject = objc2::msg_send![objc2::class!(NSMenu), alloc];
    let menu: *mut AnyObject = objc2::msg_send![menu, initWithTitle: &*empty];

    // `performClose:` is AppKit's own and closes the tab rather than the group; `newWindowForTab:`
    // and the two duplicates are the methods `install_tab_actions` put on the window class.
    let [duplicate, duplicate_in_window] = duplicate_commands(labels);
    let items: [(&str, Sel, &str, bool); 4] = [
        (
            labels.new_tab,
            objc2::sel!(newWindowForTab:),
            "plus",
            false,
        ),
        (duplicate.0, duplicate.1, duplicate.2, false),
        (
            duplicate_in_window.0,
            duplicate_in_window.1,
            duplicate_in_window.2,
            false,
        ),
        (labels.close, objc2::sel!(performClose:), "xmark", true),
    ];
    for (title, action, symbol, after_separator) in items {
        if after_separator {
            let separator: *mut AnyObject =
                objc2::msg_send![objc2::class!(NSMenuItem), separatorItem];
            let _: () = objc2::msg_send![menu, addItem: separator];
        }
        let item = build_menu_item(title, action, symbol, target);
        let _: () = objc2::msg_send![menu, addItem: item];
        // The menu holds it now; this drops the reference `alloc` handed over.
        let _: () = objc2::msg_send![item, release];
    }
    menu
}

/// An object's class name. Empty when there is none to read — every caller treats that as no match.
#[cfg(target_os = "macos")]
unsafe fn class_name(object: *mut objc2::runtime::AnyObject) -> String {
    use objc2::runtime::AnyClass;

    if object.is_null() {
        return String::new();
    }
    let class: *const AnyClass = objc2::msg_send![object, class];
    if class.is_null() {
        return String::new();
    }
    (*class).name().to_string_lossy().into_owned()
}

/// Tooltips for the titlebar buttons, set once from the menu builder so the translations stay in
/// the one place.
#[cfg(target_os = "macos")]
static TITLEBAR_LABELS: OnceLock<(String, String, String)> = OnceLock::new();

#[cfg(target_os = "macos")]
pub fn set_titlebar_labels(back: &str, reload: &str, new_tab: &str) {
    let _ = TITLEBAR_LABELS.set((back.to_string(), reload.to_string(), new_tab.to_string()));
}

/// Width and height of one titlebar button.
#[cfg(target_os = "macos")]
const TITLEBAR_BUTTON_SIZE: f64 = 26.0;

/// Height the strip starts at. AppKit stretches it to whatever the titlebar actually is, and the
/// buttons ride along centred — starting a little taller than the buttons gives that centring a
/// margin to divide rather than a zero it has to guess at.
#[cfg(target_os = "macos")]
const TITLEBAR_STRIP_HEIGHT: f64 = 28.0;

/// Put 뒤로 and 새로고침 in the titlebar, just right of the traffic lights.
///
/// A titlebar accessory rather than a toolbar: the tab bar is one too, so they sit together without
/// a toolbar row appearing and changing the window's proportions. The buttons act on the window
/// they belong to through the methods `install_tab_actions` put on the window class, so each tab
/// drives its own page.
#[cfg(target_os = "macos")]
pub fn install_titlebar_buttons(window: &tauri::WebviewWindow) {
    use objc2::runtime::AnyObject;
    use objc2_foundation::{NSRect, NSString};

    let (back_label, reload_label, new_tab_label) = match TITLEBAR_LABELS.get() {
        Some(labels) => labels.clone(),
        None => (
            "Back".to_string(),
            "Reload".to_string(),
            "New Tab".to_string(),
        ),
    };
    let window = window.clone();
    let _ = window.clone().run_on_main_thread(move || unsafe {
        let Ok(handle) = window.ns_window() else {
            return;
        };
        let ns_window = handle as *mut AnyObject;
        if ns_window.is_null() {
            return;
        }

        // The tab bar's "+" only exists once a window has tabs, so on a window with one tab there
        // is no way to open another without the menu. This one is always here.
        let buttons = [
            ("chevron.backward", objc2::sel!(shellGoBack:), &back_label),
            ("arrow.clockwise", objc2::sel!(shellReload:), &reload_label),
            ("plus", objc2::sel!(newWindowForTab:), &new_tab_label),
        ];
        let width = TITLEBAR_BUTTON_SIZE * buttons.len() as f64;
        let container: *mut AnyObject = objc2::msg_send![objc2::class!(NSView), alloc];
        let container: *mut AnyObject = objc2::msg_send![
            container,
            initWithFrame: NSRect::new(
                objc2_foundation::NSPoint::new(0.0, 0.0),
                objc2_foundation::NSSize::new(width, TITLEBAR_STRIP_HEIGHT),
            )
        ];
        if container.is_null() {
            return;
        }
        // NSViewHeightSizable — take the titlebar's full height, so the buttons have the whole of
        // it to centre themselves in rather than sitting on its floor.
        let _: () = objc2::msg_send![container, setAutoresizingMask: 16usize];

        for (index, (symbol, action, label)) in buttons.iter().enumerate() {
            let image = symbol_image(symbol);
            if image.is_null() {
                continue;
            }
            let button: *mut AnyObject = objc2::msg_send![
                objc2::class!(NSButton),
                buttonWithImage: image,
                target: ns_window,
                action: *action
            ];
            if button.is_null() {
                continue;
            }
            let _: () = objc2::msg_send![button, setBordered: false];
            let tooltip = NSString::from_str(label);
            let _: () = objc2::msg_send![button, setToolTip: &*tooltip];
            let _: () = objc2::msg_send![
                button,
                setFrame: NSRect::new(
                    objc2_foundation::NSPoint::new(
                        TITLEBAR_BUTTON_SIZE * index as f64,
                        (TITLEBAR_STRIP_HEIGHT - TITLEBAR_BUTTON_SIZE) / 2.0,
                    ),
                    objc2_foundation::NSSize::new(
                        TITLEBAR_BUTTON_SIZE,
                        TITLEBAR_BUTTON_SIZE,
                    ),
                )
            ];
            // NSViewMinYMargin | NSViewMaxYMargin — both margins give, so the button stays centred
            // as the strip grows to the titlebar's height.
            let _: () = objc2::msg_send![button, setAutoresizingMask: 40usize];
            let _: () = objc2::msg_send![container, addSubview: button];
        }

        let controller: *mut AnyObject =
            objc2::msg_send![objc2::class!(NSTitlebarAccessoryViewController), alloc];
        let controller: *mut AnyObject = objc2::msg_send![controller, init];
        if controller.is_null() {
            let _: () = objc2::msg_send![container, release];
            return;
        }
        let _: () = objc2::msg_send![controller, setView: container];
        // NSLayoutAttributeLeft — the leading edge of the titlebar, after the traffic lights.
        let _: () = objc2::msg_send![controller, setLayoutAttribute: 1isize];
        let _: () = objc2::msg_send![ns_window, addTitlebarAccessoryViewController: controller];
        // The window holds both now; this drops the references `alloc` handed over.
        let _: () = objc2::msg_send![controller, release];
        let _: () = objc2::msg_send![container, release];
    });
}

/// Show or hide macOS's native tab overview (모든 탭 보기).
///
/// Sent through `NSApp` rather than by setting `NSWindowTabGroup.overviewVisible` directly: driving
/// the property put the overview on screen but left it without keyboard focus, so arrow keys and
/// Tab did nothing. Going through the action machinery is what AppKit's own menu item does.
#[cfg(target_os = "macos")]
pub fn toggle_tab_overview(window: &tauri::WebviewWindow) -> Result<(), String> {
    send_window_action(window, objc2::sel!(toggleTabOverview:))
}

/// Move to the next or previous tab of this window's tab group.
///
/// The group is driven directly instead of sending `selectNextTab:` down the responder chain: with
/// the webview holding first responder, the first press only moved focus out of the page and a
/// second one was needed to actually switch.
#[cfg(target_os = "macos")]
pub fn select_adjacent_tab(window: &tauri::WebviewWindow, next: bool) -> Result<(), String> {
    use objc2::runtime::AnyObject;

    let ns_window = window
        .ns_window()
        .map_err(|e| format!("창 핸들을 얻을 수 없습니다: {e}"))? as usize;

    window
        .run_on_main_thread(move || unsafe {
            let ns_window = ns_window as *mut AnyObject;
            let group: *mut AnyObject = objc2::msg_send![ns_window, tabGroup];
            if group.is_null() {
                return;
            }
            let windows: *mut AnyObject = objc2::msg_send![group, windows];
            let count: usize = objc2::msg_send![windows, count];
            if count < 2 {
                return;
            }
            let selected: *mut AnyObject = objc2::msg_send![group, selectedWindow];
            let current: usize = objc2::msg_send![windows, indexOfObject: selected];
            // NSNotFound comes back as a huge value when nothing is selected yet.
            let current = if current >= count { 0 } else { current };
            let target = if next {
                (current + 1) % count
            } else {
                (current + count - 1) % count
            };
            let target: *mut AnyObject = objc2::msg_send![windows, objectAtIndex: target];
            show_tab(group, target);
        })
        .map_err(|e| format!("탭을 전환할 수 없습니다: {e}"))
}

/// Select the nth tab (0-based) of this window's tab group, the way Cmd+1…9 does elsewhere.
/// Out-of-range indexes are ignored — there is no tab to go to.
#[cfg(target_os = "macos")]
pub fn select_tab_at(window: &tauri::WebviewWindow, index: usize) -> Result<(), String> {
    use objc2::runtime::AnyObject;

    let ns_window = window
        .ns_window()
        .map_err(|e| format!("창 핸들을 얻을 수 없습니다: {e}"))? as usize;

    window
        .run_on_main_thread(move || unsafe {
            let ns_window = ns_window as *mut AnyObject;
            let group: *mut AnyObject = objc2::msg_send![ns_window, tabGroup];
            if group.is_null() {
                return;
            }
            let windows: *mut AnyObject = objc2::msg_send![group, windows];
            let count: usize = objc2::msg_send![windows, count];
            if index >= count {
                return;
            }
            let target: *mut AnyObject = objc2::msg_send![windows, objectAtIndex: index];
            show_tab(group, target);
        })
        .map_err(|e| format!("탭을 선택할 수 없습니다: {e}"))
}

/// Pull every separate window into this one as tabs (macOS's "모든 창 통합").
///
/// The identifiers have to be levelled first: a window opened as its own window is given a unique
/// `tabbingIdentifier` — that is what keeps it out of the existing tab group — and macOS only
/// merges windows that share one. Without this step `mergeAllWindows:` silently did nothing.
#[cfg(target_os = "macos")]
pub fn merge_all_windows(window: &tauri::WebviewWindow) -> Result<(), String> {
    use objc2::runtime::AnyObject;

    let others: Vec<(String, usize)> = shell_windows(window.app_handle())
        .into_iter()
        .filter_map(|w| {
            w.ns_window()
                .ok()
                .map(|ptr| (w.label().to_string(), ptr as usize))
        })
        .collect();
    let target = window
        .ns_window()
        .map_err(|e| format!("창 핸들을 얻을 수 없습니다: {e}"))? as usize;
    let identifier = std::ffi::CString::new(TABBING_IDENTIFIER)
        .map_err(|e| format!("탭 식별자를 만들 수 없습니다: {e}"))?;

    // They are all tabs of one window now, so a restart should bring them back that way.
    if let Ok(mut set) = tabbed_windows().lock() {
        for (label, _) in &others {
            set.insert(label.clone());
        }
    }

    window
        .run_on_main_thread(move || unsafe {
            let shared: *mut AnyObject = objc2::msg_send![
                objc2::class!(NSString),
                stringWithUTF8String: identifier.as_ptr()
            ];
            for (_, ptr) in &others {
                let w = *ptr as *mut AnyObject;
                let _: () = objc2::msg_send![w, setTabbingIdentifier: shared];
            }
            let target = target as *mut AnyObject;
            let nil = std::ptr::null_mut::<AnyObject>();
            let _: () = objc2::msg_send![target, mergeAllWindows: nil];
        })
        .map_err(|e| format!("창을 합칠 수 없습니다: {e}"))
}

/// Have the menu bar clean itself up whenever a menu is about to open.
///
/// AppKit inserts its own tab commands as part of opening the menu, not at startup — measured:
/// nothing appeared through 54 window-focus sweeps — so removing them on focus was always too
/// early. `menuNeedsUpdate:` is the one moment that is not.
#[cfg(target_os = "macos")]
pub fn install_menu_watcher() {
    use objc2::runtime::{AnyClass, AnyObject, Imp, Sel};

    extern "C-unwind" fn menu_needs_update(
        _this: *mut AnyObject,
        _cmd: Sel,
        _menu: *mut AnyObject,
    ) {
        strip_appkit_tab_menu_items();
        // AppKit's own additions arrive here too, without an icon and at the wrong indent.
        refresh_menu_symbols();
    }

    unsafe {
        let nsapp: *mut AnyObject = objc2::msg_send![objc2::class!(NSApplication), sharedApplication];
        let delegate: *mut AnyObject = objc2::msg_send![nsapp, delegate];
        if delegate.is_null() {
            eprintln!("[shell] 메뉴 감시를 설치할 수 없습니다: 앱 델리게이트 없음");
            return;
        }
        // Same trick as the tab button: add the method to the delegate's own class. `-class` looks
        // past any KVO subclass, which is where an added method would go unseen.
        let class: *const AnyClass = objc2::msg_send![delegate, class];
        let imp: Imp = std::mem::transmute(
            menu_needs_update as extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject),
        );
        objc2::ffi::class_addMethod(
            class.cast_mut(),
            objc2::sel!(menuNeedsUpdate:),
            imp,
            c"v@:@".as_ptr(),
        );

        // Every top-level menu, since AppKit picks where to put its items.
        let main_menu: *mut AnyObject = objc2::msg_send![nsapp, mainMenu];
        if main_menu.is_null() {
            return;
        }
        let count: isize = objc2::msg_send![main_menu, numberOfItems];
        for i in 0..count {
            let item: *mut AnyObject = objc2::msg_send![main_menu, itemAtIndex: i];
            let submenu: *mut AnyObject = objc2::msg_send![item, submenu];
            if !submenu.is_null() {
                let _: () = objc2::msg_send![submenu, setDelegate: delegate];
            }
        }
    }
}

/// Watch for Ctrl+Tab before the page gets a chance at it.
///
/// A menu shortcut is offered to the key window's `performKeyEquivalent:` first, and WKWebView
/// answers that — so while the page had focus the first Ctrl+Tab was swallowed there and only the
/// second one reached the menu. A local event monitor runs ahead of that, and returning null keeps
/// the event from travelling any further.
#[cfg(target_os = "macos")]
pub fn install_tab_key_monitor(app: tauri::AppHandle) {
    use block2::RcBlock;
    use objc2::runtime::AnyObject;

    /// NSEventMaskKeyDown — 1 << NSEventTypeKeyDown.
    const KEY_DOWN_MASK: u64 = 1 << 10;
    /// Virtual key codes, which are layout-independent.
    const TAB_KEY_CODE: u16 = 48;
    const ESCAPE_KEY_CODE: u16 = 53;
    const W_KEY_CODE: u16 = 13;
    const EQUAL_KEY_CODE: u16 = 24;
    const MINUS_KEY_CODE: u16 = 27;
    const ZERO_KEY_CODE: u16 = 29;
    const KEYPAD_PLUS_KEY_CODE: u16 = 69;
    const KEYPAD_MINUS_KEY_CODE: u16 = 78;
    const KEYPAD_ZERO_KEY_CODE: u16 = 82;
    const CONTROL_FLAG: u64 = 1 << 18;
    const SHIFT_FLAG: u64 = 1 << 17;
    const OPTION_FLAG: u64 = 1 << 19;
    const COMMAND_FLAG: u64 = 1 << 20;

    let handler = RcBlock::new(move |event: *mut AnyObject| -> *mut AnyObject {
        unsafe {
            let key_code: u16 = objc2::msg_send![event, keyCode];
            let flags: u64 = objc2::msg_send![event, modifierFlags];

            // Esc closes the tab overview. AppKit normally does this itself, but not reliably here,
            // and the page needs Esc for its own dialogs — so it is only taken while the overview
            // is actually on screen.
            if key_code == ESCAPE_KEY_CODE {
                if !tab_overview_is_open() {
                    return event;
                }
                let nsapp: *mut AnyObject =
                    objc2::msg_send![objc2::class!(NSApplication), sharedApplication];
                let nil = std::ptr::null_mut::<AnyObject>();
                let _: objc2::runtime::Bool = objc2::msg_send![
                    nsapp,
                    sendAction: objc2::sel!(toggleTabOverview:),
                    to: nil,
                    from: nil
                ];
                return std::ptr::null_mut();
            }

            // ⇧⌘W. AppKit binds it to closing the window only once the window has a tab bar: it
            // rewrites the Close item and adds 탭 닫기 (⌘W) beside it. A window showing a single
            // tab never gets that far, so the shortcut was bound to nothing and pressing it did
            // nothing. Handled here only in that case — with a tab bar, AppKit's own binding
            // closes the whole group, which is what it should do.
            if key_code == W_KEY_CODE
                && flags & COMMAND_FLAG != 0
                && flags & SHIFT_FLAG != 0
                && flags & CONTROL_FLAG == 0
            {
                let Some(window) = focused_shell_window(&app) else {
                    return event;
                };
                if is_tabbed(&window) {
                    return event;
                }
                let _ = window.close();
                return std::ptr::null_mut();
            }

            // ⌘+ / ⌘- / ⌘0. Shift is allowed through because "+" is typed as ⇧⌘=, and a menu
            // item bound to = never matches that — so all three are taken here rather than half in
            // the menu, which also puts them ahead of the page's own key handling.
            if flags & COMMAND_FLAG != 0 && flags & CONTROL_FLAG == 0 && flags & OPTION_FLAG == 0 {
                let step = match key_code {
                    EQUAL_KEY_CODE | KEYPAD_PLUS_KEY_CODE => Some(super::zoom::Step::In),
                    MINUS_KEY_CODE | KEYPAD_MINUS_KEY_CODE => Some(super::zoom::Step::Out),
                    ZERO_KEY_CODE | KEYPAD_ZERO_KEY_CODE => Some(super::zoom::Step::Reset),
                    _ => None,
                };
                // The settings and log windows keep their own text size and their own shortcuts.
                if let Some(step) = step.filter(|_| focused_shell_window(&app).is_some()) {
                    super::zoom::step(&app, step);
                    return std::ptr::null_mut();
                }
            }

            if key_code != TAB_KEY_CODE || flags & CONTROL_FLAG == 0 {
                return event;
            }
            let Some(window) = focused_shell_window(&app) else {
                return event;
            };
            // Shift reverses direction, the way it does in every other tabbed app.
            if let Err(e) = select_adjacent_tab(&window, flags & SHIFT_FLAG == 0) {
                eprintln!("[shell] 탭 전환 실패: {e}");
            }
            std::ptr::null_mut()
        }
    });

    unsafe {
        let _: *mut AnyObject = objc2::msg_send![
            objc2::class!(NSEvent),
            addLocalMonitorForEventsMatchingMask: KEY_DOWN_MASK,
            handler: &*handler
        ];
    }
    // The monitor outlives this call and keeps calling the block, so it must not be dropped.
    std::mem::forget(handler);
}

/// Whether macOS's tab overview is currently on screen. It lives in a window of AppKit's own.
#[cfg(target_os = "macos")]
unsafe fn tab_overview_is_open() -> bool {
    use objc2::runtime::{AnyObject, Bool};

    let nsapp: *mut AnyObject = objc2::msg_send![objc2::class!(NSApplication), sharedApplication];
    let windows: *mut AnyObject = objc2::msg_send![nsapp, windows];
    let count: usize = objc2::msg_send![windows, count];
    for i in 0..count {
        let candidate: *mut AnyObject = objc2::msg_send![windows, objectAtIndex: i];
        let class_name = objc2::ffi::object_getClassName(candidate as *const AnyObject);
        let class_name = std::ffi::CStr::from_ptr(class_name).to_string_lossy();
        // KVO renames the class, hence a fragment match rather than the whole name.
        if !class_name.contains("TabPicker") {
            continue;
        }
        let visible: Bool = objc2::msg_send![candidate, isVisible];
        if visible.as_bool() {
            return true;
        }
    }
    false
}

/// Bring a tab to the front and hand the keyboard back to its page.
#[cfg(target_os = "macos")]
unsafe fn show_tab(group: *mut objc2::runtime::AnyObject, target: *mut objc2::runtime::AnyObject) {
    let _: () = objc2::msg_send![group, setSelectedWindow: target];
    let nil = std::ptr::null_mut::<objc2::runtime::AnyObject>();
    let _: () = objc2::msg_send![target, makeKeyAndOrderFront: nil];
    focus_web_content(target);
}

/// Put first responder back on the page. AppKit leaves it on the window after a tab switch, which
/// left Tab cycling the tab bar instead of reaching the web app — so the quick search (Cmd+K) and
/// everything else keyboard-driven was unreachable until the page was clicked.
#[cfg(target_os = "macos")]
unsafe fn focus_web_content(ns_window: *mut objc2::runtime::AnyObject) {
    use objc2::runtime::{AnyObject, Bool};

    let content: *mut AnyObject = objc2::msg_send![ns_window, contentView];
    let web_view = find_web_view(content, 0);
    if !web_view.is_null() {
        let _: Bool = objc2::msg_send![ns_window, makeFirstResponder: web_view];
    }
}

/// Depth-first search for the web view. Bounded: this walks a view tree AppKit and wry own.
///
/// Matched by class kind, not by name: wry installs a `WKWebView` subclass of its own
/// (`WryWebView`), so comparing the class name against "WKWebView" never hit.
#[cfg(target_os = "macos")]
unsafe fn find_web_view(
    view: *mut objc2::runtime::AnyObject,
    depth: usize,
) -> *mut objc2::runtime::AnyObject {
    use objc2::runtime::{AnyObject, Bool};

    if view.is_null() || depth > 8 {
        return std::ptr::null_mut();
    }
    let is_web_view: Bool = objc2::msg_send![view, isKindOfClass: objc2::class!(WKWebView)];
    if is_web_view.as_bool() {
        return view;
    }
    let subviews: *mut AnyObject = objc2::msg_send![view, subviews];
    let count: usize = objc2::msg_send![subviews, count];
    for i in 0..count {
        let sub: *mut AnyObject = objc2::msg_send![subviews, objectAtIndex: i];
        let found = find_web_view(sub, depth + 1);
        if !found.is_null() {
            return found;
        }
    }
    std::ptr::null_mut()
}

/// Give the page exactly the content area the window has left.
///
/// macOS's tab bar is a titlebar accessory: it appears the moment a second tab joins the group and
/// takes its height out of the window's content area without the window itself resizing. wry gives
/// the web view its frame when the window is built and otherwise leaves it to autoresizing, which
/// never runs here — so a window that gained a tab bar kept a view one tab bar too tall, with its
/// top hidden behind the bar. That is the cut-off page header on the first launch of a restored
/// multi-tab session; losing the bar again leaves the mirror image, a blank strip at the bottom.
#[cfg(target_os = "macos")]
pub fn fit_web_content(window: &tauri::WebviewWindow) {
    use objc2::runtime::AnyObject;
    use objc2_foundation::NSRect;

    let window = window.clone();
    let _ = window.clone().run_on_main_thread(move || unsafe {
        let Ok(ns_window) = window.ns_window() else {
            return;
        };
        let ns_window = ns_window as *mut AnyObject;
        let content: *mut AnyObject = objc2::msg_send![ns_window, contentView];
        if content.is_null() {
            return;
        }
        let web_view = find_web_view(content, 0);
        if web_view.is_null() {
            return;
        }
        // contentLayoutRect rather than the content view's bounds: it is the part of the window
        // that the titlebar and its accessories — the tab bar among them — leave alone, already in
        // the content view's coordinates.
        let target: NSRect = objc2::msg_send![ns_window, contentLayoutRect];
        let current: NSRect = objc2::msg_send![web_view, frame];
        // Called on every focus, so the common case must cost nothing visible.
        if current == target {
            return;
        }
        let _: () = objc2::msg_send![web_view, setFrame: target];
    });
}

/// The same for every shell window: a tab bar appearing or going away changes all of them at once.
#[cfg(target_os = "macos")]
pub fn fit_all_web_content(app: &tauri::AppHandle) {
    for window in shell_windows(app) {
        fit_web_content(&window);
    }
}

/// Send an AppKit action down the responder chain from the main thread. The window is only used to
/// hop threads — AppKit routes the action to whichever window is in front.
#[cfg(target_os = "macos")]
fn send_window_action(window: &tauri::WebviewWindow, selector: objc2::runtime::Sel) -> Result<(), String> {
    use objc2::runtime::{AnyObject, Bool};

    window
        .run_on_main_thread(move || unsafe {
            let app: *mut AnyObject =
                objc2::msg_send![objc2::class!(NSApplication), sharedApplication];
            let nil = std::ptr::null_mut::<AnyObject>();
            let _: Bool = objc2::msg_send![app, sendAction: selector, to: nil, from: nil];
        })
        .map_err(|e| format!("탭 명령을 보낼 수 없습니다: {e}"))
}

/// Drop the tab commands AppKit adds to the menu bar by itself. They arrive without a shortcut and
/// sit next to the ones declared in `build_menu`, which do the same thing and do have one.
/// Idempotent, so it can be called again whenever a window appears.
#[cfg(target_os = "macos")]
pub fn strip_appkit_tab_menu_items() {
    use objc2::runtime::{AnyObject, Sel};

    // Only the duplicates: Show Tab Bar and Merge All Windows have no counterpart here and stay.
    let unwanted: [Sel; 1] = [objc2::sel!(toggleTabOverview:)];

    unsafe {
        let app: *mut AnyObject = objc2::msg_send![objc2::class!(NSApplication), sharedApplication];
        let main_menu: *mut AnyObject = objc2::msg_send![app, mainMenu];
        if main_menu.is_null() {
            return;
        }
        let menu_count: isize = objc2::msg_send![main_menu, numberOfItems];
        for i in 0..menu_count {
            let item: *mut AnyObject = objc2::msg_send![main_menu, itemAtIndex: i];
            let submenu: *mut AnyObject = objc2::msg_send![item, submenu];
            if submenu.is_null() {
                continue;
            }
            let count: isize = objc2::msg_send![submenu, numberOfItems];
            // Backwards, so removing one does not shift the indexes still to be looked at.
            for j in (0..count).rev() {
                let sub_item: *mut AnyObject = objc2::msg_send![submenu, itemAtIndex: j];
                let action: Option<Sel> = objc2::msg_send![sub_item, action];
                let Some(action) = action else { continue };
                if unwanted.contains(&action) {
                    let _: () = objc2::msg_send![submenu, removeItemAtIndex: j];
                }
            }
        }
    }
}

/// Window tabs are a macOS feature, so elsewhere these do nothing.
#[cfg(not(target_os = "macos"))]
pub fn toggle_tab_overview(_window: &tauri::WebviewWindow) -> Result<(), String> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the old desktop actually wrote, field for field.
    const OLD_SERVERS: &str = r#"{
  "schema_version": 1,
  "servers": [
    { "url": "http://localhost:5173", "lastUsedAt": 1700000000000 },
    { "url": "https://issue.example.com", "lastUsedAt": 1800000000000 }
  ]
}"#;
    /// Including the login fields it carried: the account id, and the plaintext token of a still
    /// older build. Neither may survive being read here.
    const OLD_SESSION: &str = r#"[
  { "url": "https://issue.example.com/acme/issues", "tabbed": false, "active": false,
    "userId": "u-1", "tokenSavedAt": 1800000000000 },
  { "url": "http://localhost:5173/acme/docs", "tabbed": true, "active": true,
    "token": "old-plaintext-bearer-token" }
]"#;

    #[cfg(feature = "standalone")]
    #[test]
    fn the_standalone_entry_is_confirmed_labelled_and_replaced_when_it_moves() {
        let mut list = with_standalone(known(), "http://127.0.0.1:20000", "내 컴퓨터", 500);
        let entry = list.iter().find(|s| s.standalone).unwrap().clone();
        assert_eq!(entry.url, "http://127.0.0.1:20000");
        assert!(entry.confirmed);
        assert_eq!(entry.label.as_deref(), Some("내 컴퓨터"));
        assert_eq!(standalone_origin(&list).as_deref(), Some("http://127.0.0.1:20000"));
        assert!(is_confirmed_origin(&list, "http://127.0.0.1:20000"));

        list = with_standalone(list, "http://127.0.0.1:30000", "내 컴퓨터", 900);
        assert_eq!(list.iter().filter(|s| s.standalone).count(), 1);
        assert!(!list.iter().any(|s| s.url == "http://127.0.0.1:20000"), "the old address goes");
        assert_eq!(list.iter().find(|s| s.standalone).unwrap().last_used_at, 500, "still as recent as it was");

        // Every start writes the label again, so an entry saved under an older name picks up this one.
        list = with_standalone(list, "http://127.0.0.1:30000", "새 이름", 900);
        assert_eq!(list.iter().find(|s| s.standalone).unwrap().label.as_deref(), Some("새 이름"));
    }

    #[cfg(feature = "standalone")]
    #[test]
    fn a_new_standalone_entry_takes_over_a_typed_entry_at_the_same_address() {
        let mut typed = known();
        typed.push(ServerEntry {
            url: "http://127.0.0.1:20000".into(),
            last_used_at: 1,
            confirmed: false,
            label: None,
            standalone: false,
        });
        let list = with_standalone(typed, "http://127.0.0.1:20000", "x", 500);
        assert_eq!(list.iter().filter(|s| s.url == "http://127.0.0.1:20000").count(), 1);
    }

    #[cfg(feature = "standalone")]
    #[tokio::test]
    async fn resetting_the_data_forgets_only_that_servers_saved_tabs() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        let own = "http://127.0.0.1:20000";
        let entries = vec![
            session_entry("http://127.0.0.1:20000/local/issues", false, true),
            session_entry("https://a.example.com/x", true, false),
        ];
        std::fs::write(&path, serde_json::to_string(&entries).unwrap()).unwrap();

        drop_origin_from_session_file(&path, own).await.unwrap();
        let left = on_disk(&path);
        assert_eq!(urls(&left), ["https://a.example.com/x"]);

        let missing = dir.path().join("none.json");
        drop_origin_from_session_file(&missing, own).await.unwrap();
        assert!(!missing.exists(), "nothing saved is nothing to write");
    }

    #[cfg(feature = "standalone")]
    #[test]
    fn the_address_box_is_never_prefilled_with_the_standalone_server() {
        let list = with_standalone(confirmed(), "http://127.0.0.1:20000", "내 컴퓨터", i64::MAX);
        assert_eq!(list[0].url, "http://127.0.0.1:20000", "it is the most recent");
        assert_ne!(prefill_address(&list), Some("http://127.0.0.1:20000"));
        assert_eq!(prefill_address(&with_standalone(vec![], "http://127.0.0.1:20000", "x", 1)), None);
    }

    #[cfg(feature = "standalone")]
    #[test]
    fn only_tabs_on_the_old_address_move() {
        let old = "http://127.0.0.1:20000";
        let new = "http://127.0.0.1:30000";
        assert_eq!(moved_url("http://127.0.0.1:20000/local/issues?x=1", old, new).as_deref(), Some("http://127.0.0.1:30000/local/issues?x=1"));
        assert_eq!(moved_url(old, old, new).as_deref(), Some(new));
        assert_eq!(moved_url("http://127.0.0.1:200001/x", old, new), None, "another port that starts the same");
        assert_eq!(moved_url("https://a.example.com/", old, new), None);
    }

    #[cfg(feature = "standalone")]
    #[test]
    fn the_standalone_flag_survives_the_file_and_an_entry_without_it_reads_as_any_other() {
        let list = with_standalone(known(), "http://127.0.0.1:20000", "x", 1);
        let read = parse_servers(&serialize_servers(&list).unwrap()).unwrap();
        assert!(read.iter().any(|s| s.standalone));
        assert!(read.iter().filter(|s| !s.standalone).count() >= 1);
        let plain = serialize_servers(&known()).unwrap();
        assert!(!plain.contains("standalone"), "an ordinary list is written as before");
    }

    fn known() -> Vec<ServerEntry> {
        parse_servers(OLD_SERVERS).unwrap()
    }

    /// The old list after the user has connected to both of its servers in this app.
    fn confirmed() -> Vec<ServerEntry> {
        known().into_iter().map(|entry| ServerEntry { confirmed: true, ..entry }).collect()
    }

    #[test]
    fn an_address_is_normalized_the_way_a_user_types_it() {
        assert_eq!(normalize("issue.example.com").unwrap(), "https://issue.example.com");
        assert_eq!(normalize(" http://localhost:5173/ ").unwrap(), "http://localhost:5173");
        assert_eq!(
            normalize("https://issue.example.com/acme/issues").unwrap(),
            "https://issue.example.com/acme/issues"
        );
        assert!(normalize("").is_err());
        assert!(normalize("   ").is_err());
        assert!(normalize("file:///etc/passwd").is_err());
        assert!(normalize("javascript://alert(1)").is_err());
        assert!(normalize("tauri://localhost").is_err());
    }

    #[test]
    fn an_origin_drops_the_path() {
        assert_eq!(
            origin_of("https://issue.example.com/acme/issues?a=1").unwrap(),
            "https://issue.example.com"
        );
        assert_eq!(origin_of("localhost:5173").unwrap(), "https://localhost:5173");
        assert_eq!(origin_of("http://localhost:5173/x").unwrap(), "http://localhost:5173");
    }

    /// On this machine or the local network a bare address could be either scheme, so both are
    /// tried, https first. A scheme the user spelled out is taken at its word.
    #[test]
    fn a_local_probe_tries_https_then_http_unless_told() {
        assert_eq!(
            probe_candidates("localhost:5173").unwrap(),
            vec!["https://localhost:5173", "http://localhost:5173"]
        );
        assert_eq!(
            probe_candidates("http://localhost:5173").unwrap(),
            vec!["http://localhost:5173"]
        );
        assert_eq!(
            probe_candidates("https://localhost:5173").unwrap(),
            vec!["https://localhost:5173"]
        );
    }

    /// Anything else stays on https unless http is asked for, or whoever blocks 443 picks the page.
    #[test]
    fn a_public_probe_never_falls_back_to_plain_http_by_itself() {
        assert_eq!(
            probe_candidates("issue.example.com").unwrap(),
            vec!["https://issue.example.com"]
        );
        assert_eq!(
            probe_candidates("http://issue.example.com").unwrap(),
            vec!["http://issue.example.com"],
            "typed out, it is the user's call"
        );
    }

    /// A host the app window cannot show is refused before anything is probed, with the message that
    /// says so — not the connection error a probe that fails first would leave behind.
    #[test]
    #[cfg(any(target_os = "macos", windows))]
    fn a_host_the_filter_blocks_is_refused_before_probing() {
        for raw in [
            "한글.kr",
            "xn--bj0bj06e.kr",
            "https://xn--bj0bj06e.kr",
            "http://issue.xn--bj0bj06e.kr:8080",
        ] {
            let error = probe_candidates(raw).unwrap_err();
            assert!(error.contains("xn--"), "{raw}: {error}");
            assert!(error.contains("국제화 도메인"), "{raw}: {error}");
        }
    }

    #[test]
    fn only_loopback_and_private_hosts_may_fall_back() {
        let falls_back = |raw: &str| {
            let url = Url::parse(&normalize(&format!("https://{raw}")).unwrap()).unwrap();
            may_fall_back_to_http(&url)
        };
        for local in [
            "localhost",
            "LOCALHOST",
            "localhost:5173",
            "docker.localhost:8080",
            "127.0.0.1",
            "127.0.0.1:4000",
            "127.1",
            "2130706433",
            "0x7f.0.0.1",
            "10.0.0.1",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.10:3000",
            "169.254.1.1",
            "[::1]:5173",
            "[fd00::1]",
            "[fc00::1]",
            "[fe80::1]",
            "[::ffff:10.0.0.1]",
        ] {
            assert!(falls_back(local), "{local} should fall back");
        }
        for public in [
            "issue.example.com",
            "example.com:8080",
            "8.8.8.8",
            "11.0.0.1",
            "172.15.0.1",
            "172.32.0.1",
            "192.169.0.1",
            "0.0.0.0",
            "[2606:4700::1]",
            "[::ffff:8.8.8.8]",
            // Look-alikes: the names are what they are, whatever they start with.
            "10.0.0.1.evil.com",
            "192.168.1.1.example.com",
            "127.0.0.1.nip.io",
            "localhost.evil.com",
            "evil-localhost",
            "notlocalhost",
            "localhost.",
            // Userinfo is not the host.
            "localhost@evil.com",
            "10.0.0.1@evil.com",
            "localhost:80@evil.com",
            // A path or fragment is not the host either.
            "evil.com/localhost",
            "evil.com#localhost",
            // A name's address is unknown here, so an internal one has to spell http:// out.
            "intranet",
            "server.local",
        ] {
            assert!(!falls_back(public), "{public} should not fall back");
        }
    }

    /// The app's own page in each form it takes. Treating one as a server would write it into the
    /// address book and grant it remote access.
    #[test]
    fn the_apps_own_pages_are_not_servers() {
        let picker = |u: &str| is_picker_url(&Url::parse(u).unwrap());
        let standalone = |u: &str| is_standalone_page(&Url::parse(u).unwrap());
        assert!(picker("tauri://localhost/standalone.html"), "an app page, not a server");
        assert!(picker("http://tauri.localhost/standalone.html"));
        #[cfg(feature = "standalone")]
        {
            assert!(standalone("tauri://localhost/standalone.html"));
            // WebView2's bundle origin, and a network host anywhere else (P2 verify T-1).
            assert_eq!(standalone("http://tauri.localhost/standalone.html"), cfg!(windows));
            // A link leaves the page alone, and takes the picker or a window with nothing loaded.
            assert!(!link_may_replace(Some(&Url::parse("tauri://localhost/standalone.html").unwrap())));
            assert_eq!(
                link_may_replace(Some(&Url::parse("http://tauri.localhost/standalone.html").unwrap())),
                !cfg!(windows)
            );
        }
        // A build without the module has no such page to be on.
        #[cfg(not(feature = "standalone"))]
        assert!(!standalone("tauri://localhost/standalone.html"));
        assert!(!standalone("tauri://localhost/home.html"));
        assert!(!standalone("https://issue.example.com/standalone.html"), "a server's page of that name");
        assert!(link_may_replace(Some(&Url::parse("tauri://localhost/home.html").unwrap())));
        assert!(link_may_replace(None));
        assert!(!link_may_replace(Some(&Url::parse("https://issue.example.com/").unwrap())), "a server stays");
        // Not restored into anything: a saved 단독버전 page has no origin to go back to.
        let saved = |url: &str| SessionEntry { url: url.to_string(), tabbed: false, active: false, login_ref: None };
        assert_eq!(entry_origin(&saved("tauri://localhost/standalone.html")), None);
        assert_eq!(entry_origin(&saved("http://tauri.localhost/standalone.html")), None);
        assert!(picker("tauri://localhost/home.html"));
        assert!(picker("http://tauri.localhost/home.html"));
        assert!(picker("about:blank"));
        assert!(!picker("https://issue.example.com/"));
        assert!(!picker("http://localhost:5173/"));
        #[cfg(debug_assertions)]
        assert!(picker("http://localhost:1420/home.html"));
    }

    #[test]
    fn the_old_desktops_server_list_reads_as_it_is() {
        let list = known();
        // Most recent first, whatever order the file is in.
        assert_eq!(list[0].url, "https://issue.example.com");
        assert_eq!(list[0].last_used_at, 1800000000000);
        assert_eq!(list[1].url, "http://localhost:5173");
        // Nothing in the old file says the user chose these.
        assert!(list.iter().all(|entry| !entry.confirmed));
    }

    /// The file stays readable by the build that wrote it, so a downgrade finds its list.
    #[test]
    fn the_server_list_is_written_in_the_old_format() {
        let text = serialize_servers(&known()).unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["schema_version"], 1);
        assert_eq!(value["servers"][0]["lastUsedAt"], 1800000000000i64);
        assert_eq!(parse_servers(&text).unwrap(), known());

        // What the old desktop's own struct makes of a file written here, confirmed field and all.
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct OldEntry {
            url: String,
            last_used_at: i64,
        }
        #[derive(Deserialize)]
        struct OldFile {
            servers: Vec<OldEntry>,
        }
        let text = serialize_servers(&confirmed()).unwrap();
        let old: OldFile = serde_json::from_str(&text).unwrap();
        assert_eq!(old.servers[0].url, "https://issue.example.com");
        assert_eq!(old.servers[0].last_used_at, 1800000000000);
    }

    /// Connecting is what turns an inherited entry into one the app acts on by itself, and only the
    /// entry connected to.
    #[test]
    fn connecting_confirms_an_entry_and_nothing_else() {
        let list = touched(known(), "http://localhost:5173", 1900000000000);
        assert!(is_confirmed_origin(&list, "http://localhost:5173"));
        assert!(!is_confirmed_origin(&list, "https://issue.example.com"));
        assert_eq!(list.len(), 2, "the other stays listed");

        let reread = parse_servers(&serialize_servers(&list).unwrap()).unwrap();
        assert!(is_confirmed_origin(&reread, "http://localhost:5173"), "it survives a save");

        let new = touched(Vec::new(), "https://new.example.com", 1);
        assert!(new[0].confirmed, "an address typed here is confirmed from the start");
    }

    /// An old list gives a deep link and a session nothing to go on.
    #[test]
    fn an_inherited_entry_is_not_confirmed() {
        assert!(!is_confirmed_origin(&known(), "https://issue.example.com"));
        assert!(!is_confirmed_origin(&known(), "http://localhost:5173"));
        assert!(is_confirmed_origin(&confirmed(), "https://issue.example.com"));
        assert!(!is_confirmed_origin(&confirmed(), "https://evil.example.net"));
    }

    #[test]
    fn a_connect_moves_the_address_to_the_front_and_caps_the_list() {
        let list = touched(known(), "http://localhost:5173", 1900000000000);
        assert_eq!(list[0].url, "http://localhost:5173");
        assert_eq!(list.len(), 2, "an address already listed is not added twice");

        let mut list = Vec::new();
        for n in 0..(MAX_ENTRIES as i64 + 3) {
            list = touched(list, &format!("https://s{n}.example.com"), n);
        }
        assert_eq!(list.len(), MAX_ENTRIES);
        assert_eq!(list[0].url, format!("https://s{}.example.com", MAX_ENTRIES + 2));
    }

    /// Only the window arrangement is read, and only that is written back.
    #[test]
    fn the_old_session_reads_without_its_login_fields() {
        let entries = parse_session(OLD_SESSION).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].url, "https://issue.example.com/acme/issues");
        assert!(!entries[0].tabbed);
        assert!(entries[1].tabbed);
        assert!(entries[1].active);

        let written = serde_json::to_string(&entries).unwrap();
        for field in ["token", "userId", "tokenSavedAt", "old-plaintext-bearer-token"] {
            assert!(!written.contains(field), "{field} came through in {written}");
        }
        // And a session written here still parses in the old desktop: `tabbed` is required there.
        assert!(written.contains("\"tabbed\""));
    }

    #[test]
    fn a_session_missing_the_newer_field_still_reads() {
        let entries = parse_session(r#"[{"url":"https://a.example.com","tabbed":false}]"#).unwrap();
        assert!(!entries[0].active);
    }

    /// IST-86-4: a tab's kept login is a reference in the file, never the token, and a file written
    /// without one (this app's earlier builds, the old desktop) still reads.
    #[test]
    fn a_session_entry_carries_a_login_reference_and_nothing_more() {
        let old = parse_session(r#"[{"url":"https://a.example.com/x","tabbed":false}]"#).unwrap();
        assert_eq!(old[0].login_ref, None);
        let text = serde_json::to_string(&old).unwrap();
        assert!(!text.contains("loginRef"), "{text}");
        let with = SessionEntry {
            login_ref: Some("AAAAAAAAAAAAAAAAAAAAAA".into()),
            ..old[0].clone()
        };
        let text = serde_json::to_string(&with).unwrap();
        assert!(text.contains(r#""loginRef":"AAAAAAAAAAAAAAAAAAAAAA""#), "{text}");
        assert_eq!(parse_session(&format!("[{text}]")).unwrap()[0], with);
    }

    /// IST-86-4. The page's name, then the entry's label, then the host, with nothing special about
    /// `localhost`; a label stays in front of a page's name.
    #[test]
    fn a_tab_is_named_by_the_page_then_the_label_then_the_host() {
        assert_eq!(compose_title(None, None, Some("localhost")), "localhost");
        assert_eq!(compose_title(None, None, None), DEFAULT_TITLE);
        assert_eq!(compose_title(None, Some("내 컴퓨터"), Some("127.0.0.1")), "내 컴퓨터");
        assert_eq!(compose_title(Some("조직 · 나"), None, Some("a.test")), "조직 · 나");
        assert_eq!(
            compose_title(Some("조직 · 나"), Some("내 컴퓨터"), Some("127.0.0.1")),
            "내 컴퓨터 · 조직 · 나"
        );
    }

    #[test]
    fn a_label_is_found_by_origin_and_a_blank_one_is_none() {
        let list = parse_servers(
            r#"{"servers":[
                {"url":"http://127.0.0.1:4100","lastUsedAt":2,"confirmed":true,"label":"내 컴퓨터"},
                {"url":"https://a.test","lastUsedAt":1,"confirmed":true,"label":"  "},
                {"url":"https://b.test","lastUsedAt":0}
            ]}"#,
        )
        .unwrap();
        assert_eq!(label_of(&list, "http://127.0.0.1:4100").as_deref(), Some("내 컴퓨터"));
        assert_eq!(label_of(&list, "https://a.test"), None);
        assert_eq!(label_of(&list, "https://b.test"), None);
        assert_eq!(label_of(&list, "http://127.0.0.1:5173"), None, "another port is another server");
        assert!(!serialize_servers(&list[2..]).unwrap().contains("label"));
    }

    /// The one line between a URL in a file and an IPC grant.
    #[test]
    fn a_session_only_brings_back_pages_of_confirmed_servers() {
        let entry = |url: &str| SessionEntry {
            url: url.to_string(),
            tabbed: false,
            active: false,
            login_ref: None,
        };
        let restorable = |entries: Vec<SessionEntry>, servers: &[ServerEntry]| {
            partition_session(entries, &[], servers).0
        };
        let kept = restorable(
            vec![
                entry("https://issue.example.com/acme/issues"),
                // Where a link in a page took the window before the app quit.
                entry("https://evil.example.net/landing"),
                // The same host on another scheme or port is another origin.
                entry("http://issue.example.com/acme"),
                entry("https://issue.example.com:8443/acme"),
                entry("tauri://localhost/home.html"),
                entry("not a url"),
                entry("http://localhost:5173/acme/docs"),
            ],
            &confirmed(),
        );
        let urls: Vec<&str> = kept.iter().map(|e| e.url.as_str()).collect();
        assert_eq!(
            urls,
            vec!["https://issue.example.com/acme/issues", "http://localhost:5173/acme/docs"]
        );
        assert!(restorable(vec![entry("https://issue.example.com/")], &[]).is_empty());
        // The old install's session, against the old install's list: listed, and not restored.
        assert!(restorable(parse_session(OLD_SESSION).unwrap(), &known()).is_empty());
        assert_eq!(restorable(parse_session(OLD_SESSION).unwrap(), &confirmed()).len(), 2);
    }

    /// The one way out of the freeze is a restore that has secured the session, and until there has
    /// been one a window asked for is told to bring the session back first. That second part is the
    /// `open` deep link from a launch with only the tray up, and Cmd+T from the settings window.
    #[test]
    fn only_a_secured_restore_lets_saves_start() {
        freeze_session();
        assert!(restore_pending(), "tray only: the first window has to restore first");

        begin_restore();
        assert!(!restore_pending(), "its own windows are not asking again");
        end_restore();
        assert!(is_session_frozen(), "the hold could not be written: session.json stays the only copy");
        assert!(restore_pending());

        begin_restore();
        SESSION_SECURED.store(true, Ordering::SeqCst);
        assert!(is_session_frozen(), "still restoring: a save now would see half the windows");
        end_restore();
        assert!(!is_session_frozen());
        assert!(!restore_pending(), "windows are up: nothing to bring back");

        freeze_session();
        assert!(restore_pending(), "the last window closed");
        begin_restore();
        end_restore();
        assert!(is_session_frozen(), "being secured once does not carry over a freeze");
        freeze_session();
    }

    fn session_entry(url: &str, tabbed: bool, active: bool) -> SessionEntry {
        SessionEntry { url: url.to_string(), tabbed, active, login_ref: None }
    }

    fn urls(entries: &[SessionEntry]) -> Vec<&str> {
        entries.iter().map(|entry| entry.url.as_str()).collect()
    }

    /// A bundle folder holding what the old desktop left: `session.json` and its list, unconfirmed.
    struct Folder {
        _dir: tempfile::TempDir,
        session: std::path::PathBuf,
        hold: std::path::PathBuf,
    }

    fn old_install() -> Folder {
        let dir = tempfile::tempdir().unwrap();
        let session = dir.path().join(crate::shell::SESSION_FILE);
        let hold = dir.path().join(crate::shell::HELD_FILE);
        std::fs::write(&session, OLD_SESSION).unwrap();
        Folder { _dir: dir, session, hold }
    }

    fn on_disk(path: &Path) -> Vec<SessionEntry> {
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    /// The first run after an update: nothing is confirmed, so nothing comes back, and every tab is
    /// kept with its arrangement. The session file itself is left as it was, and no temp file behind.
    #[tokio::test]
    async fn a_first_run_with_nothing_confirmed_keeps_every_tab() {
        let folder = old_install();
        let restore = secure_saved_session(&folder.session, &folder.hold, &known()).await.unwrap();
        assert!(restore.is_empty());
        assert_eq!(
            on_disk(&folder.hold),
            vec![
                session_entry("https://issue.example.com/acme/issues", false, false),
                session_entry("http://localhost:5173/acme/docs", true, true),
            ]
        );
        assert_eq!(std::fs::read_to_string(&folder.session).unwrap(), OLD_SESSION);
        let hold_text = std::fs::read_to_string(&folder.hold).unwrap();
        for field in ["token", "userId", "tokenSavedAt"] {
            assert!(!hold_text.contains(field), "{field} went into the hold: {hold_text}");
        }
        let names: Vec<_> = std::fs::read_dir(folder.hold.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names.len(), 2, "{names:?}");
    }

    /// Closing the window, or quitting, on the first run writes an empty session over the file. The
    /// tabs are not in it any more and have to survive that, however many runs later.
    #[tokio::test]
    async fn closing_or_quitting_does_not_lose_held_tabs() {
        let folder = old_install();
        secure_saved_session(&folder.session, &folder.hold, &known()).await.unwrap();
        let held = on_disk(&folder.hold);

        for overwritten in ["[]", "[]", "not even json"] {
            std::fs::write(&folder.session, overwritten).unwrap();
            let restore =
                secure_saved_session(&folder.session, &folder.hold, &known()).await.unwrap();
            assert!(restore.is_empty());
            assert_eq!(on_disk(&folder.hold), held);
        }
    }

    /// The same session read twice, as when a run quits before anything overwrote it: no doubles.
    #[tokio::test]
    async fn reading_the_same_session_twice_holds_it_once() {
        let folder = old_install();
        secure_saved_session(&folder.session, &folder.hold, &known()).await.unwrap();
        secure_saved_session(&folder.session, &folder.hold, &known()).await.unwrap();
        assert_eq!(on_disk(&folder.hold).len(), 2);
    }

    /// Confirming one origin brings back that origin's tabs and no other's, and an origin is the whole
    /// of it: scheme, host and port.
    #[tokio::test]
    async fn confirming_one_origin_reopens_only_its_tabs() {
        let held = vec![
            session_entry("https://issue.example.com/acme/issues", false, false),
            session_entry("https://issue.example.com/acme/docs", true, true),
            session_entry("http://issue.example.com/acme", true, false),
            session_entry("https://issue.example.com:8443/acme", true, false),
            session_entry("https://sub.issue.example.com/acme", true, false),
            session_entry("https://evil.example.net/landing", true, false),
        ];
        let mine = held_for_origin(&held, "https://issue.example.com");
        assert_eq!(
            urls(&mine),
            vec!["https://issue.example.com/acme/issues", "https://issue.example.com/acme/docs"]
        );
        assert!(mine[1].tabbed && mine[1].active, "the arrangement comes with them");

        let dir = tempfile::tempdir().unwrap();
        let hold = dir.path().join(crate::shell::HELD_FILE);
        adjust_hold(&hold, held.clone(), &[]).await.unwrap();
        let reopened: Vec<String> = mine.iter().map(|entry| entry.url.clone()).collect();
        adjust_hold(&hold, Vec::new(), &reopened).await.unwrap();
        let left = on_disk(&hold);
        assert_eq!(left, held[2..].to_vec(), "the rest wait for their own servers");
        assert!(held_for_origin(&left, "https://issue.example.com").is_empty());
    }

    /// An `open` deep link with only the tray up. The path goes through a restore first, so the tabs of the
    /// confirmed server come back, the others go into the hold, and when the link's own window then
    /// overwrites the session nothing has been lost.
    #[tokio::test]
    async fn a_link_from_the_tray_leaves_every_tab_somewhere() {
        let folder = old_install();
        let servers = touched(known(), "https://issue.example.com", 1900000000000);
        let restore = secure_saved_session(&folder.session, &folder.hold, &servers).await.unwrap();
        assert_eq!(urls(&restore), vec!["https://issue.example.com/acme/issues"]);
        assert_eq!(urls(&on_disk(&folder.hold)), vec!["http://localhost:5173/acme/docs"]);

        // What the link's window saves once the restore has let saves start.
        std::fs::write(&folder.session, r#"[{"url":"https://issue.example.com/link","tabbed":false}]"#)
            .unwrap();
        let next = secure_saved_session(&folder.session, &folder.hold, &servers).await.unwrap();
        assert_eq!(urls(&next), vec!["https://issue.example.com/link"]);
        assert_eq!(urls(&on_disk(&folder.hold)), vec!["http://localhost:5173/acme/docs"]);
    }

    /// A smaller session, or an empty one, or a different one: the hold only ever grows from reading.
    #[tokio::test]
    async fn a_hold_is_not_clobbered_by_a_smaller_one() {
        let folder = old_install();
        secure_saved_session(&folder.session, &folder.hold, &known()).await.unwrap();
        assert_eq!(on_disk(&folder.hold).len(), 2);

        std::fs::write(&folder.session, r#"[{"url":"https://third.example.org/x","tabbed":false}]"#)
            .unwrap();
        secure_saved_session(&folder.session, &folder.hold, &known()).await.unwrap();
        assert_eq!(
            urls(&on_disk(&folder.hold)),
            vec![
                "https://issue.example.com/acme/issues",
                "http://localhost:5173/acme/docs",
                "https://third.example.org/x",
            ]
        );

        std::fs::remove_file(&folder.session).unwrap();
        secure_saved_session(&folder.session, &folder.hold, &known()).await.unwrap();
        assert_eq!(on_disk(&folder.hold).len(), 3, "no session file at all");
    }

    /// A hold it cannot read is refused rather than replaced, and that leaves the session frozen: the
    /// caller only marks it secured on success.
    #[tokio::test]
    async fn an_unreadable_hold_is_an_error_and_stays_as_it_was() {
        let folder = old_install();
        std::fs::write(&folder.hold, "not a hold").unwrap();
        assert!(secure_saved_session(&folder.session, &folder.hold, &known()).await.is_err());
        assert_eq!(std::fs::read_to_string(&folder.hold).unwrap(), "not a hold");
        assert_eq!(std::fs::read_to_string(&folder.session).unwrap(), OLD_SESSION);
    }

    /// An entry that went into the hold and whose server has been confirmed since comes back at the
    /// next restore, after the session's own, once. That covers a crash between connecting and
    /// reopening, and a tab whose reopening failed.
    #[test]
    fn a_held_entry_comes_back_once_its_server_is_confirmed() {
        let held = vec![
            session_entry("https://issue.example.com/held", true, false),
            session_entry("https://issue.example.com/same", true, false),
            session_entry("https://elsewhere.example.org/held", true, false),
        ];
        let session = vec![session_entry("https://issue.example.com/same", false, true)];
        let (restore, waiting) = partition_session(session, &held, &confirmed());
        assert_eq!(
            urls(&restore),
            vec!["https://issue.example.com/same", "https://issue.example.com/held"]
        );
        assert!(waiting.is_empty());
    }

    /// Neither of these can ever be reopened, so neither is worth keeping.
    #[test]
    fn the_hold_keeps_only_pages_a_window_could_go_back_to() {
        let session = vec![
            session_entry("tauri://localhost/home.html", false, false),
            session_entry("not a url", false, false),
            session_entry("https://elsewhere.example.org/x", false, false),
        ];
        let (restore, waiting) = partition_session(session, &[], &known());
        assert!(restore.is_empty());
        assert_eq!(urls(&waiting), vec!["https://elsewhere.example.org/x"]);
    }

    /// Enter on the picker's address is a habit. Only an address the user has connected to here gets
    /// to be there, even if an inherited one is more recent.
    #[test]
    fn only_a_confirmed_address_is_prefilled() {
        assert_eq!(prefill_address(&known()), None, "a first run prefills nothing");
        assert_eq!(prefill_address(&[]), None);
        let list = touched(known(), "http://localhost:5173", 1500000000000);
        assert_eq!(list[0].url, "https://issue.example.com", "the inherited one is on top");
        assert_eq!(prefill_address(&list), Some("http://localhost:5173"));
        assert_eq!(prefill_address(&confirmed()), Some("https://issue.example.com"));
    }

    #[test]
    fn the_pickers_address_is_one_the_app_recognises() {
        let url = Url::parse("tauri://localhost").unwrap().join(PICKER_PAGE).unwrap();
        assert_eq!(url.as_str(), "tauri://localhost/home.html");
        assert!(is_picker_url(&url));
    }

    /// The settings, confirmation and log windows are not the shell's to sweep up.
    #[test]
    fn only_the_shells_windows_count_as_shell_windows() {
        for label in ["main", "server-1", "server-12"] {
            assert!(is_server_window(label));
            assert!(is_shell_window(label));
            assert!(!is_external_window(label));
        }
        assert!(is_external_window("ext-1"));
        assert!(is_shell_window("ext-1"));
        assert!(!is_server_window("ext-1"));
        for label in ["settings", "logs", "confirm", crate::runtime::confirm_window::LABEL] {
            assert!(!is_shell_window(label), "{label}");
        }
    }

    #[test]
    fn a_label_is_forgotten_with_its_window() {
        mark_loaded("server-77");
        assert!(has_loaded("server-77"));
        assert!(first_show("server-77"));
        assert!(!first_show("server-77"), "only once while it lives");
        forget_window("server-77");
        assert!(!has_loaded("server-77"));
        assert!(first_show("server-77"), "the label's next window starts fresh");
        forget_window("server-77");
    }

    /// Reading the session is what `restorable` guards; writing it must not touch what the old
    /// desktop left beside it. `write_atomic` is the only writer that goes through a temp file.
    #[tokio::test]
    async fn saving_the_list_leaves_the_old_desktops_other_files_alone() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let others = [
            ("logins.json", "{\"logins\":[]}"),
            ("mcp-token.json", "{}"),
            ("runners.json", "[]"),
            ("settings.json", "{}"),
            ("projects.json", "[]"),
            ("sessions/index.json", "[]"),
            ("templates/design.md", "# design"),
        ];
        std::fs::create_dir_all(root.join("sessions")).unwrap();
        std::fs::create_dir_all(root.join("templates")).unwrap();
        for (name, body) in others {
            std::fs::write(root.join(name), body).unwrap();
        }
        let path = root.join(crate::shell::SERVERS_FILE);
        std::fs::write(&path, OLD_SERVERS).unwrap();

        let read = read_servers(&path).await.unwrap();
        assert_eq!(read, known());
        let next = touched(read, "https://new.example.com", 1900000000000);
        write_atomic(&path, serialize_servers(&next).unwrap().as_bytes())
            .await
            .unwrap();

        assert_eq!(read_servers(&path).await.unwrap(), next);
        for (name, body) in others {
            assert_eq!(std::fs::read_to_string(root.join(name)).unwrap(), body, "{name}");
        }
        // Nothing left behind but the file that was written and the ones that were there.
        let mut left: Vec<String> = std::fs::read_dir(root)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(
            left,
            vec![
                "logins.json",
                "mcp-token.json",
                "projects.json",
                "runners.json",
                "servers.json",
                "sessions",
                "settings.json",
                "templates",
            ]
        );
    }

    /// Refused with the reason, before the filter's answer and before anything is opened.
    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn a_server_on_an_xn_host_is_refused_and_told_why() {
        for address in ["https://xn--bj0bj06e.kr", "한글.kr", "https://sub.xn--bj0bj06e.kr/acme"] {
            let refused = connectable(address).await.unwrap_err();
            assert!(refused.contains("xn--bj0bj06e.kr"), "{address}: {refused}");
            assert!(refused.contains("국제화 도메인"), "{address}: {refused}");
        }
    }

    #[test]
    fn a_missing_list_is_an_empty_one() {
        let dir = tempfile::tempdir().unwrap();
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let list = rt.block_on(read_servers(&dir.path().join("servers.json"))).unwrap();
        assert!(list.is_empty());
    }

    #[test]
    fn a_broken_file_is_an_error_rather_than_an_empty_list() {
        assert!(parse_servers("not json").is_err());
        assert!(parse_session("{").is_err());
    }

    #[test]
    fn open_links_carry_their_target() {
        assert_eq!(
            deep_link_target("probe://open?url=https%3A%2F%2Ft.example.com%2Fu%2Fissue%2FFON-774")
                .as_deref(),
            Some("https://t.example.com/u/issue/FON-774")
        );
        assert_eq!(deep_link_target("probe://open"), None);
    }

    #[test]
    fn the_capability_names_only_the_shells_server_windows() {
        let url = Url::parse("https://issue.example.com/acme/issues").unwrap();
        let capability = server_capability(&url);
        assert_eq!(capability["windows"], serde_json::json!(["main", "server-*"]));
        assert_eq!(capability["local"], false);
        assert_eq!(
            capability["remote"]["urls"],
            serde_json::json!(["https://issue.example.com", "https://issue.example.com/*"])
        );
    }

    #[test]
    fn a_pattern_escapes_what_it_would_read_as_syntax() {
        let pattern = |u: &str| origin_pattern(&Url::parse(u).unwrap());
        assert_eq!(pattern("https://issue.example.com/acme"), "https://issue.example.com");
        assert_eq!(pattern("https://issue.example.com:443/"), "https://issue.example.com");
        assert_eq!(pattern("http://localhost:5173/"), "http://localhost:5173");
        assert_eq!(pattern("http://[::1]:5173/"), r"http://[\:\:1]:5173");
        assert_eq!(pattern("https://a*b.example.com/"), r"https://a\*b.example.com");
    }
}
