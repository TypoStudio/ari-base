//! The seam the ported runtime is written against (RLY-1-3).
//!
//! `desktop/src-tauri/src/` reaches for `AppHandle`, `WebviewWindow`, `servers::emit_to_server` and
//! `config::*_path` directly. None of those exist in a tray-resident app with no window, so the
//! modules ported in RLY-1-4/1-5 take a `&dyn RuntimeContext` instead and this file is the whole
//! list of what they are allowed to ask the app for. Anything not here is not portable.
//!
//! Three traits, per `docs/relay-port-inventory.md` §2: `RuntimeContext` (events, paths, storage,
//! the deployment's tracker token), [`SecretStore`] (already in `storage::secrets`, RLY-1-2) and
//! [`NativeUi`](super::native::NativeUi) (the questions only the machine in front of the user can
//! answer).
//!
//! D8 runs through all of it: every server-scoped capability takes a `deployment_id`, and nothing
//! app-scoped accepts one. That is what keeps server A's events, files and secrets away from
//! server B.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crate::storage::secrets::{SecretScope, SecretStore, NAME_LOGIN_TOKEN};
use crate::storage::{Storage, StorageError};

use super::events::{EventSink, RuntimeEvent};
use super::native::NativeUi;

/// The open store, shared between the Tauri managed state and whoever holds the context.
///
/// `Storage` owns a `rusqlite::Connection`, which is `Send` but not `Sync`, so it cannot simply be
/// put in an `Arc` behind a `Send + Sync` trait. The `Mutex` is what makes the context shareable,
/// and `None` is the RLY-1-2 case where the credential store refused the key — see
/// [`RuntimeContext::storage`].
pub type SharedStorageSlot = Arc<Mutex<Option<Storage>>>;

/// Who an event is for. Replaces `servers::emit_to_server`'s window labels: a label was only ever a
/// stand-in for "a subscriber attached to this origin", and in the relay the origin *is* the
/// `deploymentId`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EventScope {
    /// The app itself — tray and settings. Never carries a fact about one server (D8), because
    /// every remote transport would then forward it to every server.
    App,
    /// Everything attached to one deployment server. The old `emit_to_server`.
    Deployment(String),
    /// One conversation of one server. The only scope that is persisted, because the protocol
    /// replays a conversation from `events.seq` (design §8).
    Conversation {
        deployment_id: String,
        conversation_id: String,
    },
}

impl EventScope {
    /// The server this event belongs to, or `None` for app-wide events.
    pub fn deployment_id(&self) -> Option<&str> {
        match self {
            EventScope::App => None,
            EventScope::Deployment(id) => Some(id.as_str()),
            EventScope::Conversation { deployment_id, .. } => Some(deployment_id.as_str()),
        }
    }
}

/// A file belonging to the whole app. Inventory §2(b), "앱 공용" rows.
///
/// `device-id.json` from the desktop app is deliberately absent: the `deviceId` is derived from the
/// device identity key (`shell::agent_window::local_device_id`), and the machine's own opaque id is
/// `Storage::install_id`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppFile {
    /// The runner catalogue. App-wide on purpose — design §2.1, "러너 비밀 값은 어느 서버에도
    /// 보내지 않는다".
    Runners,
    /// `settings.json`, the desktop app's shape. Read through [`RuntimeContext::default_cwd`].
    Settings,
    /// The app's own log. A tray app has no console the user can look at.
    Log,
}

/// A file belonging to one origin (plan P3 §3.1).
///
/// Kept as an enum rather than free path functions so that moving any of these into SQLite later
/// changes this file only — an `OriginFile` is a `WHERE origin = ?` waiting to happen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OriginFile {
    /// `sessions/index.json`.
    SessionsIndex,
    /// `scratch/` — the directories a single run makes and removes when it is over: a one-shot
    /// turn's output (`oneshot`), a `runners.ask` question's folder (`runner_ask`). Each run names
    /// its own with a fresh UUID; nothing here outlives the run that made it (security review S-18).
    Scratch,
    /// The root of this server's attachment store (RLY-3-5). One directory per conversation hangs
    /// off it; `attachments.rs` joins the two encoded segments.
    ///
    /// Inside the app data directory on purpose — design §3 is that a browser's file is *uploaded*
    /// before it can be used, and a project checkout is not a scratch area for bytes that arrived
    /// over the wire. Nothing here is ever written into a workspace root.
    Attachments,
}

/// Directory under the app data dir that every origin's files hang off (`deployments/` before the
/// protocol v2 restart; a development machine may still have that one, unread).
pub const ORIGINS_DIR: &str = "origins";

/// Something the app could not give the runtime.
#[derive(Debug)]
pub enum RuntimeError {
    /// There is no open database: the OS credential store could not produce the storage key, so
    /// `AppState::protected_store_unavailable` is set and every command is refused (design §7.2 —
    /// no plaintext fallback). The context is still built, so callers get this error rather than a
    /// panic or a missing state entry.
    StorageUnavailable,
    Storage(StorageError),
}

impl std::fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RuntimeError::StorageUnavailable => {
                write!(f, "보호 저장소 사용 불가 — 명령 거부 중")
            }
            RuntimeError::Storage(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for RuntimeError {}

impl From<StorageError> for RuntimeError {
    fn from(e: StorageError) -> Self {
        RuntimeError::Storage(e)
    }
}

/// A borrowed, open [`Storage`].
///
/// The store sits behind a `Mutex` because its SQLite connection is not `Sync`, so `&Storage`
/// cannot be handed out directly. This guard is the smaller of the two changes that would make the
/// borrow work — the alternative, a `with_storage(&self, f: &mut dyn FnMut(&Storage))` callback,
/// turns every call site into a closure and loses `?`.
///
/// It holds the lock for as long as it lives, so it must not be kept across an `.await`: the
/// runtime's async call sites should take it, use it, and drop it inside one statement.
pub struct StorageRef<'a>(MutexGuard<'a, Option<Storage>>);

impl std::ops::Deref for StorageRef<'_> {
    type Target = Storage;

    fn deref(&self) -> &Storage {
        // `lock_storage` is the only constructor and it rejects `None` first.
        self.0.as_ref().expect("StorageRef holds an open store")
    }
}

/// Takes the storage lock, refusing when the store was never opened.
pub fn lock_storage(slot: &SharedStorageSlot) -> Result<StorageRef<'_>, RuntimeError> {
    let guard = slot.lock().expect("storage lock");
    if guard.is_none() {
        return Err(RuntimeError::StorageUnavailable);
    }
    Ok(StorageRef(guard))
}

/// Everything a ported runtime module may ask of the app.
///
/// The methods with bodies are the ones every implementation must answer identically — a test
/// context that emitted differently from the real one would not be testing anything. What is left
/// abstract is only where the answer genuinely differs: the data directory, the credential store,
/// the database handle, and who gets asked a native question.
pub trait RuntimeContext: Send + Sync {
    // ---------- implementation-specific ----------

    /// The in-process fan-out. Transports (loopback, remote) subscribe here.
    fn events(&self) -> &EventSink;

    fn app_file(&self, f: AppFile) -> PathBuf;

    fn origin_file(&self, deployment_id: &str, f: OriginFile) -> PathBuf;

    fn secrets(&self) -> &dyn SecretStore;

    /// The open store, or [`RuntimeError::StorageUnavailable`] when the credential store refused.
    fn storage(&self) -> Result<StorageRef<'_>, RuntimeError>;

    /// The questions that can only be answered at the machine — see [`NativeUi`].
    fn ui(&self) -> &dyn NativeUi;

    // ---------- same for everyone ----------

    /// Records a `Conversation`-scoped event and hands every matching subscriber a copy.
    ///
    /// `App` and `Deployment` events are fanned out but not stored: they describe the app or a
    /// connection, not a conversation's transcript, and the protocol has no cursor to replay them
    /// from. A conversation event that cannot be stored is still delivered live — dropping it as
    /// well would leave an attached browser with nothing at all — and the gap shows up as a missing
    /// `seq` on the next reconnect, which is exactly the case design §8 already covers.
    fn emit(&self, scope: EventScope, name: &str, payload: serde_json::Value) {
        let mut seq = None;
        if let EventScope::Conversation {
            deployment_id,
            conversation_id,
        } = &scope
        {
            let bytes = serde_json::to_vec(&payload).unwrap_or_else(|_| b"null".to_vec());
            match self
                .storage()
                .and_then(|s| {
                    s.append_event(deployment_id, conversation_id, name, &bytes)
                        .map_err(RuntimeError::from)
                }) {
                Ok(n) => seq = Some(n),
                Err(e) => eprintln!("[relay] event {name} not recorded: {e}"),
            }
        }
        self.events().publish(RuntimeEvent {
            scope,
            name: name.to_string(),
            payload,
            seq,
        });
    }

    /// The configured working directory for conversations started without one.
    ///
    /// Hoisted here out of `sandbox::default_roots`, which reads it through
    /// `sessions::load_settings` today. That back-reference is the one edge that would force
    /// RLY-1-4 and RLY-1-5 to be done in sequence (inventory §3); going through the context breaks
    /// it. `deployment_id` is accepted because D8 lists the mapping side of this as server-scoped,
    /// but the setting itself is app-wide, so today every server gets the same answer.
    ///
    /// Read from its sealed row ([`stored_default_cwd`]), not the settings file (S-47). Takes the
    /// storage lock: not for a caller that holds it.
    fn default_cwd(&self, deployment_id: &str) -> Option<PathBuf> {
        let _ = deployment_id;
        stored_default_cwd(self).ok().flatten().map(PathBuf::from)
    }

    /// The tool host this origin's conversations get right now (plan P4 §1.4), or none.
    ///
    /// The app's decision alone: no protocol message names a tool target. `None` by default; the app
    /// answers the live standalone's host for the bundled screen and for that standalone's own
    /// origin (lane H), the test context answers what a test scripted, and a fork's context answers
    /// its own host — Ari Deck's entry point. Asked at every use, never stored on a conversation.
    fn tool_host(&self, deployment_id: &str) -> Option<std::sync::Arc<dyn super::toolhost::ToolHost>> {
        let _ = deployment_id;
        None
    }

    /// How a conversation of this origin with this `context` must run (`feature::SessionRule`).
    /// The default for every origin by default; the app answers its feature's rule for its own
    /// screens' conversations and the default for every other origin, the test context what a test
    /// set. Asked at every launch with the context read back from the store, never kept.
    fn session_rule(&self, deployment_id: &str, context: Option<&super::protocol::ConversationContext>) -> crate::feature::SessionRule {
        let _ = (deployment_id, context);
        crate::feature::SessionRule::default()
    }

    /// How a conversation of this origin reads an attached document as text
    /// (`feature::AttachmentText`), beyond the base's plain text. `None` by default; the app answers
    /// its feature's for its own screens' conversations only, the test context what a test set.
    fn attachment_text(&self, deployment_id: &str) -> Option<crate::feature::AttachmentText> {
        let _ = deployment_id;
        None
    }

    /// Whether `deployment_id` is the origin of the Standalone server this app runs right now, and
    /// not stopping (T2, `standalone::is_live_origin`). What lets a Standalone origin hold the app's
    /// own screens' baseline (`permissions::baseline`). `false` by default: a context that runs no
    /// such server has no live T2 origin.
    fn standalone_live(&self, deployment_id: &str) -> bool {
        let _ = deployment_id;
        false
    }

    /// Whether `account`'s connection to `deployment_id` still stands: the app's own account
    /// (`origins::LOCAL_ACCOUNT`) always, a server account only while the app's feature holds it
    /// (`ServerTrust::holds`, T3). What a grant of a server account is held to at every use
    /// (`permissions::elevation_of`, second security review L1), so the end of the connection ends
    /// the grant whether or not the feature told the base. Only the app's own account by default: a
    /// context with no servers has no other connected account.
    fn account_live(&self, deployment_id: &str, account: &str) -> bool {
        let _ = deployment_id;
        account == super::origins::LOCAL_ACCOUNT
    }

    /// The tracker credential of one account connected to that server (IST-75).
    ///
    /// Server- and account-scoped: the credential store entry is
    /// `deployment/<deploymentId>/login-token/<accountUserId>` under the brand's keychain service,
    /// which is what pairing files. There is no "the server's token" any more — several
    /// accounts can be connected to one server, and every caller names the one it acts as (a
    /// conversation's own account, a trigger connection's, a browser's).
    fn account_token(&self, deployment_id: &str, account_user_id: &str) -> Option<String> {
        self.secrets()
            .get(
                SecretScope::Deployment(deployment_id),
                &format!("{NAME_LOGIN_TOKEN}/{account_user_id}"),
            )
            .unwrap_or_else(|e| {
                eprintln!("[relay] account token unavailable: {e}");
                None
            })
    }

    /// Wall clock, milliseconds since the Unix epoch. What goes into a protocol field.
    ///
    /// Also what a **server-granted deadline** is compared against — `jobguard`'s job lease and
    /// `auth::lease`'s permission lease both read this, corrected by the offset the server's own
    /// timestamps reveal. The monotonic clock stops while the machine is suspended, so a laptop
    /// closed mid-session would come back with its deadline pushed out by however long the lid was
    /// shut, which is exactly when an unattended agent is least likely to be noticed.
    fn now_ms(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    }

    /// The monotonic clock. Design §8: "앱은 단조 시계와 여유 시간을 사용하여 만료 전에 관리
    /// 작업을 중단한다".
    ///
    /// The *local* half of that sentence: how often to look and when to renew (`auth::lease`'s
    /// renewal interval and tick). A wall-clock step — NTP correcting, a user fixing the date —
    /// must not turn into a burst of heartbeats or a skipped check. What the check then compares
    /// is [`now_ms`](RuntimeContext::now_ms); the two clocks answer two different questions.
    fn monotonic(&self) -> Instant {
        Instant::now()
    }
}

// ---------- path layout ----------

pub fn app_file_path(data_dir: &Path, f: &AppFile) -> PathBuf {
    match f {
        AppFile::Runners => data_dir.join("runners.json"),
        AppFile::Settings => data_dir.join("settings.json"),
        AppFile::Log => data_dir.join("relay.log"),
    }
}

/// `<data>/origins/<encoded origin>/`.
pub fn origin_dir(data_dir: &Path, deployment_id: &str) -> PathBuf {
    data_dir
        .join(ORIGINS_DIR)
        .join(encode_path_segment(deployment_id))
}

pub fn origin_file_path(data_dir: &Path, deployment_id: &str, f: &OriginFile) -> PathBuf {
    let dir = origin_dir(data_dir, deployment_id);
    match f {
        OriginFile::SessionsIndex => dir.join("sessions").join("index.json"),
        OriginFile::Scratch => dir.join("scratch"),
        OriginFile::Attachments => dir.join("attachments"),
    }
}

/// Turns an arbitrary identifier into one filesystem path component.
///
/// A `deploymentId` is a web origin — `https://issue.example-a.test`, `http://localhost:5173` —
/// which contains `/` and `:`, neither of which may appear in a path component (`:` is illegal on
/// Windows and means a stream there, `/` would silently create nesting). Percent-encoding keeps
/// the name readable and, more importantly, keeps it injective: two different origins cannot
/// produce the same directory, so one server can never read another's files.
///
/// A leading `.` is escaped too, which is what stops `.` and `..` — the only path-traversal
/// spellings that survive the rest of the table — from ever being emitted.
pub fn encode_path_segment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for (i, b) in raw.bytes().enumerate() {
        let plain = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.');
        if plain && !(i == 0 && b == b'.') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(hex_upper(b >> 4));
            out.push(hex_upper(b & 0x0f));
        }
    }
    out
}

fn hex_upper(nibble: u8) -> char {
    char::from_digit(nibble as u32, 16)
        .expect("nibble")
        .to_ascii_uppercase()
}

/// The `secrets` row (scope `app`) that holds `session.defaultCwd` (S-47). App-wide, like the
/// settings file it used to sit in in the clear: an absolute path names the user and their work.
pub const DEFAULT_CWD_SECRET: &str = "settings/defaultCwd";

/// `session.defaultCwd`, from its sealed row — after moving a plaintext one out of the settings file
/// ([`seal_plaintext_default_cwd`]). `None` when there is none or it is blank: the app decides.
pub fn stored_default_cwd<C: RuntimeContext + ?Sized>(ctx: &C) -> Result<Option<String>, RuntimeError> {
    seal_plaintext_default_cwd(ctx)?;
    let storage = ctx.storage()?;
    let value = crate::storage::sealed_secrets::get(&storage, "app", DEFAULT_CWD_SECRET).map_err(StorageError::from)?;
    Ok(value.filter(|v| !v.trim().is_empty()))
}

/// Seals `value` as `session.defaultCwd`; `None` or blank removes it.
pub fn store_default_cwd<C: RuntimeContext + ?Sized>(ctx: &C, value: Option<&str>) -> Result<(), RuntimeError> {
    let storage = ctx.storage()?;
    let stored = match value.map(str::trim).filter(|v| !v.is_empty()) {
        Some(value) => crate::storage::sealed_secrets::put(&storage, "app", DEFAULT_CWD_SECRET, value),
        None => crate::storage::sealed_secrets::delete(&storage, "app", DEFAULT_CWD_SECRET),
    };
    stored.map_err(|e| RuntimeError::Storage(e.into()))
}

/// Moves a `session.defaultCwd` that a build before S-47's fix (or a copied desktop settings file —
/// the shape is the desktop app's) left in the settings file into its sealed row, then takes it out
/// of the file. Once: the file no longer holds it afterwards. A blank one clears the setting, as it
/// meant. Answers whether there was one. Run at start-up and before every read.
pub fn seal_plaintext_default_cwd<C: RuntimeContext + ?Sized>(ctx: &C) -> Result<bool, RuntimeError> {
    let path = ctx.app_file(AppFile::Settings);
    let Ok(text) = std::fs::read_to_string(&path) else { return Ok(false) };
    let Ok(mut file) = serde_json::from_str::<serde_json::Value>(&text) else { return Ok(false) };
    let Some(session) = file.get_mut("session").and_then(|s| s.as_object_mut()) else { return Ok(false) };
    let Some(plain) = session.remove("defaultCwd") else { return Ok(false) };
    store_default_cwd(ctx, plain.as_str())?;
    let io = |e: std::io::Error| RuntimeError::Storage(StorageError::Io { path: path.clone(), source: e });
    // Write-then-rename, as `sessions::save_settings` writes this file.
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(&file).unwrap_or_default()).map_err(io)?;
    std::fs::rename(&tmp, &path).map_err(io)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_origins_get_distinct_filesystem_safe_directories() {
        let a = encode_path_segment("https://issue.example-a.test");
        let b = encode_path_segment("http://localhost:5173");

        assert_eq!(a, "https%3A%2F%2Fissue.example-a.test");
        assert_eq!(b, "http%3A%2F%2Flocalhost%3A5173");
        assert_ne!(a, b);

        for name in [&a, &b] {
            assert!(
                !name.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|']),
                "{name} still holds a character a path component may not contain"
            );
            assert!(name != "." && name != "..");
        }
    }

    #[test]
    fn encoding_cannot_be_talked_into_a_traversal() {
        assert_eq!(encode_path_segment(".."), "%2E.");
        assert_eq!(encode_path_segment("."), "%2E");
        assert_eq!(encode_path_segment("../../etc"), "%2E.%2F..%2Fetc");
        // Injective on the pieces that differ: an origin cannot be spelled two ways.
        assert_ne!(
            encode_path_segment("https://a.test"),
            encode_path_segment("https://a.test/")
        );
    }

    #[test]
    fn app_files_sit_at_the_top_and_origin_files_under_their_origin() {
        let data = PathBuf::from("/data");

        assert_eq!(
            app_file_path(&data, &AppFile::Runners),
            PathBuf::from("/data/runners.json")
        );
        assert_eq!(
            app_file_path(&data, &AppFile::Settings),
            PathBuf::from("/data/settings.json")
        );
        assert_eq!(
            app_file_path(&data, &AppFile::Log),
            PathBuf::from("/data/relay.log")
        );

        let id = "https://issue.example-a.test";
        let root = PathBuf::from("/data/origins/https%3A%2F%2Fissue.example-a.test");
        assert_eq!(
            origin_file_path(&data, id, &OriginFile::SessionsIndex),
            root.join("sessions/index.json")
        );
        assert_eq!(
            origin_file_path(&data, id, &OriginFile::Scratch),
            root.join("scratch")
        );

        // No app-scoped file may land inside a server's directory, and no two servers may share one.
        let other = origin_file_path(&data, "http://localhost:5173", &OriginFile::Scratch);
        assert_ne!(
            other,
            origin_file_path(&data, id, &OriginFile::Scratch)
        );
        assert!(!app_file_path(&data, &AppFile::Runners).starts_with(root));
    }

    #[test]
    fn event_scope_reports_the_server_it_belongs_to() {
        assert_eq!(EventScope::App.deployment_id(), None);
        assert_eq!(
            EventScope::Deployment("https://a.test".into()).deployment_id(),
            Some("https://a.test")
        );
        assert_eq!(
            EventScope::Conversation {
                deployment_id: "https://a.test".into(),
                conversation_id: "c1".into(),
            }
            .deployment_id(),
            Some("https://a.test")
        );
    }

    /// S-47. The default folder is a sealed row; one a settings file still holds in clear is moved
    /// into it at the first read and taken out of the file, which keeps its other keys.
    #[test]
    fn default_cwd_is_sealed_and_a_plaintext_one_moves_out_of_the_settings_file() {
        let ctx = crate::runtime::test_ctx::InMemoryRuntimeContext::new();
        let path = ctx.app_file(AppFile::Settings);
        assert_eq!(ctx.default_cwd("https://a.test"), None, "no file at all");

        std::fs::write(&path, r#"{"session":{"idleTimeoutMin":30}}"#).unwrap();
        assert_eq!(ctx.default_cwd("https://a.test"), None, "file without the key");

        std::fs::write(&path, r#"{"session":{"idleTimeoutMin":30,"defaultCwd":"/work/CANARY-cwd"},"device":{"name":"x"}}"#).unwrap();
        assert_eq!(ctx.default_cwd("https://a.test"), Some(PathBuf::from("/work/CANARY-cwd")), "moved, then read");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("CANARY-cwd"), "{text}");
        let file: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(file["session"]["idleTimeoutMin"], 30);
        assert_eq!(file["device"]["name"], "x");
        assert!(!seal_plaintext_default_cwd(&ctx).unwrap(), "once");
        assert_eq!(stored_default_cwd(&ctx).unwrap().as_deref(), Some("/work/CANARY-cwd"), "still there");

        std::fs::write(&path, r#"{"session":{"defaultCwd":"   "}}"#).unwrap();
        assert_eq!(ctx.default_cwd("https://a.test"), None, "blank means the app decides");

        store_default_cwd(&ctx, Some("/work/trees")).unwrap();
        std::fs::write(&path, "not json").unwrap();
        assert_eq!(ctx.default_cwd("https://a.test"), Some(PathBuf::from("/work/trees")), "the file is not read for it");
        store_default_cwd(&ctx, None).unwrap();
        assert_eq!(ctx.default_cwd("https://a.test"), None);
    }
}
