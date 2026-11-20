//! Window logins kept across a restart (IST-86-4, review §5 P1, U4), and each server's last login
//! (IST-86-9).
//!
//! `window_login` holds each window's login in memory, so a restored tab came back signed out. This
//! keeps a copy in the credential store's vault, one slot per window: `window-login/<loginRef>`
//! under the server's deployment scope, holding `{token, origin, savedAt, exp}`. `session.json` and
//! `session-held.json` carry only the opaque `loginRef`, never the token.
//!
//! Beside those, one slot per server, `server-login` under the same deployment scope and in the same
//! shape: the last login any window of that server saved. A new tab on the server that has no login
//! of its own starts with it, so closing every tab of a server and opening another does not land on
//! the login screen. It is read, never consumed: every such tab gets it.
//!
//! The rules that keep this from widening what a remote page can reach:
//!
//! 1. This module is the only way the shell touches the vault, and none of its functions takes a
//!    name: a window slot is addressed by `(origin, loginRef)`, the prefix is added here, and a
//!    `loginRef` that is not 22 base64url characters names nothing; a server slot is addressed by
//!    its origin alone. No caller can point it at the agent's entries (device key, agent tokens,
//!    runner secrets).
//! 2. A kept token goes back through `window_login`, which hands it only to a document committed
//!    on the origin it was saved under.
//! 3. Only confirmed servers are saved, and a held tab's slot is used only once its server is
//!    confirmed again (`reopen_held`). The server slot is written under the same conditions as a
//!    window's login (`save_auth_token`) and read only for a confirmed server.
//! 4. Signing out, removing the server, an expired token, and closing the window (anything but quitting
//!    or closing the last window, which freezes the session) delete a window's slot. Slots the saved
//!    session no longer refers to are swept when it is restored. The server slot outlives its windows
//!    — that is its point — and goes on signing out of that server, removing it, or its token
//!    expiring; the restore's sweep does not touch it.
//! 5. The old desktop's `logins.json` and keychain entries stay unread.
//! 6. A setting turns it off (default on); turning it off deletes every slot, the server slots too.
//!    While it is off nothing is kept, so a new tab starts at the login screen.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde::{Deserialize, Serialize};

use crate::runtime::context::AppFile;
use crate::runtime::RuntimeContext;
use crate::storage::secrets::{SecretScope, SecretStore};

/// The settings key, in `settings.json`: `{ "windowLogins": { "keep": bool } }`.
pub const SETTINGS_KEY: &str = "windowLogins";
pub const KEEP_KEY: &str = "keep";

/// The slot prefix under a deployment's scope.
const SLOT_PREFIX: &str = "window-login/";
/// Every `(origin, loginRef)` this app has a slot for, so they can be swept without a vault listing.
const INDEX_NAME: &str = "window-login-index";
/// A server's last login, under its deployment scope (IST-86-9).
const SERVER_SLOT: &str = "server-login";
/// Every origin with a server slot, so turning the setting off can find them.
const SERVER_INDEX_NAME: &str = "server-login-index";
/// The largest token kept. The page chooses what it saves and the vault is one keychain item
/// holding the agent's secrets too, so its size cannot be left to the page. A real JWT is well under
/// this.
const MAX_TOKEN_BYTES: usize = 8 * 1024;
/// A JWT with no readable `exp` is kept as long as the server's default session (30 days).
const DEFAULT_LIFETIME_MS: u64 = 30 * 24 * 60 * 60 * 1000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Slot {
    token: String,
    origin: String,
    saved_at: u64,
    exp: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexEntry {
    pub origin: String,
    pub login_ref: String,
}

/// Whether window logins are kept (U4, default on).
pub fn keep_enabled(ctx: &dyn RuntimeContext) -> bool {
    std::fs::read_to_string(ctx.app_file(AppFile::Settings))
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|v| v.get(SETTINGS_KEY)?.get(KEEP_KEY)?.as_bool())
        .unwrap_or(true)
}

/// A fresh `loginRef`: 16 random bytes, base64url.
pub fn new_ref() -> String {
    use rand_core::RngCore;
    let mut raw = [0u8; 16];
    rand_core::OsRng.fill_bytes(&mut raw);
    URL_SAFE_NO_PAD.encode(raw)
}

/// The slot name for a `loginRef`, or none for anything that is not one.
fn slot_name(login_ref: &str) -> Option<String> {
    let valid = login_ref.len() == 22
        && login_ref
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    valid.then(|| format!("{SLOT_PREFIX}{login_ref}"))
}

/// The token's own `exp`, in milliseconds, read without verifying — it only decides when to stop
/// keeping it; the server decides whether it is any good.
fn token_exp_ms(token: &str, saved_at: u64) -> u64 {
    token
        .split('.')
        .nth(1)
        .and_then(|payload| URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')).ok())
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .and_then(|claims| claims.get("exp")?.as_u64())
        .map(|secs| secs.saturating_mul(1000))
        .unwrap_or(saved_at + DEFAULT_LIFETIME_MS)
}

fn read_index(store: &dyn SecretStore) -> Vec<IndexEntry> {
    store
        .get(SecretScope::App, INDEX_NAME)
        .ok()
        .flatten()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn write_index(store: &dyn SecretStore, index: &[IndexEntry]) {
    let result = if index.is_empty() {
        store.delete(SecretScope::App, INDEX_NAME)
    } else {
        match serde_json::to_string(index) {
            Ok(text) => store.put(SecretScope::App, INDEX_NAME, &text),
            Err(_) => return,
        }
    };
    if let Err(e) = result {
        eprintln!("[shell] 창 로그인 목록을 저장하지 못했습니다: {e}");
    }
}

/// Writes `token` into `name` under `origin`'s scope.
fn put_slot(store: &dyn SecretStore, origin: &str, name: &str, token: &str, now_ms: u64) -> bool {
    if token.len() > MAX_TOKEN_BYTES {
        return false;
    }
    let slot = Slot {
        token: token.to_string(),
        origin: origin.to_string(),
        saved_at: now_ms,
        exp: token_exp_ms(token, now_ms),
    };
    let Ok(text) = serde_json::to_string(&slot) else {
        return false;
    };
    if let Err(e) = store.put(SecretScope::Deployment(origin), name, &text) {
        eprintln!("[shell] 창 로그인을 저장하지 못했습니다: {e}");
        return false;
    }
    true
}

/// What `name` under `origin`'s scope holds, if it was saved under this origin. Whether it has
/// expired is the caller's to act on, since only the caller knows which index it is in.
fn read_slot(store: &dyn SecretStore, origin: &str, name: &str) -> Option<Slot> {
    let text = store.get(SecretScope::Deployment(origin), name).ok()??;
    let slot: Slot = serde_json::from_str(&text).ok()?;
    (slot.origin == origin).then_some(slot)
}

/// Saves `token` in `(origin, login_ref)`'s slot.
pub fn save(store: &dyn SecretStore, origin: &str, login_ref: &str, token: &str, now_ms: u64) -> bool {
    let Some(name) = slot_name(login_ref) else {
        return false;
    };
    if !put_slot(store, origin, &name, token, now_ms) {
        return false;
    }
    let mut index = read_index(store);
    let entry = IndexEntry {
        origin: origin.to_string(),
        login_ref: login_ref.to_string(),
    };
    if !index.contains(&entry) {
        index.push(entry);
        write_index(store, &index);
    }
    true
}

/// The token in `(origin, login_ref)`'s slot, if it is there, was saved under this origin and has
/// not expired. An expired slot is deleted on the way.
pub fn load(store: &dyn SecretStore, origin: &str, login_ref: &str, now_ms: u64) -> Option<String> {
    let slot = read_slot(store, origin, &slot_name(login_ref)?)?;
    if slot.exp <= now_ms {
        delete(store, origin, login_ref);
        return None;
    }
    Some(slot.token)
}

/// Deletes `(origin, login_ref)`'s slot.
pub fn delete(store: &dyn SecretStore, origin: &str, login_ref: &str) {
    let Some(name) = slot_name(login_ref) else {
        return;
    };
    if let Err(e) = store.delete(SecretScope::Deployment(origin), &name) {
        eprintln!("[shell] 창 로그인을 지우지 못했습니다: {e}");
    }
    let mut index = read_index(store);
    let before = index.len();
    index.retain(|e| !(e.origin == origin && e.login_ref == login_ref));
    if index.len() != before {
        write_index(store, &index);
    }
}

/// Deletes every window slot except `keep`. With `origin`, only that server's. A server's last login
/// is not a window slot and stays.
pub fn sweep(store: &dyn SecretStore, keep: &[IndexEntry], origin: Option<&str>) {
    for entry in read_index(store) {
        let in_scope = origin.is_none_or(|o| o == entry.origin);
        if in_scope && !keep.contains(&entry) {
            delete(store, &entry.origin, &entry.login_ref);
        }
    }
}

// ---------------------------------------------------------------------------
// Each server's last login (IST-86-9)
// ---------------------------------------------------------------------------

fn read_server_index(store: &dyn SecretStore) -> Vec<String> {
    store
        .get(SecretScope::App, SERVER_INDEX_NAME)
        .ok()
        .flatten()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn write_server_index(store: &dyn SecretStore, origins: &[String]) {
    let result = if origins.is_empty() {
        store.delete(SecretScope::App, SERVER_INDEX_NAME)
    } else {
        match serde_json::to_string(origins) {
            Ok(text) => store.put(SecretScope::App, SERVER_INDEX_NAME, &text),
            Err(_) => return,
        }
    };
    if let Err(e) = result {
        eprintln!("[shell] 서버 로그인 목록을 저장하지 못했습니다: {e}");
    }
}

/// Makes `token` `origin`'s last login.
pub fn save_server(store: &dyn SecretStore, origin: &str, token: &str, now_ms: u64) -> bool {
    if !put_slot(store, origin, SERVER_SLOT, token, now_ms) {
        return false;
    }
    let mut origins = read_server_index(store);
    if !origins.iter().any(|o| o == origin) {
        origins.push(origin.to_string());
        write_server_index(store, &origins);
    }
    true
}

/// `origin`'s last login, if one was saved under this origin and has not expired. An expired one is
/// deleted on the way.
pub fn load_server(store: &dyn SecretStore, origin: &str, now_ms: u64) -> Option<String> {
    let slot = read_slot(store, origin, SERVER_SLOT)?;
    if slot.exp <= now_ms {
        delete_server(store, origin);
        return None;
    }
    Some(slot.token)
}

/// Deletes `origin`'s last login.
pub fn delete_server(store: &dyn SecretStore, origin: &str) {
    if let Err(e) = store.delete(SecretScope::Deployment(origin), SERVER_SLOT) {
        eprintln!("[shell] 서버 로그인을 지우지 못했습니다: {e}");
    }
    let mut origins = read_server_index(store);
    let before = origins.len();
    origins.retain(|o| o != origin);
    if origins.len() != before {
        write_server_index(store, &origins);
    }
}

/// A window of `origin` saved a login: it is now the one a new tab there starts with. Nothing is
/// kept while the setting is off.
pub fn keep_server_login(ctx: &dyn RuntimeContext, origin: &str, token: &str) -> bool {
    keep_enabled(ctx) && save_server(ctx.secrets(), origin, token, ctx.now_ms())
}

/// The login a new tab on `origin` with none of its own starts with. Not consumed.
pub fn server_login(ctx: &dyn RuntimeContext, origin: &str) -> Option<String> {
    if !keep_enabled(ctx) {
        return None;
    }
    load_server(ctx.secrets(), origin, ctx.now_ms())
}

/// Signed out of `origin`: new tabs there start at the login screen again.
pub fn forget_server_login(ctx: &dyn RuntimeContext, origin: &str) {
    delete_server(ctx.secrets(), origin);
}

// ---------------------------------------------------------------------------
// Which window holds which slot
// ---------------------------------------------------------------------------

/// `label` → its slot, and the token last written there (so an unchanged login is not rewritten on
/// every session save).
fn bound() -> &'static Mutex<HashMap<String, (IndexEntry, String)>> {
    static BOUND: OnceLock<Mutex<HashMap<String, (IndexEntry, String)>>> = OnceLock::new();
    BOUND.get_or_init(Default::default)
}

/// The slot `label` keeps its login of `origin` in, creating or updating it. None when keeping is
/// off or the store refused.
pub fn keep_window_login(
    ctx: &dyn RuntimeContext,
    label: &str,
    origin: &str,
    token: &str,
) -> Option<String> {
    if !keep_enabled(ctx) {
        return None;
    }
    let existing = bound().lock().ok()?.get(label).cloned();
    if let Some((entry, saved)) = &existing {
        if entry.origin == origin {
            if saved == token {
                return Some(entry.login_ref.clone());
            }
            if save(ctx.secrets(), origin, &entry.login_ref, token, ctx.now_ms()) {
                bound().lock().ok()?.insert(label.to_string(), (entry.clone(), token.to_string()));
                return Some(entry.login_ref.clone());
            }
            return None;
        }
        // The window moved to another server: the old slot is the old server's login.
        delete(ctx.secrets(), &entry.origin, &entry.login_ref);
    }
    let login_ref = new_ref();
    if !save(ctx.secrets(), origin, &login_ref, token, ctx.now_ms()) {
        return None;
    }
    let entry = IndexEntry {
        origin: origin.to_string(),
        login_ref: login_ref.clone(),
    };
    bound().lock().ok()?.insert(label.to_string(), (entry, token.to_string()));
    Some(login_ref)
}

/// Binds a slot restored from the session to the window it was restored into.
pub fn adopt(label: &str, origin: &str, login_ref: &str, token: &str) {
    if let Ok(mut map) = bound().lock() {
        map.insert(
            label.to_string(),
            (
                IndexEntry {
                    origin: origin.to_string(),
                    login_ref: login_ref.to_string(),
                },
                token.to_string(),
            ),
        );
    }
}

/// `label` no longer holds its slot. `delete_slot` for a sign-out or a window the user closed;
/// `false` when the session is frozen (quitting, the last window) and the slot is what comes back.
pub fn release(ctx: &dyn RuntimeContext, label: &str, delete_slot: bool) {
    let released = bound().lock().ok().and_then(|mut map| map.remove(label));
    if let (Some((entry, _)), true) = (released, delete_slot) {
        delete(ctx.secrets(), &entry.origin, &entry.login_ref);
    }
}

/// Every slot of one server goes, its last login too: it was removed from the picker.
pub fn forget_origin(ctx: &dyn RuntimeContext, origin: &str) {
    if let Ok(mut map) = bound().lock() {
        map.retain(|_, (entry, _)| entry.origin != origin);
    }
    sweep(ctx.secrets(), &[], Some(origin));
    delete_server(ctx.secrets(), origin);
}

/// Every slot goes, every server's last login too: the setting was turned off.
pub fn forget_all(ctx: &dyn RuntimeContext) {
    if let Ok(mut map) = bound().lock() {
        map.clear();
    }
    sweep(ctx.secrets(), &[], None);
    for origin in read_server_index(ctx.secrets()) {
        delete_server(ctx.secrets(), &origin);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::secrets::InMemorySecretStore;

    const A: &str = "https://a.example.com";
    const B: &str = "https://b.example.com";
    const NOW: u64 = 1_800_000_000_000;

    fn jwt(exp_secs: u64) -> String {
        let payload = URL_SAFE_NO_PAD.encode(format!("{{\"sub\":\"u\",\"exp\":{exp_secs}}}"));
        format!("eyJhbGciOiJIUzI1NiJ9.{payload}.sig")
    }

    #[test]
    fn a_slot_comes_back_to_its_own_origin_only() {
        let store = InMemorySecretStore::new();
        let r = new_ref();
        let token = jwt(NOW / 1000 + 3600);
        assert!(save(&store, A, &r, &token, NOW));
        assert_eq!(load(&store, A, &r, NOW).as_deref(), Some(token.as_str()));
        assert_eq!(load(&store, B, &r, NOW), None, "another server's scope has no such slot");
    }

    #[test]
    fn a_login_ref_cannot_name_anything_but_a_window_slot() {
        let store = InMemorySecretStore::new();
        store
            .put(SecretScope::Deployment(A), "mcp-token/u_alice", "secret")
            .unwrap();
        for bad in ["../mcp-token/u_alice", "mcp-token/u_alice", "", "short", "AAAAAAAAAAAAAAAAAAAAA/"] {
            assert!(slot_name(bad).is_none(), "{bad}");
            assert!(!save(&store, A, bad, "t", NOW), "{bad}");
            assert_eq!(load(&store, A, bad, NOW), None, "{bad}");
        }
        assert_eq!(slot_name(&new_ref()).map(|n| n.starts_with(SLOT_PREFIX)), Some(true));
        assert_eq!(
            store.get(SecretScope::Deployment(A), "mcp-token/u_alice").unwrap().as_deref(),
            Some("secret")
        );
    }

    #[test]
    fn an_oversized_token_is_not_kept() {
        let store = InMemorySecretStore::new();
        let r = new_ref();
        assert!(!save(&store, A, &r, &"x".repeat(MAX_TOKEN_BYTES + 1), NOW));
        assert_eq!(load(&store, A, &r, NOW), None);
        assert!(read_index(&store).is_empty());
        assert!(save(&store, A, &r, &"x".repeat(MAX_TOKEN_BYTES), NOW));
    }

    #[test]
    fn an_expired_slot_is_deleted_rather_than_restored() {
        let store = InMemorySecretStore::new();
        let r = new_ref();
        assert!(save(&store, A, &r, &jwt(NOW / 1000 - 1), NOW - 10_000));
        assert_eq!(load(&store, A, &r, NOW), None);
        assert!(read_index(&store).is_empty());
        assert!(store
            .get(SecretScope::Deployment(A), &slot_name(&r).unwrap())
            .unwrap()
            .is_none());
    }

    #[test]
    fn a_token_without_a_readable_exp_is_kept_for_the_default_lifetime() {
        assert_eq!(token_exp_ms("opaque", NOW), NOW + DEFAULT_LIFETIME_MS);
        assert_eq!(token_exp_ms(&jwt(2_000_000_000), NOW), 2_000_000_000_000);
    }

    #[test]
    fn sweeping_keeps_what_the_session_refers_to() {
        let store = InMemorySecretStore::new();
        let (kept, dropped, other) = (new_ref(), new_ref(), new_ref());
        let token = jwt(NOW / 1000 + 3600);
        save(&store, A, &kept, &token, NOW);
        save(&store, A, &dropped, &token, NOW);
        save(&store, B, &other, &token, NOW);
        let keep = vec![IndexEntry {
            origin: A.into(),
            login_ref: kept.clone(),
        }];
        sweep(&store, &keep, Some(A));
        assert!(load(&store, A, &kept, NOW).is_some());
        assert!(load(&store, A, &dropped, NOW).is_none());
        assert!(load(&store, B, &other, NOW).is_some(), "only the named server was swept");
        sweep(&store, &keep, None);
        assert!(load(&store, B, &other, NOW).is_none());
    }

    // -- Each server's last login (IST-86-9) --

    use crate::runtime::test_ctx::InMemoryRuntimeContext;

    fn set_keep(ctx: &InMemoryRuntimeContext, keep: bool) {
        let path = ctx.app_file(AppFile::Settings);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, serde_json::json!({ SETTINGS_KEY: { KEEP_KEY: keep } }).to_string()).unwrap();
    }

    fn fresh_jwt(ctx: &InMemoryRuntimeContext) -> String {
        jwt(ctx.now_ms() / 1000 + 3600)
    }

    /// Read, never consumed; and another server's scope has no such slot.
    #[test]
    fn a_servers_last_login_is_read_by_every_new_tab_and_only_on_that_server() {
        let ctx = InMemoryRuntimeContext::new();
        let token = fresh_jwt(&ctx);
        assert!(keep_server_login(&ctx, A, &token));
        assert_eq!(server_login(&ctx, A).as_deref(), Some(token.as_str()));
        assert_eq!(server_login(&ctx, A).as_deref(), Some(token.as_str()), "not consumed");
        assert_eq!(server_login(&ctx, B), None);
    }

    #[test]
    fn a_later_login_replaces_the_servers_last_one() {
        let ctx = InMemoryRuntimeContext::new();
        let (alice, bob) = (fresh_jwt(&ctx), format!("{}x", fresh_jwt(&ctx)));
        keep_server_login(&ctx, A, &alice);
        keep_server_login(&ctx, A, &bob);
        assert_eq!(server_login(&ctx, A).as_deref(), Some(bob.as_str()));
        assert_eq!(read_server_index(ctx.secrets()), vec![A.to_string()]);
    }

    #[test]
    fn signing_out_removing_the_server_and_turning_it_off_forget_the_servers_last_login() {
        let ctx = InMemoryRuntimeContext::new();
        let token = fresh_jwt(&ctx);

        keep_server_login(&ctx, A, &token);
        forget_server_login(&ctx, A);
        assert_eq!(server_login(&ctx, A), None, "signed out");

        keep_server_login(&ctx, A, &token);
        keep_server_login(&ctx, B, &token);
        forget_origin(&ctx, A);
        assert_eq!(server_login(&ctx, A), None, "removed");
        assert!(server_login(&ctx, B).is_some(), "only the removed server");

        keep_server_login(&ctx, A, &token);
        forget_all(&ctx);
        assert_eq!(load_server(ctx.secrets(), A, ctx.now_ms()), None, "turned off");
        assert_eq!(load_server(ctx.secrets(), B, ctx.now_ms()), None);
        assert!(read_server_index(ctx.secrets()).is_empty(), "nothing left behind");
    }

    #[test]
    fn an_expired_servers_last_login_is_deleted_rather_than_handed_out() {
        let ctx = InMemoryRuntimeContext::new();
        keep_server_login(&ctx, A, &jwt(ctx.now_ms() / 1000 + 60));
        ctx.advance_ms(61_000);
        assert_eq!(server_login(&ctx, A), None);
        assert!(read_server_index(ctx.secrets()).is_empty());
        assert!(ctx.secrets().get(SecretScope::Deployment(A), SERVER_SLOT).unwrap().is_none());
    }

    #[test]
    fn nothing_is_kept_or_read_while_the_setting_is_off() {
        let ctx = InMemoryRuntimeContext::new();
        let token = fresh_jwt(&ctx);
        keep_server_login(&ctx, A, &token);
        set_keep(&ctx, false);
        assert_eq!(server_login(&ctx, A), None, "off: not read");
        assert!(!keep_server_login(&ctx, B, &token), "off: not kept");
        set_keep(&ctx, true);
        assert_eq!(server_login(&ctx, B), None);
    }

    #[test]
    fn an_oversized_token_is_not_kept_as_a_servers_last_login() {
        let store = InMemorySecretStore::new();
        assert!(!save_server(&store, A, &"x".repeat(MAX_TOKEN_BYTES + 1), NOW));
        assert!(read_server_index(&store).is_empty());
    }

    /// The restore's sweep keeps only the window slots the session refers to; the server slot is not
    /// one of them and survives it — which is what a restart goes through — and is not in the window
    /// index to be leaked by it either.
    #[test]
    fn a_servers_last_login_survives_the_restores_sweep() {
        let store = InMemorySecretStore::new();
        let token = jwt(NOW / 1000 + 3600);
        assert!(save_server(&store, A, &token, NOW));
        let window = new_ref();
        save(&store, A, &window, &token, NOW);
        sweep(&store, &[], None);
        assert_eq!(load(&store, A, &window, NOW), None);
        assert_eq!(load_server(&store, A, NOW).as_deref(), Some(token.as_str()));
        assert!(read_index(&store).is_empty());
    }

    /// Stored like a window slot: saved under one origin, handed back only to that origin, whatever
    /// scope it is read from.
    #[test]
    fn a_server_slot_saved_under_another_origin_is_not_handed_out() {
        let store = InMemorySecretStore::new();
        let planted = serde_json::to_string(&Slot {
            token: "b-token".into(),
            origin: B.into(),
            saved_at: NOW,
            exp: NOW + 1000,
        })
        .unwrap();
        store.put(SecretScope::Deployment(A), SERVER_SLOT, &planted).unwrap();
        assert_eq!(load_server(&store, A, NOW), None);
    }
}
