//! Per-window login, ported from desktop/src-tauri/src/commands.rs @ 2e25a5d9.
//!
//! The web app keeps its token in sessionStorage, which is per webview: that is what lets two
//! windows hold two logins (web/src/utils/windowSession.ts). This is the shell's copy of it, which is
//! how a reload keeps its login and a duplicated tab continues the session it was made from.
//!
//! In memory here, unlike the original. The old desktop's `logins.json` and keychain entries are not
//! read. Keeping a login across a restart is `login_vault`'s (IST-86-4): a slot per window in the
//! credential store's vault, addressed only by an opaque reference so a remote page that can call
//! these cannot name any other entry there.
//!
//! **A new tab starts with its server's last login** (IST-86-9). Every login a window saves is also
//! kept as its server's last login (`login_vault`, one slot per origin), which outlives the windows.
//! A server window with no login of its own — a new tab, even after every tab of that server was
//! closed or the app restarted — is handed that one by `resolve_window_login`, looked up by the
//! committed origin only, so no page reaches another server's. It is not consumed. A window that has its own login (signed in there, a duplicate, a
//! restored tab) keeps it, so tabs can still hold different accounts. Signing out of a server forgets
//! it, and so new tabs there start at the login screen until someone signs in again.
//!
//! **Which origin a call speaks for.** Tauri's ACL checks the document or frame that sent the call,
//! so an iframe of another connected server passes it on its own origin, while the window belongs to
//! its top-level document. Decisions are therefore made from the URL of the document that committed
//! in the window, recorded in `record_commit`, and a call is refused unless it comes from that
//! document's origin.
//!
//! **The Standalone server's windows** have no login screen: `resolve_window_login` signs a token for
//! them, from the same committed-origin check, only while that origin is the app's own running
//! server — a fresh one on every call, since those tokens live minutes and a restart changes the
//! secret (security review S-17). A page whose token is refused mid-session asks
//! `standalone_renew_login` for another. That token is not kept in the vault, nor as the server's
//! last login.
//!
//! The three commands are synchronous on purpose. A sync command runs inline in the invoke handler
//! on the main thread, which is also where commits are reported, so nothing can commit between
//! `allowed` and the body. As `async` fns they ran after an await point, in that gap.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use tauri::ipc::{CommandArg, CommandItem, Invoke, InvokeError};
use tauri::utils::acl::resolved::ResolvedCommand;
use tauri::utils::acl::ExecutionContext;
#[cfg(feature = "servers")]
use tauri::Manager;
use tauri::{Runtime, Url};

use crate::feature::AppFeature;

/// The chat window's page, the one document that may call `command_names::CHAT_WINDOW`.
pub const CHAT_PAGE: &str = "/chat.html";
/// The settings window's page: the document `command_names::LOCALMODEL_COMMANDS` and `EXTERNAL_AGENTS` answer (and the setup
/// window's page, `runner_guide::PAGE`, the part of them in `LOCALMODEL_GUIDE`).
pub const SETTINGS_PAGE: &str = "/settings.html";

/// The commands answered only to the committed document: the three that hand out or accept a
/// window's token, and the app window's agent connection (IST-86-4, `shell::agent_window`).
pub const GATED_COMMANDS: [&str; 9] = [
    "save_auth_token",
    "resolve_window_login",
    "clear_auth_token",
    "agent_window_status",
    "agent_window_attach",
    "agent_loopback_frame",
    "agent_window_enroll",
    "agent_window_retry",
    "standalone_renew_login",
];

/// The gated commands that run on a tokio task: everything after the gate is later than the gate, so
/// the document it let through is captured there and handed to the body as [`CommittedDocument`]
/// rather than read again once a commit may have happened. Each of these takes that argument.
pub const DOCUMENT_BOUND_COMMANDS: [&str; 6] = [
    "agent_window_status",
    "agent_window_attach",
    "agent_loopback_frame",
    "agent_window_enroll",
    "agent_window_retry",
    "standalone_renew_login",
];

/// One window's login.
#[cfg(feature = "servers")]
#[derive(Clone, Debug, PartialEq)]
pub struct TokenRecord {
    pub token: String,
    /// The origin the token was issued by.
    pub origin: String,
}

#[cfg(feature = "servers")]
fn window_tokens() -> &'static Mutex<HashMap<String, TokenRecord>> {
    static TOKENS: OnceLock<Mutex<HashMap<String, TokenRecord>>> = OnceLock::new();
    TOKENS.get_or_init(Default::default)
}

/// The URL of the document each window last committed, while that document is a server's.
fn committed_urls() -> &'static Mutex<HashMap<String, Url>> {
    static COMMITTED: OnceLock<Mutex<HashMap<String, Url>>> = OnceLock::new();
    COMMITTED.get_or_init(Default::default)
}

/// Which document each window is on, as a number that changes on every commit and when the window
/// goes (IST-86-4). What the agent connection of a window is bound to: an approval made for one
/// document must not survive into the next, even on the same origin, because the key it approved
/// lived in the old document's memory.
fn epochs() -> &'static Mutex<HashMap<String, u64>> {
    static EPOCHS: OnceLock<Mutex<HashMap<String, u64>>> = OnceLock::new();
    EPOCHS.get_or_init(Default::default)
}

/// Called with a label whenever the document in it is gone — a commit, the window closing, or the
/// page signing out — so the agent connection made for it can be dropped. Set once at startup;
/// unset (the tests) it does nothing.
type DocumentGone = Box<dyn Fn(&str) + Send + Sync>;

fn document_gone_hook() -> &'static OnceLock<DocumentGone> {
    static HOOK: OnceLock<DocumentGone> = OnceLock::new();
    &HOOK
}

/// Installs the hook `record_commit`, `forget_window` and `clear_auth_token` call. First call wins.
pub fn on_document_gone(hook: impl Fn(&str) + Send + Sync + 'static) {
    let _ = document_gone_hook().set(Box::new(hook));
}

/// Moves `label` to a new epoch and tells the hook its document is gone.
fn end_document(label: &str) {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let next = NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    if let Ok(mut map) = epochs().lock() {
        map.insert(label.to_string(), next);
    }
    if let Some(hook) = document_gone_hook().get() {
        hook(label);
    }
}

/// The document `label` is on: its committed origin and its epoch. None on the picker, before
/// anything has committed, and after the window is gone.
pub fn current_document(label: &str) -> Option<(String, u64)> {
    let origin = committed_origin(label)?;
    let epoch = *epochs().lock().ok()?.get(label)?;
    Some((origin, epoch))
}

/// Remember `label`'s login.
#[cfg(feature = "servers")]
pub fn set_window_token(label: &str, record: TokenRecord) {
    if let Ok(mut map) = window_tokens().lock() {
        map.insert(label.to_string(), record);
    }
}

/// Forget it. Labels are reused once their window is gone, so a stale entry would hand the next
/// window someone else's session.
#[cfg(feature = "servers")]
pub fn clear_window_token(label: &str) {
    if let Ok(mut map) = window_tokens().lock() {
        map.remove(label);
    }
}

/// What a duplicate of this window carries over.
#[cfg(feature = "servers")]
pub fn window_token_record(label: &str) -> Option<TokenRecord> {
    window_tokens().lock().ok()?.get(label).cloned()
}

/// Windows whose committed document is a page of the app's bundle, with that page's path.
fn bundled_windows() -> &'static Mutex<HashMap<String, String>> {
    static BUNDLED: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    BUNDLED.get_or_init(Default::default)
}

/// A document committed in `label`. `is_app_page` is this app's own picker, which belongs to no
/// server: a window on its way to a server passes through it holding the token it was given, so it
/// clears nothing, and on Windows it passes through `about:blank` the same way. Arriving on any other
/// origin than the token's clears it, because the token is the old origin's and going back there
/// should not silently bring it back to whoever was left in charge.
pub fn record_commit(label: &str, url: &Url, is_app_page: bool) {
    if let Ok(mut map) = committed_urls().lock() {
        if is_app_page {
            map.remove(label);
        } else {
            map.insert(label.to_string(), url.clone());
        }
    }
    if let Ok(mut set) = bundled_windows().lock() {
        if super::pages::is_bundled_page(url) {
            set.insert(label.to_string(), url.path().to_string());
        } else {
            set.remove(label);
        }
    }
    // Every commit is a new document, the picker's included.
    end_document(label);
    #[cfg(feature = "servers")]
    if !is_app_page {
        let origin = url.origin().ascii_serialization();
        if window_token_record(label).is_some_and(|record| record.origin != origin) {
            clear_window_token(label);
        }
    }
}

/// The Standalone server moved to another port: every window's login of the old origin is now the
/// new one's. Same server, same account, so the login stays with its window.
#[cfg(feature = "servers")]
pub fn move_origin(old: &str, new: &str) {
    if let Ok(mut map) = window_tokens().lock() {
        for record in map.values_mut().filter(|record| record.origin == old) {
            record.origin = new.to_string();
        }
    }
}

/// Labels are handed out again once a window is gone.
pub fn forget_window(label: &str) {
    if let Ok(mut map) = committed_urls().lock() {
        map.remove(label);
    }
    if let Ok(mut set) = bundled_windows().lock() {
        set.remove(label);
    }
    #[cfg(feature = "servers")]
    clear_window_token(label);
    end_document(label);
    if let Ok(mut map) = epochs().lock() {
        map.remove(label);
    }
}

fn committed_url(label: &str) -> Option<Url> {
    committed_urls().lock().ok()?.get(label).cloned()
}

/// The origin of the document in `label`. None on the picker, or before anything has committed.
pub fn committed_origin(label: &str) -> Option<String> {
    committed_url(label).map(|url| url.origin().ascii_serialization())
}

/// The document the agent connection of `label` is bound to: on a bundled page, the fixed T1
/// pseudo-origin and the epoch; otherwise the committed server document. Decided by
/// [`on_bundled_page`] alone — a window with nothing committed, `about:blank` or a `blob:` has no
/// server document either, and it gets nothing here.
pub fn agent_document(label: &str) -> Option<(String, u64)> {
    if on_bundled_page(label) {
        let epoch = *epochs().lock().ok()?.get(label)?;
        return Some((crate::runtime::origins::BUNDLED_ORIGIN.to_string(), epoch));
    }
    current_document(label)
}

/// Whether the caller these ACL entries were resolved for is on the committed document's origin.
/// `acl` is what Tauri matched the caller's own origin against, so a pattern that also covers the
/// committed URL means the two are the same server.
pub fn caller_is_on_committed_origin(acl: &[ResolvedCommand], committed: Option<&Url>) -> bool {
    let Some(committed) = committed else {
        return false;
    };
    acl.iter().any(|command| match &command.context {
        ExecutionContext::Remote { url } => url.test(committed),
        ExecutionContext::Local => false,
    })
}

/// Whether the caller these ACL entries were resolved for is one of the app's own pages: something
/// was resolved, and all of it through a local capability. A remote caller resolves only `Remote`
/// entries, so a server's frame inside a bundled page is not local.
pub fn caller_is_local(acl: &[ResolvedCommand]) -> bool {
    !acl.is_empty() && acl.iter().all(|command| matches!(command.context, ExecutionContext::Local))
}

/// Whether the window's committed document is a page of the app's bundle, which the 단독버전
/// commands require. The ACL goes by the sending frame, so a bundled page framed inside something
/// else would pass it as local; `frame-ancestors` is one guard against that, and this is the other.
/// Asked positively because "no server committed" is also true of a `blob:` or `about:blank` document.
pub fn on_bundled_page(label: &str) -> bool {
    bundled_windows().lock().is_ok_and(|set| set.contains_key(label))
}

/// Whether the window's committed document is the bundled page `path` (`/chat.html`), which a page's
/// own commands require: not merely some page of the bundle. Asked positively, like
/// [`on_bundled_page`].
pub fn on_bundled_page_at(label: &str, path: &str) -> bool {
    bundled_windows().lock().is_ok_and(|set| set.get(label).is_some_and(|p| p == path))
}

/// The document that passed the gate for this very call.
///
/// Carried in a `ResolvedCommand` the gate appends to the invoke's ACL list, whose `scope_id` is a
/// ticket into [`stamps`]. That list is the only per-call value Tauri moves from the invoke handler
/// into a command's async body; none of these commands reads scopes, so nothing else looks at it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommittedDocument {
    pub origin: String,
    pub epoch: u64,
}

impl CommittedDocument {
    pub fn pair(&self) -> (String, u64) {
        (self.origin.clone(), self.epoch)
    }
}

fn stamps() -> &'static Mutex<HashMap<u64, CommittedDocument>> {
    static STAMPS: OnceLock<Mutex<HashMap<u64, CommittedDocument>>> = OnceLock::new();
    STAMPS.get_or_init(Default::default)
}

fn stamp_document(acl: &mut Option<Vec<ResolvedCommand>>, document: CommittedDocument) {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let ticket = NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    if let Ok(mut map) = stamps().lock() {
        map.insert(ticket, document);
    }
    acl.get_or_insert_with(Vec::new).push(ResolvedCommand {
        scope_id: Some(ticket),
        ..ResolvedCommand::default()
    });
}

/// Takes the stamp off an invoke's ACL list. Once: the ticket is spent with the call.
fn take_document(acl: &Option<Vec<ResolvedCommand>>) -> Option<CommittedDocument> {
    let ticket = acl.as_ref()?.last()?.scope_id?;
    stamps().lock().ok()?.remove(&ticket)
}

impl<'de, R: Runtime> CommandArg<'de, R> for CommittedDocument {
    fn from_command(command: CommandItem<'de, R>) -> Result<Self, InvokeError> {
        take_document(command.acl)
            .ok_or_else(|| InvokeError::from("이 창에 표시된 문서가 보낸 요청이 아닙니다"))
    }
}

/// The gate in front of `GATED_COMMANDS`, in the app's invoke handler. Everything else passes
/// straight through: this is about which document is asking, not whether it may ask at all.
fn allowed<R: Runtime>(invoke: &Invoke<R>) -> bool {
    passes_gate(
        invoke.message.command(),
        invoke.message.webview_ref().label(),
        invoke.acl.as_deref().unwrap_or_default(),
    )
}

/// [`allowed`] from what it reads off the invoke: the command, the window, and the ACL entries
/// Tauri resolved for the calling frame. A gated command passes for the committed server document's
/// own origin; the agent commands (`command_names::AGENT_LOCAL`) also for one of the app's own pages
/// while the window's committed document is a bundled page (T1).
pub fn passes_gate(command: &str, label: &str, acl: &[ResolvedCommand]) -> bool {
    passes_gate_for(crate::feature::app(), command, label, acl)
}

/// [`passes_gate`] for the app's feature `feature`.
pub fn passes_gate_for(feature: &AppFeature, command: &str, label: &str, acl: &[ResolvedCommand]) -> bool {
    if feature.server_commands.contains(&command) && !crate::command_names::ALL.contains(&command) {
        // The feature's server-window commands: like the gated ones below, answered only to the
        // committed server document's own origin, and only in a window that shows servers — and
        // only on a secure origin whose server the feature holds a connection to now (security
        // review M2): a plain-http server on the network, or one the feature does not trust, gets
        // none of them however its page got into a server window.
        return is_server_window(label)
            && caller_is_on_committed_origin(acl, committed_url(label).as_ref())
            && committed_origin(label).is_some_and(|origin| feature_server_live(feature, &origin));
    }
    if feature.external_commands.contains(&command)
        && !crate::command_names::ALL.contains(&command)
        && !feature.commands.contains(&command)
    {
        // The feature's external-window commands: answered only to an external window holding a
        // committed document, from that document's own origin — which may be any site (S-72).
        return is_external_window(label) && caller_is_on_committed_origin(acl, committed_url(label).as_ref());
    }
    if !crate::command_names::ALL.contains(&command) || crate::command_names::CHAT_NAV.contains(&command) {
        // Every command that is not the base's is the app's feature's — whether or not the feature
        // listed it in `AppFeature::commands` — and so is the way from its page to the chat window:
        // answered to one of the feature's windows' own page and nothing else — not another bundled
        // page that window navigated to, not a frame, not a remote document. Its capability file
        // already holds them to the windows `<label>` and `<label>-*`, local callers; a window of the
        // feature is the first or one of the further ones the app made beside it
        // (`AppFeature::is_window`).
        return feature.is_window(label) && caller_is_local(acl) && on_bundled_page_at(label, &feature.page_path());
    }
    if crate::command_names::SUBJECT_CHAT.contains(&command) {
        let page = if feature.is_window(label) { feature.page_path() } else if label == "agent" { "/agent.html".into() } else if super::app_windows::is_chat_label(label) { CHAT_PAGE.into() } else { return false; };
        return caller_is_local(acl) && on_bundled_page_at(label, &page);
    }
    if crate::command_names::CHAT_WINDOW.contains(&command) {
        // The same for the chat window's page and its window's height.
        return super::app_windows::is_chat_label(label)
            && caller_is_local(acl)
            && on_bundled_page_at(label, CHAT_PAGE);
    }
    if crate::command_names::RUNNER_GUIDE.contains(&command) {
        // The same for the runner guide's page and its commands.
        use super::runner_guide::{LABEL, PAGE};
        return label == LABEL && caller_is_local(acl) && on_bundled_page_at(label, PAGE);
    }
    if crate::command_names::LOCALMODEL_COMMANDS.contains(&command) {
        // The same for the settings window's page and the built-in model — and for the setup
        // window's page and the part of it its card uses (`LOCALMODEL_GUIDE`).
        use super::runner_guide::{LABEL, PAGE};
        let page = if label == crate::SETTINGS_LABEL {
            SETTINGS_PAGE
        } else if label == LABEL && crate::command_names::LOCALMODEL_GUIDE.contains(&command) {
            PAGE
        } else {
            return false;
        };
        return caller_is_local(acl) && on_bundled_page_at(label, page);
    }
    if crate::command_names::EXTERNAL_AGENTS.contains(&command) {
        // The same for the settings window's page and the agents on this computer.
        return label == crate::SETTINGS_LABEL && caller_is_local(acl) && on_bundled_page_at(label, SETTINGS_PAGE);
    }
    if crate::command_names::STANDALONE_PAGE.contains(&command) {
        // The ACL already holds these to local callers; asked here too, so a bundled-page check
        // alone never decides it (P2 verify T-1).
        return caller_is_local(acl) && on_bundled_page(label);
    }
    if !GATED_COMMANDS.contains(&command) {
        return true;
    }
    caller_is_on_committed_origin(acl, committed_url(label).as_ref())
        || (crate::command_names::AGENT_LOCAL.contains(&command)
            && caller_is_local(acl)
            && on_bundled_page(label))
}

/// Wraps the app's invoke handler with `allowed`.
pub fn guard_token_commands<R, F>(handler: F) -> impl Fn(Invoke<R>) -> bool + Send + Sync + 'static
where
    R: Runtime,
    F: Fn(Invoke<R>) -> bool + Send + Sync + 'static,
{
    move |mut invoke| {
        if !allowed(&invoke) {
            invoke
                .resolver
                .reject("이 창에 표시된 문서가 보낸 요청이 아닙니다");
            return true;
        }
        let command = invoke.message.command();
        if DOCUMENT_BOUND_COMMANDS.contains(&command) || is_feature_server_command(command) {
            // In the same turn as the gate above, on the thread commits are reported on.
            let label = invoke.message.webview_ref().label();
            let document = if crate::command_names::AGENT_LOCAL.contains(&command) {
                agent_document(label)
            } else {
                current_document(label)
            };
            let Some((origin, epoch)) = document else {
                invoke
                    .resolver
                    .reject("이 창에 표시된 문서가 보낸 요청이 아닙니다");
                return true;
            };
            stamp_document(&mut invoke.acl, CommittedDocument { origin, epoch });
        }
        handler(invoke)
    }
}

/// Whether `command` is one of the feature's server-window commands, which take the committed
/// document the gate let through (`CommittedDocument`) like the document-bound ones.
fn is_feature_server_command(command: &str) -> bool {
    let feature = crate::feature::app();
    (feature.server_commands.contains(&command) || feature.external_commands.contains(&command))
        && !crate::command_names::ALL.contains(&command)
}

/// A window that shows an external page; none without the `servers` module.
fn is_external_window(_label: &str) -> bool {
    #[cfg(feature = "servers")]
    return super::servers::is_external_window(_label);
    #[cfg(not(feature = "servers"))]
    false
}

/// Whether `origin` may get the feature's server-window commands: a secure origin
/// (`agent_window::secure_origin`) whose server the feature holds a connection to now
/// (`ServerTrust::live`). Asked at every call, from memory.
fn feature_server_live(feature: &AppFeature, origin: &str) -> bool {
    #[cfg(not(feature = "servers"))]
    let _ = (feature, origin);
    #[cfg(not(feature = "servers"))]
    return false;
    #[cfg(feature = "servers")]
    return super::agent_window::secure_origin(origin) && feature.server_trust.is_some_and(|trust| trust.live(origin));
}

/// A window that shows servers; none without the `servers` module.
fn is_server_window(_label: &str) -> bool {
    #[cfg(feature = "servers")]
    return super::servers::is_server_window(_label);
    #[cfg(not(feature = "servers"))]
    false
}

/// The token `label` may be handed while its committed document is on `origin`.
#[cfg(feature = "servers")]
fn window_login(label: &str, origin: &str) -> Option<String> {
    window_token_record(label)
        .filter(|record| record.origin == origin)
        .map(|record| record.token)
}

/// Files `token` under the committed document's origin, the only one the caller can speak for.
#[cfg(feature = "servers")]
fn save_login(label: &str, token: String) -> Result<(), String> {
    let origin = committed_origin(label).ok_or("연결된 서버가 없는 창입니다")?;
    let unchanged = window_token_record(label).is_some_and(|r| r.token == token && r.origin == origin);
    set_window_token(label, TokenRecord { token, origin });
    // A different login may be a different account, and the agent connection was made under the
    // old one. The page attaches again — the one place a T2 approval ends without a navigation.
    if !unchanged {
        end_document(label);
    }
    Ok(())
}

#[cfg(feature = "servers")]
fn resolve_login(label: &str) -> Option<String> {
    window_login(label, &committed_origin(label)?)
}

/// Also keeps the login across a restart, and as the server's last login, when that is on and the
/// server is one the user chose (`login_vault`, IST-86-4, IST-86-9).
#[cfg(feature = "servers")]
#[tauri::command]
pub fn save_auth_token(window: tauri::WebviewWindow, token: String) -> Result<(), String> {
    save_login(window.label(), token.clone())?;
    let (Some(origin), Some(ctx)) = (
        committed_origin(window.label()),
        window.try_state::<crate::runtime::SharedRuntime>(),
    ) else {
        return Ok(());
    };
    // Not the Standalone server's: its windows are given a token each run (`resolve_window_login`).
    if super::servers::is_confirmed_now(window.app_handle(), &origin)
        && !is_own_standalone(window.app_handle(), &origin)
    {
        super::login_vault::keep_window_login(ctx.inner().as_ref(), window.label(), &origin, &token);
        super::login_vault::keep_server_login(ctx.inner().as_ref(), &origin, &token);
    }
    Ok(())
}

/// The session this window is to come up in, or none — in which case the page signs out and shows
/// the login screen. A server window on this app's own Standalone server, which has no login screen
/// to send it to, is signed a fresh token. Any other window arrives signed in because it signed in,
/// or is a duplicate of one that did, or because its server has a last login (IST-86-9) and the
/// window has none of its own.
#[cfg(feature = "servers")]
#[tauri::command]
pub fn resolve_window_login(window: tauri::WebviewWindow) -> Option<String> {
    #[cfg(feature = "standalone")]
    if let Some(token) = starting_login(window.label(), |origin| crate::standalone::token_for(&window, origin)) {
        return Some(token);
    }
    resolve_for(window.label(), |origin| server_last_login(&window, origin))
}

/// Whether `origin` is the app's own Standalone server's. Never, without the module.
#[cfg(feature = "servers")]
pub(crate) fn is_own_standalone(_app: &tauri::AppHandle, _origin: &str) -> bool {
    #[cfg(feature = "standalone")]
    return crate::standalone::is_own_origin(_app, _origin);
    #[cfg(not(feature = "standalone"))]
    false
}

/// The window's own login first; only a window without one is given a starting login.
#[cfg(feature = "servers")]
fn resolve_for(label: &str, starting: impl FnOnce(&str) -> Option<String>) -> Option<String> {
    resolve_login(label).or_else(|| starting_login(label, starting))
}

/// `origin`'s last login, while it is a server the user chose and not the app's own.
#[cfg(feature = "servers")]
fn server_last_login(window: &tauri::WebviewWindow, origin: &str) -> Option<String> {
    let app = window.app_handle();
    if !super::servers::is_confirmed_now(app, origin) || is_own_standalone(app, origin) {
        return None;
    }
    let ctx = window.try_state::<crate::runtime::SharedRuntime>()?;
    super::login_vault::server_login(ctx.inner().as_ref(), origin)
}

/// The login a server window with none of its own starts with: the Standalone server's token, or
/// the server's last login. `lookup` is asked for the committed origin only. Filed like any other
/// window's login, so the agent connection and a duplicated tab find it where they look.
#[cfg(feature = "servers")]
fn starting_login(label: &str, lookup: impl FnOnce(&str) -> Option<String>) -> Option<String> {
    if !super::servers::is_server_window(label) {
        return None;
    }
    let origin = committed_origin(label)?;
    let token = lookup(&origin)?;
    set_window_token(label, TokenRecord { token: token.clone(), origin });
    Some(token)
}

/// Signing out also ends the window's agent connection: it was made for the account that just left.
/// And it forgets the server's last login, so new tabs there start at the login screen (IST-86-9);
/// other tabs keep their own logins.
#[cfg(feature = "servers")]
#[tauri::command]
pub fn clear_auth_token(window: tauri::WebviewWindow) {
    let origin = committed_origin(window.label());
    clear_window_token(window.label());
    end_document(window.label());
    if let Some(ctx) = window.try_state::<crate::runtime::SharedRuntime>() {
        let ctx = ctx.inner().as_ref();
        super::login_vault::release(ctx, window.label(), true);
        if let Some(origin) = origin {
            super::login_vault::forget_server_login(ctx, &origin);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "https://a.example.com";
    const B: &str = "https://b.example.com";

    fn url(u: &str) -> Url {
        Url::parse(u).unwrap()
    }

    fn commit(label: &str, u: &str) {
        record_commit(label, &url(u), false);
    }

    /// A feature's external-window command is answered only to an external window holding a
    /// committed document, from that document's own origin — not a server window, not the feature's
    /// own window, not another origin than the committed one. And none is granted by default.
    #[cfg(feature = "servers")]
    #[test]
    fn a_features_external_commands_answer_only_an_external_windows_own_document() {
        let feature = AppFeature { external_commands: &["board_peek"], ..crate::feature::TEST_FEATURE };
        let remote = |origin: &str| [ResolvedCommand { context: ExecutionContext::Remote { url: format!("{origin}/*").parse().unwrap() }, ..ResolvedCommand::default() }];
        let site = "https://widget.example.org";
        let label = "ext-931";
        commit(label, &format!("{site}/page"));
        assert!(passes_gate_for(&feature, "board_peek", label, &remote(site)));
        assert!(!passes_gate_for(&feature, "board_peek", label, &remote(B)), "another origin than the committed one");
        commit("server-932", &format!("{site}/page"));
        assert!(!passes_gate_for(&feature, "board_peek", "server-932", &remote(site)), "a server window");
        assert!(!passes_gate_for(&feature, "board_peek", "ext-933", &remote(site)), "nothing committed");
        assert!(crate::shell::servers::external_capability().is_none(), "the sample gives external windows nothing");
        // A command of the feature's own page listed as an external one by mistake stays its page's
        // (second security review L7).
        let mistaken = AppFeature { commands: &["board_peek"], ..feature };
        assert!(!passes_gate_for(&mistaken, "board_peek", label, &remote(site)));
        forget_window(label);
        forget_window("server-932");
    }

    /// Security review M2: a feature's server-window command is answered only to a server window's
    /// committed document on a secure origin whose server the feature holds now — not on plain http
    /// on the network, not on a server it does not hold, and not once that connection ended.
    #[cfg(feature = "servers")]
    #[test]
    fn a_features_server_command_needs_a_secure_origin_the_feature_holds() {
        use super::super::server_trust::{Answer, ServerGrant, ServerStep, ServerTrust, ServerWindow};
        use std::sync::atomic::{AtomicBool, Ordering};
        struct Holds(AtomicBool);
        impl ServerTrust for Holds {
            fn status<'a>(&'a self, _w: ServerWindow<'a>) -> Answer<'a, ServerStep> { Box::pin(async { Err("no") }) }
            fn attach<'a>(&'a self, _w: ServerWindow<'a>) -> Answer<'a, ServerGrant> { Box::pin(async { Err("no") }) }
            fn enroll<'a>(&'a self, _w: ServerWindow<'a>, _r: serde_json::Value) -> Answer<'a, serde_json::Value> { Box::pin(async { Err("no") }) }
            fn retry<'a>(&'a self, _w: ServerWindow<'a>) -> Answer<'a, bool> { Box::pin(async { Ok(false) }) }
            fn holds(&self, _o: &str, _p: &str) -> bool { false }
            fn live(&self, origin: &str) -> bool {
                self.0.load(Ordering::SeqCst) && (origin == A || origin == "http://192.168.0.7:8080")
            }
            fn active(&self, _o: &str, _p: Option<&str>) -> bool { true }
            fn tool_host(&self, _a: &tauri::AppHandle, _o: &str) -> Option<std::sync::Arc<dyn crate::runtime::toolhost::ToolHost>> { None }
            fn origin_removed(&self, _a: &tauri::AppHandle, _o: &str) {}
        }
        static HOLDS: Holds = Holds(AtomicBool::new(true));
        let feature = AppFeature {
            server_commands: &["fake_server_command"],
            server_trust: Some(&HOLDS),
            ..crate::feature::TEST_FEATURE
        };
        let remote = |origin: &str| [ResolvedCommand { context: ExecutionContext::Remote { url: origin.parse().unwrap() }, ..ResolvedCommand::default() }];
        let asks = |label: &str, origin: &str| passes_gate_for(&feature, "fake_server_command", label, &remote(&format!("{origin}/*")));

        let label = "server-931";
        commit(label, &format!("{A}/workspace"));
        assert!(asks(label, A), "held, secure, the committed origin");
        assert!(!asks(label, B), "another origin than the committed one");
        HOLDS.0.store(false, Ordering::SeqCst);
        assert!(!asks(label, A), "the connection ended");
        HOLDS.0.store(true, Ordering::SeqCst);
        commit(label, &format!("{B}/workspace"));
        assert!(!asks(label, B), "a server the feature does not hold");
        commit(label, "http://192.168.0.7:8080/workspace");
        assert!(!asks(label, "http://192.168.0.7:8080"), "plain http on the network, even held");
        forget_window(label);
    }

    #[test]
    fn subject_chat_is_bound_to_a_local_feature_document() {
        let feature = AppFeature { label: "agent", ..crate::feature::TEST_FEATURE };
        let label="agent-10";
        let local=[ResolvedCommand { context: ExecutionContext::Local, ..ResolvedCommand::default() }];
        let remote=[ResolvedCommand { context: ExecutionContext::Remote { url: "https://example.test".parse().unwrap() }, ..ResolvedCommand::default() }];
        record_commit(label,&url("tauri://localhost/agent.html"),true);
        assert!(passes_gate_for(&feature,"subject_chat",label,&local));
        assert!(!passes_gate_for(&feature,"subject_chat",label,&remote));
        assert!(!passes_gate_for(&feature,"subject_chat","settings",&local));
        record_commit(label,&url("tauri://localhost/settings.html"),true);
        assert!(!passes_gate_for(&feature,"subject_chat",label,&local));
        forget_window(label);
    }

    /// The app's feature's page commands, and the way to the chat window, are answered only to a
    /// local caller in one of the feature's windows while its committed document is the feature's
    /// own page — asked here of a made-up feature whose page is a bundled one, in labels no other
    /// test commits in.
    #[test]
    fn a_features_commands_answer_only_its_windows_own_page() {
        use tauri::utils::acl::resolved::ResolvedCommand;
        let feature = AppFeature { label: "agent", ..crate::feature::TEST_FEATURE };
        let local = [ResolvedCommand { context: ExecutionContext::Local, ..ResolvedCommand::default() }];
        let remote = [ResolvedCommand {
            context: ExecutionContext::Remote { url: "https://a.example.com".parse().unwrap() },
            ..ResolvedCommand::default()
        }];
        let page = |label: &str, u: &str| record_commit(label, &url(u), super::super::pages::is_picker_url(&url(u)));
        let gated = ["board_list", "board_add", "open_chat_window"];
        for label in ["agent-7", "agent-8"] {
            for command in gated {
                assert!(!passes_gate_for(&feature, command, label, &local), "{command} before a commit");
            }
            page(label, "tauri://localhost/agent.html");
            for command in gated {
                assert!(passes_gate_for(&feature, command, label, &local), "{command} in {label}");
                assert!(!passes_gate_for(&feature, command, label, &remote), "{command}: a remote caller");
                assert!(!passes_gate_for(&feature, command, label, &[]), "{command}: nothing resolved");
            }
            for other in ["tauri://localhost/settings.html", "tauri://localhost/agent.html?x=1", "about:blank", "https://a.example.com/agent.html"] {
                page(label, "tauri://localhost/agent.html");
                page(label, other);
                for command in gated {
                    assert!(!passes_gate_for(&feature, command, label, &local), "{command} on {other}");
                }
            }
            forget_window(label);
        }
        // Not a window of the feature, though on its page.
        for label in ["t-gate-agent-13", "agent-13"] {
            page(label, "tauri://localhost/agent.html");
            for command in gated {
                assert!(!passes_gate_for(&feature, command, label, &local), "{command} in {label}");
            }
            forget_window(label);
        }
        // A command that is not the base's is held the same way, listed or not: a feature that left
        // one out of its list does not take the gate away from it.
        let unlisted = AppFeature { commands: &[], ..feature };
        page("agent-9", "tauri://localhost/agent.html");
        assert!(passes_gate_for(&unlisted, "board_add", "agent-9", &local));
        assert!(!passes_gate_for(&unlisted, "board_add", "agent-9", &remote));
        page("agent-9", "tauri://localhost/settings.html");
        assert!(!passes_gate_for(&unlisted, "board_add", "agent-9", &local));
        forget_window("agent-9");
        page("t-gate-x", "tauri://localhost/agent.html");
        assert!(!passes_gate_for(&unlisted, "board_add", "t-gate-x", &local));
        forget_window("t-gate-x");
        // A base command is the base's to gate: one with no gate of its own passes here.
        assert!(passes_gate_for(&feature, "settings_get", "t-gate-x", &[]));
    }

    /// The window system has already moved its URL to B, because a navigation started there and has
    /// not committed. This code never looks at that URL, so what the document on A can do is decided
    /// by A alone: it cannot read B's token, and what it saves is filed under A and goes with A.
    #[cfg(feature = "servers")]
    #[test]
    fn a_document_on_its_way_out_cannot_read_or_plant_the_next_origins_token() {
        let label = "t-provisional";
        commit(label, A);
        set_window_token(label, TokenRecord { token: "b-token".into(), origin: B.into() });
        // `w.url()` would now answer B. The committed document is still A's.
        assert_eq!(resolve_login(label), None, "theft: A asked while heading to B");

        save_login(label, "attacker".into()).unwrap();
        assert_eq!(
            window_token_record(label).map(|r| r.origin).as_deref(),
            Some(A),
            "fixation: saved under the committed origin, not the destination"
        );

        commit(label, B);
        assert_eq!(resolve_login(label), None, "B boots without A's token");
        assert_eq!(window_token_record(label), None, "and it does not wait around for a way back");
        forget_window(label);
    }

    #[cfg(feature = "servers")]
    #[test]
    fn a_token_goes_back_only_to_the_origin_it_came_from() {
        set_window_token("t-origin", TokenRecord { token: "tok".into(), origin: A.into() });
        assert_eq!(window_login("t-origin", A).as_deref(), Some("tok"));
        assert_eq!(window_login("t-origin", B), None, "the window has moved to another server");
        forget_window("t-origin");
    }

    #[cfg(feature = "servers")]
    #[test]
    fn a_token_belongs_to_one_window() {
        set_window_token("t-one", TokenRecord { token: "one".into(), origin: A.into() });
        assert_eq!(window_login("t-two", A), None);
        forget_window("t-one");
    }

    #[cfg(feature = "servers")]
    #[test]
    fn clearing_forgets_it() {
        set_window_token("t-clear", TokenRecord { token: "tok".into(), origin: A.into() });
        clear_window_token("t-clear");
        assert_eq!(window_login("t-clear", A), None);
        assert_eq!(window_token_record("t-clear"), None);
    }

    /// A reload and a move within the server keep the login.
    #[cfg(feature = "servers")]
    #[test]
    fn a_commit_on_the_same_origin_keeps_the_token() {
        let label = "t-same";
        commit(label, A);
        save_login(label, "tok".into()).unwrap();
        commit(label, &format!("{A}/another/page"));
        assert_eq!(resolve_login(label).as_deref(), Some("tok"));
        forget_window(label);
    }

    /// A duplicate is given its token before it exists, then passes through the picker on the way to
    /// the server. Neither step may lose it, or duplicating would drop the session.
    #[cfg(feature = "servers")]
    #[test]
    fn a_window_keeps_the_token_it_was_given_through_the_picker() {
        let label = "t-duplicate";
        set_window_token(label, TokenRecord { token: "tok".into(), origin: A.into() });
        record_commit(label, &url("tauri://localhost/home.html"), true);
        assert_eq!(committed_origin(label), None, "the picker speaks for no server");
        assert_eq!(resolve_login(label), None);
        commit(label, &format!("{A}/acme/issues"));
        assert_eq!(resolve_login(label).as_deref(), Some("tok"));
        forget_window(label);
    }

    /// The agent connection is bound to the document, so every commit — a reload on the same
    /// origin included — and the window going both move the epoch on.
    #[test]
    fn every_commit_and_the_window_closing_end_the_document() {
        let label = "t-epoch";
        commit(label, A);
        let (origin, first) = current_document(label).unwrap();
        assert_eq!(origin, A);
        commit(label, &format!("{A}/reloaded"));
        let (_, second) = current_document(label).unwrap();
        assert_ne!(first, second, "a reload is a new document");
        record_commit(label, &url("tauri://localhost/home.html"), true);
        assert_eq!(current_document(label), None, "the picker is no server's document");
        commit(label, A);
        forget_window(label);
        assert_eq!(current_document(label), None);
    }

    /// T1's document is the window's bundled page: the pseudo-origin and the epoch, gone with the
    /// next commit whatever it is, and never handed to a document that is merely not a server's.
    #[test]
    fn a_bundled_page_has_a_document_of_its_own_and_loses_it_on_the_next_commit() {
        use crate::runtime::origins::BUNDLED_ORIGIN;
        let label = "t-agent-document";
        let app_page = |u: &str| record_commit(label, &url(u), super::super::pages::is_picker_url(&url(u)));
        assert_eq!(agent_document(label), None, "nothing committed yet");

        app_page("tauri://localhost/agent.html");
        let (origin, first) = agent_document(label).unwrap();
        assert_eq!(origin, BUNDLED_ORIGIN);
        assert_eq!(current_document(label), None, "no server document");

        app_page("tauri://localhost/agent.html");
        let (_, second) = agent_document(label).unwrap();
        assert_ne!(first, second, "a reload is a new document");

        commit(label, A);
        assert_eq!(agent_document(label), current_document(label));
        assert_eq!(agent_document(label).unwrap().0, A, "a server's page is its own origin's");

        for not_bundled in ["about:blank", "blob:http://tauri.localhost/1f6c0c5e-uuid", "data:text/html,x", "http://tauri.localhost:8080/agent.html"] {
            app_page("tauri://localhost/agent.html");
            assert!(agent_document(label).is_some());
            app_page(not_bundled);
            assert_eq!(agent_document(label), None, "{not_bundled}");
        }
        app_page("tauri://localhost/agent.html");
        forget_window(label);
        assert_eq!(agent_document(label), None, "labels are handed out again");
    }

    /// The approval is bound to the account of the login it was made under, so a different login
    /// ends it; the same token saved again (every boot does) does not.
    #[cfg(feature = "servers")]
    #[test]
    fn saving_a_different_login_ends_the_document_and_the_same_one_does_not() {
        let label = "t-relogin";
        commit(label, A);
        save_login(label, "alice".into()).unwrap();
        let (_, first) = current_document(label).unwrap();

        save_login(label, "alice".into()).unwrap();
        assert_eq!(current_document(label).unwrap().1, first, "the same login, saved again");

        save_login(label, "bob".into()).unwrap();
        assert_ne!(current_document(label).unwrap().1, first, "another login");
        forget_window(label);
    }

    /// What the gate let through is what the async body acts for, whatever commits in between.
    #[test]
    fn the_document_stamped_at_the_gate_survives_a_later_commit_and_is_spent_once() {
        let label = "t-stamp";
        commit(label, A);
        let (origin, epoch) = current_document(label).unwrap();
        let mut acl = Some(vec![ResolvedCommand::default()]);
        stamp_document(&mut acl, CommittedDocument { origin, epoch });

        commit(label, B);

        assert_eq!(take_document(&acl), Some(CommittedDocument { origin: A.into(), epoch }));
        assert_eq!(take_document(&acl), None, "one call, one stamp");
        assert_eq!(take_document(&Some(vec![ResolvedCommand::default()])), None);
        assert_eq!(take_document(&None), None);
        forget_window(label);
    }

    #[test]
    fn every_document_bound_command_is_behind_the_gate_and_takes_the_document() {
        let sources = concat!(
            include_str!("agent_window.rs"),
            include_str!("../standalone/commands.rs")
        );
        for command in DOCUMENT_BOUND_COMMANDS {
            assert!(GATED_COMMANDS.contains(&command), "{command}");
            let signature = sources
                .split(&format!("pub async fn {command}("))
                .nth(1)
                .and_then(|rest| rest.split(") ->").next())
                .unwrap_or_else(|| panic!("{command} not found"));
            assert!(signature.contains("document: CommittedDocument"), "{command}");
        }
        // And nothing outside the list takes it: the argument would have no stamp to read.
        assert_eq!(
            sources.matches("    document: CommittedDocument,").count(),
            DOCUMENT_BOUND_COMMANDS.len()
        );
    }

    /// The app signs a token for a window on its own server only: not for another origin, not for
    /// an external window on the same address, and not before anything has committed.
    #[cfg(feature = "servers")]
    #[test]
    fn only_a_server_window_on_the_running_standalone_origin_is_signed_in_by_the_app() {
        let own = "http://127.0.0.1:20000";
        let token_for = |origin: &str| (origin == own).then(|| "signed-here".to_string());

        let label = "server-standalone-test";
        assert_eq!(starting_login(label, token_for), None, "nothing committed yet");

        commit(label, A);
        assert_eq!(starting_login(label, token_for), None, "another server gets nothing");
        assert_eq!(window_token_record(label), None);

        commit(label, own);
        assert_eq!(starting_login(label, token_for).as_deref(), Some("signed-here"));
        assert_eq!(resolve_login(label).as_deref(), Some("signed-here"), "kept like any window's login");
        // Asked again (a reload after the token expired): signed anew over what the window holds.
        let fresh = |origin: &str| (origin == own).then(|| "signed-again".to_string());
        assert_eq!(starting_login(label, fresh).as_deref(), Some("signed-again"));
        assert_eq!(resolve_login(label).as_deref(), Some("signed-again"));

        commit(label, A);
        assert_eq!(resolve_login(label), None, "and it does not follow the window elsewhere");
        forget_window(label);

        commit("ext-standalone-test", own);
        assert_eq!(starting_login("ext-standalone-test", token_for), None, "not an external window");
        forget_window("ext-standalone-test");
    }

    #[cfg(feature = "servers")]
    #[test]
    fn moving_the_port_carries_a_windows_login_with_it() {
        set_window_token("t-move", TokenRecord { token: "tok".into(), origin: "http://127.0.0.1:1".into() });
        set_window_token("t-stay", TokenRecord { token: "tok".into(), origin: A.into() });
        move_origin("http://127.0.0.1:1", "http://127.0.0.1:2");
        assert_eq!(window_token_record("t-move").unwrap().origin, "http://127.0.0.1:2");
        assert_eq!(window_token_record("t-stay").unwrap().origin, A);
        forget_window("t-move");
        forget_window("t-stay");
    }

    #[cfg(feature = "servers")]
    #[test]
    fn nothing_committed_means_nothing_to_save_under() {
        assert!(save_login("t-nothing", "tok".into()).is_err());
        assert_eq!(resolve_login("t-nothing"), None);
    }

    /// A new tab starts with its server's last login (IST-86-9) — the `servers` module's vault.
    #[cfg(feature = "servers")]
    mod last_login {
        use super::*;

        // -- A new tab starts with its server's last login (IST-86-9) --

        use crate::shell::login_vault::{delete_server, load_server, save_server};
        use crate::storage::secrets::InMemorySecretStore;

        const NOW: u64 = 1_800_000_000_000;

        /// Closing every tab of A leaves A's last login behind: each new tab on A starts with it, and a
        /// new tab on B never does.
        #[test]
        fn every_new_tab_on_a_server_starts_with_its_last_login_and_no_other_server_gets_it() {
            let store = InMemorySecretStore::new();
            assert!(save_server(&store, A, "a-token", NOW));
            let lookup = |origin: &str| load_server(&store, origin, NOW);

            commit("server-901", A);
            assert_eq!(resolve_for("server-901", lookup).as_deref(), Some("a-token"));
            assert_eq!(resolve_login("server-901").as_deref(), Some("a-token"), "filed as its own");

            commit("server-902", A);
            assert_eq!(resolve_for("server-902", lookup).as_deref(), Some("a-token"), "not consumed");

            commit("server-903", B);
            assert_eq!(resolve_for("server-903", lookup), None, "another server's tab");
            assert_eq!(window_token_record("server-903"), None);

            commit("ext-904", A);
            assert_eq!(resolve_for("ext-904", lookup), None, "not an external window");

            // A page that has left for B in a window that holds nothing asks for B's, never A's.
            commit("server-901", B);
            assert_eq!(resolve_for("server-901", lookup), None);

            for label in ["server-901", "server-902", "server-903", "ext-904"] {
                forget_window(label);
            }
        }

        /// Signed in there, a duplicate, a restored tab: a window that has its own login keeps it, so tabs
        /// can hold different accounts.
        #[test]
        fn a_tab_with_its_own_login_keeps_it_over_the_servers_last_one() {
            let store = InMemorySecretStore::new();
            save_server(&store, A, "alice", NOW);
            let label = "server-911";
            set_window_token(label, TokenRecord { token: "bob".into(), origin: A.into() });
            commit(label, A);
            assert_eq!(
                resolve_for(label, |origin| load_server(&store, origin, NOW)).as_deref(),
                Some("bob")
            );
            forget_window(label);
        }

        /// Signing out of A forgets A's last login, so the next new tab there starts signed out.
        #[test]
        fn after_signing_out_of_a_server_new_tabs_there_start_signed_out() {
            let store = InMemorySecretStore::new();
            save_server(&store, A, "a-token", NOW);
            delete_server(&store, A);
            let label = "server-921";
            commit(label, A);
            assert_eq!(resolve_for(label, |origin| load_server(&store, origin, NOW)), None);
            forget_window(label);
        }
    }
}
