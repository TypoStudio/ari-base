// Ported from desktop/src-tauri/src/jobs.rs @ 1b877a8
//
// Agent job type + state store + events. Inventory §1 lists this file as a verbatim copy, and the
// body is: the only edits are the two D8 ones the inventory §4 calls for, plus one decoupling.
//
//   - `Job.server: Option<String>` → `Job.deployment_id: String`, required. The `Option` was the
//     hole: a `None` record is visible to whichever server asks, which breaks "다른 서버의 개체
//     ID 는 404". `list`/`get`/`has_active_for`/`request_cancel` therefore take `&str`, never
//     `Option<&str>`, and there is no legacy record to migrate — this is a new app.
//   - `issue_lock` splits in two. Same issue code on two servers is two different issues, so that
//     lock is keyed `(deployment_id, issue_code)`; the *worktree* is one directory on one disk
//     however many servers point at it, so [`JobStore::worktree_lock`] ignores the deployment and
//     keys on the canonical path (design §2.1, last item).
//   - `kill_all` took `transports::util::kill_process_group` directly. That module is RLY-1-4's,
//     and a cross-ticket `use` would make these two ports build only in lockstep, so the killer
//     arrives as an argument. The call site passes the same function.
//
// Concurrency:
//   - Different issueCodes may run concurrently
//   - Same issueCode of the same deployment is serialized (per-issue mutex)
//   - Global concurrency N (default 4) — Semaphore
//
// Events:
//   - Emitted through `RuntimeContext::emit` on `agent://job/update`, scoped to the deployment
//   - Once per state transition (Queued→Running→Succeeded/Failed/Cancelled)

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{Mutex, Semaphore};
use uuid::Uuid;

pub const EVENT_JOB_UPDATE: &str = "agent://job/update";
/// Incremental stdout of a running job. Emitted many times per job, unlike EVENT_JOB_UPDATE.
pub const EVENT_JOB_STREAM: &str = "agent://job/stream";
/// Finished jobs kept in memory. Matches the session index's own bound in spirit
/// (`sessions::MAX_PERSISTED`), and comfortably exceeds what a person looks back through.
const MAX_JOBS: usize = 100;

pub const DEFAULT_MAX_CONCURRENT: usize = 4;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum JobStatus {
    Queued,
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum JobMode {
    Design,
    Execute,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ChatMessage {
    pub role: String, // "user" | "assistant" | "system"
    pub content: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Job {
    pub id: String,
    pub issue_code: String,
    pub mode: JobMode,
    pub runner_id: String,
    pub model: String,
    pub status: JobStatus,
    pub created_at: i64,
    /// The deployment server this job was dispatched from. Jobs are per-machine like sessions,
    /// so this is what keeps one server's subscriber from listing another's work. Required, and
    /// deliberately without `#[serde(default)]`: an absent value used to mean "everybody's".
    ///
    /// Renamed in Rust but **not on the wire**. The field was `server` in the desktop app, and
    /// the browser reads it: design §8 and the trust model both have the page re-check `server`
    /// on every payload it hears, because a JS `listen()` is an `Any` target and delivery
    /// filtering alone is not enough. `AgentSession` and `JobStreamEvent` keep the same spelling,
    /// so one job cannot be `server` on `agent://job/stream` and `deploymentId` on
    /// `agent://job/update`.
    #[serde(rename = "server")]
    pub deployment_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Accumulated conversation. Dispatch input messages + this turn's user/assistant messages appended.
    #[serde(default)]
    pub messages: Vec<ChatMessage>,
    /// Session id to pass to the next turn in native session mode (e.g. claude --resume).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// CLI transport only — PID of the spawned child process. Used for UI status display and log lookup.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// Child is still alive past the soft timeout and wait is ongoing.
    /// Status remains Running but the UI shows a separate badge.
    #[serde(default)]
    pub detached: bool,
    /// CLI transport only — absolute path of the file to which the child's stdout is redirected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdout_log: Option<String>,
    /// CLI transport only — absolute path of the file to which the child's stderr is redirected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stderr_log: Option<String>,
    /// The workspace this job runs in (RLY-3-4). `None` for a job dispatched by something that
    /// has no workspace — a personal trigger, or a caller that named a directory directly.
    ///
    /// This is what the browser is told instead of the directory: `job.list` masks every path out
    /// of a record, and an id the browser already holds is the one handle that still identifies
    /// which checkout a job touched (design §5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
}

impl Job {
    pub fn new(
        deployment_id: String,
        issue_code: String,
        mode: JobMode,
        runner_id: String,
        model: String,
    ) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            issue_code,
            mode,
            runner_id,
            model,
            status: JobStatus::Queued,
            created_at: now_ms(),
            deployment_id,
            started_at: None,
            finished_at: None,
            output: None,
            error: None,
            messages: Vec::new(),
            session_id: None,
            pid: None,
            detached: false,
            stdout_log: None,
            stderr_log: None,
            workspace_id: None,
        }
    }
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

// ---------- Store ----------

#[derive(Default)]
struct StoreInner {
    jobs: HashMap<String, Job>,
    issue_locks: HashMap<String, Arc<Mutex<()>>>,
    worktree_locks: HashMap<String, Arc<Mutex<()>>>,
    cancel_flags: HashMap<String, Arc<std::sync::atomic::AtomicBool>>,
}

#[derive(Clone)]
pub struct JobStore {
    inner: Arc<Mutex<StoreInner>>,
    semaphore: Arc<Semaphore>,
}

impl JobStore {
    pub fn new(max_concurrent: usize) -> Self {
        Self {
            inner: Arc::new(Mutex::new(StoreInner::default())),
            semaphore: Arc::new(Semaphore::new(max_concurrent)),
        }
    }

    /// Jobs dispatched from `deployment_id`, newest first.
    ///
    /// The server is required rather than optional. Every subscriber shares one store, so an
    /// unscoped list is one server reading another's work.
    pub async fn list(&self, deployment_id: &str) -> Vec<Job> {
        let g = self.inner.lock().await;
        let mut v: Vec<Job> = g
            .jobs
            .values()
            .filter(|j| j.deployment_id == deployment_id)
            .cloned()
            .collect();
        v.sort_by_key(|j| std::cmp::Reverse(j.created_at));
        v
    }

    /// One job, if it belongs to `deployment_id`. None either way, so an id from another server is
    /// indistinguishable from an id that does not exist.
    pub async fn get(&self, deployment_id: &str, id: &str) -> Option<Job> {
        let g = self.inner.lock().await;
        g.jobs
            .get(id)
            .filter(|j| j.deployment_id == deployment_id)
            .cloned()
    }

    /// Unscoped lookup for the dispatch pipeline, which is already working on a known job.
    /// Never reachable from a remote caller — see `get`.
    pub async fn get_internal(&self, id: &str) -> Option<Job> {
        let g = self.inner.lock().await;
        g.jobs.get(id).cloned()
    }

    /// Whether one issue already has work in flight (Queued|Running). Scoped by server as well
    /// as by code: two backends hand out the same project prefixes, so the code alone would have
    /// a run against one of them block a run against the other.
    pub async fn has_active_for(&self, issue_code: &str, deployment_id: &str) -> bool {
        let g = self.inner.lock().await;
        g.jobs.values().any(|j| {
            j.issue_code == issue_code
                && j.deployment_id == deployment_id
                && matches!(j.status, JobStatus::Queued | JobStatus::Running)
        })
    }

    pub async fn insert(&self, job: Job) {
        {
            let mut g = self.inner.lock().await;
            g.cancel_flags
                .insert(job.id.clone(), Arc::new(false.into()));
            g.jobs.insert(job.id.clone(), job);
        }
        // At the one moment the map grows, so it cannot climb.
        self.evict_old().await;
    }

    pub async fn update<F: FnOnce(&mut Job)>(&self, id: &str, f: F) -> Option<Job> {
        let mut g = self.inner.lock().await;
        if let Some(j) = g.jobs.get_mut(id) {
            f(j);
            return Some(j.clone());
        }
        None
    }

    /// Serialises runs against one issue — of one server.
    ///
    /// Keyed by code alone, two backends that hand out the same project prefixes would block
    /// each other: server A's `DEV-1` job running to the hard timeout would hold server B's
    /// `DEV-1` for four hours. `has_active_for` is scoped for exactly this reason; the lock was
    /// not, which left the same cross-server stall reachable one step later.
    pub async fn issue_lock(&self, deployment_id: &str, issue_code: &str) -> Arc<Mutex<()>> {
        let key = format!("{deployment_id}|{issue_code}");
        let mut g = self.inner.lock().await;
        g.issue_locks
            .entry(key)
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    /// Serialises runs against one working tree — of every server at once.
    ///
    /// The opposite scoping to [`issue_lock`](JobStore::issue_lock), and deliberately so. Two
    /// deployment servers can have project mappings pointing at the same folder on this machine
    /// (inventory §4: "`source_path` 는 로컬 경로라 서버별이 아니다"), and two agents editing one
    /// checkout at the same time corrupt it whatever their issue codes say. So the key is the
    /// path and nothing else.
    ///
    /// Pass a canonical path — `sandbox::ensure_allowed_cwd` returns one, which is the path the
    /// spawn uses.
    pub async fn worktree_lock(&self, path: &std::path::Path) -> Arc<Mutex<()>> {
        let key = path.to_string_lossy().into_owned();
        let mut g = self.inner.lock().await;
        g.worktree_locks
            .entry(key)
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    pub async fn cancel_flag(&self, id: &str) -> Option<Arc<std::sync::atomic::AtomicBool>> {
        let g = self.inner.lock().await;
        g.cancel_flags.get(id).cloned()
    }

    /// Cancel a job of `deployment_id`'s. Another server's id reads as not found, which is what it
    /// is from that caller's point of view.
    pub async fn request_cancel(&self, deployment_id: &str, id: &str) -> Result<(), String> {
        let g = self.inner.lock().await;
        let owned = g
            .jobs
            .get(id)
            .is_some_and(|j| j.deployment_id == deployment_id);
        match g.cancel_flags.get(id).filter(|_| owned) {
            Some(flag) => {
                flag.store(true, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            }
            None => Err(format!("job not found: {id}")),
        }
    }

    pub fn semaphore(&self) -> Arc<Semaphore> {
        self.semaphore.clone()
    }

    /// Drop the oldest finished jobs, and the per-job state that went with them.
    ///
    /// Nothing evicted before: one entry per dispatch, each holding the whole conversation and
    /// its output, plus a lock and a cancel flag that outlived the job. Dispatch is remotely
    /// callable with a caller-chosen issue code, so the count is the caller's to decide.
    /// `MAX_JOB_DIRS` bounded the logs on disk; this is the same bound in memory.
    ///
    /// Running and queued jobs are never dropped regardless of age.
    async fn evict_old(&self) {
        let mut g = self.inner.lock().await;
        let mut finished: Vec<(i64, String)> = g
            .jobs
            .values()
            .filter(|j| !matches!(j.status, JobStatus::Queued | JobStatus::Running))
            .map(|j| (j.finished_at.unwrap_or(j.created_at), j.id.clone()))
            .collect();
        if finished.len() <= MAX_JOBS {
            return;
        }
        finished.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
        for (_, id) in finished.into_iter().skip(MAX_JOBS) {
            g.jobs.remove(&id);
            g.cancel_flags.remove(&id);
        }
        // A lock nobody holds is an entry nobody needs. Ones still in use have a strong count
        // above one, so they stay.
        g.issue_locks.retain(|_, lock| Arc::strong_count(lock) > 1);
        g.worktree_locks.retain(|_, lock| Arc::strong_count(lock) > 1);
    }

    /// Ids of the jobs that have not finished. Used to keep their logs out of the sweep.
    pub async fn live_ids(&self) -> Vec<String> {
        let g = self.inner.lock().await;
        g.jobs
            .values()
            .filter(|j| matches!(j.status, JobStatus::Queued | JobStatus::Running))
            .map(|j| j.id.clone())
            .collect()
    }

    /// Stop every running job's process tree.
    ///
    /// Called when the app is going away. A detached job outlives the task that was waiting on
    /// it, so without this it also outlives the app — still burning CPU and network, with
    /// nothing left that could cancel it and no PID the user was told about.
    ///
    /// `kill` is `transports::util::kill_process_group`; it is passed in rather than imported so
    /// this module does not depend on RLY-1-4's half of the port.
    pub async fn kill_all(&self, kill: fn(u32)) {
        let pids: Vec<u32> = {
            let g = self.inner.lock().await;
            g.jobs
                .values()
                .filter(|j| matches!(j.status, JobStatus::Queued | JobStatus::Running))
                .filter_map(|j| j.pid)
                .collect()
        };
        for pid in pids {
            kill(pid);
        }
    }
}

pub fn mark_started(job: &mut Job) {
    job.status = JobStatus::Running;
    job.started_at = Some(now_ms());
}

pub fn mark_succeeded(job: &mut Job, output: String) {
    job.status = JobStatus::Succeeded;
    job.finished_at = Some(now_ms());
    job.output = Some(output);
}

pub fn mark_failed(job: &mut Job, error: String) {
    job.status = JobStatus::Failed;
    job.finished_at = Some(now_ms());
    job.error = Some(error);
}

pub fn mark_cancelled(job: &mut Job) {
    job.status = JobStatus::Cancelled;
    job.finished_at = Some(now_ms());
}

/// Transition to the state where wait continues past the soft timeout.
pub fn mark_detached(job: &mut Job) {
    job.detached = true;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn job_from(deployment: &str, issue: &str) -> Job {
        Job::new(
            deployment.into(),
            issue.into(),
            JobMode::Execute,
            "r".into(),
            "m".into(),
        )
    }

    /// Two servers open at once share one store. Before the origin was part of the key, either
    /// side could list the other's jobs and then read, tail or cancel any of them by id.
    #[tokio::test]
    async fn one_server_sees_only_its_own_jobs() {
        let store = JobStore::new(2);
        let a = job_from("https://a.example.com", "A-1");
        let b = job_from("https://b.example.com", "B-1");
        let (a_id, b_id) = (a.id.clone(), b.id.clone());
        store.insert(a).await;
        store.insert(b).await;

        let listed = store.list("https://a.example.com").await;
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, a_id);

        assert!(store.get("https://a.example.com", &a_id).await.is_some());
        assert!(store.get("https://a.example.com", &b_id).await.is_none());
        assert!(store
            .request_cancel("https://a.example.com", &b_id)
            .await
            .is_err());
        assert!(store
            .request_cancel("https://b.example.com", &b_id)
            .await
            .is_ok());
    }

    /// An origin that merely looks similar is a different server.
    #[tokio::test]
    async fn a_lookalike_origin_is_not_a_match() {
        let store = JobStore::new(1);
        let j = job_from("https://a.example.com", "A-1");
        let id = j.id.clone();
        store.insert(j).await;
        for other in [
            "https://a.example.com.evil.net",
            "http://a.example.com",
            "https://a.example.com:8443",
            "https://A.example.com",
        ] {
            assert!(store.get(other, &id).await.is_none(), "{other} matched");
            assert!(store.list(other).await.is_empty(), "{other} listed");
        }
    }

    /// D8, the in-flight check: the same issue code on two servers is two different issues, so
    /// one running does not block the other.
    #[tokio::test]
    async fn the_same_issue_code_on_two_servers_does_not_collide() {
        let store = JobStore::new(2);
        let mut a = job_from("https://a.example.com", "DEV-1");
        mark_started(&mut a);
        store.insert(a).await;

        assert!(store.has_active_for("DEV-1", "https://a.example.com").await);
        assert!(
            !store.has_active_for("DEV-1", "https://b.example.com").await,
            "server B's DEV-1 is a different issue"
        );

        // And the lock that serialises them is keyed the same way, so B's run is not queued
        // behind A's for the whole hard timeout.
        let a_lock = store.issue_lock("https://a.example.com", "DEV-1").await;
        let b_lock = store.issue_lock("https://b.example.com", "DEV-1").await;
        let _held = a_lock.lock().await;
        assert!(b_lock.try_lock().is_ok(), "B blocked behind A");
        // The same (server, code) is one lock, which is the serialisation that must stay.
        let a_again = store.issue_lock("https://a.example.com", "DEV-1").await;
        assert!(a_again.try_lock().is_err());
    }

    /// The browser re-checks `server` on every payload it hears, because a JS `listen()` is an
    /// `Any` target and delivery filtering alone does not stop one server's event being handled
    /// by another's page. So the Rust rename to `deployment_id` must not reach the wire, and the
    /// two events of one job must not disagree about what the field is called.
    #[test]
    fn the_server_field_keeps_its_wire_name() {
        let job = job_from("https://a.example.com", "A-1");
        let wire = serde_json::to_value(&job).expect("serialize");
        assert_eq!(wire["server"], "https://a.example.com");
        assert!(
            wire.get("deploymentId").is_none(),
            "a second spelling is how a re-check gets written against the wrong key"
        );
    }

    /// The other half of the split: one directory on this disk is one directory however many
    /// servers point at it, so the worktree lock ignores the deployment entirely.
    #[tokio::test]
    async fn one_worktree_is_locked_across_every_server() {
        let store = JobStore::new(2);
        let tree = PathBuf::from("/work/shared-checkout");
        let from_a = store.worktree_lock(&tree).await;
        let from_b = store.worktree_lock(&tree).await;

        let _held = from_a.lock().await;
        assert!(
            from_b.try_lock().is_err(),
            "two servers editing one checkout must serialise"
        );

        // A different tree is a different lock.
        let other = store.worktree_lock(&PathBuf::from("/work/other")).await;
        assert!(other.try_lock().is_ok());
    }
}
