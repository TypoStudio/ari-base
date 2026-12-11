//! The loopback transport (RLY-2-5) — the `/v1` HTTP surface a browser on this machine talks to.
//!
//! Decision D2 fixes the shape: HTTP/1.1 on `127.0.0.1` (and `::1` when configured), one default
//! port with a fallback, no TLS, and every piece of business data inside the D1 encrypted envelope
//! rather than protected by the transport. Design §6 fixes what the server has to refuse before it
//! looks at a request at all, and D8 fixes the one rule that runs through the whole module: **a
//! connection session is bound to one `deploymentId`, and the request `Origin` must equal it.**
//!
//! - [`guard`] — everything checked before a handler runs: `Host`, `Origin`, the session binding,
//!   CORS preflight, method/route, content type, body size, rate.
//! - [`session`] — the authenticated key exchange (`/v1/connections/challenge` → `/open`) and the
//!   session table the guard resolves `X-Agent-Session` against.
//! - [`envelope`] — `Frame` in, sealed [`OuterEnvelope`](crate::crypto::frame::OuterEnvelope) out.
//! - [`local`] — the listener, the routes, and the handle the app keeps in managed state.
//!
//! ## Why `hyper` here and `tiny_http` in the spike
//!
//! `desktop/spike/loopback/server` picked `tiny_http` because the thing being measured was the
//! browser, the whole crate tree was five dependencies, and it had no runtime to fit into. This
//! module is inside the app, which already runs tokio (`rt-multi-thread`, and `reqwest`/`tauri`
//! both pull hyper in regardless), so `hyper 1` + `hyper-util` adds no new async runtime and no new
//! transitive tree — and RLY-2-7 needs a streaming response body (`/…/events?after=`), which a
//! thread-per-request server can only answer by holding a thread per attached browser.

pub mod envelope;
pub mod guard;
pub mod local;
/// The `/v1` routes that answer from the store (RLY-2-7): capabilities, conversations, events,
/// permission answers.
pub mod routes;
pub mod session;

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::OptionalExtension;

use crate::storage::Storage;

pub use guard::{
    Guard, GuardConfig, RateConfig, Route, ATTACHMENT_MAX_BODY_BYTES, DEFAULT_MAX_BODY_BYTES,
};
pub use local::{
    start, FeatureRouteAnswer, FeatureRouteRequest, FeatureRoutes, LocalTransport, LocalTransportConfig,
    LocalTransportHandle, LocalTransportInfo, RelayRefused, DEFAULT_PORT,
};
pub use session::{
    ApprovedBrowser, ApprovedBrowsers, Session, SessionRegistry, StoredBrowsers, WindowApproval, WindowApprovalRefused,
};

/// Which servers the user paused, shared between the tray, the guard and the command core
/// (RLY-5-4).
///
/// One object rather than a copy per surface: a pause has to be answered identically by the HTTP
/// guard (503) and by the command core (`command.rejected{paused}`), and two tables are two chances
/// to resume one of them and not the other. [`crate::auth::lifecycle::Lifecycle`] is the only
/// writer — it lives here rather than in `auth` so the transport keeps its own dependency direction
/// (design §6: the transport takes the clock and the dedupe store from the app, nothing else).
///
/// `all` is kept apart from the per-server set on purpose: 전체 can be lifted without having to
/// remember which servers were paused on their own, which is the same reason
/// [`crate::state::AppState::paused_all`] is a separate field.
#[derive(Default)]
pub struct PausedDeployments {
    all: AtomicBool,
    ids: Mutex<HashSet<String>>,
}

impl PausedDeployments {
    pub fn new() -> PausedDeployments {
        PausedDeployments::default()
    }

    /// Whether new requests and new turns of this server are refused.
    pub fn is_paused(&self, deployment_id: &str) -> bool {
        if self.all.load(Ordering::SeqCst) {
            return true;
        }
        self.ids
            .lock()
            .map(|ids| ids.contains(deployment_id))
            .unwrap_or(false)
    }

    /// Pauses or resumes one server. Resuming while 전체 is on lifts 전체 as well — the same rule
    /// `AppState::set_paused` follows, so the menu's check marks and this table cannot disagree.
    pub fn set(&self, deployment_id: &str, paused: bool) {
        if let Ok(mut ids) = self.ids.lock() {
            if paused {
                ids.insert(deployment_id.to_string());
            } else {
                ids.remove(deployment_id);
            }
        }
        if !paused {
            self.all.store(false, Ordering::SeqCst);
        }
    }

    /// The 전체 toggle. Clears the per-server set, because resuming everything must not leave a
    /// server paused by a flag nobody can see any more.
    pub fn set_all(&self, paused: bool) {
        self.all.store(paused, Ordering::SeqCst);
        if let Ok(mut ids) = self.ids.lock() {
            ids.clear();
        }
    }

    pub fn all_paused(&self) -> bool {
        self.all.load(Ordering::SeqCst)
    }
}

/// The two things the transport needs from the rest of the app.
///
/// Deliberately *not* [`RuntimeContext`](crate::runtime::RuntimeContext): the transport only wants
/// the clock and the de-duplication store, and taking the whole context would tie this module to
/// every runtime module still being ported. It also means a test can drive a real bound listener
/// without building an app.
pub trait TransportHost: Send + Sync {
    /// Wall clock, milliseconds since the Unix epoch. What `expiresAtMs` is compared against and
    /// what a session's idle timer is measured with.
    fn now_ms(&self) -> u64;

    /// Whether the protected store is open. `false` makes every `/v1/*` route except `/v1/health`
    /// answer 503 — design §7.2, the app does not fall back to running without it.
    fn storage_ready(&self) -> bool;

    /// The §5 step 5 question: has `(deploymentId, commandId)` already been handled?
    ///
    /// Records the pair when the answer is no, so the next delivery of the same command finds it.
    /// The recorded *result* is RLY-2-6's job; this only reserves the tuple.
    fn command_seen(
        &self,
        deployment_id: &str,
        command_id: &str,
        conversation_id: &str,
        client_request_id: &str,
    ) -> bool;

    /// Whether this server's connection is paused (RLY-5-4). Every session-bound request of a
    /// paused server is answered `503` with an empty body; `GET /v1/health` carries no session and
    /// keeps answering, which is what lets a browser tell "paused" from "the app is gone".
    ///
    /// Defaulted to `false` so a host that knows nothing about pausing — every test whose subject
    /// is something else — behaves exactly as it did before.
    fn is_paused(&self, _deployment_id: &str) -> bool {
        false
    }

    /// Whether this computer still answers `deployment_id`'s sessions at all (P2 verify T-2): asked
    /// by the guard on every request, on the socket and through the window relay alike, so a session
    /// of an origin that is no longer trusted is refused on its next request even before anything
    /// revoked it. No default: every host says which rule it answers with.
    fn deployment_live(&self, deployment_id: &str) -> bool;

    /// Whether a session acting as `principal` (`ApprovedBrowser::principal`) on a live
    /// `deployment_id` is still served: the app's own account always, a server account only while
    /// the app's feature holds that account's connection (`ServerTrust::holds`, security review L2).
    /// Asked by the guard on every session-bound request, so a window approval's session is held to
    /// its account on the socket as well as through the window relay. Defaulted to yes for a host
    /// whose tests are about something else; the app's host answers with [`account_live`].
    fn account_live(&self, deployment_id: &str, principal: &str) -> bool {
        let _ = (deployment_id, principal);
        true
    }
}

/// The rule [`TransportHost::account_live`] answers with in the app: the app's own account
/// (`origins::LOCAL_ACCOUNT` — T1, T2) always, any other only while `server_holds` says so.
pub fn account_live(deployment_id: &str, principal: &str, server_holds: &dyn Fn(&str, &str) -> bool) -> bool {
    principal == crate::runtime::origins::LOCAL_ACCOUNT || server_holds(deployment_id, principal)
}

/// Answers whether the app's feature holds one account's connection to an origin (T3).
pub type AccountLiveness = Arc<dyn Fn(&str, &str) -> bool + Send + Sync>;

/// Answers whether the Standalone server this app runs is live on an origin right now.
pub type StandaloneLiveness = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// The one rule [`TransportHost::deployment_live`] answers with: the app's own bundled page (T1) is
/// always this app's, and any other origin only while it is the running Standalone server's (T2,
/// `standalone::is_live_origin`) or one the app's feature holds a connection to (T3,
/// `shell::server_trust::ServerTrust::live`). Every other origin has no session to serve.
pub fn deployment_live(
    deployment_id: &str,
    standalone_live: &dyn Fn(&str) -> bool,
    server_live: &dyn Fn(&str) -> bool,
) -> bool {
    deployment_id == crate::runtime::origins::BUNDLED_ORIGIN
        || standalone_live(deployment_id)
        || server_live(deployment_id)
}

/// Wall clock helper, so the two hosts agree on what "now" means.
pub fn wall_clock_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// The host the app runs: the clock plus the `commands` table of the protected store.
///
/// Takes the storage slot rather than the `RuntimeContext` so that this file compiles against
/// RLY-1-2 alone. `None` in the slot is the credential-store failure — [`storage_ready`] answers
/// `false` and the guard turns it into 503.
///
/// [`storage_ready`]: TransportHost::storage_ready
pub struct StorageHost {
    slot: Arc<Mutex<Option<Storage>>>,
    pauses: Arc<PausedDeployments>,
    standalone_live: StandaloneLiveness,
    server_live: StandaloneLiveness,
    server_holds: AccountLiveness,
}

impl StorageHost {
    pub fn new(slot: Arc<Mutex<Option<Storage>>>) -> StorageHost {
        StorageHost {
            slot,
            pauses: Arc::new(PausedDeployments::new()),
            // Until `lib.rs` says how to ask, no origin is the Standalone server's: an unwired host
            // serves the bundled page only (fail closed).
            standalone_live: Arc::new(|_: &str| false),
            // The same until the app's feature says which servers it holds (T3).
            server_live: Arc::new(|_: &str| false),
            // No server account is held until the feature says so.
            server_holds: Arc::new(|_: &str, _: &str| false),
        }
    }

    /// How to ask whether the app's feature holds one account's connection to an origin (T3,
    /// `shell::server_trust::ServerTrust::holds`).
    pub fn with_account_liveness(mut self, server_holds: AccountLiveness) -> StorageHost {
        self.server_holds = server_holds;
        self
    }

    /// How to ask whether an origin is the running Standalone server's (`standalone::is_live_origin`).
    pub fn with_standalone_liveness(mut self, standalone_live: StandaloneLiveness) -> StorageHost {
        self.standalone_live = standalone_live;
        self
    }

    /// How to ask whether the app's feature holds a connection to an origin (T3,
    /// `shell::server_trust::ServerTrust::live`).
    pub fn with_server_liveness(mut self, server_live: StandaloneLiveness) -> StorageHost {
        self.server_live = server_live;
        self
    }

    /// Shares the app's pause table with the guard (RLY-5-4). A builder rather than a `new`
    /// parameter because the loopback transport is started before the lifecycle coordinator exists,
    /// and a host with no table simply never reports a pause.
    pub fn with_pauses(mut self, pauses: Arc<PausedDeployments>) -> StorageHost {
        self.pauses = pauses;
        self
    }
}

impl TransportHost for StorageHost {
    fn now_ms(&self) -> u64 {
        wall_clock_ms()
    }

    fn is_paused(&self, deployment_id: &str) -> bool {
        self.pauses.is_paused(deployment_id)
    }

    fn deployment_live(&self, deployment_id: &str) -> bool {
        deployment_live(deployment_id, self.standalone_live.as_ref(), self.server_live.as_ref())
    }

    fn account_live(&self, deployment_id: &str, principal: &str) -> bool {
        account_live(deployment_id, principal, self.server_holds.as_ref())
    }

    fn storage_ready(&self) -> bool {
        self.slot
            .lock()
            .map(|guard| guard.is_some())
            .unwrap_or(false)
    }

    fn command_seen(
        &self,
        deployment_id: &str,
        command_id: &str,
        conversation_id: &str,
        client_request_id: &str,
    ) -> bool {
        let guard = match self.slot.lock() {
            Ok(guard) => guard,
            Err(_) => return false,
        };
        let storage = match guard.as_ref() {
            Some(storage) => storage,
            None => return false,
        };
        let conn = storage.conn();

        let already = conn
            .query_row(
                "SELECT 1 FROM commands WHERE origin = ?1 AND command_id = ?2",
                rusqlite::params![deployment_id, command_id],
                |_| Ok(()),
            )
            .optional()
            .unwrap_or(None)
            .is_some();
        if already {
            return true;
        }

        // TODO(RLY-2-6): the command core owns `state` and `result_blob`, and answers a duplicate
        // with the recorded result instead of a fresh acceptance. Until then the row exists only
        // so the pair is reserved across a restart.
        let recorded = conn.execute(
            "INSERT INTO commands
                 (origin, command_id, conversation_id, client_request_id, received_at, state)
             VALUES (?1, ?2, ?3, ?4, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), 'received')",
            rusqlite::params![deployment_id, command_id, conversation_id, client_request_id],
        );
        if let Err(e) = recorded {
            // The foreign key on `deployments` is the expected failure when the origin has no row
            // (an app window's attach writes it, `origins::ensure_origin`). Logged without the ids' contents so the line carries no business data.
            eprintln!("[relay] command dedupe not recorded: {e}");
        }
        false
    }
}

/// The host the tests run, and the one the app falls back to when there is no store.
///
/// The clock is settable, which is what makes "expired session" and "expired frame" deterministic
/// rather than a sleep.
pub struct InMemoryHost {
    now_ms: AtomicU64,
    ready: AtomicBool,
    seen: Mutex<HashSet<(String, String)>>,
    pauses: Arc<PausedDeployments>,
    /// `None`: every deployment is live. The tests' origins are web servers this build never
    /// attaches (the T3 seam) and their subject is something else; a test about liveness sets the
    /// rule the app runs with [`with_standalone_liveness`](InMemoryHost::with_standalone_liveness).
    standalone_live: Option<StandaloneLiveness>,
    /// `None`: every account is live. A test about the per-account rule sets it with
    /// [`with_account_liveness`](InMemoryHost::with_account_liveness).
    server_holds: Option<AccountLiveness>,
}

impl InMemoryHost {
    /// A ready host whose clock starts at the real wall clock, so protocol timestamps built by a
    /// caller line up without any arrangement.
    pub fn new() -> InMemoryHost {
        InMemoryHost {
            now_ms: AtomicU64::new(wall_clock_ms()),
            ready: AtomicBool::new(true),
            seen: Mutex::new(HashSet::new()),
            pauses: Arc::new(PausedDeployments::new()),
            standalone_live: None,
            server_holds: None,
        }
    }

    /// Answers [`TransportHost::account_live`] with the app's rule, [`account_live`].
    pub fn with_account_liveness(mut self, server_holds: AccountLiveness) -> InMemoryHost {
        self.server_holds = Some(server_holds);
        self
    }

    /// Answers [`TransportHost::deployment_live`] with the app's rule, [`deployment_live`].
    pub fn with_standalone_liveness(mut self, standalone_live: StandaloneLiveness) -> InMemoryHost {
        self.standalone_live = Some(standalone_live);
        self
    }

    /// A host that reports the protected store as unusable.
    pub fn unavailable() -> InMemoryHost {
        let host = InMemoryHost::new();
        host.ready.store(false, Ordering::SeqCst);
        host
    }

    /// The same table the app shares with its lifecycle coordinator, so a test can pause through
    /// the real coordinator and see the real 503 (RLY-5-4).
    pub fn with_pauses(mut self, pauses: Arc<PausedDeployments>) -> InMemoryHost {
        self.pauses = pauses;
        self
    }

    /// The pause table this host answers from, for a test that pauses directly.
    pub fn pauses(&self) -> &Arc<PausedDeployments> {
        &self.pauses
    }

    pub fn set_now_ms(&self, now_ms: u64) {
        self.now_ms.store(now_ms, Ordering::SeqCst);
    }

    pub fn advance_ms(&self, delta_ms: u64) {
        self.now_ms.fetch_add(delta_ms, Ordering::SeqCst);
    }

    /// How many distinct `(deploymentId, commandId)` pairs have been recorded.
    pub fn seen_count(&self) -> usize {
        self.seen.lock().expect("dedupe lock").len()
    }
}

impl Default for InMemoryHost {
    fn default() -> Self {
        InMemoryHost::new()
    }
}

impl TransportHost for InMemoryHost {
    fn now_ms(&self) -> u64 {
        self.now_ms.load(Ordering::SeqCst)
    }

    fn deployment_live(&self, deployment_id: &str) -> bool {
        self.standalone_live
            .as_ref()
            .is_none_or(|live| deployment_live(deployment_id, live.as_ref(), &|_: &str| false))
    }

    fn account_live(&self, deployment_id: &str, principal: &str) -> bool {
        self.server_holds
            .as_ref()
            .is_none_or(|holds| account_live(deployment_id, principal, holds.as_ref()))
    }

    fn is_paused(&self, deployment_id: &str) -> bool {
        self.pauses.is_paused(deployment_id)
    }

    fn storage_ready(&self) -> bool {
        self.ready.load(Ordering::SeqCst)
    }

    fn command_seen(
        &self,
        deployment_id: &str,
        command_id: &str,
        _conversation_id: &str,
        _client_request_id: &str,
    ) -> bool {
        let mut seen = self.seen.lock().expect("dedupe lock");
        // D8: the tuple, never the command id alone.
        !seen.insert((deployment_id.to_string(), command_id.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::secrets::InMemorySecretStore;

    #[test]
    fn the_in_memory_host_deduplicates_per_deployment() {
        let host = InMemoryHost::new();

        assert!(!host.command_seen("https://a.test", "cmd_1", "conv_1", "req_1"));
        assert!(host.command_seen("https://a.test", "cmd_1", "conv_1", "req_1"));
        // Same command id on another server is a different command (D8).
        assert!(!host.command_seen("https://b.test", "cmd_1", "conv_1", "req_1"));
        assert_eq!(host.seen_count(), 2);
    }

    #[test]
    fn the_storage_host_deduplicates_across_a_restart() {
        let dir = tempfile::tempdir().expect("temp dir");
        let secrets = InMemorySecretStore::new();

        let register = |storage: &Storage| {
            storage
                .conn()
                .execute(
                    "INSERT OR IGNORE INTO origins (origin, label, trust_kind, added_at)
                     VALUES ('https://a.test', 'A', 'server', '2026-09-12T00:00:00Z')",
                    [],
                )
                .expect("register deployment");
        };

        {
            let storage = Storage::open_in(dir.path(), &secrets).expect("open");
            register(&storage);
            let host = StorageHost::new(Arc::new(Mutex::new(Some(storage))));
            assert!(host.storage_ready());
            assert!(!host.command_seen("https://a.test", "cmd_1", "conv_1", "req_1"));
            assert!(host.command_seen("https://a.test", "cmd_1", "conv_1", "req_1"));
        }

        // §7.3: "수신 순번과 처리한 명령 ID는 재시작 후에도 유지한다".
        let storage = Storage::open_in(dir.path(), &secrets).expect("reopen");
        let host = StorageHost::new(Arc::new(Mutex::new(Some(storage))));
        assert!(host.command_seen("https://a.test", "cmd_1", "conv_1", "req_1"));
        assert!(!host.command_seen("https://a.test", "cmd_2", "conv_1", "req_2"));
    }

    #[test]
    fn a_closed_store_is_reported_rather_than_worked_around() {
        let host = StorageHost::new(Arc::new(Mutex::new(None)));
        assert!(!host.storage_ready());
        assert!(!InMemoryHost::unavailable().storage_ready());
    }
}
