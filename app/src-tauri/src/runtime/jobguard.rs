// Ported from desktop/src-tauri/src/jobguard.rs @ 1b877a8
//
// Local deadline supervision for personal-trigger jobs.
//
// A trigger job is parked in its owner's queue on the server; this app claims it and starts an
// agent session with the job's prompt. The claim comes with a lease the subscriber renews every
// minute, and the session writes to the tracker under a credential minted for that one job.
//
// Renewal alone is not a safety property. The subscriber can freeze, the network can drop, the lid
// can close — and the agent goes on editing files the whole time, because nothing in the session
// itself knows the lease died. So the deadline is held here, in Rust, on a clock of its own: the
// subscriber asks for extensions, this module does the killing whether or not anyone asks it to.
//
// Four things changed in the port:
//
//  - **The registry key is `(deployment_id, job_id)`** (D8, inventory §4). Two servers hand out
//    job ids independently, so a `HashMap<String, _>` keyed on the id alone lets server B's claim
//    overwrite server A's supervision — and then nothing kills A's agent.
//  - **`claimed_by` is per server.** It was one `device-id.json` for the whole machine; the
//    `deviceId` is issued *by* a server, so it is read from the `enrollments` row of that server
//    (RLY-1-2). An app that is not enrolled has no id to claim with, which is an error rather
//    than a freshly invented uuid.
//  - **Both events were whole-app broadcasts** (`app.emit`), which in D8 means server A's abort
//    shows up at server B. They are `EventScope::Deployment` now.
//  - **`sessions::stop` arrives through [`SessionKiller`]** rather than
//    `app.state::<SessionStore>()`. That single line was the only `Manager`/`State` use in the
//    whole port (inventory §0), and the trait also breaks the `sessions ⇄ jobguard` cycle so
//    RLY-1-4 and RLY-1-5 can compile independently. `SessionStore` implements it in one line.
//
// Clocks (ticket RLY-2-11 wording): the deadline comparison stays **wall clock** — `ctx.now_ms()`
// against a deadline derived from the server's own timestamps — because a monotonic clock stops
// while the machine is suspended and a laptop closed mid-session would come back with its deadline
// pushed out by however long the lid was shut. The *local timer* that decides when to look is
// monotonic (`tokio::time::sleep`, which is `ctx.monotonic()`'s clock), so a wall-clock step does
// not change how often the check runs.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};

use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::Mutex;

use super::context::{EventScope, RuntimeContext};

/// A supervised job ran out of time and its session was killed.
pub const EVENT_JOB_ABORTED: &str = "agent-job-aborted";
/// The session backing a supervised job was deleted. The subscriber is expected to cancel the job
/// server-side from here — revoking the job token is its call, not ours.
pub const EVENT_JOB_SESSION_REMOVED: &str = "agent-job-session-removed";

/// Ceiling on any single lease, whatever the server answers. The server's lease is five minutes;
/// capping it again locally means a server bug — or a tampered reply — cannot buy an unattended
/// agent an afternoon.
const MAX_LEASE_MS: i64 = 5 * 60_000;
/// Shaved off every lease so the kill lands *before* the server considers the lease expired and
/// offers the job to another desktop. Two machines running the same job is the failure this
/// margin exists to prevent.
const SAFETY_MARGIN_MS: i64 = 15_000;
/// How often deadlines are re-checked. This is also why waking from sleep needs no detection of
/// its own: the deadline is wall-clock, so a machine that slept past it simply finds an expired
/// job on the next tick.
const TICK: std::time::Duration = std::time::Duration::from_secs(2);

/// The one thing this module needs from the session machinery: end a session and everything it
/// started.
///
/// A trait rather than a `use crate::runtime::sessions`, for two reasons. It is what replaces
/// `app.state::<SessionStore>()` — the last `tauri::Manager` use in the ported runtime — and it
/// cuts the `sessions ⇄ jobguard` compile cycle the inventory flagged (§3), which is what lets
/// RLY-1-4 and RLY-1-5 land in either order.
///
/// The future is boxed because `async fn` in a trait is not `dyn`-compatible, and this has to be
/// held as `Arc<dyn SessionKiller>` by the ticker.
pub trait SessionKiller: Send + Sync {
    /// Kills the session's process group, as `sessions::stop` does. Errors are the caller's to
    /// ignore: a session that is already gone is the outcome that was wanted.
    ///
    /// `deployment_id` is not decoration: the session store is keyed `(deployment_id,
    /// session_id)` (D8), so an id on its own either misses or — the reason this is required —
    /// finds the *other* server's session that happens to share the id.
    fn stop_session<'a>(
        &'a self,
        deployment_id: &'a str,
        session_id: &'a str,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>>;
}

/// What the server told us about a claim or a renewal.
///
/// `server_now` and `lease_until` are both ISO-8601 from the same reply, so subtracting them
/// cancels out any offset between the two machines' clocks.
#[derive(Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct JobLease {
    pub job_id: String,
    pub claimed_by: String,
    /// Epoch ms taken by the caller immediately *before* it sent the request. See
    /// [`deadline_for`] for why it is not "now".
    pub request_started_ms: i64,
    pub server_now: String,
    pub lease_until: String,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct SupervisedJob {
    /// The server that granted the lease (D8). Leases are independent per server.
    ///
    /// `server` on the wire, for the same reason as `jobs::Job::deployment_id`: the page that
    /// reads this list also handles `agent-job-aborted`, whose payload says `server`, and one
    /// value spelled two ways on one screen is the thing that gets re-checked wrongly.
    #[serde(rename = "server")]
    pub deployment_id: String,
    pub job_id: String,
    pub session_id: String,
    pub claimed_by: String,
    pub deadline_ms: i64,
}

/// `(deployment_id, job_id)`. Keyed on the id alone, server B's claim would evict server A's
/// supervision and A's agent would then run unwatched.
type JobKey = (String, String);

fn registry() -> &'static Mutex<HashMap<JobKey, SupervisedJob>> {
    static JOBS: OnceLock<Mutex<HashMap<JobKey, SupervisedJob>>> = OnceLock::new();
    JOBS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn key(deployment_id: &str, job_id: &str) -> JobKey {
    (deployment_id.to_string(), job_id.to_string())
}

/// Turns a lease into a local wall-clock deadline.
///
/// Anchored to `request_started_ms` rather than to the current time: the reply may have taken
/// seconds to come back, and those seconds are already spent out of the lease. Anchoring to "now"
/// would quietly hand the round trip back on every single renewal, and sixty of those add up to
/// an agent running well past the lease the server thinks it granted.
///
/// Wall clock on purpose. A monotonic clock stops while the machine is suspended, so a laptop
/// closed mid-session would come back with its deadline pushed out by however long the lid was
/// shut — the one case where an unsupervised agent is most likely to be running unnoticed.
fn deadline_for(lease: &JobLease) -> Result<i64, String> {
    let now = parse_ms(&lease.server_now)?;
    let until = parse_ms(&lease.lease_until)?;
    let allowed = (until - now).min(MAX_LEASE_MS) - SAFETY_MARGIN_MS;
    Ok(lease.request_started_ms + allowed)
}

fn parse_ms(iso: &str) -> Result<i64, String> {
    chrono::DateTime::parse_from_rfc3339(iso)
        .map(|t| t.timestamp_millis())
        .map_err(|e| format!("리스 시각을 해석할 수 없습니다 ({iso}): {e}"))
}

/// Wall clock, as `sessions::now_ms()` was. See the module comment on clocks.
fn now_ms(ctx: &dyn RuntimeContext) -> i64 {
    ctx.now_ms() as i64
}

/// Puts `session_id` under supervision and returns the deadline it will be killed at.
///
/// Callers register *before* spawning the child: a child that starts ahead of its supervisor is
/// one nobody would stop if the lease turned out to be dead on arrival.
pub async fn register(
    ctx: &Arc<dyn RuntimeContext>,
    killer: &Arc<dyn SessionKiller>,
    deployment_id: &str,
    session_id: &str,
    lease: &JobLease,
) -> Result<i64, String> {
    let deadline_ms = deadline_for(lease)?;
    if deadline_ms <= now_ms(ctx.as_ref()) {
        return Err("트리거 작업 리스가 이미 만료되었습니다".to_string());
    }
    registry().lock().await.insert(
        key(deployment_id, &lease.job_id),
        SupervisedJob {
            deployment_id: deployment_id.to_string(),
            job_id: lease.job_id.clone(),
            session_id: session_id.to_string(),
            claimed_by: lease.claimed_by.clone(),
            deadline_ms,
        },
    );
    ensure_ticker(ctx, killer);
    Ok(deadline_ms)
}

/// Pushes a supervised job's deadline out after the server renewed its lease.
///
/// Only ever called on a *successful* renewal. A timeout, a network error or a 5xx must leave the
/// deadline untouched — which happens by itself, because the caller simply does not call.
pub async fn renew(
    ctx: &dyn RuntimeContext,
    killer: &dyn SessionKiller,
    deployment_id: &str,
    lease: &JobLease,
) -> Result<i64, String> {
    let deadline_ms = deadline_for(lease)?;
    let expired = {
        let mut g = registry().lock().await;
        let job = g
            .get_mut(&key(deployment_id, &lease.job_id))
            .ok_or_else(|| format!("supervised job not found: {}", lease.job_id))?;
        // A renewal quoting a different device is a stale poller or a job the server has since
        // handed on; extending on it would keep a session alive for an owner it no longer has.
        if job.claimed_by != lease.claimed_by {
            return Err(format!("claimedBy가 일치하지 않습니다: {}", lease.job_id));
        }
        if deadline_ms > now_ms(ctx) {
            // Never shortened. A reply that works out to less time than the session already has
            // is not a reason to kill it sooner, and a clock that stepped backwards would
            // otherwise cut a perfectly healthy session short.
            job.deadline_ms = job.deadline_ms.max(deadline_ms);
            return Ok(job.deadline_ms);
        }
        job.clone()
    };
    // Renewed into the past: the round trip outlived the lease it was asking to extend.
    abort_job(ctx, killer, &expired, "lease-expired").await;
    Err("트리거 작업 리스가 이미 만료되었습니다".to_string())
}

/// Kills the job's session now and drops the supervision.
///
/// Unknown job ids are not an error: the subscriber aborts on any rejection from the server, and by
/// then the ticker or a session removal may already have cleaned the job up.
pub async fn abort(
    ctx: &dyn RuntimeContext,
    killer: &dyn SessionKiller,
    deployment_id: &str,
    job_id: &str,
    reason: &str,
) -> Result<(), String> {
    let job = registry()
        .lock()
        .await
        .get(&key(deployment_id, job_id))
        .cloned();
    if let Some(job) = job {
        abort_job(ctx, killer, &job, reason).await;
    }
    Ok(())
}

/// Drops supervision without touching the session. Used once the server has confirmed the job is
/// done: the job is over, but the session stays idle so the person can carry on in it.
pub async fn release(deployment_id: &str, job_id: &str) {
    registry().lock().await.remove(&key(deployment_id, job_id));
}

/// Everything this server currently has supervised, soonest deadline first. A reconnecting
/// subscriber — or a restarted app — reads this before it does anything else, so it can resume
/// renewing instead of leaving a running session to be killed at its deadline.
pub async fn active(deployment_id: &str) -> Vec<SupervisedJob> {
    let mut v: Vec<SupervisedJob> = registry()
        .lock()
        .await
        .values()
        .filter(|j| j.deployment_id == deployment_id)
        .cloned()
        .collect();
    v.sort_by_key(|j| j.deadline_ms);
    v
}

/// Called when a session is deleted. Its job can no longer be worked on, so supervision ends and
/// the subscriber is told to cancel the job on the server.
pub async fn forget_session(ctx: &dyn RuntimeContext, deployment_id: &str, session_id: &str) {
    let job_id = {
        let mut g = registry().lock().await;
        let found = g
            .values()
            .find(|j| j.deployment_id == deployment_id && j.session_id == session_id)
            .map(|j| j.job_id.clone());
        let Some(job_id) = found else { return };
        g.remove(&key(deployment_id, &job_id));
        job_id
    };
    // Was `app.emit` — every window on the machine, whichever server it belonged to.
    ctx.emit(
        EventScope::Deployment(deployment_id.to_string()),
        EVENT_JOB_SESSION_REMOVED,
        json!({ "jobId": job_id, "server": deployment_id }),
    );
}

/// Empties the registry from the synchronous exit handler.
///
/// The sessions themselves are killed on the same path by `sessions::kill_all` — a supervised
/// job's session is an ordinary session in that store — so all this does is stop the ticker from
/// firing an abort into a store that is being torn down.
pub fn clear_for_exit() {
    if let Ok(mut g) = registry().try_lock() {
        g.clear();
    }
}

async fn abort_job(
    ctx: &dyn RuntimeContext,
    killer: &dyn SessionKiller,
    job: &SupervisedJob,
    reason: &str,
) {
    // `stop` owns process-group termination — the agent's MCP children have to go too, and
    // killing the leader alone leaves them running.
    killer.stop_session(&job.deployment_id, &job.session_id).await;
    registry()
        .lock()
        .await
        .remove(&key(&job.deployment_id, &job.job_id));
    ctx.emit(
        EventScope::Deployment(job.deployment_id.clone()),
        EVENT_JOB_ABORTED,
        json!({
            "jobId": job.job_id,
            "sessionId": job.session_id,
            "reason": reason,
            "server": job.deployment_id,
        }),
    );
}

/// Starts the single ticking task, on first registration rather than at boot: an app that never
/// runs a trigger job never wakes up for one.
///
/// One ticker for every server, as it was for every window: the registry is one map and the
/// deadlines in it are absolute, so a second task would only duplicate the sweep.
fn ensure_ticker(ctx: &Arc<dyn RuntimeContext>, killer: &Arc<dyn SessionKiller>) {
    static TICKER: OnceLock<()> = OnceLock::new();
    TICKER.get_or_init(|| {
        let ctx = Arc::clone(ctx);
        let killer = Arc::clone(killer);
        tokio::spawn(async move {
            loop {
                // Monotonic by construction: a wall-clock step must not change how often the
                // sweep runs, only what it finds due.
                tokio::time::sleep(TICK).await;
                let now = now_ms(ctx.as_ref());
                let due: Vec<SupervisedJob> = {
                    let g = registry().lock().await;
                    g.values().filter(|j| j.deadline_ms <= now).cloned().collect()
                };
                for job in due {
                    abort_job(ctx.as_ref(), killer.as_ref(), &job, "deadline").await;
                }
            }
        });
    });
}

/// The identifier this app claims jobs with on one server, sent as `claimedBy`.
///
/// Was a uuid written to `device-id.json` once and read back afterwards. In D8 the `deviceId` is
/// **issued by the server** at enrollment, so it is read from that server's `enrollments` row
/// instead; the machine's own app-wide identity is `Storage::install_id` and the long-term key
/// pair, neither of which a server may be told about directly.
///
/// Not being enrolled yet is an error rather than a fresh id: a claim quoting an id the server
/// never issued is one it will refuse to renew, and inventing one hides that behind a lease that
/// silently never extends.
pub fn device_id(ctx: &dyn RuntimeContext, deployment_id: &str) -> Result<String, String> {
    let storage = ctx.storage().map_err(|e| e.to_string())?;
    storage
        .conn()
        .query_row(
            "SELECT device_id FROM enrollments WHERE deployment_id = ?1 AND revoked_at IS NULL",
            rusqlite::params![deployment_id],
            |row| row.get::<_, String>(0),
        )
        .map_err(|_| format!("이 서버에 아직 등록되지 않았습니다: {deployment_id}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::test_ctx::InMemoryRuntimeContext;
    use std::sync::Mutex as StdMutex;

    const A: &str = "https://a.test";
    const B: &str = "https://b.test";

    /// Records which sessions it was asked to kill instead of killing anything.
    #[derive(Default)]
    struct RecordingKiller {
        stopped: StdMutex<Vec<String>>,
    }

    impl RecordingKiller {
        fn stopped(&self) -> Vec<String> {
            self.stopped.lock().expect("killer lock").clone()
        }
    }

    impl SessionKiller for RecordingKiller {
        fn stop_session<'a>(
            &'a self,
            deployment_id: &'a str,
            session_id: &'a str,
        ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
            Box::pin(async move {
                self.stopped
                    .lock()
                    .expect("killer lock")
                    .push(format!("{deployment_id}|{session_id}"));
            })
        }
    }

    /// A lease granting `secs` from now, as the server would report it.
    fn lease(job_id: &str, claimed_by: &str, secs: i64) -> JobLease {
        let now = chrono::Utc::now();
        JobLease {
            job_id: job_id.into(),
            claimed_by: claimed_by.into(),
            request_started_ms: now.timestamp_millis(),
            server_now: now.to_rfc3339(),
            lease_until: (now + chrono::Duration::seconds(secs)).to_rfc3339(),
        }
    }

    struct Fixture {
        /// The concrete context, for `drain_emitted`.
        mem: Arc<InMemoryRuntimeContext>,
        ctx: Arc<dyn RuntimeContext>,
        killer: Arc<RecordingKiller>,
        as_trait: Arc<dyn SessionKiller>,
    }

    fn fixture() -> Fixture {
        let mem = Arc::new(InMemoryRuntimeContext::new());
        mem.register_deployment(A);
        mem.register_deployment(B);
        let killer = Arc::new(RecordingKiller::default());
        Fixture {
            ctx: mem.clone(),
            mem,
            as_trait: killer.clone(),
            killer,
        }
    }

    /// D8: the registry key. Two servers issue job ids independently, so `"job-1"` from server B
    /// used to overwrite server A's supervision — and A's agent was then never killed.
    #[tokio::test]
    async fn the_same_job_id_under_two_deployments_is_two_supervisions() {
        // The registry is process-global and tests run in parallel, so each test owns
        // its own deployment ids instead of sharing the module-level A/B.
        const A: &str = "https://a.same-id.test";
        const B: &str = "https://b.same-id.test";
        let Fixture {
            ctx,
            killer,
            as_trait,
            ..
        } = fixture();
        let job = "job-1";

        register(&ctx, &as_trait, A, "sess-a", &lease(job, "dev-a", 120))
            .await
            .expect("register A");
        register(&ctx, &as_trait, B, "sess-b", &lease(job, "dev-b", 120))
            .await
            .expect("register B");

        let a_active = active(A).await;
        let b_active = active(B).await;
        assert_eq!(a_active.len(), 1, "A's supervision survived B's claim");
        assert_eq!(a_active[0].session_id, "sess-a");
        assert_eq!(b_active.len(), 1);
        assert_eq!(b_active[0].session_id, "sess-b");

        // Aborting B's job leaves A's running, and only B hears about it.
        abort(ctx.as_ref(), as_trait.as_ref(), B, job, "test")
            .await
            .expect("abort");
        assert_eq!(killer.stopped(), vec![format!("{B}|sess-b")]);
        assert_eq!(active(A).await.len(), 1);
        assert!(active(B).await.is_empty());

        // Clean up the process-global registry for the other tests in this binary.
        release(A, job).await;
    }

    /// The two events were `app.emit` broadcasts. In D8 that puts server A's abort in front of
    /// server B, which is the leak the inventory flagged.
    #[tokio::test]
    async fn an_abort_is_told_only_to_the_server_that_owns_the_job() {
        // The registry is process-global and tests run in parallel, so each test owns
        // its own deployment ids instead of sharing the module-level A/B.
        const A: &str = "https://a.abort.test";
        let Fixture {
            mem, ctx, as_trait, ..
        } = fixture();
        let job = "scoped-1";
        register(&ctx, &as_trait, A, "sess-scoped", &lease(job, "dev-a", 120))
            .await
            .expect("register");
        mem.drain_emitted();

        abort(ctx.as_ref(), as_trait.as_ref(), A, job, "deadline")
            .await
            .expect("abort");

        let emitted = mem.drain_emitted();
        assert_eq!(emitted.len(), 1);
        assert_eq!(emitted[0].name, EVENT_JOB_ABORTED);
        assert_eq!(emitted[0].scope, EventScope::Deployment(A.to_string()));
        // The payload still names the server, which is the belt-and-braces the browser checks.
        assert_eq!(emitted[0].payload["server"], A);
    }

    /// The lease arithmetic, unchanged from the original: capped, margin-shaved, and anchored to
    /// the moment the request went out rather than to the moment the reply came back.
    #[test]
    fn a_lease_is_capped_shaved_and_anchored_to_the_request() {
        let started = 1_000_000i64;
        let now = chrono::Utc::now();
        let l = JobLease {
            job_id: "j".into(),
            claimed_by: "d".into(),
            request_started_ms: started,
            server_now: now.to_rfc3339(),
            // An hour, which the local cap must cut to five minutes.
            lease_until: (now + chrono::Duration::hours(1)).to_rfc3339(),
        };
        let deadline = deadline_for(&l).expect("deadline");
        assert_eq!(deadline, started + MAX_LEASE_MS - SAFETY_MARGIN_MS);

        // Unparseable timestamps are refused rather than defaulted.
        let bad = JobLease {
            server_now: "어제".into(),
            ..l
        };
        assert!(deadline_for(&bad).is_err());
    }

    /// A renewal has to come from the device that holds the claim.
    #[tokio::test]
    async fn a_renewal_from_another_device_is_refused() {
        // The registry is process-global and tests run in parallel, so each test owns
        // its own deployment ids instead of sharing the module-level A/B.
        const A: &str = "https://a.renew.test";
        const B: &str = "https://b.renew.test";
        let Fixture { ctx, as_trait, .. } = fixture();
        let job = "claim-1";
        register(&ctx, &as_trait, A, "sess-claim", &lease(job, "dev-a", 120))
            .await
            .expect("register");

        let err = renew(ctx.as_ref(), as_trait.as_ref(), A, &lease(job, "dev-other", 120))
            .await
            .unwrap_err();
        assert!(err.contains("claimedBy"), "{err}");
        // And a renewal naming the right device but the wrong server does not find it at all.
        let err = renew(ctx.as_ref(), as_trait.as_ref(), B, &lease(job, "dev-a", 120))
            .await
            .unwrap_err();
        assert!(err.contains("not found"), "{err}");

        release(A, job).await;
    }

    #[test]
    fn the_claim_id_comes_from_that_servers_enrollment() {
        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment(A);
        ctx.register_deployment(B);
        // Not enrolled yet: an error, not an invented uuid.
        assert!(device_id(&ctx, A).is_err());

        let storage = ctx.storage().expect("storage");
        storage
            .conn()
            .execute(
                "INSERT INTO enrollments
                   (deployment_id, device_id, account_user_id, org_ids_json, enrolled_at)
                 VALUES (?1, ?2, 'u1', '[]', '2026-09-11T00:00:00.000Z')",
                rusqlite::params![A, "device-from-a"],
            )
            .expect("enroll");
        drop(storage);

        assert_eq!(device_id(&ctx, A).expect("id"), "device-from-a");
        // The other server has issued no id of its own, and must not be handed A's.
        assert!(device_id(&ctx, B).is_err());
    }
}
