//! The personal-trigger worker end to end (RLY-3-7, IST-23).
//!
//! Every case here is about what the loop takes and what it leaves alone:
//!
//!  1. a queued job is claimed, launched and reported with **no approval step** — nothing is asked
//!     on this machine (IST-23);
//!  2. a definition that changed between the listing and the claim is retried on the next poll,
//!     under the version the server now lists;
//!  3. a job this computer cannot run — no subject, or no folder mapping — is left queued and
//!     reported as skipped with the reason;
//!  4. two servers poll independently, and one losing its lease stops only its own polling (D8);
//!  5. jobs run side by side up to this computer's limit even in one mapped folder — the agent
//!     makes its own worktree — while two jobs on one issue still run one at a time; the rest stay
//!     queued, and a freed place starts the next one oldest first (IST-29).
//!
//! The server is a fake [`TriggerApi`] and the session machinery is a fake [`SessionLauncher`], so
//! what is under test is the worker's own decisions: what it asks for, what it refuses to ask for,
//! and in which order. Everything else — the runtime context, the event sink, the issue locks,
//! `jobguard` — is the real thing.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use simple_issue_tracker_relay_lib::auth::lease::LeaseGate;
use simple_issue_tracker_relay_lib::runtime::context::RuntimeContext;
use simple_issue_tracker_relay_lib::runtime::jobguard::{self, SessionKiller};
use simple_issue_tracker_relay_lib::runtime::jobs::JobStore;
use simple_issue_tracker_relay_lib::runtime::projects::{self, ProjectMapping};
use simple_issue_tracker_relay_lib::runtime::test_ctx::InMemoryRuntimeContext;
use simple_issue_tracker_relay_lib::runtime::triggers::{
    ClaimRequest, ClaimedJob, DeviceRequest, LaunchSpec, Launched, QueuedJob, ReportAck, ReportRequest,
    SessionLauncher, SessionState, SkipReason, TriggerApi, TriggerApiError, TriggerDeployment,
    TriggerWorker, WorkerConfig,
};

// **Every test declares deployment ids of its own**, and there is deliberately no shared pair here
// to reach for: `jobguard`'s registry and the issue locks are process-global and the tests in
// this binary run in parallel, so two tests sharing a deployment id would see each other's
// supervision. `jobguard`'s own tests do the same thing for the same reason.
const DEVICE_A: &str = "dev_5BsJZSPshSbKBs11uZRzuQ";
const DEVICE_B: &str = "dev_zGXqvyeSkOnjFVYyQRmpxw";
const ORG: &str = "org_a";
const V1: &str = "9f3c21aa0b1c2d3e";
const V2: &str = "11223344556677ff";

// ---------------------------------------------------------------------------
// The fake server
// ---------------------------------------------------------------------------

#[derive(Default)]
struct ApiState {
    /// What `GET …/jobs` answers, per deployment.
    queues: HashMap<String, Vec<QueuedJob>>,
    /// The version the server considers current, per trigger. A claim quoting anything else is
    /// refused `TRIGGER_APPROVAL_STALE`, exactly as `agentJobService.claimJob` does.
    current_version: HashMap<String, String>,
    claims: Vec<ClaimRequest>,
    reports: Vec<ReportRequest>,
    lists: Vec<DeviceRequest>,
}

#[derive(Default)]
struct FakeApi {
    state: Mutex<ApiState>,
}

impl FakeApi {
    fn queue(&self, deployment_id: &str, jobs: Vec<QueuedJob>) {
        let mut state = self.state.lock().expect("api lock");
        for job in &jobs {
            state
                .current_version
                .insert(job.trigger_id.clone(), job.definition_version.clone());
        }
        state.queues.insert(deployment_id.to_string(), jobs);
    }

    /// The definition changed on the server — a rule was edited while its job sat in the queue.
    fn bump_version(&self, trigger_id: &str, version: &str) {
        self.state
            .lock()
            .expect("api lock")
            .current_version
            .insert(trigger_id.to_string(), version.to_string());
    }

    fn claims(&self) -> Vec<ClaimRequest> {
        self.state.lock().expect("api lock").claims.clone()
    }

    fn reports(&self) -> Vec<ReportRequest> {
        self.state.lock().expect("api lock").reports.clone()
    }

    fn statuses(&self) -> Vec<String> {
        self.reports()
            .into_iter()
            .filter_map(|r| r.status)
            .collect()
    }

    fn lists_for(&self, deployment_id: &str) -> usize {
        self.state
            .lock()
            .expect("api lock")
            .lists
            .iter()
            .filter(|r| r.deployment_id == deployment_id)
            .count()
    }
}

impl TriggerApi for FakeApi {
    fn list_jobs<'a>(
        &'a self,
        request: DeviceRequest,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<QueuedJob>, TriggerApiError>> + Send + 'a>> {
        Box::pin(async move {
            let mut state = self.state.lock().expect("api lock");
            let jobs = state
                .queues
                .get(&request.deployment_id)
                .cloned()
                .unwrap_or_default();
            state.lists.push(request);
            Ok(jobs)
        })
    }

    fn claim<'a>(
        &'a self,
        request: ClaimRequest,
    ) -> Pin<Box<dyn Future<Output = Result<ClaimedJob, TriggerApiError>> + Send + 'a>> {
        Box::pin(async move {
            let mut state = self.state.lock().expect("api lock");
            let job = state
                .queues
                .get(&request.device.deployment_id)
                .and_then(|jobs| jobs.iter().find(|j| j.id == request.job_id).cloned())
                .ok_or(TriggerApiError::Refused(404))?;
            let current = state
                .current_version
                .get(&job.trigger_id)
                .cloned()
                .unwrap_or_default();
            state.claims.push(request.clone());
            if current != request.definition_version {
                return Err(TriggerApiError::DefinitionChanged);
            }
            // Taken: the next listing no longer offers it, as the real queue would not.
            if let Some(listed) = state
                .queues
                .get_mut(&request.device.deployment_id)
                .and_then(|jobs| jobs.iter_mut().find(|j| j.id == request.job_id))
            {
                listed.status = "claimed".into();
            }
            let now = chrono::Utc::now();
            Ok(serde_json::from_value(serde_json::json!({
                "job": {
                    "id": job.id,
                    "triggerId": job.trigger_id,
                    "triggerName": job.trigger_name,
                    "subjectCode": job.subject_code,
                    "sessionTitle": job.subject_code.as_ref().map(|c| format!("{c} 로그인 만료 처리")),
                    "prompt": "{{project.sourcePath}} 에서 고쳐 줘",
                    "runnerId": "claude",
                    "model": "sonnet",
                    "permissionMode": "acceptEdits",
                    "continueSession": job.continue_session,
                },
                "jobToken": format!("itk_{}", job.id),
                "serverNow": now.to_rfc3339(),
                "leaseUntil": (now + chrono::Duration::minutes(5)).to_rfc3339(),
            }))
            .expect("claim body"))
        })
    }

    fn report<'a>(
        &'a self,
        request: ReportRequest,
    ) -> Pin<Box<dyn Future<Output = Result<ReportAck, TriggerApiError>> + Send + 'a>> {
        Box::pin(async move {
            let now = chrono::Utc::now();
            self.state.lock().expect("api lock").reports.push(request);
            Ok(ReportAck {
                status: "ok".into(),
                lease_until: Some((now + chrono::Duration::minutes(5)).to_rfc3339()),
                server_now: now.to_rfc3339(),
            })
        })
    }
}

// ---------------------------------------------------------------------------
// The fake session machinery
// ---------------------------------------------------------------------------

#[derive(Default)]
struct KillLog {
    stopped: Mutex<Vec<String>>,
}

impl SessionKiller for KillLog {
    fn stop_session<'a>(
        &'a self,
        deployment_id: &'a str,
        session_id: &'a str,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async move {
            self.stopped
                .lock()
                .expect("kill lock")
                .push(format!("{deployment_id}|{session_id}"));
        })
    }
}

/// Starts nothing. It records what it was asked for, registers the lease with `jobguard` the way
/// `sessions::start` does, and then answers `Running` once before going `Idle` — which is the
/// running → idle transition the worker reads as "the first turn ended".
struct FakeLauncher {
    ctx: Arc<dyn RuntimeContext>,
    killer: Arc<KillLog>,
    launches: Mutex<Vec<LaunchSpec>>,
    /// Every launch and return, in the order they happened. The serialisation assertion.
    timeline: Arc<Mutex<Vec<String>>>,
    /// Polls per session, not per launcher: one counter shared across two sessions would have the
    /// second one answering `Idle` on its first poll — which the worker reads as a turn that never
    /// started, and it would wait for a `Running` that had already been handed to somebody else.
    polls: Mutex<HashMap<String, usize>>,
    /// How long `start` pretends the launch takes, so two servers can overlap if the lock lets
    /// them.
    launch_delay: Duration,
    /// What `continuation_busy` answers — the issue's session is mid-turn (IST-48).
    busy: std::sync::atomic::AtomicBool,
}

impl FakeLauncher {
    fn new(ctx: Arc<dyn RuntimeContext>, timeline: Arc<Mutex<Vec<String>>>, launch_delay: Duration) -> Arc<Self> {
        Arc::new(FakeLauncher {
            ctx,
            killer: Arc::new(KillLog::default()),
            launches: Mutex::new(Vec::new()),
            timeline,
            polls: Mutex::new(HashMap::new()),
            launch_delay,
            busy: std::sync::atomic::AtomicBool::new(false),
        })
    }

    fn launches(&self) -> Vec<LaunchSpec> {
        self.launches.lock().expect("launch lock").clone()
    }

    fn note(&self, what: String) {
        self.timeline.lock().expect("timeline lock").push(what);
    }
}

impl SessionLauncher for FakeLauncher {
    fn start<'a>(
        &'a self,
        spec: LaunchSpec,
    ) -> Pin<Box<dyn Future<Output = Result<Launched, String>> + Send + 'a>> {
        Box::pin(async move {
            self.note(format!("start {}", spec.deployment_id));
            let session_id = format!("sess-{}", spec.lease.job_id);
            let killer: Arc<dyn SessionKiller> = self.killer.clone();
            // The real launcher registers inside `sessions::start`, before the child is spawned.
            jobguard::register(
                &self.ctx,
                &killer,
                &spec.deployment_id,
                &session_id,
                &spec.lease,
            )
            .await?;
            tokio::time::sleep(self.launch_delay).await;
            self.launches.lock().expect("launch lock").push(spec);
            Ok(Launched { session_id, conversation_id: None, resumed: false })
        })
    }

    fn poll<'a>(
        &'a self,
        deployment_id: &'a str,
        session_id: &'a str,
    ) -> Pin<Box<dyn Future<Output = SessionState> + Send + 'a>> {
        Box::pin(async move {
            let seen = {
                let mut polls = self.polls.lock().expect("poll lock");
                let entry = polls.entry(session_id.to_string()).or_insert(0);
                let seen = *entry;
                *entry += 1;
                seen
            };
            // One turn: running, then idle. Anything before the first `Running` would be read as
            // the CLI still waiting for its prompt.
            match seen {
                0 => SessionState::Running,
                _ => {
                    self.note(format!("end {deployment_id}"));
                    SessionState::Idle
                }
            }
        })
    }

    fn killer(&self) -> Arc<dyn SessionKiller> {
        self.killer.clone()
    }

    fn continuation_busy<'a>(
        &'a self,
        _deployment_id: &'a str,
        _issue_code: &'a str,
    ) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>> {
        let busy = self.busy.load(std::sync::atomic::Ordering::SeqCst);
        Box::pin(async move { busy })
    }
}

// ---------------------------------------------------------------------------
// The lease gate
// ---------------------------------------------------------------------------

/// Every registered server is Active until a test says otherwise.
#[derive(Default)]
struct Gate {
    inactive: Mutex<Vec<String>>,
}

impl Gate {
    fn lose(&self, deployment_id: &str) {
        self.inactive
            .lock()
            .expect("gate lock")
            .push(deployment_id.to_string());
    }
}

impl LeaseGate for Gate {
    fn is_active(&self, deployment_id: &str) -> bool {
        !self
            .inactive
            .lock()
            .expect("gate lock")
            .iter()
            .any(|id| id == deployment_id)
    }
}

// ---------------------------------------------------------------------------
// The harness
// ---------------------------------------------------------------------------

struct Harness {
    ctx: Arc<InMemoryRuntimeContext>,
    api: Arc<FakeApi>,
    launcher: Arc<FakeLauncher>,
    gate: Arc<Gate>,
    worker: Arc<TriggerWorker>,
    timeline: Arc<Mutex<Vec<String>>>,
    /// Kept alive so the checkout directories outlive the worker.
    _checkout: tempfile::TempDir,
    checkout: String,
}

impl Harness {
    async fn new(deployments: &[(&str, &str)]) -> Harness {
        Harness::with_delay(deployments, Duration::from_millis(0)).await
    }

    async fn with_delay(deployments: &[(&str, &str)], launch_delay: Duration) -> Harness {
        let ctx = Arc::new(InMemoryRuntimeContext::new());
        let checkout = tempfile::tempdir().expect("checkout dir");
        let checkout_path = checkout.path().to_string_lossy().into_owned();
        for (deployment_id, _) in deployments {
            ctx.register_deployment(deployment_id);
            // One checkout, shared by every server here.
            projects::save(
                ctx.as_ref(),
                deployment_id,
                &[ProjectMapping {
                    deployment_id: deployment_id.to_string(),
                    prefix: "FON".into(),
                    org_id: Some(ORG.into()),
                    org_name: None,
                    source_path: checkout_path.clone(),
                    default_runner_id: None,
                    default_model: None,
                    extra_prompt: None,
                    default_effort: None,
                }],
            )
            .await
            .expect("save mapping");
        }

        let timeline = Arc::new(Mutex::new(Vec::new()));
        let api = Arc::new(FakeApi::default());
        let runtime: Arc<dyn RuntimeContext> = ctx.clone();
        let launcher = FakeLauncher::new(runtime.clone(), timeline.clone(), launch_delay);
        let gate = Arc::new(Gate::default());
        let worker = TriggerWorker::with_config(
            runtime,
            api.clone(),
            launcher.clone(),
            JobStore::new(2),
            gate.clone(),
            WorkerConfig {
                poll_every: Duration::from_millis(20),
                renew_every: Duration::from_millis(20),
                watch_every: Duration::from_millis(2),
                min_poll_gap: Duration::from_millis(0),
            },
        );
        for (deployment_id, device_id) in deployments {
            worker.register(TriggerDeployment {
                deployment_id: deployment_id.to_string(),
                device_id: device_id.to_string(),
                org_id: ORG.into(),
                account_user_id: "u_alice".into(),
            });
        }

        Harness {
            ctx,
            api,
            launcher,
            gate,
            worker,
            timeline,
            _checkout: checkout,
            checkout: checkout_path,
        }
    }

    fn timeline(&self) -> Vec<String> {
        self.timeline.lock().expect("timeline lock").clone()
    }
}

fn job(id: &str, trigger_id: &str, version: &str) -> QueuedJob {
    serde_json::from_value(serde_json::json!({
        "id": id,
        "triggerId": trigger_id,
        "triggerName": "리뷰 요청되면 QA",
        "definitionVersion": version,
        "projectId": "p_1",
        "projectIds": ["p_1"],
        "runnerHint": "claude",
        "permissionCeiling": "acceptEdits",
        "subjectCode": "FON-12",
        "status": "queued",
    }))
    .expect("queued job")
}

// ---------------------------------------------------------------------------
// 1. A queued job runs with no approval step
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_queued_job_is_claimed_launched_and_reported_without_asking() {
    // This test's own servers — see the note on `A` above.
    const A: &str = "https://a.auto.test";
    let h = Harness::new(&[(A, DEVICE_A)]).await;
    h.api.queue(A, vec![job("job_2", "trg_2", V1)]);

    h.worker.poll_once(A).await;

    // IST-23: nothing was asked on this machine — the owner wrote the rule and paired the device.
    assert!(h.ctx.ui_script().requests().is_empty(), "no dialog");

    let claims = h.api.claims();
    assert_eq!(claims.len(), 1);
    assert_eq!(claims[0].job_id, "job_2");
    // The claim quotes the listed version, so the server can refuse a definition that moved.
    assert_eq!(claims[0].definition_version, V1);
    assert_eq!(claims[0].device.device_id, DEVICE_A);
    assert!(
        claims[0].device.authorization.starts_with("Relay-Device dev_"),
        "signed as this device, never a bearer token: {}",
        claims[0].device.authorization
    );

    let launches = h.launcher.launches();
    assert_eq!(launches.len(), 1);
    assert_eq!(launches[0].cwd, h.checkout);
    // The trigger's permission mode is still the ceiling the CLI runs under.
    assert_eq!(launches[0].permission_mode.as_deref(), Some("acceptEdits"));
    assert_eq!(launches[0].job_token, "itk_job_2");
    // The one variable the server leaves standing, because only this machine knows the path.
    assert_eq!(launches[0].prompt, format!("{} 에서 고쳐 줘", h.checkout));
    // Named after the issue the server put on the job, not the prompt's first line (IST-107).
    assert_eq!(launches[0].title, "FON-12 로그인 만료 처리");

    // running → done, and every report carries the job token rather than a device signature.
    assert_eq!(h.api.statuses(), vec!["running", "done"]);
    for report in h.api.reports() {
        assert_eq!(report.job_token, "itk_job_2");
        assert_eq!(report.claimed_by, DEVICE_A);
    }
    // The job is over and the supervision with it; the session stays idle for the person (§3).
    assert!(h.worker.running(A).is_empty());
    assert!(jobguard::active(A).await.is_empty());
    assert!(h.worker.state(A).skipped.is_empty());
}

/// IST-75: two accounts paired to one server are two trigger loops — each lists its own device's
/// queue — and disconnecting one leaves the other polling. A job runs as the account whose loop
/// claimed it.
#[tokio::test]
async fn two_accounts_on_one_server_poll_their_own_queues() {
    const A: &str = "https://a.two-accounts.test";
    let h = Harness::new(&[(A, DEVICE_A)]).await;
    h.worker.register(TriggerDeployment {
        deployment_id: A.into(),
        device_id: "dev_bob".into(),
        org_id: ORG.into(),
        account_user_id: "u_bob".into(),
    });
    assert!(h.worker.is_account_registered(A, "u_alice"));
    assert!(h.worker.is_account_registered(A, "u_bob"));

    h.worker.poll_once(A).await;
    let mut devices: Vec<String> = h
        .api
        .state
        .lock()
        .unwrap()
        .lists
        .iter()
        .map(|r| r.device_id.clone())
        .collect();
    devices.sort();
    assert_eq!(devices, vec![DEVICE_A.to_string(), "dev_bob".to_string()]);

    // Alice disconnects: her loop goes, Bob's stays — and Bob's loop runs his job as him.
    h.worker.stop_account(A, "u_alice");
    assert!(!h.worker.is_account_registered(A, "u_alice"));
    assert!(h.worker.is_registered(A));
    h.api.queue(A, vec![job("job_b", "trg_b", V1)]);
    h.worker.poll_once(A).await;
    assert_eq!(h.api.lists_for(A), 3, "only Bob's loop listed the second time");
    let claims = h.api.claims();
    assert_eq!(claims.len(), 1);
    assert_eq!(claims[0].device.device_id, "dev_bob");
    let launches = h.launcher.launches();
    assert_eq!(launches.len(), 1);
    assert_eq!(launches[0].account_user_id, "u_bob");
}

#[tokio::test]
async fn a_continuing_job_waits_while_the_issues_session_is_mid_turn() {
    // IST-48: a job that would go into the issue's session is not claimed while a turn is
    // running there — it stays queued and goes in on a later poll, once the turn is over.
    const A: &str = "https://a.continue-busy.test";
    let h = Harness::new(&[(A, DEVICE_A)]).await;
    let mut continuing = job("job_c", "trg_c", V1);
    continuing.continue_session = true;
    h.api.queue(A, vec![continuing]);

    h.launcher.busy.store(true, std::sync::atomic::Ordering::SeqCst);
    h.worker.poll_once(A).await;
    assert!(h.api.claims().is_empty(), "left queued while the session is busy");

    h.launcher.busy.store(false, std::sync::atomic::Ordering::SeqCst);
    h.worker.poll_once(A).await;
    let launches = h.launcher.launches();
    assert_eq!(launches.len(), 1);
    assert!(launches[0].continue_session, "the option reaches the launch");
}

#[tokio::test]
async fn a_job_without_the_option_ignores_a_busy_issue_session() {
    // Off means a new session every time, as before IST-48, so nothing has to wait for.
    const A: &str = "https://a.continue-off.test";
    let h = Harness::new(&[(A, DEVICE_A)]).await;
    h.api.queue(A, vec![job("job_n", "trg_n", V1)]);
    h.launcher.busy.store(true, std::sync::atomic::Ordering::SeqCst);

    h.worker.poll_once(A).await;

    let launches = h.launcher.launches();
    assert_eq!(launches.len(), 1);
    assert!(!launches[0].continue_session);
}

#[tokio::test]
async fn registering_a_server_again_polls_as_the_new_device() {
    // A re-pairing replaces this computer's device on the server and revokes the old one, and the
    // app registers the server again after it (`lib.rs::start_lease_for`). A loop left on the old
    // id is answered 410 on every poll, and its jobs stay queued until the app is restarted.
    const A: &str = "https://a.repair.test";
    let h = Harness::new(&[(A, DEVICE_A)]).await;
    h.worker.register(TriggerDeployment {
        deployment_id: A.into(),
        device_id: DEVICE_B.into(),
        org_id: ORG.into(),
        account_user_id: "u_alice".into(),
    });
    h.api.queue(A, vec![job("job_r", "trg_r", V1)]);

    h.worker.poll_once(A).await;

    let claims = h.api.claims();
    assert_eq!(claims.len(), 1);
    assert_eq!(claims[0].device.device_id, DEVICE_B);
}

#[tokio::test]
async fn a_stale_or_expired_job_is_not_started() {
    // This test's own servers — see the note on `A` above.
    const A: &str = "https://a.stale-job.test";
    let h = Harness::new(&[(A, DEVICE_A)]).await;
    let mut stale = job("job_s", "trg_s", V1);
    stale.stale = true;
    let mut expired = job("job_e", "trg_e", V1);
    expired.expired = true;
    h.api.queue(A, vec![stale, expired]);

    h.worker.poll_once(A).await;

    assert!(h.api.claims().is_empty(), "opening a laptop must not start day-old work");
    assert!(h.launcher.launches().is_empty());
}

// ---------------------------------------------------------------------------
// 2. A definition that changed under the listing is retried
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_claim_refused_as_stale_is_retried_on_the_next_poll() {
    // This test's own servers — see the note on `A` above.
    const A: &str = "https://a.stale.test";
    let h = Harness::new(&[(A, DEVICE_A)]).await;
    h.api.queue(A, vec![job("job_5", "trg_5", V1)]);
    // The edit lands after the queue was built, so the listing still advertises V1.
    h.api.bump_version("trg_5", V2);

    h.worker.poll_once(A).await;

    assert_eq!(h.api.claims().len(), 1, "it was tried");
    assert!(h.launcher.launches().is_empty(), "and refused before anything started");
    // No report was sent: there is no job to report on, and the server never handed out a token.
    assert!(h.api.reports().is_empty());

    // The next listing carries the current version, and the claim goes through under it.
    h.api.queue(A, vec![job("job_5", "trg_5", V2)]);
    h.worker.poll_once(A).await;
    let claims = h.api.claims();
    assert_eq!(claims.len(), 2);
    assert_eq!(claims[1].definition_version, V2);
    assert_eq!(h.launcher.launches().len(), 1);
    assert_eq!(h.api.statuses(), vec!["running", "done"]);
}

// ---------------------------------------------------------------------------
// 3. What this computer cannot run is left queued, with the reason
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_job_with_no_subject_or_no_mapping_is_skipped_with_the_reason() {
    // This test's own servers — see the note on `A` above.
    const A: &str = "https://a.skipped.test";
    let h = Harness::new(&[(A, DEVICE_A)]).await;
    let mut masked = job("job_m", "trg_m", V1);
    masked.subject_code = None;
    let mut other = job("job_o", "trg_o", V1);
    other.subject_code = Some("BAR-3".into());
    h.api.queue(A, vec![masked, other]);

    h.worker.poll_once(A).await;

    assert!(h.api.claims().is_empty(), "nothing this computer cannot run is claimed");
    let skipped = h.worker.state(A).skipped;
    assert_eq!(skipped.len(), 2);
    let by_job = |id: &str| skipped.iter().find(|s| s.job_id == id).expect("skipped row").clone();
    assert_eq!(by_job("job_m").reason, SkipReason::NoSubject);
    assert_eq!(by_job("job_m").prefix, None);
    assert_eq!(by_job("job_o").reason, SkipReason::NoMapping);
    assert_eq!(by_job("job_o").prefix.as_deref(), Some("BAR"));

    // What the browser reads: snake_case reasons, camelCase fields, and no prompt or path.
    let wire = serde_json::to_value(h.worker.state(A)).expect("serialize");
    let row = wire["skipped"]
        .as_array()
        .expect("skipped")
        .iter()
        .find(|r| r["jobId"] == "job_o")
        .expect("row")
        .clone();
    assert_eq!(row["reason"], "no_mapping");
    assert_eq!(row["triggerId"], "trg_o");
    assert!(wire.get("approvals").is_none() && wire.get("pending").is_none());

    // A mapped job behind them is still taken, and the skipped rows stay reported.
    h.api.queue(
        A,
        vec![job("job_ok", "trg_ok", V1), {
            let mut j = job("job_o", "trg_o", V1);
            j.subject_code = Some("BAR-3".into());
            j
        }],
    );
    h.worker.poll_once(A).await;
    assert_eq!(h.api.claims().len(), 1);
    assert_eq!(h.api.claims()[0].job_id, "job_ok");
    assert_eq!(h.worker.state(A).skipped.len(), 1);
}

// ---------------------------------------------------------------------------
// 4. Servers are independent (D8)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn losing_one_servers_lease_stops_only_that_servers_polling() {
    // This test's own servers — see the note on `A` above.
    const A: &str = "https://a.lease.test";
    const B: &str = "https://b.lease.test";
    let h = Harness::new(&[(A, DEVICE_A), (B, DEVICE_B)]).await;
    h.api.queue(A, vec![job("job_a", "trg_a", V1)]);
    h.api.queue(B, vec![job("job_b", "trg_b", V1)]);

    h.gate.lose(A);
    h.worker.poll_once(A).await;
    h.worker.poll_once(B).await;

    // Design §8: 서버에 연결할 수 없으면 새 작업을 거부한다. A lease that is not Active is exactly
    // that, and a trigger job is new work — so A is not even asked.
    assert_eq!(h.api.lists_for(A), 0, "a server without a lease is not polled");
    assert_eq!(h.api.lists_for(B), 1, "and the other one carries on");
    assert_eq!(h.api.claims().len(), 1);
    assert_eq!(h.api.claims()[0].device.deployment_id, B);

    // Stopping A's loop leaves B's registered.
    h.worker.stop_for(A);
    assert!(!h.worker.is_registered(A));
    assert!(h.worker.is_registered(B));
}

// ---------------------------------------------------------------------------
// 5. One checkout, two servers, side by side
// ---------------------------------------------------------------------------

#[tokio::test]
async fn two_servers_jobs_in_the_same_checkout_run_side_by_side() {
    // This test's own servers — see the note on `A` above.
    const A: &str = "https://a.worktree.test";
    const B: &str = "https://b.worktree.test";
    // A launch that takes long enough for the two polls to overlap.
    let h = Harness::with_delay(&[(A, DEVICE_A), (B, DEVICE_B)], Duration::from_millis(60)).await;
    h.api.queue(A, vec![job("job_a", "trg_a", V1)]);
    h.api.queue(B, vec![job("job_b", "trg_b", V1)]);

    let worker = Arc::clone(&h.worker);
    let first = tokio::spawn(async move { worker.poll_once(A).await });
    tokio::time::sleep(Duration::from_millis(5)).await;
    let worker = Arc::clone(&h.worker);
    let second = tokio::spawn(async move { worker.poll_once(B).await });
    first.await.expect("A");
    second.await.expect("B");

    // Both mappings point at one folder, and that no longer holds either back: each agent makes
    // its own worktree to work in (IST-29).
    assert_eq!(h.api.claims().len(), 2);
    assert_eq!(peak(&h.timeline()), 2, "{:?}", h.timeline());
}

// ---------------------------------------------------------------------------
// IST-28. A browser's poke lists the queue now instead of at the end of the minute
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_poke_lists_the_queue_now_and_a_burst_of_pokes_lists_it_once() {
    const A: &str = "https://a.poke.test";
    let h = Harness::new(&[]).await;
    // Its own worker, with a wait long enough that only a poke can explain a second list.
    let worker = TriggerWorker::with_config(
        h.ctx.clone(),
        h.api.clone(),
        h.launcher.clone(),
        JobStore::new(2),
        h.gate.clone(),
        WorkerConfig {
            poll_every: Duration::from_secs(600),
            renew_every: Duration::from_secs(600),
            watch_every: Duration::from_millis(2),
            min_poll_gap: Duration::from_millis(30),
        },
    );
    assert!(!worker.poll_now(A), "no loop for a server that is not registered");
    worker.start_for(TriggerDeployment {
        deployment_id: A.into(),
        device_id: DEVICE_A.into(),
        org_id: ORG.into(),
        account_user_id: "u_alice".into(),
    });

    let wait_for = |n: usize| {
        let api = h.api.clone();
        async move {
            for _ in 0..100 {
                if api.lists_for(A) >= n {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            api.lists_for(A)
        }
    };
    assert_eq!(wait_for(1).await, 1, "the loop lists once on start");

    for _ in 0..5 {
        assert!(worker.poll_now(A));
    }
    assert_eq!(wait_for(2).await, 2, "a poke lists again without waiting out the interval");
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(h.api.lists_for(A), 2, "five pokes at once are one more list, not five");

    worker.stop_for(A);
}

/// IST-86-4. Mappings are `(deployment, org, prefix)`: a job from this device's org must not run in
/// the checkout another org has under the same prefix.
#[tokio::test]
async fn a_mapping_of_the_same_prefix_in_another_org_is_not_this_jobs_checkout() {
    // This test's own servers — see the note on `A` above.
    const A: &str = "https://a.other-org.test";
    let h = Harness::new(&[(A, DEVICE_A)]).await;
    let mut mappings = projects::load(h.ctx.as_ref(), A).await.expect("load mappings");
    for mapping in &mut mappings {
        mapping.org_id = Some("org_someone_else".into());
    }
    projects::save(h.ctx.as_ref(), A, &mappings).await.expect("save mappings");
    h.api.queue(A, vec![job("job_x", "trg_x", V1)]);

    h.worker.poll_once(A).await;

    assert!(h.api.claims().is_empty(), "another org's checkout is not taken");
    let skipped = h.worker.state(A).skipped;
    assert_eq!(skipped.len(), 1);
    assert_eq!(skipped[0].reason, SkipReason::NoMapping);
    assert_eq!(skipped[0].prefix.as_deref(), Some("FON"));
}

// ---------------------------------------------------------------------------
// 6. How many at once (IST-29)
// ---------------------------------------------------------------------------

/// Gives `prefix` a checkout of its own on `deployment_id`, beside the harness's shared `FON` one.
async fn own_checkout(h: &Harness, deployment_id: &str, prefixes: &[&str]) -> Vec<tempfile::TempDir> {
    let mut dirs = Vec::new();
    let mut mappings = projects::load(h.ctx.as_ref(), deployment_id)
        .await
        .expect("load mappings");
    for prefix in prefixes {
        let dir = tempfile::tempdir().expect("checkout dir");
        mappings.push(ProjectMapping {
            deployment_id: deployment_id.to_string(),
            prefix: prefix.to_string(),
            org_id: Some(ORG.into()),
            org_name: None,
            source_path: dir.path().to_string_lossy().into_owned(),
            default_runner_id: None,
            default_model: None,
            extra_prompt: None,
            default_effort: None,
        });
        dirs.push(dir);
    }
    projects::save(h.ctx.as_ref(), deployment_id, &mappings)
        .await
        .expect("save mappings");
    dirs
}

fn job_on(id: &str, subject: &str) -> QueuedJob {
    let mut j = job(id, &format!("trg_{id}"), V1);
    j.subject_code = Some(subject.into());
    j
}

fn set_limit(h: &Harness, n: u64) {
    use simple_issue_tracker_relay_lib::runtime::context::AppFile;
    std::fs::write(
        h.ctx.app_file(AppFile::Settings),
        serde_json::json!({ "triggers": { "maxConcurrent": n } }).to_string(),
    )
    .expect("write settings");
}

/// The most sessions the timeline ever had open at once.
fn peak(timeline: &[String]) -> usize {
    let (mut open, mut most) = (0usize, 0usize);
    for line in timeline {
        if line.starts_with("start ") {
            open += 1;
            most = most.max(open);
        } else if line.starts_with("end ") {
            open -= 1;
        }
    }
    most
}

#[tokio::test]
async fn jobs_in_different_checkouts_run_together_up_to_the_limit() {
    const A: &str = "https://a.concurrent.test";
    let h = Harness::with_delay(&[(A, DEVICE_A)], Duration::from_millis(40)).await;
    let _dirs = own_checkout(&h, A, &["AAA", "BBB", "CCC"]).await;
    set_limit(&h, 2);
    // Newest first, as the server lists them.
    h.api.queue(
        A,
        vec![job_on("job_c", "CCC-1"), job_on("job_b", "BBB-1"), job_on("job_a", "AAA-1")],
    );

    h.worker.poll_once(A).await;

    // The two oldest ran side by side; the third was not claimed and is still queued.
    let claimed: Vec<String> = h.api.claims().into_iter().map(|c| c.job_id).collect();
    assert_eq!(claimed, vec!["job_a", "job_b"]);
    assert_eq!(peak(&h.timeline()), 2, "{:?}", h.timeline());

    // Their places are free again, and the next poll takes the one left.
    h.worker.poll_once(A).await;
    let claimed: Vec<String> = h.api.claims().into_iter().map(|c| c.job_id).collect();
    assert_eq!(claimed, vec!["job_a", "job_b", "job_c"]);
    assert!(h.worker.running(A).is_empty());
}

#[tokio::test]
async fn with_no_setting_ten_run_at_once() {
    const A: &str = "https://a.default-limit.test";
    let h = Harness::with_delay(&[(A, DEVICE_A)], Duration::from_millis(40)).await;
    let prefixes: Vec<String> = (0..12).map(|i| format!("P{i:02}")).collect();
    let refs: Vec<&str> = prefixes.iter().map(String::as_str).collect();
    let _dirs = own_checkout(&h, A, &refs).await;
    h.api.queue(
        A,
        prefixes
            .iter()
            .rev()
            .map(|p| job_on(&format!("job_{p}"), &format!("{p}-1")))
            .collect(),
    );

    h.worker.poll_once(A).await;

    assert_eq!(h.api.claims().len(), 10, "the default is ten");
    assert_eq!(peak(&h.timeline()), 10, "{:?}", h.timeline());
}

#[tokio::test]
async fn jobs_in_the_same_checkout_run_side_by_side_up_to_the_limit() {
    const A: &str = "https://a.same-tree.test";
    let h = Harness::with_delay(&[(A, DEVICE_A)], Duration::from_millis(20)).await;
    set_limit(&h, 10);
    // Two issues, one project, one folder.
    h.api.queue(A, vec![job_on("job_2", "FON-2"), job_on("job_1", "FON-1")]);

    h.worker.poll_once(A).await;
    assert_eq!(h.api.claims().len(), 2, "one folder does not make them wait");
    assert_eq!(peak(&h.timeline()), 2, "{:?}", h.timeline());
}

#[tokio::test]
async fn jobs_on_the_same_issue_never_overlap_whatever_the_limit() {
    const A: &str = "https://a.same-issue.test";
    let h = Harness::with_delay(&[(A, DEVICE_A)], Duration::from_millis(20)).await;
    set_limit(&h, 10);
    h.api.queue(A, vec![job_on("job_2", "FON-1"), job_on("job_1", "FON-1")]);

    h.worker.poll_once(A).await;
    assert_eq!(h.api.claims().len(), 1, "the second waits, queued, for the issue");
    assert_eq!(h.api.claims()[0].job_id, "job_1");

    h.worker.poll_once(A).await;
    assert_eq!(h.api.claims().len(), 2);
    assert_eq!(peak(&h.timeline()), 1, "{:?}", h.timeline());
}

#[tokio::test]
async fn a_limit_of_one_runs_one_at_a_time_and_a_freed_place_starts_the_next() {
    const A: &str = "https://a.limit-one.test";
    let h = Harness::with_delay(&[(A, DEVICE_A)], Duration::from_millis(20)).await;
    let _dirs = own_checkout(&h, A, &["AAA", "BBB", "CCC"]).await;
    set_limit(&h, 1);
    h.api.queue(
        A,
        vec![job_on("job_c", "CCC-1"), job_on("job_b", "BBB-1"), job_on("job_a", "AAA-1")],
    );

    // Its own loop, with a wait long enough that only a freed place can explain the next start.
    let worker = TriggerWorker::with_config(
        h.ctx.clone(),
        h.api.clone(),
        h.launcher.clone(),
        JobStore::new(2),
        h.gate.clone(),
        WorkerConfig {
            poll_every: Duration::from_secs(600),
            renew_every: Duration::from_secs(600),
            watch_every: Duration::from_millis(2),
            min_poll_gap: Duration::from_millis(0),
        },
    );
    worker.start_for(TriggerDeployment {
        deployment_id: A.into(),
        device_id: DEVICE_A.into(),
        org_id: ORG.into(),
        account_user_id: "u_alice".into(),
    });
    for _ in 0..200 {
        if h.api.statuses().iter().filter(|s| *s == "done").count() == 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    worker.stop_for(A);

    let claimed: Vec<String> = h.api.claims().into_iter().map(|c| c.job_id).collect();
    assert_eq!(claimed, vec!["job_a", "job_b", "job_c"], "oldest first");
    assert_eq!(peak(&h.timeline()), 1, "{:?}", h.timeline());
}
