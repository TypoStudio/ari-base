//! An in-memory [`RuntimeContext`] for tests (RLY-1-3).
//!
//! Everything real except the app around it: a `tempfile` directory instead of the app data
//! directory, [`InMemorySecretStore`] instead of the keychain, a real `Storage` opened in that
//! directory, the real [`EventSink`], and a scripted [`NativeUi`] that answers whatever the test
//! queued. The trait's shared method bodies (`emit`, `default_cwd`, `account_token`) are the
//! ones the app runs, so a test that passes here is testing the shipped behaviour.
//!
//! `#[cfg(test)]`: this is a unit-test fixture, and the ported modules' tests live beside them.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use tempfile::TempDir;
use tokio::sync::mpsc::UnboundedReceiver;

use crate::storage::secrets::{InMemorySecretStore, RefusingSecretStore, SecretStore};
use crate::storage::Storage;

use super::context::{
    app_file_path, origin_file_path, lock_storage, AppFile, OriginFile, RuntimeContext,
    RuntimeError, SharedStorageSlot, StorageRef,
};
use super::events::{EventFilter, EventSink, RuntimeEvent};
use super::native::{NativeConfirm, NativeDecision, NativeUi};

pub struct InMemoryRuntimeContext {
    dir: TempDir,
    _documents: TempDir,
    secrets: InMemorySecretStore,
    storage: SharedStorageSlot,
    events: EventSink,
    ui: ScriptedNativeUi,
    /// An ordinary `EventFilter::All` subscription rather than a hook inside `emit`, so the
    /// recording goes through the same fan-out the app uses.
    recorder: Mutex<UnboundedReceiver<RuntimeEvent>>,
    /// Milliseconds added to the wall clock by [`advance_ms`](InMemoryRuntimeContext::advance_ms).
    ///
    /// An offset rather than a fixed instant, so a test that does not touch the clock still sees
    /// real timestamps and protocol `expiresAtMs` values a caller built by hand still line up.
    clock_offset_ms: AtomicI64,
    /// Whether [`secrets`](RuntimeContext::secrets) answers with [`RefusingSecretStore`].
    ///
    /// A switch rather than a second constructor because the case it stands for is a keychain that
    /// locks *while the app runs*: a test can store a runner, refuse, and check that the refusal
    /// left the earlier one alone. Design §7.2 has no plaintext fallback for either moment.
    refuse_secrets: std::sync::atomic::AtomicBool,
    /// What [`tool_host`](RuntimeContext::tool_host) answers, per origin (plan P4 §1.4). Empty: no
    /// origin has a host, as in the app with no standalone running.
    tool_hosts: Mutex<std::collections::HashMap<String, Arc<dyn crate::runtime::toolhost::ToolHost>>>,
    /// What [`session_rule`](RuntimeContext::session_rule) answers, per origin. Empty: the default.
    session_rules: Mutex<std::collections::HashMap<String, SessionRuleFn>>,
    /// What [`attachment_text`](RuntimeContext::attachment_text) answers, per origin. Empty: none.
    attachment_texts: Mutex<std::collections::HashMap<String, crate::feature::AttachmentText>>,
    /// What [`standalone_live`](RuntimeContext::standalone_live) answers yes for. Empty: no
    /// Standalone server is running, so a `standalone` origin is not the app's own (T2).
    live_standalone: Mutex<std::collections::HashSet<String>>,
    /// The (origin, account) pairs whose connection [`account_live`](RuntimeContext::account_live)
    /// answers ended. Empty: every account a test names is connected.
    ended_accounts: Mutex<std::collections::HashSet<(String, String)>>,
}

/// A test's session rule: the context in, the rule out.
pub type SessionRuleFn = Arc<dyn Fn(Option<&super::protocol::ConversationContext>) -> crate::feature::SessionRule + Send + Sync>;

impl InMemoryRuntimeContext {
    /// A context with an open store.
    pub fn new() -> Self {
        Self::build(true)
    }

    /// A context whose `storage()` refuses, standing in for the run where the credential store
    /// would not give up the key.
    pub fn without_storage() -> Self {
        Self::build(false)
    }

    fn build(with_storage: bool) -> Self {
        let dir = tempfile::tempdir().expect("temp dir");
        let documents = tempfile::tempdir().expect("documents dir");
        let secrets = InMemorySecretStore::new();
        let slot: SharedStorageSlot = if with_storage {
            let storage = Storage::open_in(dir.path(), &secrets).expect("open storage").with_documents_dir(documents.path().to_path_buf());
            Arc::new(Mutex::new(Some(storage)))
        } else {
            Arc::new(Mutex::new(None))
        };
        let events = EventSink::new();
        let recorder = Mutex::new(events.subscribe(EventFilter::All));
        InMemoryRuntimeContext {
            dir,
            _documents: documents,
            secrets,
            storage: slot,
            events,
            ui: ScriptedNativeUi::default(),
            recorder,
            clock_offset_ms: AtomicI64::new(0),
            refuse_secrets: std::sync::atomic::AtomicBool::new(false),
            tool_hosts: Mutex::new(std::collections::HashMap::new()),
            session_rules: Mutex::new(std::collections::HashMap::new()),
            attachment_texts: Mutex::new(std::collections::HashMap::new()),
            live_standalone: Mutex::new(std::collections::HashSet::new()),
            ended_accounts: Mutex::new(std::collections::HashSet::new()),
        }
    }

    /// Scripts [`tool_host`](RuntimeContext::tool_host) for one origin; `None` takes its host
    /// away, as a standalone that stopped would.
    pub fn set_tool_host(&self, deployment_id: &str, host: Option<Arc<dyn crate::runtime::toolhost::ToolHost>>) {
        let mut hosts = self.tool_hosts.lock().expect("tool hosts");
        match host {
            Some(host) => hosts.insert(deployment_id.to_string(), host),
            None => hosts.remove(deployment_id),
        };
    }

    /// Scripts [`session_rule`](RuntimeContext::session_rule) for one origin; `None` puts it back to
    /// the default.
    pub fn set_session_rule(&self, deployment_id: &str, rule: Option<SessionRuleFn>) {
        let mut rules = self.session_rules.lock().expect("session rules");
        match rule {
            Some(rule) => rules.insert(deployment_id.to_string(), rule),
            None => rules.remove(deployment_id),
        };
    }

    /// Scripts [`attachment_text`](RuntimeContext::attachment_text) for one origin; `None` takes it
    /// away.
    pub fn set_attachment_text(&self, deployment_id: &str, reader: Option<crate::feature::AttachmentText>) {
        let mut readers = self.attachment_texts.lock().expect("attachment readers");
        match reader {
            Some(reader) => readers.insert(deployment_id.to_string(), reader),
            None => readers.remove(deployment_id),
        };
    }

    /// Scripts [`standalone_live`](RuntimeContext::standalone_live) for one origin: `true` while it
    /// is the running Standalone server's, `false` once that server stopped.
    pub fn set_standalone_live(&self, deployment_id: &str, live: bool) {
        let mut origins = self.live_standalone.lock().expect("live standalone");
        if live {
            origins.insert(deployment_id.to_string());
        } else {
            origins.remove(deployment_id);
        }
    }

    /// Scripts [`account_live`](RuntimeContext::account_live) for one server account: `false` once
    /// its connection ended, `true` again when it is connected anew.
    pub fn set_account_live(&self, deployment_id: &str, account: &str, live: bool) {
        let mut ended = self.ended_accounts.lock().expect("ended accounts");
        let key = (deployment_id.to_string(), account.to_string());
        if live {
            ended.remove(&key);
        } else {
            ended.insert(key);
        }
    }

    /// From here on, the credential store refuses every read, write and delete.
    /// The store's slot, for a host that works on it as the app's in-app host does
    /// (`toolhost::app::AppToolHost`).
    pub fn storage_slot(&self) -> SharedStorageSlot {
        Arc::clone(&self.storage)
    }

    pub fn refuse_secrets(&self) {
        self.refuse_secrets.store(true, Ordering::SeqCst);
    }

    /// Closes and reopens the store over the same directory — what a restart does to it.
    ///
    /// The directory outlives the call (it belongs to this context), so everything that was
    /// written is still there and everything that was only in memory is gone. That is the
    /// difference a test about persistence is trying to observe.
    pub fn reopen_storage(&self) {
        let mut slot = self.storage.lock().expect("storage lock");
        *slot = None;
        *slot = Some(Storage::open_in(self.dir.path(), &self.secrets).expect("reopen storage"));
    }

    /// Moves this context's clock forward. What makes "the permission prompt expired" a statement
    /// rather than a sleep.
    pub fn advance_ms(&self, delta_ms: u64) {
        self.clock_offset_ms
            .fetch_add(delta_ms as i64, Ordering::SeqCst);
    }

    /// The stand-in for the app data directory.
    pub fn dir(&self) -> &Path {
        self.dir.path()
    }

    /// The events emitted since the last call, in order.
    pub fn drain_emitted(&self) -> Vec<RuntimeEvent> {
        let mut rx = self.recorder.lock().expect("recorder lock");
        let mut out = Vec::new();
        while let Ok(event) = rx.try_recv() {
            out.push(event);
        }
        out
    }

    pub fn ui_script(&self) -> &ScriptedNativeUi {
        &self.ui
    }

    pub fn secret_store(&self) -> &InMemorySecretStore {
        &self.secrets
    }

    /// Sets the default folder `default_cwd` reads — its sealed row (S-47).
    pub fn write_default_cwd(&self, cwd: &str) {
        super::context::store_default_cwd(self, Some(cwd)).expect("store the default folder");
    }

    /// Inserts the `origins` row every origin-scoped table hangs off. Events carry a foreign key to
    /// it, so a test that emits has to register the origin first, as the app does when a window
    /// attaches.
    ///
    /// Trust kind `standalone`: what the app attaches today (T1/T2) are its own screens — no
    /// `server` origin exists before T3 — and the default folder is theirs (Q2). A test about a
    /// `server` origin makes its row with `origins::ensure_origin`.
    pub fn register_deployment(&self, deployment_id: &str) {
        let storage = self.storage().expect("storage");
        storage
            .conn()
            .execute(
                "INSERT INTO origins (origin, label, trust_kind, added_at)
                 VALUES (?1, ?1, 'standalone', '2026-09-11T00:00:00.000Z')",
                rusqlite::params![deployment_id],
            )
            .expect("register deployment");
    }
}

impl Default for InMemoryRuntimeContext {
    fn default() -> Self {
        Self::new()
    }
}

impl RuntimeContext for InMemoryRuntimeContext {
    fn events(&self) -> &EventSink {
        &self.events
    }

    fn app_file(&self, f: AppFile) -> PathBuf {
        app_file_path(self.dir.path(), &f)
    }

    fn origin_file(&self, deployment_id: &str, f: OriginFile) -> PathBuf {
        origin_file_path(self.dir.path(), deployment_id, &f)
    }

    fn secrets(&self) -> &dyn SecretStore {
        if self.refuse_secrets.load(Ordering::SeqCst) {
            return &RefusingSecretStore;
        }
        &self.secrets
    }

    fn storage(&self) -> Result<StorageRef<'_>, RuntimeError> {
        lock_storage(&self.storage)
    }

    fn ui(&self) -> &dyn NativeUi {
        &self.ui
    }

    fn tool_host(&self, deployment_id: &str) -> Option<Arc<dyn crate::runtime::toolhost::ToolHost>> {
        self.tool_hosts.lock().expect("tool hosts").get(deployment_id).cloned()
    }

    fn session_rule(&self, deployment_id: &str, context: Option<&super::protocol::ConversationContext>) -> crate::feature::SessionRule {
        let rule = self.session_rules.lock().expect("session rules").get(deployment_id).cloned();
        rule.map(|rule| rule(context)).unwrap_or_default()
    }

    fn attachment_text(&self, deployment_id: &str) -> Option<crate::feature::AttachmentText> {
        self.attachment_texts.lock().expect("attachment readers").get(deployment_id).copied()
    }

    fn standalone_live(&self, deployment_id: &str) -> bool {
        self.live_standalone.lock().expect("live standalone").contains(deployment_id)
    }

    fn account_live(&self, deployment_id: &str, account: &str) -> bool {
        !self
            .ended_accounts
            .lock()
            .expect("ended accounts")
            .contains(&(deployment_id.to_string(), account.to_string()))
    }

    fn now_ms(&self) -> u64 {
        let real = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        real.saturating_add(self.clock_offset_ms.load(Ordering::SeqCst))
            .max(0) as u64
    }
}

/// A [`NativeUi`] that answers from a queue and keeps what it was asked.
///
/// Running out of answers gives [`NativeDecision::Unavailable`] rather than a default approval:
/// that is the same answer the app gives when there is nobody at the machine to ask, and a test
/// that forgot to queue a decision should see a refusal, never a silent yes.
#[derive(Default)]
pub struct ScriptedNativeUi {
    decisions: Mutex<VecDeque<NativeDecision>>,
    folders: Mutex<VecDeque<Option<PathBuf>>>,
    files: Mutex<VecDeque<Vec<PathBuf>>>,
    requests: Mutex<Vec<NativeConfirm>>,
    /// The title of every folder or file dialog put up, in order.
    picker_titles: Mutex<Vec<String>>,
    /// While true, a confirmation waits after it is recorded — a question left up on screen.
    held: Mutex<bool>,
    released: Condvar,
}

impl ScriptedNativeUi {
    pub fn push_decision(&self, decision: NativeDecision) {
        self.decisions
            .lock()
            .expect("script lock")
            .push_back(decision);
    }

    pub fn push_folder(&self, folder: Option<PathBuf>) {
        self.folders.lock().expect("script lock").push_back(folder);
    }

    pub fn push_files(&self, files: Vec<PathBuf>) {
        self.files.lock().expect("script lock").push_back(files);
    }

    /// Keeps every later question on screen until [`release`](ScriptedNativeUi::release).
    pub fn hold(&self) {
        *self.held.lock().expect("script lock") = true;
    }

    /// Lets the held questions take their answers.
    pub fn release(&self) {
        *self.held.lock().expect("script lock") = false;
        self.released.notify_all();
    }

    /// Every confirmation that was asked for, in order.
    pub fn requests(&self) -> Vec<NativeConfirm> {
        self.requests.lock().expect("script lock").clone()
    }

    /// The title of every folder or file dialog that was put up, in order.
    pub fn picker_titles(&self) -> Vec<String> {
        self.picker_titles.lock().expect("script lock").clone()
    }
}

impl NativeUi for ScriptedNativeUi {
    fn confirm(&self, req: NativeConfirm) -> NativeDecision {
        self.requests.lock().expect("script lock").push(req);
        let mut held = self.held.lock().expect("script lock");
        while *held {
            held = self.released.wait(held).expect("script lock");
        }
        drop(held);
        self.decisions
            .lock()
            .expect("script lock")
            .pop_front()
            .unwrap_or(NativeDecision::Unavailable)
    }

    fn pick_folder(&self, title: &str) -> Option<PathBuf> {
        self.picker_titles.lock().expect("script lock").push(title.to_string());
        self.folders
            .lock()
            .expect("script lock")
            .pop_front()
            .flatten()
    }

    fn pick_files(&self, title: &str) -> Vec<PathBuf> {
        self.picker_titles.lock().expect("script lock").push(title.to_string());
        self.files
            .lock()
            .expect("script lock")
            .pop_front()
            .unwrap_or_default()
    }
}
