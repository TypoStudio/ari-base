//! The personal-trigger worker (RLY-3-7) — the loop that used to live in the webview.
//!
//! A personal trigger fires on the server and parks a job in its owner's queue
//! (`docs/design-personal-triggers.md` §3). Somebody's computer has to come and take it, because
//! the server cannot reach into a laptop. In the desktop app that somebody was
//! `web/src/stores/triggerJobStore.ts`: a 60-second timer inside the Tauri webview that listed,
//! claimed, started a session, renewed the lease and reported back. Two things make that the wrong
//! place now.
//!
//!  - **A webview is not always there.** The relay app is a tray process; the settings window is
//!    closed most of the time, and a browser on another machine is not a place to run the owner's
//!    execution loop from at all.
//!
//! ## No pre-approval (IST-23)
//!
//! RLY-3-7 made every `(triggerId, definitionVersion)` wait for a native approval on this machine
//! before its jobs were claimed. Nothing told the user so, and jobs piled up as "queued" forever.
//! The trigger is a rule its owner wrote under their own account, and this device is one they
//! paired themselves — asking the same person twice bought nothing. So a takeable job is claimed
//! as soon as it is seen. What still bounds it: the trigger's `permissionMode` is the ceiling the
//! CLI runs under, a stale job is never started, only a project with a folder mapping here runs,
//! at most [`max_concurrent`] jobs run on this computer at once, and a server whose lease is not
//! Active is not polled.
//!
//! ## How many at once (IST-29)
//!
//! The server used to hold one lock per owner, so one job ran at a time however many were queued.
//! The lease is now per job, and the limit is this computer's: `triggers.maxConcurrent` in
//! `settings.json` (default [`DEFAULT_MAX_CONCURRENT`]), set from the settings window. It counts
//! **trigger jobs only**, across every server, from claim until the first turn ends — the idle
//! session a person carries on in afterwards is a conversation, not a slot. Several machines of one
//! owner each run up to their own limit; the server does not cap the sum, because what the limit
//! protects is this machine and its checkouts.
//!
//! What still runs one at a time is **one issue**: a job whose issue is busy is not claimed at all
//! — it stays `queued` on the server and is taken on a later poll, oldest first. A freed slot wakes
//! every server's loop, so the next job does not wait out the minute.
//!
//! The mapped folder is **not** locked. A trigger job's agent makes its own git worktree to work
//! in, after it starts, so the folder the session starts from is only where it branches off — and
//! locking it ran every job of a project one at a time however high the limit was. Keeping two
//! jobs out of one checkout is the prompt's job now.
//!
//! ## The state machine, per server
//!
//! ```text
//!   lease not Active ──► (do not poll at all)
//!           │
//!           ▼
//!   GET /triggers/me/jobs?device=…        device-signed, never a bearer token
//!           │
//!           ├─ queued job, mapped here ──► POST …/claim  (approvedDefinitionVersion = listed version)
//!           │        │
//!           │        ├─ 409 TRIGGER_APPROVAL_STALE ──► retried on the next poll (the definition
//!           │        │                                  changed between the list and the claim)
//!           │        └─ ok ──► launch (jobguard registers) ──► PATCH running
//!           │                    └─ renew: PATCH {} ──► jobguard::renew
//!           │                    └─ first turn ends ──► PATCH done ──► jobguard::release
//!           │
//!           └─ no subject / no mapping ──► recorded as skipped (`trigger.list`). Nothing is claimed.
//! ```
//!
//! One loop per registered server (D8), started and stopped with that server's lease loop. They
//! share the **places** ([`max_concurrent`] is per computer). The per-issue lock stays per server,
//! as it is in `dispatch::run_with_locks`, and is only *tried* here, so a trigger job and a
//! dispatched job cannot deadlock against each other.
//!
//! ## Who registers with `jobguard`
//!
//! The supervision is keyed on the *session* id, and that id is minted inside `sessions::start` —
//! so `start` is what registers, before it spawns the child, exactly as it did when the desktop
//! passed `jobLease` down through `start_session`. This module owns the rest of that lifetime:
//! `renew` on every successful report, `release` when the server has accepted `done`, and `abort`
//! when the server answers a report with a refusal. A report that merely failed to arrive extends
//! nothing — the deadline stands, and `jobguard`'s own ticker is what ends the session.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::context::RuntimeContext;
use super::jobguard::{self, JobLease, SessionKiller};
use super::jobs::JobStore;
use super::projects::{self, ProjectMapping};
use crate::auth::lease::LeaseGate;

/// How many trigger jobs this computer runs at once when the settings window was never touched.
pub const DEFAULT_MAX_CONCURRENT: usize = 10;
/// The largest value the settings window accepts. Every job is a CLI agent with its own process
/// tree; past this a laptop is swapping rather than working.
pub const MAX_CONCURRENT_LIMIT: usize = 20;

/// Where the limit lives inside `AppFile::Settings` — a sibling of `session` and `device`.
pub const SETTINGS_KEY: &str = "triggers";
pub const MAX_CONCURRENT_KEY: &str = "maxConcurrent";

/// The limit as saved, or the default when it is missing or out of range. Read on every poll, so a
/// change in the settings window applies without a restart.
pub fn max_concurrent(ctx: &dyn RuntimeContext) -> usize {
    let path = ctx.app_file(super::context::AppFile::Settings);
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|v| v.get(SETTINGS_KEY)?.get(MAX_CONCURRENT_KEY)?.as_u64())
        .map(|n| n as usize)
        .filter(|n| (1..=MAX_CONCURRENT_LIMIT).contains(n))
        .unwrap_or(DEFAULT_MAX_CONCURRENT)
}

/// The queue listing. Signed per request; the query string is not part of the signature, which is
/// why `device` may ride along in it.
pub const JOBS_PATH: &str = "/api/manage/triggers/me/jobs";

pub fn claim_path(job_id: &str) -> String {
    format!("{JOBS_PATH}/{job_id}/claim")
}

pub fn report_path(job_id: &str) -> String {
    format!("{JOBS_PATH}/{job_id}")
}

/// The claim's JSON body, built once and used twice: the device signature covers `sha256` of these
/// bytes and [`HttpTriggerApi`](crate::transport::remote::HttpTriggerApi) sends these same bytes
/// (RLY-4-1 결함 5). One function rather than a `json!` literal at each end, because two literals
/// cannot promise to serialise identically.
///
/// `approvedDefinitionVersion` is the version the listing showed. The server still compares it with
/// the current definition, so a rule edited between the list and the claim is not run under the old
/// listing — the next poll sees the new version and claims then.
pub fn claim_body(device_id: &str, definition_version: &str) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "claimedBy": device_id,
        "approvedDefinitionVersion": definition_version,
    }))
    .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// What the server says
// ---------------------------------------------------------------------------

/// One row of `GET /triggers/me/jobs`, trimmed to what this worker decides on.
///
/// `prompt` is deliberately absent: the list is a status view and the server only ever hands the
/// prompt to the machine that claimed the job.
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct QueuedJob {
    pub id: String,
    pub trigger_id: String,
    #[serde(default)]
    pub trigger_name: String,
    /// The server's content hash of the current trigger definition. Quoted back on the claim.
    #[serde(default)]
    pub definition_version: String,
    #[serde(default)]
    pub project_id: String,
    #[serde(default)]
    pub project_ids: Vec<String>,
    #[serde(default)]
    pub runner_hint: Option<String>,
    #[serde(default)]
    pub permission_ceiling: Option<String>,
    #[serde(default)]
    pub subject_code: Option<String>,
    pub status: String,
    #[serde(default)]
    pub stale: bool,
    #[serde(default)]
    pub expired: bool,
    /// The trigger's "기존 세션에 이어서" option (IST-48). A server that predates it sends nothing,
    /// and nothing means a new session, as it always did.
    #[serde(default)]
    pub continue_session: bool,
}

impl QueuedJob {
    /// Claimable at all: queued, not stale, not expired.
    ///
    /// A stale job is left alone on purpose — opening a laptop must not set an agent loose on
    /// something that was assigned three days ago. The server refuses it too; a person starts that
    /// one deliberately, from the list.
    fn is_takeable(&self) -> bool {
        self.status == "queued" && !self.stale && !self.expired
    }

    /// The project prefix this job's checkout is mapped under.
    ///
    /// Taken from the subject code (`FON-1` → `FON`) because that is the only project name the
    /// queue carries that a local mapping is keyed on: `projectId` is a server-side id this app has
    /// never seen, and mappings are `(deployment, org, prefix)`.
    fn prefix(&self) -> Option<&str> {
        let code = self.subject_code.as_deref()?;
        code.split_once('-').map(|(prefix, _)| prefix)
    }
}

/// `POST …/claim` — the prompt, the job's own credential, and the two clocks the local deadline is
/// computed from (§3.3).
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaimedJob {
    pub job: ClaimedJobBody,
    pub job_token: String,
    pub server_now: String,
    pub lease_until: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaimedJobBody {
    pub id: String,
    pub trigger_id: String,
    #[serde(default)]
    pub trigger_name: String,
    #[serde(default)]
    pub subject_code: Option<String>,
    /// "FON-12 로그인 만료 처리" — what the session list shows for this job (IST-107). A server that
    /// predates it sends nothing and the prompt's first line is used, as before.
    #[serde(default)]
    pub session_title: Option<String>,
    pub prompt: String,
    #[serde(default)]
    pub runner_id: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub permission_mode: Option<String>,
    #[serde(default)]
    pub continue_session: bool,
}

/// What a `PATCH` answered. `lease_until` is absent on a report that closed the job.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReportAck {
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub lease_until: Option<String>,
    #[serde(default)]
    pub server_now: String,
}

/// The device-signed half of a request: everything the HTTP layer needs and no key material.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceRequest {
    pub deployment_id: String,
    pub device_id: String,
    pub org_id: String,
    /// The finished `Authorization: Relay-Device …` header value.
    pub authorization: String,
    /// The request body the signature was made over, sent verbatim. Empty for a `GET` — that is
    /// `sha256("")` in the payload, not an omitted field (결함 5).
    pub body: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimRequest {
    pub device: DeviceRequest,
    pub job_id: String,
    /// The version the listing showed. The server refuses with `TRIGGER_APPROVAL_STALE` when it is
    /// no longer the current one — the definition changed between the list and the claim.
    pub definition_version: String,
}

/// A progress report. Authenticated with the **job token**, not with the device signature: the
/// token says "this is job X", which is what lets the server tell an agent's write apart from its
/// owner's (§2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportRequest {
    pub deployment_id: String,
    pub org_id: String,
    pub job_id: String,
    pub job_token: String,
    pub claimed_by: String,
    /// `None` renews the lease without changing anything else.
    pub status: Option<String>,
    pub session_id: Option<String>,
    pub error: Option<String>,
    /// The browser's id for the job's conversation, so the issue history can open it (IST-50).
    pub conversation_id: Option<String>,
    /// Whether the job went into the issue's previous conversation rather than a new one (IST-50).
    pub resumed: Option<bool>,
}

/// What [`SessionLauncher::start`] started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launched {
    pub session_id: String,
    /// `None` when the conversation could not be filed — the job still runs.
    pub conversation_id: Option<String>,
    /// The job continued the issue's last conversation (`--resume`) instead of opening one.
    pub resumed: bool,
}

/// Why a call did not produce an answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TriggerApiError {
    /// 409 `TRIGGER_APPROVAL_STALE` — the definition changed since the listing. Retried next poll.
    DefinitionChanged,
    /// The server said no, and meant it: the job is gone, closed, claimed elsewhere, or this
    /// credential is finished. Reported as the HTTP status so the caller can stop rather than
    /// retry.
    Refused(u16),
    /// No answer, or one this app could not read. Says nothing; the next poll tries again.
    Unreachable(String),
}

impl std::fmt::Display for TriggerApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TriggerApiError::DefinitionChanged => {
                write!(f, "트리거 정의가 바뀌었습니다 — 다음 폴링에서 다시 시도합니다")
            }
            TriggerApiError::Refused(status) => write!(f, "서버가 거부했습니다 (HTTP {status})"),
            TriggerApiError::Unreachable(why) => write!(f, "서버에 연결할 수 없습니다: {why}"),
        }
    }
}

type ApiFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, TriggerApiError>> + Send + 'a>>;

/// The three server calls. A trait so the worker can be driven by a fake with no network — and so
/// the HTTP shape lives in `transport::remote`, next to the heartbeat it is built like.
pub trait TriggerApi: Send + Sync {
    fn list_jobs<'a>(&'a self, request: DeviceRequest) -> ApiFuture<'a, Vec<QueuedJob>>;
    fn claim<'a>(&'a self, request: ClaimRequest) -> ApiFuture<'a, ClaimedJob>;
    fn report<'a>(&'a self, request: ReportRequest) -> ApiFuture<'a, ReportAck>;
}

// ---------------------------------------------------------------------------
// Running the claimed job
// ---------------------------------------------------------------------------

/// Everything a claimed job needs to become a running session.
#[derive(Debug, Clone)]
pub struct LaunchSpec {
    pub deployment_id: String,
    /// The account whose trigger connection claimed the job (IST-75). The conversation the job is
    /// filed under runs as this account, and a continuing job only goes into that account's own
    /// conversations.
    pub account_user_id: String,
    /// The server-side org and project the job belongs to, and the mapped prefix — what the
    /// conversation the session is filed under carries, so the browser lists it with the others.
    pub org_id: String,
    pub project_id: Option<String>,
    pub project_prefix: String,
    pub issue_code: String,
    pub title: String,
    pub runner_id: String,
    pub model: String,
    pub cwd: String,
    /// The trigger's permission ceiling. Passed to the CLI as `--permission-mode`; a job
    /// whose mode this app could not enforce is not started (see [`TriggerWorker::run_claimed`]).
    pub permission_mode: Option<String>,
    /// The project's default thinking effort (IST-111). A new session resolves it against the
    /// runner (`sessions::initial_effort`) and stores the result back here.
    pub effort: Option<String>,
    pub prompt: String,
    /// The credential the session's MCP config runs under (§2). Never on the command line.
    pub job_token: String,
    /// Registered with `jobguard` before the child is spawned — see the module comment.
    pub lease: JobLease,
    /// Send the prompt into the issue's last session instead of a new one, when that
    /// session can take it ([`continuable`]). IST-48.
    pub continue_session: bool,
}

/// What the session is doing, as the worker's state machine reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionState {
    Starting,
    Running,
    /// The turn stopped at a permission prompt. Not the end of the turn — a person has to answer —
    /// and saying so is the point: an unattended run that stalls silently is the worst outcome.
    WaitingPermission,
    Idle,
    Failed(String),
    /// The session is no longer in the store. Someone removed it.
    Gone,
}

/// Starting the session a claimed job runs in, and answering what it is doing.
///
/// A trait for the same reason [`SessionKiller`] is one: it keeps this loop off the session store's
/// concrete type, and it is what lets the state machine be tested without spawning a CLI.
pub trait SessionLauncher: Send + Sync {
    /// Starts the session and sends the job's prompt. Registers the lease with `jobguard` *before*
    /// the child is spawned. Answers the new session's id, its conversation and whether it resumed.
    fn start<'a>(
        &'a self,
        spec: LaunchSpec,
    ) -> Pin<Box<dyn Future<Output = Result<Launched, String>> + Send + 'a>>;

    fn poll<'a>(
        &'a self,
        deployment_id: &'a str,
        session_id: &'a str,
    ) -> Pin<Box<dyn Future<Output = SessionState> + Send + 'a>>;

    /// The killer `jobguard` aborts through. The same store the sessions were started in.
    fn killer(&self) -> Arc<dyn SessionKiller>;

    /// Whether the session a continuing job would go into is in the middle of a turn (IST-48).
    /// Such a job is left queued rather than claimed, like one whose issue lock is taken, and is
    /// sent once that turn is over.
    fn continuation_busy<'a>(
        &'a self,
        _deployment_id: &'a str,
        _issue_code: &'a str,
    ) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>> {
        Box::pin(async { false })
    }
}

// ---------------------------------------------------------------------------
// What `trigger.list` reports
// ---------------------------------------------------------------------------

/// Why a takeable job was left queued by this computer (IST-23). Not a refusal: another of the
/// owner's machines may have the checkout, so the job stays queued — but the row says why.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SkipReason {
    /// The server sent no subject code (masked or none), so there is no prefix to map.
    NoSubject,
    /// No project folder mapping for the subject's prefix on this computer.
    NoMapping,
}

/// A queued job this computer saw and did not take, with the reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SkippedJob {
    pub job_id: String,
    pub trigger_id: String,
    pub reason: SkipReason,
    /// The unmapped prefix, when there was one.
    pub prefix: Option<String>,
}

/// A job this computer is running right now, as `trigger.list` reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunningJob {
    pub job_id: String,
    pub trigger_id: String,
    pub session_id: Option<String>,
    pub deadline_ms: i64,
}

/// The whole answer to `trigger.list`. Masked by construction: ids, a reason and a prefix — no
/// prompt, no issue title, no path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TriggerState {
    pub running: Vec<RunningJob>,
    /// Takeable jobs this computer left queued on its last poll, and why (IST-23).
    pub skipped: Vec<SkippedJob>,
    /// Whether a worker is installed at all (RLY-3-11, D-9).
    ///
    /// `lib.rs` builds the worker only once there is a permission lease, so until this app is logged
    /// in to that server there is nobody to ask. The command used to answer `not_routed_yet` in that
    /// state and the browser swallowed the refusal into empty lists — which made "nothing is held
    /// up" and "we could not ask" the same screen. The flag is the difference, and it is on the
    /// answer rather than in a rejection so the empty lists stay readable.
    pub worker_active: bool,
}

impl TriggerState {
    /// The answer for a build with no worker: nothing running, nothing skipped, and **said out
    /// loud** that this is not the same as an empty queue.
    pub fn inactive() -> TriggerState {
        TriggerState {
            running: Vec::new(),
            skipped: Vec::new(),
            worker_active: false,
        }
    }
}

// ---------------------------------------------------------------------------
// The worker
// ---------------------------------------------------------------------------

/// One connected account on one server, as the worker needs it. The same row the lease loop is
/// built from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriggerDeployment {
    pub deployment_id: String,
    pub device_id: String,
    pub org_id: String,
    /// The account this device was registered for (IST-75). Each account connected to a server is
    /// its own device there with its own job queue, so it has its own loop.
    pub account_user_id: String,
}

/// What the worker's entries are keyed by: `(deployment_id, account_user_id)` (IST-75).
type ConnectionKey = (String, String);

fn key_of(deployment: &TriggerDeployment) -> ConnectionKey {
    (deployment.deployment_id.clone(), deployment.account_user_id.clone())
}

/// The intervals. Fields rather than constants so a test can drive the loop in milliseconds
/// instead of waiting on real minutes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkerConfig {
    /// How often the queue is listed. The desktop's timer, unchanged.
    pub poll_every: Duration,
    /// How often a running job's lease is renewed. The server's lease is five minutes and it
    /// refuses a renewal that arrives late, so a minute leaves room for one failure.
    pub renew_every: Duration,
    /// How often a running session is looked at.
    pub watch_every: Duration,
    /// The shortest wait between two polls of one server, however often [`TriggerWorker::poll_now`]
    /// is asked. A page that pokes in a loop costs the server one list per gap, not one per poke.
    pub min_poll_gap: Duration,
}

impl Default for WorkerConfig {
    fn default() -> Self {
        WorkerConfig {
            poll_every: Duration::from_secs(60),
            renew_every: Duration::from_secs(60),
            watch_every: Duration::from_secs(2),
            min_poll_gap: Duration::from_secs(3),
        }
    }
}

struct Entry {
    deployment: TriggerDeployment,
    skipped: Vec<SkippedJob>,
    /// The jobs this server is running here, each with what a report for it would look like, minus
    /// the status (RLY-5-4).
    ///
    /// Kept here and **not** on [`RunningJob`], which is serialised into `trigger.list`: it carries
    /// the job token, and a browser must never be handed the credential the agent writes with (§2).
    /// It exists so that a stop that comes from outside the job's own loop — 전체 작업 중단, a
    /// logout, a revoked device — can still tell the server the job ended instead of leaving it to
    /// look running until its lease lapses.
    running: Vec<(RunningJob, ReportRequest)>,
    task: Option<tokio::task::JoinHandle<()>>,
    /// Passes the loop started and did not wait for — each one lives as long as the jobs it took,
    /// so the loop can keep listing while they run. Aborted with the loop.
    passes: Vec<tokio::task::JoinHandle<()>>,
    /// Cuts the loop's wait short — [`TriggerWorker::poll_now`]. A `Notify` keeps one permit, so a
    /// burst of pokes during a poll becomes one more poll, not several.
    wake: Arc<tokio::sync::Notify>,
}

/// One polling loop per connected account per server (D8, IST-75).
pub struct TriggerWorker {
    ctx: Arc<dyn RuntimeContext>,
    api: Arc<dyn TriggerApi>,
    launcher: Arc<dyn SessionLauncher>,
    /// Only for its issue lock. A trigger job is not a `jobs::Job`, but it works on the same
    /// issues, so it queues behind the same mutex.
    jobs: JobStore,
    gate: Arc<dyn LeaseGate>,
    config: WorkerConfig,
    entries: Mutex<HashMap<ConnectionKey, Entry>>,
    /// Jobs running on this computer, every server together — what [`max_concurrent`] bounds.
    active: AtomicUsize,
}

/// One of the [`max_concurrent`] places, held from just before the claim until the job is over.
struct Slot<'a> {
    worker: &'a TriggerWorker,
    /// Set once the job really ran. Only then is a freed place news: a claim the server refused
    /// gives its place back quietly, or every refusal would set off another poll at once.
    ran: bool,
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        self.worker.active.fetch_sub(1, Ordering::SeqCst);
        if self.ran {
            // Any server's queue may be what fills it.
            for entry in self.worker.entries.lock().expect("trigger lock").values() {
                entry.wake.notify_one();
            }
        }
    }
}

impl TriggerWorker {
    pub fn new(
        ctx: Arc<dyn RuntimeContext>,
        api: Arc<dyn TriggerApi>,
        launcher: Arc<dyn SessionLauncher>,
        jobs: JobStore,
        gate: Arc<dyn LeaseGate>,
    ) -> Arc<TriggerWorker> {
        TriggerWorker::with_config(ctx, api, launcher, jobs, gate, WorkerConfig::default())
    }

    pub fn with_config(
        ctx: Arc<dyn RuntimeContext>,
        api: Arc<dyn TriggerApi>,
        launcher: Arc<dyn SessionLauncher>,
        jobs: JobStore,
        gate: Arc<dyn LeaseGate>,
        config: WorkerConfig,
    ) -> Arc<TriggerWorker> {
        Arc::new(TriggerWorker {
            ctx,
            api,
            launcher,
            jobs,
            gate,
            config,
            entries: Mutex::new(HashMap::new()),
            active: AtomicUsize::new(0),
        })
    }

    /// Records a connection without starting its loop — the seam the tests step through by hand.
    /// Registering one that is already there replaces it; the server's other accounts are left
    /// alone.
    pub fn register(&self, deployment: TriggerDeployment) {
        let key = key_of(&deployment);
        self.stop_account(&key.0, &key.1);
        self.entries.lock().expect("trigger lock").insert(
            key,
            Entry {
                deployment,
                skipped: Vec::new(),
                running: Vec::new(),
                task: None,
                passes: Vec::new(),
                wake: Arc::new(tokio::sync::Notify::new()),
            },
        );
    }

    /// Registers a connection and starts polling for it.
    pub fn start_for(self: &Arc<Self>, deployment: TriggerDeployment) {
        let key = key_of(&deployment);
        self.register(deployment);

        let worker = Arc::clone(self);
        let loop_key = key.clone();
        let handle = tokio::spawn(async move { worker.run_loop(loop_key).await });
        if let Some(entry) = self.entries.lock().expect("trigger lock").get_mut(&key) {
            entry.task = Some(handle);
        }
    }

    /// Stops polling one server — every account connected to it — and forgets what it was waiting
    /// on.
    ///
    /// A job already running is **not** killed: the lease that admits new work and the agent that
    /// is already editing files are different questions, and `jobguard`'s deadline is what answers
    /// the second one (design §3, the three layers).
    pub fn stop_for(&self, deployment_id: &str) {
        let removed: Vec<Entry> = {
            let mut entries = self.entries.lock().expect("trigger lock");
            let keys: Vec<ConnectionKey> = entries
                .keys()
                .filter(|(d, _)| d == deployment_id)
                .cloned()
                .collect();
            keys.iter().filter_map(|k| entries.remove(k)).collect()
        };
        for entry in removed {
            entry.task.into_iter().chain(entry.passes).for_each(|t| t.abort());
        }
    }

    /// Stops polling for one account of one server (IST-75). The server's other accounts keep
    /// their loops. Same rule as [`stop_for`](TriggerWorker::stop_for) about running jobs.
    pub fn stop_account(&self, deployment_id: &str, account_user_id: &str) {
        let removed = self
            .entries
            .lock()
            .expect("trigger lock")
            .remove(&(deployment_id.to_string(), account_user_id.to_string()));
        if let Some(entry) = removed {
            entry.task.into_iter().chain(entry.passes).for_each(|t| t.abort());
        }
    }

    /// Whether any account of this server has a loop registered.
    pub fn is_registered(&self, deployment_id: &str) -> bool {
        self.entries
            .lock()
            .expect("trigger lock")
            .keys()
            .any(|(d, _)| d == deployment_id)
    }

    /// Whether this account of this server has a loop registered (IST-75).
    pub fn is_account_registered(&self, deployment_id: &str, account_user_id: &str) -> bool {
        self.entries
            .lock()
            .expect("trigger lock")
            .contains_key(&(deployment_id.to_string(), account_user_id.to_string()))
    }

    /// The keys of one server's connections.
    fn keys_of(&self, deployment_id: &str) -> Vec<ConnectionKey> {
        let mut keys: Vec<ConnectionKey> = self
            .entries
            .lock()
            .expect("trigger lock")
            .keys()
            .filter(|(d, _)| d == deployment_id)
            .cloned()
            .collect();
        keys.sort();
        keys
    }

    /// Asks for this server's queue to be listed now rather than at the end of the wait (IST-28).
    ///
    /// A browser on this computer sends it right after its user changed an issue, which is the
    /// moment a personal trigger may just have queued a job — so the job starts in seconds instead
    /// of up to a minute later. Only a hint: what may be claimed is still the server's decision on
    /// the next list. Every account's loop of that server is woken. `false` when this server has no
    /// loop here.
    pub fn poll_now(&self, deployment_id: &str) -> bool {
        let entries = self.entries.lock().expect("trigger lock");
        let mut any = false;
        for ((d, _), entry) in entries.iter() {
            if d == deployment_id {
                entry.wake.notify_one();
                any = true;
            }
        }
        any
    }

    async fn run_loop(self: Arc<Self>, key: ConnectionKey) {
        let Some(wake) = self
            .entries
            .lock()
            .expect("trigger lock")
            .get(&key)
            .map(|e| Arc::clone(&e.wake))
        else {
            return;
        };
        loop {
            // A poke that arrived since the wait ended is answered by this poll; left stored, it
            // would buy a second one straight after. `timeout` polls the future once before its
            // deadline, which is what takes the permit.
            let _ = tokio::time::timeout(Duration::ZERO, wake.notified()).await;
            // Not awaited: a pass lasts as long as the jobs it started, and the next one has to be
            // able to fill a place that frees up meanwhile.
            let worker = Arc::clone(&self);
            let pass_key = key.clone();
            let pass = tokio::spawn(async move { worker.poll_account(&pass_key.0, &pass_key.1).await });
            match self.entries.lock().expect("trigger lock").get_mut(&key) {
                Some(entry) => {
                    entry.passes.retain(|p| !p.is_finished());
                    entry.passes.push(pass);
                }
                None => pass.abort(),
            }
            // The gap first, whatever woke us; then the rest of the interval, unless poked.
            let gap = self.config.min_poll_gap.min(self.config.poll_every);
            tokio::time::sleep(gap).await;
            tokio::select! {
                _ = tokio::time::sleep(self.config.poll_every - gap) => {}
                _ = wake.notified() => {}
            }
            if !self.is_account_registered(&key.0, &key.1) {
                return; // deregistered while we slept
            }
        }
    }

    /// One pass over one server's queues — every connected account's — starting every job there is
    /// a place and a free checkout for, and returning when those jobs are over. Public so a test
    /// can step the loop instead of waiting on real minutes.
    pub async fn poll_once(&self, deployment_id: &str) {
        let passes: Vec<_> = self
            .keys_of(deployment_id)
            .into_iter()
            .map(|(d, account)| async move { self.poll_account(&d, &account).await })
            .collect();
        futures::future::join_all(passes).await;
    }

    /// One pass over one account's queue on one server (IST-75).
    pub async fn poll_account(&self, deployment_id: &str, account_user_id: &str) {
        // Design §8: 서버에 연결할 수 없으면 새 작업·자동 재개를 거부한다. A lease that is not
        // Active is exactly that state, and a trigger job is new work — so this server is not even
        // asked. Another server's loop is untouched; the leases are per server (D8).
        if !self.gate.is_active(deployment_id) {
            return;
        }
        let key = (deployment_id.to_string(), account_user_id.to_string());
        let Some(deployment) = self.deployment(&key) else {
            return;
        };
        let limit = max_concurrent(self.ctx.as_ref());
        if self.active.load(Ordering::SeqCst) >= limit {
            return;
        }

        let Some(request) = self.device_request(&deployment, "GET", JOBS_PATH, Vec::new()) else {
            return;
        };
        let jobs = match self.api.list_jobs(request).await {
            Ok(jobs) => jobs,
            Err(e) => {
                eprintln!("[relay] 트리거 작업 목록을 읽지 못했습니다 ({deployment_id}): {e}");
                return;
            }
        };

        let mappings = projects::load(self.ctx.as_ref(), deployment_id)
            .await
            .unwrap_or_default();
        let mut skipped = Vec::new();
        let mut targets: Vec<(QueuedJob, ProjectMapping)> = Vec::new();
        // Oldest last in the server's listing, so the queue is walked backwards to take the oldest
        // first — a queue is a queue.
        for job in jobs.iter().rev() {
            if !job.is_takeable() {
                continue;
            }
            // A checkout this computer does not have is not a refusal — another of the owner's
            // machines may well have it, so the job stays queued and is simply not ours to take.
            // But the row has to say so rather than sit at "queued" with no explanation.
            let Some(prefix) = job.prefix() else {
                skipped.push(SkippedJob {
                    job_id: job.id.clone(),
                    trigger_id: job.trigger_id.clone(),
                    reason: SkipReason::NoSubject,
                    prefix: None,
                });
                continue;
            };
            // This device's org: the job came from its queue, and the same prefix in another org is
            // another project with another checkout.
            let Some(mapping) = projects::find(&mappings, prefix, Some(&deployment.org_id)) else {
                skipped.push(SkippedJob {
                    job_id: job.id.clone(),
                    trigger_id: job.trigger_id.clone(),
                    reason: SkipReason::NoMapping,
                    prefix: Some(prefix.to_string()),
                });
                continue;
            };
            targets.push((job.clone(), mapping.clone()));
        }
        self.set_skipped(&key, skipped);

        let mut starts = Vec::new();
        for (job, mapping) in targets {
            if self.active.load(Ordering::SeqCst) >= limit {
                break; // the rest stay queued on the server until a place frees up
            }
            // The issue lock `dispatch::run_with_locks` takes — per server, because the same prefix
            // on two servers is two different issues. **Tried, not waited for**, and before the
            // claim: a job whose issue is busy is left queued on the server rather than claimed and
            // parked here with its lease running. No work-tree lock — see the module comment.
            let issue_lock = self
                .jobs
                .issue_lock(deployment_id, job.subject_code.as_deref().unwrap_or(&job.id))
                .await;
            let Ok(issue_guard) = issue_lock.try_lock_owned() else {
                continue;
            };
            if job.continue_session {
                if let Some(code) = job.subject_code.as_deref() {
                    if self.launcher.continuation_busy(deployment_id, code).await {
                        continue;
                    }
                }
            }
            let Some(slot) = self.reserve(limit) else {
                break; // another server's pass took the last place meanwhile
            };
            starts.push(self.take(&deployment, job, mapping, slot, issue_guard));
        }
        futures::future::join_all(starts).await;
    }

    /// Takes one of the `limit` places, or `None` when they are all in use.
    fn reserve(&self, limit: usize) -> Option<Slot<'_>> {
        self.active
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| (n < limit).then_some(n + 1))
            .ok()
            .map(|_| Slot { worker: self, ran: false })
    }

    /// Claims one job and runs it to the end of its first turn. The place and the issue lock are
    /// held until then.
    async fn take(
        &self,
        deployment: &TriggerDeployment,
        job: QueuedJob,
        mapping: ProjectMapping,
        mut slot: Slot<'_>,
        _issue_guard: tokio::sync::OwnedMutexGuard<()>,
    ) {

        let Some(device) = self.device_request(
            deployment,
            "POST",
            &claim_path(&job.id),
            claim_body(&deployment.device_id, &job.definition_version),
        ) else {
            return;
        };
        // Captured before the request, not after: the round trip is time already spent out of the
        // lease, and the local abort deadline has to account for it (§3.3).
        let request_started_ms = self.ctx.now_ms() as i64;
        let claimed = match self
            .api
            .claim(ClaimRequest {
                device,
                job_id: job.id.clone(),
                definition_version: job.definition_version.clone(),
            })
            .await
        {
            Ok(claimed) => claimed,
            Err(TriggerApiError::DefinitionChanged) => {
                // The definition moved between the listing and the claim. The next poll lists the
                // current version and claims under that.
                eprintln!(
                    "[relay] 트리거 정의가 바뀌어 다음 폴링에서 다시 가져옵니다 ({})",
                    job.id
                );
                return;
            }
            Err(e) => {
                eprintln!("[relay] 트리거 작업을 가져오지 못했습니다 ({}): {e}", job.id);
                return;
            }
        };

        slot.ran = true;
        self.run_claimed(deployment, &job, &mapping, claimed, request_started_ms)
            .await;
    }

    async fn run_claimed(
        &self,
        deployment: &TriggerDeployment,
        job: &QueuedJob,
        mapping: &ProjectMapping,
        claimed: ClaimedJob,
        request_started_ms: i64,
    ) {
        let deployment_id = deployment.deployment_id.as_str();
        let lease = JobLease {
            job_id: claimed.job.id.clone(),
            claimed_by: deployment.device_id.clone(),
            request_started_ms,
            server_now: claimed.server_now.clone(),
            lease_until: claimed.lease_until.clone(),
        };
        let report = |status: Option<&str>, session_id: Option<String>, error: Option<String>| {
            ReportRequest {
                deployment_id: deployment_id.to_string(),
                org_id: deployment.org_id.clone(),
                job_id: claimed.job.id.clone(),
                job_token: claimed.job_token.clone(),
                claimed_by: deployment.device_id.clone(),
                status: status.map(|s| s.to_string()),
                session_id,
                error,
                conversation_id: None,
                resumed: None,
            }
        };

        let installed: Vec<String> = super::runners::load(self.ctx.as_ref())
            .await
            .unwrap_or_default()
            .iter()
            .map(|r| r.id().to_string())
            .collect();
        let (runner_id, model) = pick_runner(
            &installed,
            claimed.job.runner_id.as_deref(),
            claimed.job.model.as_deref(),
            mapping,
        );

        // The one variable the server deliberately left standing: a project's path is a mapping
        // on this machine, and two of the owner's computers can disagree about it.
        let prompt = claimed
            .job
            .prompt
            .replace("{{project.sourcePath}}", &mapping.source_path);
        let spec = LaunchSpec {
            deployment_id: deployment_id.to_string(),
            account_user_id: deployment.account_user_id.clone(),
            org_id: deployment.org_id.clone(),
            project_id: (!job.project_id.is_empty()).then(|| job.project_id.clone()),
            project_prefix: mapping.prefix.clone(),
            issue_code: claimed.job.subject_code.clone().unwrap_or_default(),
            // Labelled by the issue the server named (IST-107); else the prompt's first line. The
            // trigger name is the same for every job it makes, so it told sessions apart from nothing.
            title: claimed
                .job
                .session_title
                .clone()
                .filter(|t| !t.trim().is_empty())
                .or_else(|| super::sessions::derive_title(&prompt))
                .unwrap_or_else(|| claimed.job.trigger_name.clone()),
            runner_id,
            model,
            cwd: mapping.source_path.clone(),
            permission_mode: claimed.job.permission_mode.clone(),
            effort: mapping.default_effort.clone(),
            prompt,
            job_token: claimed.job_token.clone(),
            lease: lease.clone(),
            continue_session: claimed.job.continue_session,
        };

        let launched = match self.launcher.start(spec).await {
            Ok(launched) => launched,
            Err(e) => {
                // A deadline that had already passed, or a checkout that is gone. Either way the
                // job is reported failed rather than left looking claimed until its lease runs out.
                let _ = self
                    .api
                    .report(report(Some("failed"), None, Some(e.clone())))
                    .await;
                eprintln!("[relay] 트리거 세션을 시작하지 못했습니다: {e}");
                return;
            }
        };

        let session_id = launched.session_id.clone();
        let key = key_of(deployment);
        self.add_running(
            &key,
            RunningJob {
                job_id: claimed.job.id.clone(),
                trigger_id: job.trigger_id.clone(),
                session_id: Some(session_id.clone()),
                deadline_ms: 0,
            },
            // The template an outside stop reports with (RLY-5-4): the same claim, status filled in
            // by whoever ends the job.
            report(None, Some(session_id.clone()), None),
        );
        let started = ReportRequest {
            conversation_id: launched.conversation_id.clone(),
            resumed: Some(launched.resumed),
            ..report(Some("running"), Some(session_id.clone()), None)
        };
        if self
            .api
            .report(started)
            .await
            .is_err()
        {
            // Not fatal by itself — the lease renewals below carry the same claim, and the
            // supervisor already holds a deadline for this session.
            eprintln!("[relay] 트리거 작업 시작 보고가 실패했습니다 ({})", claimed.job.id);
        }

        self.watch(deployment, &claimed, &session_id, &report).await;
        self.remove_running(&key, &claimed.job.id);
    }

    /// Follows one session until its first turn ends.
    ///
    /// §3: **the job's end is not the session's end.** The session stays idle afterwards so the
    /// person can carry on in it; what closes the job — and frees its place here — is the first
    /// turn finishing.
    async fn watch<F>(
        &self,
        deployment: &TriggerDeployment,
        claimed: &ClaimedJob,
        session_id: &str,
        report: &F,
    ) where
        F: Fn(Option<&str>, Option<String>, Option<String>) -> ReportRequest,
    {
        let deployment_id = deployment.deployment_id.as_str();
        let mut seen_running = false;
        let mut reported_waiting = false;
        let mut since_renew = Duration::ZERO;

        loop {
            tokio::time::sleep(self.config.watch_every).await;
            since_renew += self.config.watch_every;

            match self.launcher.poll(deployment_id, session_id).await {
                SessionState::Starting => {}
                SessionState::Running => {
                    seen_running = true;
                    if reported_waiting {
                        reported_waiting = false;
                        let _ = self.api.report(report(Some("running"), None, None)).await;
                    }
                }
                SessionState::WaitingPermission => {
                    seen_running = true;
                    if !reported_waiting {
                        reported_waiting = true;
                        let _ = self
                            .api
                            .report(report(Some("waiting_permission"), None, None))
                            .await;
                    }
                }
                SessionState::Idle => {
                    // Idle *before* the first turn started is the CLI waiting for the prompt, not
                    // a turn that ended. Only the running → idle transition closes the job.
                    if !seen_running {
                        continue;
                    }
                    match self.api.report(report(Some("done"), None, None)).await {
                        Ok(_) => {
                            jobguard::release(deployment_id, &claimed.job.id).await;
                        }
                        Err(_) => {
                            // A `done` the server never heard leaves the job claimed, so the
                            // supervision is kept: the lease lapses and the server closes the job
                            // itself. Releasing here would end the session's deadline while the
                            // server still thinks an agent is working.
                            eprintln!(
                                "[relay] 트리거 작업 완료 보고가 실패했습니다 ({})",
                                claimed.job.id
                            );
                        }
                    }
                    return;
                }
                SessionState::Failed(error) => {
                    let _ = self.api.report(report(Some("failed"), None, Some(error))).await;
                    jobguard::release(deployment_id, &claimed.job.id).await;
                    return;
                }
                SessionState::Gone => {
                    let _ = self
                        .api
                        .report(report(
                            Some("failed"),
                            None,
                            Some("세션이 사라졌습니다".to_string()),
                        ))
                        .await;
                    jobguard::release(deployment_id, &claimed.job.id).await;
                    return;
                }
            }

            if since_renew >= self.config.renew_every {
                since_renew = Duration::ZERO;
                if !self.renew(deployment, claimed, report).await {
                    return;
                }
            }
        }
    }

    /// One lease renewal. Answers whether the job may carry on.
    async fn renew<F>(&self, deployment: &TriggerDeployment, claimed: &ClaimedJob, report: &F) -> bool
    where
        F: Fn(Option<&str>, Option<String>, Option<String>) -> ReportRequest,
    {
        let deployment_id = deployment.deployment_id.as_str();
        let request_started_ms = self.ctx.now_ms() as i64;
        match self.api.report(report(None, None, None)).await {
            Ok(ack) => {
                let Some(lease_until) = ack.lease_until else {
                    return true;
                };
                // Only ever on a success. A timeout, a dropped connection or a 5xx must leave the
                // deadline exactly where it is — which happens by itself, because this is not
                // reached.
                let renewed = JobLease {
                    job_id: claimed.job.id.clone(),
                    claimed_by: deployment.device_id.clone(),
                    request_started_ms,
                    server_now: ack.server_now,
                    lease_until,
                };
                let killer = self.launcher.killer();
                if let Err(e) =
                    jobguard::renew(self.ctx.as_ref(), killer.as_ref(), deployment_id, &renewed).await
                {
                    eprintln!("[relay] 트리거 작업 리스를 연장하지 못했습니다: {e}");
                    return false;
                }
                true
            }
            Err(TriggerApiError::Refused(status)) => {
                // The server saying no — cancelled, closed, not this runner, token dead — is final,
                // and the agent is still editing files until something stops it.
                let killer = self.launcher.killer();
                let _ = jobguard::abort(
                    self.ctx.as_ref(),
                    killer.as_ref(),
                    deployment_id,
                    &claimed.job.id,
                    &format!("server {status}"),
                )
                .await;
                false
            }
            // Silence. The supervisor's own deadline is what ends this if it goes on.
            Err(_) => true,
        }
    }

    /// What `trigger.list` answers for one server.
    pub fn state(&self, deployment_id: &str) -> TriggerState {
        TriggerState {
            running: self.running(deployment_id),
            skipped: self.skipped_of(deployment_id),
            worker_active: true,
        }
    }

    /// What every account of this server left queued, together.
    pub fn skipped_of(&self, deployment_id: &str) -> Vec<SkippedJob> {
        let entries = self.entries.lock().expect("trigger lock");
        self.keys_of_locked(&entries, deployment_id)
            .iter()
            .filter_map(|k| entries.get(k))
            .flat_map(|e| e.skipped.clone())
            .collect()
    }

    /// What every account of this server is running here, together.
    pub fn running(&self, deployment_id: &str) -> Vec<RunningJob> {
        let entries = self.entries.lock().expect("trigger lock");
        self.keys_of_locked(&entries, deployment_id)
            .iter()
            .filter_map(|k| entries.get(k))
            .flat_map(|e| e.running.iter().map(|(job, _)| job.clone()))
            .collect()
    }

    // ---- entry bookkeeping ----

    fn keys_of_locked(
        &self,
        entries: &HashMap<ConnectionKey, Entry>,
        deployment_id: &str,
    ) -> Vec<ConnectionKey> {
        let mut keys: Vec<ConnectionKey> = entries
            .keys()
            .filter(|(d, _)| d == deployment_id)
            .cloned()
            .collect();
        keys.sort();
        keys
    }

    fn deployment(&self, key: &ConnectionKey) -> Option<TriggerDeployment> {
        self.entries
            .lock()
            .expect("trigger lock")
            .get(key)
            .map(|e| e.deployment.clone())
    }

    /// Records a job this server is running, together with the report template that can close it
    /// from outside the loop (RLY-5-4). Both move as one: a running job with no way to report it is
    /// what leaves a server believing an agent is still working.
    fn add_running(&self, key: &ConnectionKey, running: RunningJob, report: ReportRequest) {
        if let Some(entry) = self.entries.lock().expect("trigger lock").get_mut(key) {
            entry.running.push((running, report));
        }
    }

    fn remove_running(&self, key: &ConnectionKey, job_id: &str) {
        if let Some(entry) = self.entries.lock().expect("trigger lock").get_mut(key) {
            entry.running.retain(|(job, _)| job.job_id != job_id);
        }
    }

    /// Ends every job this server is running, tells the server each was aborted, and kills the
    /// sessions through `jobguard` (RLY-5-4). Answers whether there was any.
    ///
    /// Called by [`crate::auth::lifecycle::Lifecycle`] — 전체 작업 중단, a logout, a device that was
    /// revoked. The report goes first: once `jobguard::abort` has killed the session the loop that
    /// would have reported `failed` is gone, and a job left `running` on the server blocks the next
    /// one until its lease lapses.
    pub async fn abort_running(&self, deployment_id: &str, reason: &str) -> bool {
        let mut any = false;
        for (d, account) in self.keys_of(deployment_id) {
            any |= self.abort_running_account(&d, &account, reason).await;
        }
        any
    }

    /// The same, for one account of one server only (IST-75) — what disconnecting that account
    /// does. The server's other accounts keep their jobs.
    pub async fn abort_running_account(
        &self,
        deployment_id: &str,
        account_user_id: &str,
        reason: &str,
    ) -> bool {
        let key = (deployment_id.to_string(), account_user_id.to_string());
        let reports: Vec<ReportRequest> = self
            .entries
            .lock()
            .expect("trigger lock")
            .get(&key)
            .map(|e| e.running.iter().map(|(_, report)| report.clone()).collect())
            .unwrap_or_default();
        if reports.is_empty() {
            return false;
        }
        let killer = self.launcher.killer();
        for mut report in reports {
            let job_id = report.job_id.clone();
            report.status = Some("failed".to_string());
            report.error = Some(reason.to_string());
            if let Err(e) = self.api.report(report).await {
                // Said and not retried: the session still has to die, and the server's own lease
                // is what closes the job if this never arrived.
                eprintln!("[relay] 트리거 작업 중단 보고가 실패했습니다 ({job_id}): {e}");
            }
            let _ = jobguard::abort(
                self.ctx.as_ref(),
                killer.as_ref(),
                deployment_id,
                &job_id,
                reason,
            )
            .await;
            self.remove_running(&key, &job_id);
        }
        true
    }

    /// Replaces the skipped list, logging each job the first time it is skipped for a reason.
    fn set_skipped(&self, key: &ConnectionKey, skipped: Vec<SkippedJob>) {
        let deployment_id = key.0.as_str();
        let mut entries = self.entries.lock().expect("trigger lock");
        let Some(entry) = entries.get_mut(key) else {
            return;
        };
        for item in &skipped {
            if !entry.skipped.contains(item) {
                eprintln!(
                    "[relay] 트리거 작업을 건너뜁니다 ({deployment_id}, {}): {:?} {}",
                    item.job_id,
                    item.reason,
                    item.prefix.as_deref().unwrap_or("")
                );
            }
        }
        entry.skipped = skipped;
    }

    /// The signed `Authorization` header for one request, or `None` when this app cannot build one.
    fn device_request(
        &self,
        deployment: &TriggerDeployment,
        method: &str,
        path: &str,
        body: Vec<u8>,
    ) -> Option<DeviceRequest> {
        let identity = match crate::crypto::device_identity::DeviceIdentity::load_or_create(
            self.ctx.secrets(),
        ) {
            Ok(identity) => identity,
            Err(e) => {
                eprintln!("[relay] 기기 신원 키를 열 수 없습니다: {e}");
                return None;
            }
        };
        let ts_ms = self.ctx.now_ms() as i64;
        let authorization = crate::auth::lease::device_auth_header(
            &identity,
            &deployment.deployment_id,
            &deployment.device_id,
            ts_ms,
            method,
            path,
            &body,
        )
        .ok()?;
        Some(DeviceRequest {
            deployment_id: deployment.deployment_id.clone(),
            device_id: deployment.device_id.clone(),
            org_id: deployment.org_id.clone(),
            authorization,
            body,
        })
    }
}

/// The runner and model a claimed job starts with.
///
/// A trigger stores a runner id, and runner ids are per computer: a runner re-created here, or one
/// picked while another target was selected, leaves the trigger naming a runner this app does not
/// have — and every job failed at once with `runner not found` (IST-23). So the trigger's runner
/// is used when it is installed here; otherwise the project mapping's default runner (with the
/// mapping's model, since the trigger's model belongs to the runner it named). With neither, the
/// trigger's id stands and the start reports what is missing.
pub fn pick_runner(
    installed: &[String],
    trigger_runner: Option<&str>,
    trigger_model: Option<&str>,
    mapping: &ProjectMapping,
) -> (String, String) {
    let mapping_model = || mapping.default_model.clone().unwrap_or_default();
    match (trigger_runner, mapping.default_runner_id.as_deref()) {
        (Some(id), _) if installed.iter().any(|r| r == id) => (
            id.to_string(),
            trigger_model.map(str::to_string).unwrap_or_else(mapping_model),
        ),
        (_, Some(fallback)) if installed.iter().any(|r| r == fallback) => {
            if let Some(id) = trigger_runner {
                eprintln!("[relay] 트리거의 러너({id})가 이 컴퓨터에 없어 프로젝트 기본 러너({fallback})로 실행합니다");
            }
            (fallback.to_string(), mapping_model())
        }
        (Some(id), _) => (
            id.to_string(),
            trigger_model.map(str::to_string).unwrap_or_else(mapping_model),
        ),
        (None, fallback) => (fallback.unwrap_or_default().to_string(), mapping_model()),
    }
}

/// Files a trigger job's session as a conversation (IST-23).
///
/// The browser lists conversations, not sessions, and the bridge only translates a session's
/// output when the session is joined to one — so a session started here ran with nothing in the
/// 대화형 세션 list and no transcript to open. This writes what `conversation.start` writes: the
/// row, the start arguments, the session join, and the prompt as the user's line. After that the
/// person can open the conversation and carry on in it like any other.
async fn open_conversation(
    ctx: &super::SharedRuntime,
    spec: &LaunchSpec,
    session_id: &str,
) -> Result<String, String> {
    use base64::Engine;
    use rand_core::RngCore;
    let mut bytes = [0u8; 16];
    rand_core::OsRng.fill_bytes(&mut bytes);
    let conversation_id = format!(
        "conv_{}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
    );
    let deployment_id = spec.deployment_id.as_str();
    let rt = ctx.as_ref();

    super::turns::create(
        rt,
        &super::turns::ConversationRow {
            deployment_id: deployment_id.to_string(),
            conversation_id: conversation_id.clone(),
            kind: "issue".into(),
            project_id: spec.project_id.clone(),
            issue_id: (!spec.issue_code.is_empty()).then(|| spec.issue_code.clone()),
            revision: 0,
            generation: 1,
        },
    )
    .map_err(|e| e.to_string())?;
    super::conversations::set_account(rt, deployment_id, &conversation_id, &spec.account_user_id)
        .map_err(|e| e.to_string())?;
    let org = (!spec.org_id.is_empty()).then_some(spec.org_id.as_str());
    let workspace_id = super::workspaces::ensure(rt, deployment_id, org, &spec.project_prefix)
        .await
        .map(|w| w.workspace_id)
        .unwrap_or_default();
    super::conversations::save_start(
        rt,
        deployment_id,
        &conversation_id,
        &super::conversations::StartMeta {
            org_id: spec.org_id.clone(),
            workspace_id,
            runner_id: spec.runner_id.clone(),
            model: spec.model.clone(),
            mode: spec.permission_mode.clone().unwrap_or_default(),
            effort: spec.effort.clone(),
            title: Some(spec.title.clone()),
        },
    )
    .map_err(|e| e.to_string())?;
    super::conversations::set_session_id(rt, deployment_id, &conversation_id, session_id)
        .map_err(|e| e.to_string())?;
    record_job_prompt(ctx, spec, &conversation_id)?;
    Ok(conversation_id)
}

/// The job's prompt as the user's line of the conversation, so the transcript shows what each
/// turn was asked.
fn record_job_prompt(
    ctx: &super::SharedRuntime,
    spec: &LaunchSpec,
    conversation_id: &str,
) -> Result<(), String> {
    super::outbox::EventLog::new(ctx.clone())
        .record(
            &spec.deployment_id,
            conversation_id,
            super::protocol::InnerEvent::ConversationDelta(super::protocol::ConversationDelta {
                conversation_id: conversation_id.to_string(),
                generation: 0,
                seq: 0,
                emitted_at_ms: 0,
                turn_id: format!("job_{}", spec.lease.job_id),
                channel: "user".into(),
                text_delta: spec.prompt.clone(),
            }),
        )
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// How far a permission mode reaches, for comparing a session's mode with a job's ceiling.
/// `None` for a mode this app does not know, which is never treated as being under a ceiling.
fn mode_rank(mode: &str) -> Option<u8> {
    match mode {
        "plan" => Some(0),
        "default" => Some(1),
        "acceptEdits" => Some(2),
        "dontAsk" => Some(3),
        "bypassPermissions" => Some(4),
        _ => None,
    }
}

/// Whether a job may go into an existing conversation of its issue (IST-48) — one a trigger job
/// opened or one a person opened from the issue alike.
///
/// The runner has to be the same — one CLI cannot pick up another's thread — and the session's
/// current mode must not reach past the job's ceiling. The mode is the conversation's *current*
/// one: a person who switched the session to `bypassPermissions` has made it a session a `plan`
/// job does not go into.
pub fn continuable(
    start: &super::conversations::StartMeta,
    runner_id: &str,
    ceiling: Option<&str>,
) -> bool {
    if start.runner_id.is_empty() || start.runner_id != runner_id {
        return false;
    }
    match (mode_rank(&start.mode), mode_rank(ceiling.unwrap_or("plan"))) {
        (Some(session), Some(ceiling)) => session <= ceiling,
        _ => false,
    }
}

/// The issue's most recent conversation on this computer, with its start record. With `account`,
/// only that account's conversations are considered (IST-75): a job claimed for one account must
/// not continue in another account's session.
fn last_issue_conversation(
    ctx: &dyn super::RuntimeContext,
    deployment_id: &str,
    issue_code: &str,
    account: Option<&str>,
) -> Option<(String, super::conversations::StartMeta)> {
    if issue_code.is_empty() {
        return None;
    }
    let id = super::conversations::of_issue(ctx, deployment_id, issue_code)
        .ok()?
        .into_iter()
        .find(|id| {
            account.is_none_or(|account| {
                super::conversations::account_of(ctx, deployment_id, id) == account
            })
        })?;
    let start = super::conversations::load_start(ctx, deployment_id, &id).ok()?;
    Some((id, start))
}

// ---------------------------------------------------------------------------
// The real launcher
// ---------------------------------------------------------------------------

/// [`SessionLauncher`] over the ported session machinery — the desktop's own path, unchanged.
///
/// `start_session` is the only entry point that takes a permission mode and puts a permission
/// prompt on screen (design §4, "경로는 `start_session` 하나로 통일한다"), and it is also what
/// registers the lease with `jobguard` before it spawns anything. The one-shot `dispatch` path is
/// deliberately not used here: it has no permission mode at all, so a trigger set to `plan` would
/// run with whatever the CLI defaults to.
pub struct RuntimeSessionLauncher {
    ctx: super::SharedRuntime,
    sessions: super::sessions::SessionStore,
}

impl RuntimeSessionLauncher {
    pub fn new(ctx: super::SharedRuntime, sessions: super::sessions::SessionStore) -> Self {
        RuntimeSessionLauncher { ctx, sessions }
    }
}

impl RuntimeSessionLauncher {
    /// Sends a job into the issue's last conversation (IST-48). `None` when there is none
    /// it can go into, and the caller starts a new one as before.
    ///
    /// The child is always started again, resuming the CLI's own thread — the rule the 대화창
    /// follows for a conversation whose session has ended — even when the old one is still idle.
    /// A live child's MCP config carries the previous job's token or its owner's own, and this
    /// turn's writes have to be this job's; the restart is also where `jobguard` registers this
    /// job's lease.
    async fn continue_in_last(&self, spec: &LaunchSpec) -> Option<Result<Launched, String>> {
        use super::sessions::SessionStatus;
        let rt = self.ctx.as_ref();
        let deployment_id = spec.deployment_id.as_str();
        let (conversation_id, mut start) =
            last_issue_conversation(rt, deployment_id, &spec.issue_code, Some(&spec.account_user_id))?;
        if !continuable(&start, &spec.runner_id, spec.permission_mode.as_deref()) {
            eprintln!(
                "[relay] {} 의 기존 세션은 러너나 권한이 달라 새 세션으로 시작합니다",
                spec.issue_code
            );
            return None;
        }
        // Read under the conversation's lock: a person's prompt that got in first has already
        // turned the child to Running, and one that comes later waits for the new child.
        let _held = self
            .sessions
            .lock_conversation(deployment_id, &conversation_id)
            .await;
        let previous_id = super::conversations::session_id(rt, deployment_id, &conversation_id)
            .ok()
            .flatten()?;
        let previous = self.sessions.get(deployment_id, &previous_id).await?;
        // Without the CLI's own id there is no thread to continue.
        let native = previous.native_session_id.clone()?;
        match previous.status {
            // Somebody started a turn after the busy check. Not interrupted — a new session.
            SessionStatus::Starting | SessionStatus::Running => return None,
            SessionStatus::Idle => {
                let _ = super::sessions::stop(&self.sessions, deployment_id, &previous_id).await;
                // `stop` only raises the kill flag. Two CLIs on one thread is not something to
                // find out about, so the old one has to be gone before `--resume` starts.
                let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
                loop {
                    let ended = self
                        .sessions
                        .get(deployment_id, &previous_id)
                        .await
                        .is_none_or(|s| matches!(s.status, SessionStatus::Exited | SessionStatus::Failed));
                    if ended {
                        break;
                    }
                    if tokio::time::Instant::now() >= deadline {
                        eprintln!("[relay] {previous_id} 가 멈추지 않아 새 세션으로 시작합니다");
                        return None;
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
            SessionStatus::Exited | SessionStatus::Failed => {}
        }

        let session = match super::sessions::start(
            &self.ctx,
            &self.sessions,
            super::sessions::StartInput {
                issue_code: spec.issue_code.clone(),
                issue_title: None,
                deployment_id: deployment_id.to_string(),
                title: start.title.clone(),
                runner_id: spec.runner_id.clone(),
                model: spec.model.clone(),
                cwd: Some(spec.cwd.clone()),
                resume_session_id: Some(native),
                permission_mode: spec.permission_mode.clone(),
                // Continuing: the effort the conversation was left at.
                effort: start.effort.clone(),
                // Same as a new job's session — see `start` below.
                isolated: true,
                connect_mcp: None,
                job_token: Some(spec.job_token.clone()),
                job_lease: Some(spec.lease.clone()),
                account_user_id: spec.account_user_id.clone(),
            },
        )
        .await
        {
            Ok(session) => session,
            Err(e) => return Some(Err(e)),
        };
        if let Err(e) =
            super::conversations::set_session_id(rt, deployment_id, &conversation_id, &session.id)
        {
            // The conversation would still point at the stopped child, and the next prompt there
            // would start a third. Failed rather than run where nobody can follow it.
            let _ = super::sessions::stop(&self.sessions, deployment_id, &session.id).await;
            return Some(Err(format!("대화-세션 연결을 저장하지 못했습니다: {e}")));
        }
        // The relaunch runs with this job's model and mode; the record says so, and the snapshot
        // tells any open tab.
        start.model = spec.model.clone();
        start.mode = spec.permission_mode.clone().unwrap_or_default();
        if let Err(e) = super::conversations::save_start(rt, deployment_id, &conversation_id, &start) {
            eprintln!("[relay] conversation start arguments not stored: {e}");
        } else if let Ok(Some((event, _))) =
            super::conversations::snapshot(&self.ctx, deployment_id, &conversation_id)
        {
            let _ = super::outbox::EventLog::new(self.ctx.clone()).record(
                deployment_id,
                &conversation_id,
                event,
            );
        }
        if let Err(e) = record_job_prompt(&self.ctx, spec, &conversation_id) {
            eprintln!("[relay] 트리거 프롬프트를 대화에 기록하지 못했습니다: {e}");
        }
        if let Err(e) = super::sessions::send_prompt(
            rt,
            &self.sessions,
            deployment_id,
            &session.id,
            &spec.prompt,
        )
        .await
        {
            return Some(Err(e));
        }
        eprintln!(
            "[relay] {} 의 작업을 기존 대화 {conversation_id} 에 이어 보냈습니다 ({})",
            spec.issue_code, session.id
        );
        Some(Ok(Launched {
            session_id: session.id,
            conversation_id: Some(conversation_id),
            resumed: true,
        }))
    }
}

impl SessionLauncher for RuntimeSessionLauncher {
    fn start<'a>(
        &'a self,
        mut spec: LaunchSpec,
    ) -> Pin<Box<dyn Future<Output = Result<Launched, String>> + Send + 'a>> {
        Box::pin(async move {
            if spec.continue_session {
                if let Some(result) = self.continue_in_last(&spec).await {
                    return result;
                }
            }
            // A new conversation: the project's default effort, else the runner's (IST-111).
            spec.effort = super::sessions::initial_effort(
                self.ctx.as_ref(),
                &spec.runner_id,
                spec.effort.as_deref(),
            )
            .await;
            let session = super::sessions::start(
                &self.ctx,
                &self.sessions,
                super::sessions::StartInput {
                    issue_code: spec.issue_code.clone(),
                    issue_title: None,
                    deployment_id: spec.deployment_id.clone(),
                    title: Some(spec.title.clone()),
                    runner_id: spec.runner_id.clone(),
                    model: spec.model.clone(),
                    cwd: Some(spec.cwd.clone()),
                    resume_session_id: None,
                    permission_mode: spec.permission_mode.clone(),
                    effort: spec.effort.clone(),
                    // Cut off from the MCP servers in the runner's own config. One of them is
                    // usually this tracker under its owner's personal token, and an agent that
                    // wrote through it looked like the owner acting by hand — the server could not
                    // tell its status change from a person's, and fired the next trigger on the
                    // issue the agent was still working on (IST-48).
                    isolated: true,
                    connect_mcp: None,
                    // §2: the session's MCP config runs under the job's own credential, so a write
                    // the agent makes is distinguishable from one its owner makes.
                    job_token: Some(spec.job_token.clone()),
                    // Registered with `jobguard` inside `start`, before the child is spawned.
                    job_lease: Some(spec.lease.clone()),
                    account_user_id: spec.account_user_id.clone(),
                },
            )
            .await?;
            // Filed as a conversation before the prompt goes in, so the turn it starts is already
            // translated into that conversation's events (IST-23).
            let conversation_id = match open_conversation(&self.ctx, &spec, &session.id).await {
                Ok(id) => Some(id),
                Err(e) => {
                    // The job still runs; what is lost is the browser's view of it. Said, not swallowed.
                    eprintln!("[relay] 트리거 세션을 대화로 등록하지 못했습니다: {e}");
                    None
                }
            };
            // Two steps because `start` takes no prompt: the CLI comes up idle and waits on stdin.
            super::sessions::send_prompt(
                self.ctx.as_ref(),
                &self.sessions,
                &spec.deployment_id,
                &session.id,
                &spec.prompt,
            )
            .await?;
            Ok(Launched { session_id: session.id, conversation_id, resumed: false })
        })
    }

    fn poll<'a>(
        &'a self,
        deployment_id: &'a str,
        session_id: &'a str,
    ) -> Pin<Box<dyn Future<Output = SessionState> + Send + 'a>> {
        Box::pin(async move {
            let Some(session) =
                super::sessions::get_session(&self.sessions, deployment_id, session_id).await
            else {
                return SessionState::Gone;
            };
            match session.status {
                super::sessions::SessionStatus::Starting => SessionState::Starting,
                super::sessions::SessionStatus::Running => {
                    // A turn that stopped at a permission prompt has not ended — a person has to
                    // answer it — and the queue is told so rather than left saying "running".
                    if super::sessions::pending_permissions(&self.sessions, deployment_id, session_id)
                        .await
                        .is_empty()
                    {
                        SessionState::Running
                    } else {
                        SessionState::WaitingPermission
                    }
                }
                super::sessions::SessionStatus::Idle => SessionState::Idle,
                super::sessions::SessionStatus::Failed => {
                    SessionState::Failed(session.error.unwrap_or_else(|| "세션이 실패했습니다".into()))
                }
                super::sessions::SessionStatus::Exited => {
                    SessionState::Failed(session.error.unwrap_or_else(|| "세션이 종료되었습니다".into()))
                }
            }
        })
    }

    fn killer(&self) -> Arc<dyn SessionKiller> {
        Arc::new(self.sessions.clone())
    }

    fn continuation_busy<'a>(
        &'a self,
        deployment_id: &'a str,
        issue_code: &'a str,
    ) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>> {
        Box::pin(async move {
            let rt = self.ctx.as_ref();
            let Some((conversation_id, _)) = last_issue_conversation(rt, deployment_id, issue_code, None)
            else {
                return false;
            };
            let Ok(Some(session_id)) =
                super::conversations::session_id(rt, deployment_id, &conversation_id)
            else {
                return false;
            };
            self.sessions
                .get(deployment_id, &session_id)
                .await
                .is_some_and(|session| {
                    matches!(
                        session.status,
                        super::sessions::SessionStatus::Starting
                            | super::sessions::SessionStatus::Running
                    )
                })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mapping(default_runner: Option<&str>, default_model: Option<&str>) -> ProjectMapping {
        ProjectMapping {
            deployment_id: "https://a.test".into(),
            prefix: "FON".into(),
            org_id: None,
            org_name: None,
            source_path: "/tmp/fon".into(),
            default_runner_id: default_runner.map(str::to_string),
            default_model: default_model.map(str::to_string),
            extra_prompt: None,
            default_effort: None,
        }
    }

    #[test]
    fn the_triggers_runner_is_used_when_it_is_installed_here() {
        let installed = vec!["r_claude".to_string(), "r_codex".to_string()];
        let m = mapping(Some("r_codex"), Some("gpt"));
        assert_eq!(
            pick_runner(&installed, Some("r_claude"), Some("sonnet"), &m),
            ("r_claude".to_string(), "sonnet".to_string())
        );
    }

    #[test]
    fn a_runner_missing_here_falls_back_to_the_mappings_default_with_its_model() {
        let installed = vec!["r_codex".to_string()];
        let m = mapping(Some("r_codex"), Some("gpt"));
        assert_eq!(
            pick_runner(&installed, Some("gone"), Some("sonnet"), &m),
            ("r_codex".to_string(), "gpt".to_string())
        );
    }

    #[test]
    fn with_no_usable_fallback_the_triggers_runner_stands() {
        let m = mapping(None, None);
        assert_eq!(
            pick_runner(&[], Some("gone"), Some("sonnet"), &m),
            ("gone".to_string(), "sonnet".to_string())
        );
        assert_eq!(pick_runner(&[], None, None, &m), (String::new(), String::new()));
    }

    #[tokio::test]
    async fn a_trigger_session_is_listed_as_a_conversation_with_its_prompt() {
        const A: &str = "https://a.trigger-conversation.test";
        let ctx = Arc::new(crate::runtime::test_ctx::InMemoryRuntimeContext::new());
        ctx.register_deployment(A);
        let shared: crate::runtime::SharedRuntime = ctx.clone();
        let spec = LaunchSpec {
            deployment_id: A.into(),
            account_user_id: "u_alice".into(),
            org_id: "org_a".into(),
            project_id: Some("p_1".into()),
            project_prefix: "FON".into(),
            issue_code: "FON-12".into(),
            title: "리뷰 요청되면 QA".into(),
            runner_id: "claude".into(),
            model: "sonnet".into(),
            cwd: "/tmp/fon".into(),
            permission_mode: Some("acceptEdits".into()),
            effort: None,
            prompt: "FON-12 를 고쳐 줘".into(),
            job_token: "itk_job".into(),
            lease: JobLease {
                job_id: "job_1".into(),
                claimed_by: "dev_a".into(),
                request_started_ms: 0,
                server_now: String::new(),
                lease_until: String::new(),
            },
            continue_session: true,
        };

        let conversation = open_conversation(&shared, &spec, "sess-1").await.expect("open");

        // Listed where the browser looks, joined to the session the bridge translates from.
        let listed = crate::runtime::conversations::list(ctx.as_ref(), A).expect("list");
        let row = listed
            .iter()
            .find(|c| c.conversation_id == conversation)
            .expect("listed");
        assert_eq!(row.issue_code.as_deref(), Some("FON-12"));
        assert_eq!(row.start.runner_id, "claude");
        assert_eq!(row.start.mode, "acceptEdits");
        assert_eq!(
            crate::runtime::conversations::conversation_of_session(ctx.as_ref(), A, "sess-1")
                .expect("join"),
            Some(conversation.clone())
        );
        // The prompt is the conversation's first line, so the transcript opens with the question.
        assert!(row.last_seq >= 0, "the prompt was recorded");
        // And it runs as the account whose connection claimed the job (IST-75).
        assert_eq!(
            crate::runtime::conversations::account_of(ctx.as_ref(), A, &conversation),
            "u_alice"
        );
    }

    fn start_meta(runner: &str, mode: &str) -> crate::runtime::conversations::StartMeta {
        crate::runtime::conversations::StartMeta {
            runner_id: runner.into(),
            mode: mode.into(),
            effort: None,
            ..Default::default()
        }
    }

    #[test]
    fn a_job_continues_only_a_session_of_its_runner_within_its_ceiling() {
        let s = start_meta("claude", "acceptEdits");
        assert!(continuable(&s, "claude", Some("acceptEdits")));
        assert!(continuable(&s, "claude", Some("bypassPermissions")));
        // Past the ceiling: an acceptEdits session does not take a plan job.
        assert!(!continuable(&s, "claude", Some("plan")));
        // Another runner cannot pick up this one's thread.
        assert!(!continuable(&s, "codex", Some("acceptEdits")));
        // A conversation with no start record has no runner to match.
        assert!(!continuable(&start_meta("", "plan"), "", Some("plan")));
        // A mode this app does not know is never read as under a ceiling.
        assert!(!continuable(&start_meta("claude", "yolo"), "claude", Some("bypassPermissions")));
    }

    #[test]
    fn the_checkout_is_found_by_the_subject_codes_prefix() {
        let job = QueuedJob {
            subject_code: Some("FON-12".into()),
            ..QueuedJob::default()
        };
        assert_eq!(job.prefix(), Some("FON"));

        // A job with no subject has no prefix to map, and is left for a machine that can.
        assert_eq!(QueuedJob::default().prefix(), None);
    }

    #[test]
    fn only_a_queued_job_that_is_neither_stale_nor_expired_is_taken() {
        let base = QueuedJob {
            status: "queued".into(),
            ..QueuedJob::default()
        };
        assert!(base.is_takeable());
        assert!(!QueuedJob { stale: true, ..base.clone() }.is_takeable());
        assert!(!QueuedJob { expired: true, ..base.clone() }.is_takeable());
        assert!(!QueuedJob { status: "running".into(), ..base }.is_takeable());
    }
}
