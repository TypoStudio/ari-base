//! What a crash, a restart and a suspended machine leave behind (RLY-5-3).
//!
//! Design §8, the paragraph this file exists for: "앱이 CLI 동작 시작과 완료 기록 사이에 비정상
//! 종료되면 외부 변경이 정확히 한 번만 수행됐다고 보장할 수 없다. 해당 턴을 중단·확인 불가로
//! 표시하고 프로세스·네이티브 세션을 대조한다. **프롬프트 자동 재실행이나 다른 기기 재할당은 하지
//! 않는다.**"
//!
//! Two halves, and they are two because the failures are two:
//!
//! 1. [`Recovery::reconcile_on_startup`] — the app was not here when something it had started
//!    finished. Everything it can still read is a *record*: a conversation row with an open turn, a
//!    `commands` row in `accepted` with no result, a job whose pid is written down. So the pass is a
//!    comparison — what the store says was running against what this machine actually has — and its
//!    only output is a mark saying "this could not be established".
//! 2. [`SleepDetector`] / [`watch_for_sleep`] — the app *was* here, and the clock moved without it.
//!    A suspended laptop comes back with every server-granted deadline further into the past than
//!    the local timers noticed, because `tokio::time::sleep` is monotonic and a monotonic clock
//!    stops while the machine is asleep. Nothing is broken; the leases are simply older than the
//!    loops believe, so they are re-checked at once rather than at the next 15-second tick.
//!
//! ## What recovery is *not* allowed to do
//!
//! No CLI is spawned, no prompt is re-sent, and no conversation changes hands. That is not a
//! precaution, it is the requirement: a command that was accepted and whose result was never
//! recorded may have already created the issue, pushed the branch or written the file. Running it
//! again is the one outcome worse than admitting it is unknown. The structural guarantee is that
//! this module holds no [`CommandBackend`](super::commands::CommandBackend), no
//! [`SessionLauncher`](super::triggers::SessionLauncher) and nothing that can start a process —
//! what it holds is a [`RecoveryProbe`], whose whole vocabulary is questions.
//!
//! ## Why a new event rather than `turn.ended { outcome: "unknown" }`
//!
//! §4.2 already has an `unknown` outcome, and it would have been the smaller change. But a
//! `turn.ended` is a statement that the turn *ended*, and the content of this case is that no
//! statement about the turn can be made — including whether it is still running somewhere. A reader
//! pairing `turn.started` with `turn.ended` would close the turn and stop showing it as needing a
//! person. `turn.unverified` is deliberately unpaired: it annotates a turn that stays open.
//!
//! ## The generation bump
//!
//! After the mark, [`turns::set_generation`] moves the conversation on. §4.8/§5 step 9: a command
//! addressed to the old generation is then answered `stale_generation` rather than executed, which
//! is what stops a browser that was mid-turn when the app died from carrying on as though it were
//! not. The event is recorded **before** the bump so it lands in the generation the browser's cursor
//! is in — recorded after, it would sit in a generation nobody is reading yet.
//!
//! ## What is already handled elsewhere, and is only asserted here
//!
//! - **De-duplication.** `dedupe.rs` already answers [`Duplicate::Unverified`] for a row left in
//!   `accepted` by a run that is gone, and `commands.rs` already turns that into
//!   `command.rejected { code: "unverified_after_restart" }`. This module does not touch those rows:
//!   deleting one would let the resend run, and finishing one would invent a result. It counts them
//!   so the report can say how many commands are in that state.
//! - **The outbox.** Un-acknowledged envelopes are rows with `acked_at IS NULL`, which a restart
//!   does not change. There is nothing to do and the report says how many are waiting.
//! - **Loopback sessions.** The session registry is in memory (`transport::session`), so a restart
//!   has none to expire, and a wall-clock jump past the idle limit expires them on the next
//!   `resolve` because the limit is compared on the wall clock. Both are asserted in
//!   `tests/recovery.rs` rather than implemented.
//!
//! [`Duplicate::Unverified`]: super::dedupe::Duplicate::Unverified

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rusqlite::OptionalExtension;

use crate::storage::EVENTS_TABLE;

use super::context::{EventScope, RuntimeContext, RuntimeError};
use super::jobs::{self, JobStatus, JobStore};
use super::outbox::{EventLog, Outbox, CURSOR_START};
use super::protocol::{InnerEvent, TurnUnverified};
use super::turns;

/// Boxed because `async fn` in a trait is not `dyn`-compatible and every trait here is held as a
/// `dyn`.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The only `reason` this app puts on a `turn.unverified` or a restart-failed job.
pub const REASON_APP_RESTART: &str = "app_restart";

/// Wall-clock time that may pass unaccounted for before it is read as a suspend rather than as
/// scheduling noise.
///
/// A minute, because the shortest thing that depends on the wall clock is the permission lease — 60
/// seconds (`auth::lease`) — so a drift below this cannot have expired anything that the next
/// ordinary tick will not catch anyway. Above it, at least one lease is older than the loop thinks.
pub const SLEEP_DRIFT_MS: u64 = 60_000;

/// How often the drift is measured. Well under [`SLEEP_DRIFT_MS`], so one suspend produces one
/// detection rather than a series of partial ones.
pub const SLEEP_CHECK_EVERY: Duration = Duration::from_secs(10);

/// Most CLI-side sessions scanned when looking for one native session id.
const MAX_CLI_SCAN: usize = 100;

// ---------------------------------------------------------------------------
// What the reconciliation is allowed to ask
// ---------------------------------------------------------------------------

/// What this app wrote down about one CLI session before it stopped running it.
///
/// Read from the persisted session index, which `sessions::restore` brings back with `pid: None` and
/// `status: Exited` — the children of a dead process are dead. A `pid` therefore only survives here
/// for a session whose child this run started, which is exactly the distinction the comparison
/// needs: a written-down pid that is still alive is a turn that is *not* unverified.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionFacts {
    /// The child's process id, when this run started it.
    pub pid: Option<u32>,
    /// The id the CLI gave its own conversation. What `--resume` accepts.
    pub native_session_id: Option<String>,
    /// The directory the CLI ran in — needed to find its transcript, which is stored per cwd.
    pub cwd: Option<String>,
}

/// Every question the reconciliation may ask about the world outside the store.
///
/// A trait with three read-only methods, and no method that starts anything. That is the enforcement
/// of "재실행하지 않는다": the pass cannot spawn a CLI because nothing it holds can.
pub trait RecoveryProbe: Send + Sync {
    /// What is on record for that session, or `None` when there is no record at all.
    fn session_facts<'a>(
        &'a self,
        deployment_id: &'a str,
        session_id: &'a str,
    ) -> BoxFuture<'a, Option<SessionFacts>>;

    /// Whether a process with that id is running on this machine.
    fn process_alive(&self, pid: u32) -> bool;

    /// Whether the CLI still holds a conversation of its own matching these facts — the
    /// "네이티브 세션을 대조한다" half. `true` means a **manual** resume is possible.
    fn native_session_found<'a>(&'a self, facts: &'a SessionFacts) -> BoxFuture<'a, bool>;
}

/// The personal-trigger worker, as this module needs it.
///
/// The same one method [`auth::lifecycle::TriggerControl`](crate::auth::lifecycle::TriggerControl)
/// exposes, and deliberately not a second path: a trigger job that has to be reported aborted is
/// reported by the code that already knows how (`triggers::abort_running` sends the report *before*
/// killing the session, so the server does not keep the job `running` until its lease lapses). This
/// trait exists only so `recovery` does not depend on `auth`.
pub trait TriggerAbort: Send + Sync {
    fn abort_running<'a>(&'a self, deployment_id: &'a str, reason: &'a str) -> BoxFuture<'a, bool>;
}

impl TriggerAbort for super::triggers::TriggerWorker {
    fn abort_running<'a>(&'a self, deployment_id: &'a str, reason: &'a str) -> BoxFuture<'a, bool> {
        Box::pin(async move {
            super::triggers::TriggerWorker::abort_running(self, deployment_id, reason).await
        })
    }
}

// ---------------------------------------------------------------------------
// What it found
// ---------------------------------------------------------------------------

/// One turn a restart could not account for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnverifiedTurn {
    pub conversation_id: String,
    pub turn_id: String,
    /// The generation the mark was recorded in — the one the browser's cursor is still on.
    pub generation: u32,
    /// The `seq` the mark was recorded under, so a caller can check it is gapless.
    pub seq: u64,
    /// Whether a manual resume is possible (§8's 대조 result).
    pub native_session_found: bool,
}

/// What one server's reconciliation did and found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeploymentReport {
    pub deployment_id: String,
    /// Turns marked 중단·확인 불가.
    pub unverified_turns: Vec<UnverifiedTurn>,
    /// Turns whose child is **still running** — a detached process that outlived the app. Left
    /// alone: there is nothing unverified about a turn that is still going.
    pub live_turns: Vec<String>,
    /// `commands` rows in `accepted` with no result. Not modified — see the module note.
    pub unverified_commands: usize,
    /// Un-acknowledged outbox envelopes. Not modified either.
    pub outbox_pending: usize,
    /// Jobs moved to `failed { app_restart }` because their pid is gone.
    pub failed_jobs: Vec<String>,
    /// Whether a claimed trigger job was reported aborted to the server.
    pub trigger_aborted: bool,
}

/// Every server's report.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StartupReport {
    pub deployments: Vec<DeploymentReport>,
}

impl StartupReport {
    pub fn unverified_turns(&self) -> usize {
        self.deployments.iter().map(|d| d.unverified_turns.len()).sum()
    }

    pub fn failed_jobs(&self) -> usize {
        self.deployments.iter().map(|d| d.failed_jobs.len()).sum()
    }
}

// ---------------------------------------------------------------------------
// The reconciliation
// ---------------------------------------------------------------------------

/// The startup pass and the sleep detector's lease re-check, assembled once at boot.
pub struct Recovery {
    ctx: Arc<dyn RuntimeContext>,
    probe: Arc<dyn RecoveryProbe>,
    /// The store dispatch runs jobs in. `None` when there is no job machinery (a test, or a build
    /// without it) — the pass then has no jobs to reconcile rather than failing.
    jobs: Option<JobStore>,
    triggers: std::sync::Mutex<Option<Arc<dyn TriggerAbort>>>,
}

impl Recovery {
    pub fn new(ctx: Arc<dyn RuntimeContext>, probe: Arc<dyn RecoveryProbe>) -> Recovery {
        Recovery {
            ctx,
            probe,
            jobs: None,
            triggers: std::sync::Mutex::new(None),
        }
    }

    pub fn with_jobs(mut self, jobs: JobStore) -> Recovery {
        self.jobs = Some(jobs);
        self
    }

    /// Hands over the trigger worker once it exists. Replaces any previous one.
    pub fn set_triggers(&self, triggers: Arc<dyn TriggerAbort>) {
        *self.triggers.lock().expect("recovery lock") = Some(triggers);
    }

    /// The whole startup pass, over every registered server.
    ///
    /// Runs **after** `sessions::restore`, because what it compares against is the restored index:
    /// asked earlier it would find no session facts at all and mark a turn unverified whose record
    /// was simply not read yet.
    pub async fn reconcile_on_startup(&self) -> StartupReport {
        let ids = match super::deployments::list_deployments(self.ctx.as_ref()) {
            Ok(records) => records.into_iter().map(|r| r.deployment_id).collect(),
            Err(e) => {
                eprintln!("[relay] 재시작 정리를 위한 서버 목록을 읽지 못했습니다: {e}");
                Vec::new()
            }
        };
        let mut report = StartupReport::default();
        for id in ids {
            report.deployments.push(self.reconcile_deployment(&id).await);
        }
        report
    }

    /// One server's pass. Public so a test — and a server added while the app runs — can ask for
    /// exactly one (D8: a server's rows are never read on another's behalf).
    pub async fn reconcile_deployment(&self, deployment_id: &str) -> DeploymentReport {
        let mut report = DeploymentReport {
            deployment_id: deployment_id.to_string(),
            ..DeploymentReport::default()
        };

        for open in open_turns(self.ctx.as_ref(), deployment_id).unwrap_or_else(|e| {
            eprintln!("[relay] 열린 턴을 읽지 못했습니다 ({deployment_id}): {e}");
            Vec::new()
        }) {
            let facts = match open.session_id.as_deref() {
                Some(session_id) => self.probe.session_facts(deployment_id, session_id).await,
                None => None,
            }
            .unwrap_or_default();

            // A pid that is still alive is a child that outlived the app — detached, or the app was
            // restarted while it kept running. Nothing about that turn is unverified.
            if facts.pid.is_some_and(|pid| self.probe.process_alive(pid)) {
                report.live_turns.push(open.turn_id);
                continue;
            }

            let native_session_found = if facts.native_session_id.is_some() {
                self.probe.native_session_found(&facts).await
            } else {
                false
            };

            match self.mark_unverified(deployment_id, &open, native_session_found) {
                Ok(marked) => report.unverified_turns.push(marked),
                Err(e) => eprintln!(
                    "[relay] turn.unverified 를 기록하지 못했습니다 ({deployment_id} {}): {e}",
                    open.conversation_id
                ),
            }
        }

        report.unverified_commands = accepted_without_result(self.ctx.as_ref(), deployment_id)
            .unwrap_or_else(|e| {
                eprintln!("[relay] 확인 불가 명령을 세지 못했습니다 ({deployment_id}): {e}");
                0
            });

        // Nothing to do — an un-acked row stays un-acked. Read so the report can state it, which is
        // how a "the queue was silently dropped" regression shows up.
        report.outbox_pending = Outbox::new(Arc::clone(&self.ctx))
            .pending(deployment_id, CURSOR_START)
            .map(|pending| pending.len())
            .unwrap_or(0);

        if let Some(jobs) = self.jobs.as_ref() {
            report.failed_jobs = self.fail_dead_jobs(jobs, deployment_id).await;
        }

        let triggers = self.triggers.lock().expect("recovery lock").clone();
        if let Some(triggers) = triggers {
            report.trigger_aborted = triggers
                .abort_running(deployment_id, REASON_APP_RESTART)
                .await;
        }

        report
    }

    /// Records the mark and moves the conversation's generation on.
    fn mark_unverified(
        &self,
        deployment_id: &str,
        open: &OpenTurn,
        native_session_found: bool,
    ) -> Result<UnverifiedTurn, String> {
        let event = InnerEvent::TurnUnverified(TurnUnverified {
            conversation_id: open.conversation_id.clone(),
            // Overwritten by the log with what it actually assigned — see `EventLog::record`.
            generation: 0,
            seq: 0,
            emitted_at_ms: 0,
            turn_id: open.turn_id.clone(),
            reason: REASON_APP_RESTART.to_string(),
            // Absent rather than `false`: §7 lets a reader treat a missing optional field and its
            // falsy value the same, and there is nothing to say when there was nothing to compare.
            native_session_found: native_session_found.then_some(true),
        });
        let recorded = EventLog::new(Arc::clone(&self.ctx))
            .record(deployment_id, &open.conversation_id, event)
            .map_err(|e| e.to_string())?;

        // Only after the mark is in the old generation. §4.8 — a command naming the generation the
        // browser was mid-turn in is answered `stale_generation` from here on.
        let generation = turns::set_generation(
            self.ctx.as_ref(),
            deployment_id,
            &open.conversation_id,
            recorded.generation + 1,
        )
        .map_err(|e| e.to_string())?;
        debug_assert!(generation > recorded.generation);

        Ok(UnverifiedTurn {
            conversation_id: open.conversation_id.clone(),
            turn_id: open.turn_id.clone(),
            generation: recorded.generation,
            seq: recorded.seq,
            native_session_found,
        })
    }

    /// `running` jobs whose process is gone become `failed { app_restart }`.
    ///
    /// The transcript is untouched: `stdout_log`/`stderr_log` are the only record of what the agent
    /// did before the app died, and a job that cannot be accounted for is precisely the one whose
    /// log somebody will read. `mark_failed` writes the reason into `error`; nothing deletes files.
    async fn fail_dead_jobs(&self, jobs: &JobStore, deployment_id: &str) -> Vec<String> {
        let mut failed = Vec::new();
        for id in jobs.live_ids().await {
            let Some(job) = jobs.get_internal(&id).await else {
                continue;
            };
            if job.deployment_id != deployment_id || job.status != JobStatus::Running {
                continue;
            }
            if job.pid.is_some_and(|pid| self.probe.process_alive(pid)) {
                continue;
            }
            let updated = jobs
                .update(&id, |j| jobs::mark_failed(j, REASON_APP_RESTART.to_string()))
                .await;
            if let Some(job) = updated {
                // The same name and scope `dispatch::emit_update` uses, so a subscriber following
                // one job cannot tell a restart-failure from any other transition by shape.
                match serde_json::to_value(&job) {
                    Ok(payload) => self.ctx.emit(
                        EventScope::Conversation {
                            deployment_id: job.deployment_id.clone(),
                            conversation_id: job.id.clone(),
                        },
                        jobs::EVENT_JOB_UPDATE,
                        payload,
                    ),
                    Err(e) => eprintln!("작업 이벤트를 만들 수 없습니다: {e}"),
                }
                failed.push(id);
            }
        }
        failed
    }
}

// ---------------------------------------------------------------------------
// Reading the store
// ---------------------------------------------------------------------------

/// A turn that was started and never ended, in the conversation's current generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenTurn {
    pub conversation_id: String,
    pub generation: u32,
    pub turn_id: String,
    /// The CLI session the conversation was running on, when the join was recorded.
    pub session_id: Option<String>,
}

/// Every conversation of one server whose newest `turn.started` has no `turn.ended` after it.
///
/// Decided on the plaintext `kind` column and two `MAX(seq)` reads rather than by replaying the
/// transcript: turns are serialised per conversation (`turns::ConversationLane`), so "the last start
/// is later than the last end" is exactly "a turn is open", and a startup pass must not decrypt
/// every event of every conversation to find that out. Only the one open `turn.started` is then
/// opened, for its `turnId`.
///
/// A conversation already carrying a `turn.unverified` for that turn is not open any more — that is
/// what makes the pass idempotent across two restarts in a row.
pub fn open_turns(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
) -> Result<Vec<OpenTurn>, RuntimeError> {
    let candidates: Vec<(String, i64, Option<String>, i64)> = {
        let storage = ctx.storage()?;
        let mut stmt = storage
            .conn()
            .prepare(
                "SELECT c.conversation_id, c.generation, c.session_id, started.seq
                   FROM conversations c
                   JOIN (SELECT conversation_id, generation, MAX(seq) AS seq FROM events
                          WHERE deployment_id = ?1 AND kind = 'turn.started'
                          GROUP BY conversation_id, generation) started
                     ON started.conversation_id = c.conversation_id
                    AND started.generation = c.generation
                  WHERE c.deployment_id = ?1
                    AND started.seq > COALESCE((SELECT MAX(e.seq) FROM events e
                                                 WHERE e.deployment_id = ?1
                                                   AND e.conversation_id = c.conversation_id
                                                   AND e.generation = c.generation
                                                   AND e.kind IN ('turn.ended', 'turn.unverified')), -1)
                  ORDER BY c.conversation_id",
            )
            .map_err(|e| storage_error("prepare open turns", e))?;
        let rows = stmt
            .query_map(rusqlite::params![deployment_id], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .map_err(|e| storage_error("read open turns", e))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| storage_error("read open turns", e))?;
        rows
    };

    let mut out = Vec::with_capacity(candidates.len());
    for (conversation_id, generation, session_id, seq) in candidates {
        // No `turnId` in the event means a record this build cannot read. Skipped rather than
        // marked: a `turn.unverified` naming no turn is not something a browser can show.
        let Some(turn_id) = turn_id_at(ctx, deployment_id, &conversation_id, generation, seq)? else {
            continue;
        };
        out.push(OpenTurn {
            conversation_id,
            generation: generation as u32,
            turn_id,
            session_id: session_id.filter(|s| !s.is_empty()),
        });
    }
    Ok(out)
}

/// The `turnId` of one recorded event, opened by itself.
fn turn_id_at(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    conversation_id: &str,
    generation: i64,
    seq: i64,
) -> Result<Option<String>, RuntimeError> {
    let storage = ctx.storage()?;
    let blob: Option<Vec<u8>> = storage
        .conn()
        .query_row(
            "SELECT payload_blob FROM events
              WHERE deployment_id = ?1 AND conversation_id = ?2 AND generation = ?3 AND seq = ?4",
            rusqlite::params![deployment_id, conversation_id, generation, seq],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| storage_error("read turn event", e))?;
    let Some(blob) = blob else {
        return Ok(None);
    };
    let bytes = storage.decrypt_blob(
        EVENTS_TABLE,
        &[
            deployment_id,
            conversation_id,
            &generation.to_string(),
            &seq.to_string(),
        ],
        &blob,
    )?;
    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    Ok(value
        .get("turnId")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string()))
}

/// How many `(deployment, command)` pairs are reserved with no recorded result.
///
/// Read and **not** written. Every one of these is a command whose external effect cannot be
/// established, and `dedupe.rs` already answers a resend of one with
/// `command.rejected { unverified_after_restart }` precisely because the row is still in `accepted`.
pub fn accepted_without_result(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
) -> Result<usize, RuntimeError> {
    let storage = ctx.storage()?;
    let count: i64 = storage
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM commands
              WHERE deployment_id = ?1 AND state = 'accepted' AND result_blob IS NULL",
            rusqlite::params![deployment_id],
            |row| row.get(0),
        )
        .map_err(|e| storage_error("count accepted commands", e))?;
    Ok(count as usize)
}

fn storage_error(context: &str, e: rusqlite::Error) -> RuntimeError {
    RuntimeError::Storage(crate::storage::StorageError::Sqlite {
        context: context.to_string(),
        source: e,
    })
}

// ---------------------------------------------------------------------------
// The real probe
// ---------------------------------------------------------------------------

/// The [`RecoveryProbe`] the app runs: the restored session index, this machine's process table, and
/// the CLI's own transcript directory.
pub struct SessionStoreProbe {
    sessions: super::sessions::SessionStore,
}

impl SessionStoreProbe {
    pub fn new(sessions: super::sessions::SessionStore) -> SessionStoreProbe {
        SessionStoreProbe { sessions }
    }
}

impl RecoveryProbe for SessionStoreProbe {
    fn session_facts<'a>(
        &'a self,
        deployment_id: &'a str,
        session_id: &'a str,
    ) -> BoxFuture<'a, Option<SessionFacts>> {
        Box::pin(async move {
            // Scoped by server (D8): an id belonging to another server is absent, not filtered.
            let session = self.sessions.get(deployment_id, session_id).await?;
            Some(SessionFacts {
                pid: session.pid,
                native_session_id: session.native_session_id,
                cwd: session.cwd,
            })
        })
    }

    fn process_alive(&self, pid: u32) -> bool {
        process_alive(pid)
    }

    fn native_session_found<'a>(&'a self, facts: &'a SessionFacts) -> BoxFuture<'a, bool> {
        Box::pin(async move {
            let (Some(native), Some(cwd)) = (facts.native_session_id.as_deref(), facts.cwd.as_deref())
            else {
                // The CLI stores its transcripts per working directory, so without the directory
                // there is nowhere to look — which is "not found", not "assume yes".
                return false;
            };
            super::sessions::list_cli_sessions(cwd, MAX_CLI_SCAN)
                .await
                .iter()
                .any(|session| session.session_id == native)
        })
    }
}

/// Whether a process with this id exists.
///
/// `kill(pid, 0)` sends nothing; it only asks whether the signal *could* be delivered. `EPERM` is a
/// yes — the process exists and belongs to somebody else — which matters because an agent's child
/// can end up reparented.
///
/// The unknown-platform answer is `false`, and that direction is deliberate: a turn wrongly called
/// unverified asks a person a question, while a turn wrongly called alive is silently left as though
/// nothing happened.
#[cfg(unix)]
pub fn process_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    // SAFETY: `kill` with signal 0 performs no action; it validates the target and returns.
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    if rc == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// Windows has no `kill(pid, 0)`; `tasklist` filtered by pid is the equivalent question without
/// taking a dependency on the Win32 API. Run synchronously and only once per recorded pid, which is
/// a handful at startup.
#[cfg(windows)]
pub fn process_alive(pid: u32) -> bool {
    use std::os::windows::process::CommandExt;
    if pid == 0 {
        return false;
    }
    let mut cmd = std::process::Command::new("tasklist");
    cmd.args(["/FI", &format!("PID eq {pid}"), "/NH"])
        .creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    match cmd.output() {
        // `tasklist` exits 0 with an "INFO: No tasks..." line when the filter matches nothing, so
        // the status is not the answer — the pid appearing in the output is.
        Ok(out) => String::from_utf8_lossy(&out.stdout).contains(&pid.to_string()),
        Err(_) => false,
    }
}

#[cfg(not(any(unix, windows)))]
pub fn process_alive(_pid: u32) -> bool {
    false
}

// ---------------------------------------------------------------------------
// Sleep and resume
// ---------------------------------------------------------------------------

/// The lease loop, as the sleep watcher needs it.
///
/// Two methods because the watcher has to know *which* servers to re-check and cannot be handed a
/// list at boot: a server added while the app runs has a lease loop but was not in any list the
/// watcher was built with.
pub trait LeaseRecheck: Send + Sync {
    /// Every server with a renewal loop.
    fn deployments(&self) -> Vec<String>;

    /// One heartbeat now, out of turn. The ordinary loop keeps its own schedule.
    fn renew_now<'a>(&'a self, deployment_id: &'a str) -> BoxFuture<'a, ()>;
}

impl LeaseRecheck for crate::auth::lease::LeaseManager {
    fn deployments(&self) -> Vec<String> {
        // One entry per server even with several accounts connected (IST-75): `renew_now` renews
        // every account of the server it is given.
        let mut ids: Vec<String> = self.snapshot().into_iter().map(|s| s.deployment_id).collect();
        ids.dedup();
        ids
    }

    fn renew_now<'a>(&'a self, deployment_id: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async move { self.renew_once(deployment_id).await })
    }
}

/// The trigger worker's polling schedule, as the sleep watcher needs it.
///
/// "Backoff reset" in the ticket's sense: the loop sleeps a fixed minute between passes on a
/// monotonic timer, so a machine that slept an hour wakes up with most of that minute still to run
/// and a queue that has been waiting the whole time. Polling once immediately is what resets it.
pub trait PollReset: Send + Sync {
    fn poll_now<'a>(&'a self, deployment_id: &'a str) -> BoxFuture<'a, ()>;
}

impl PollReset for super::triggers::TriggerWorker {
    fn poll_now<'a>(&'a self, deployment_id: &'a str) -> BoxFuture<'a, ()> {
        // A poke, not a pass: since IST-29 a pass lasts as long as the jobs it starts, and the
        // sleep watcher must not wait minutes on one server's agents before renewing the next
        // server's lease. The loop polls at once; an unregistered server has no loop to wake.
        Box::pin(async move {
            super::triggers::TriggerWorker::poll_now(self, deployment_id);
        })
    }
}

/// Measures wall-clock time against monotonic time.
///
/// The two clocks answer different questions and that is the whole mechanism: `Instant` stops while
/// the machine is suspended and `SystemTime` does not, so the gap between them *is* the time the app
/// was not running. Nothing here reads a platform suspend notification — there is no portable one,
/// and a clock comparison also catches the cases a notification misses (a VM paused, a laptop that
/// resumed without firing the event, an NTP step of minutes).
pub struct SleepDetector {
    last_wall_ms: u64,
    last_mono: Instant,
    threshold_ms: u64,
}

impl SleepDetector {
    pub fn new(ctx: &dyn RuntimeContext) -> SleepDetector {
        SleepDetector::with_threshold(ctx, SLEEP_DRIFT_MS)
    }

    pub fn with_threshold(ctx: &dyn RuntimeContext, threshold_ms: u64) -> SleepDetector {
        SleepDetector {
            last_wall_ms: ctx.now_ms(),
            last_mono: ctx.monotonic(),
            threshold_ms,
        }
    }

    /// The unaccounted-for milliseconds since the last call, when there are more than the threshold.
    ///
    /// Always re-anchors both clocks, whether or not it fires. Leaving them where they were would
    /// make every later check see the same drift again and re-check the leases for ever.
    pub fn check(&mut self, ctx: &dyn RuntimeContext) -> Option<u64> {
        let wall = ctx.now_ms();
        let mono = ctx.monotonic();
        let wall_elapsed = wall.saturating_sub(self.last_wall_ms);
        let mono_elapsed = mono.saturating_duration_since(self.last_mono).as_millis() as u64;
        self.last_wall_ms = wall;
        self.last_mono = mono;
        // Only forwards. A wall clock corrected *backwards* leaves deadlines further away rather
        // than nearer, which no re-check makes safer.
        let drift = wall_elapsed.saturating_sub(mono_elapsed);
        (drift > self.threshold_ms).then_some(drift)
    }
}

/// The task `lib.rs` starts after the lease manager: measure, and on a jump re-check everything that
/// hangs off a server-granted deadline.
///
/// Deliberately not a re-run of the startup reconciliation. Waking up is not a crash — the app was
/// here the whole time and every turn it started is still in the state it left it in. What changed
/// is only how old the leases are.
pub async fn watch_for_sleep(
    ctx: Arc<dyn RuntimeContext>,
    leases: Arc<dyn LeaseRecheck>,
    triggers: Option<Arc<dyn PollReset>>,
) {
    let mut detector = SleepDetector::new(ctx.as_ref());
    loop {
        // Monotonic by construction (`tokio::time::sleep`), which is what makes the comparison
        // above meaningful: the interval itself must not move with the wall clock.
        tokio::time::sleep(SLEEP_CHECK_EVERY).await;
        let Some(drift_ms) = detector.check(ctx.as_ref()) else {
            continue;
        };
        eprintln!("[relay] 절전 복귀 감지 ({drift_ms}ms) — 임대·트리거를 다시 확인합니다");
        on_resume(Arc::clone(&leases), triggers.clone()).await;
    }
}

/// What a detected resume does, without the loop around it. Separated so a test can drive it.
///
/// Loopback sessions are absent on purpose: their idle limit is compared on the wall clock
/// (`transport::session::expired`), so a machine that slept past it finds them expired on the next
/// `resolve` with nothing to trigger. Asserted in `tests/recovery.rs`.
pub async fn on_resume(leases: Arc<dyn LeaseRecheck>, triggers: Option<Arc<dyn PollReset>>) {
    for deployment_id in leases.deployments() {
        leases.renew_now(&deployment_id).await;
        if let Some(triggers) = triggers.as_ref() {
            triggers.poll_now(&deployment_id).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::test_ctx::InMemoryRuntimeContext;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex as StdMutex;

    const A: &str = "https://issue.example-a.test";

    /// A probe that answers from a script and counts what it was asked. It has no method that could
    /// start anything, which is the point being made.
    #[derive(Default)]
    struct ScriptedProbe {
        facts: StdMutex<Option<SessionFacts>>,
        alive: StdMutex<Vec<u32>>,
        native: StdMutex<bool>,
        asked: AtomicUsize,
    }

    impl RecoveryProbe for ScriptedProbe {
        fn session_facts<'a>(
            &'a self,
            _deployment_id: &'a str,
            _session_id: &'a str,
        ) -> BoxFuture<'a, Option<SessionFacts>> {
            self.asked.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move { self.facts.lock().expect("probe lock").clone() })
        }

        fn process_alive(&self, pid: u32) -> bool {
            self.alive.lock().expect("probe lock").contains(&pid)
        }

        fn native_session_found<'a>(&'a self, _facts: &'a SessionFacts) -> BoxFuture<'a, bool> {
            Box::pin(async move { *self.native.lock().expect("probe lock") })
        }
    }

    fn fixture() -> (Arc<InMemoryRuntimeContext>, Arc<ScriptedProbe>) {
        let ctx = Arc::new(InMemoryRuntimeContext::new());
        ctx.register_deployment(A);
        (ctx, Arc::new(ScriptedProbe::default()))
    }

    fn conversation(ctx: &InMemoryRuntimeContext, conversation_id: &str) {
        turns::create(
            ctx,
            &turns::ConversationRow {
                deployment_id: A.into(),
                conversation_id: conversation_id.into(),
                kind: "issue".into(),
                project_id: Some("proj_dev".into()),
                issue_id: Some("DEV-1284".into()),
                revision: 3,
                generation: 1,
            },
        )
        .expect("create conversation");
    }

    fn start_turn(ctx: &Arc<InMemoryRuntimeContext>, conversation_id: &str, turn_id: &str) {
        let log = EventLog::new(Arc::clone(ctx) as Arc<dyn RuntimeContext>);
        log.record(
            A,
            conversation_id,
            InnerEvent::TurnStarted(crate::runtime::protocol::TurnStarted {
                conversation_id: conversation_id.into(),
                generation: 0,
                seq: 0,
                emitted_at_ms: 0,
                turn_id: turn_id.into(),
                command_id: "cmd_1".into(),
                role: "user".into(),
                revision: 3,
            }),
        )
        .expect("record turn.started");
    }

    #[tokio::test]
    async fn a_started_turn_with_no_end_is_marked_and_the_generation_moves_on() {
        let (ctx, probe) = fixture();
        conversation(&ctx, "conv_1");
        start_turn(&ctx, "conv_1", "turn_1");
        crate::runtime::conversations::set_session_id(ctx.as_ref(), A, "conv_1", "sess-a")
            .expect("join");
        *probe.facts.lock().unwrap() = Some(SessionFacts {
            pid: Some(4242),
            native_session_id: Some("native-1".into()),
            cwd: Some("/work/tree".into()),
        });
        // The pid is not in the alive list — the child died with the app.
        *probe.native.lock().unwrap() = true;

        let recovery = Recovery::new(ctx.clone() as Arc<dyn RuntimeContext>, probe.clone());
        let report = recovery.reconcile_deployment(A).await;

        assert_eq!(report.unverified_turns.len(), 1);
        let marked = &report.unverified_turns[0];
        assert_eq!(marked.turn_id, "turn_1");
        assert_eq!(marked.generation, 1, "recorded in the generation the tab is on");
        assert_eq!(marked.seq, 1, "gapless after the turn.started at 0");
        assert!(marked.native_session_found);
        assert_eq!(
            turns::read(ctx.as_ref(), A, "conv_1").unwrap().unwrap().generation,
            2,
            "§4.8 — a command from the old generation is stale from here on"
        );
    }

    #[tokio::test]
    async fn a_turn_whose_child_is_still_running_is_left_alone() {
        let (ctx, probe) = fixture();
        conversation(&ctx, "conv_1");
        start_turn(&ctx, "conv_1", "turn_1");
        crate::runtime::conversations::set_session_id(ctx.as_ref(), A, "conv_1", "sess-a")
            .expect("join");
        *probe.facts.lock().unwrap() = Some(SessionFacts {
            pid: Some(4242),
            ..SessionFacts::default()
        });
        probe.alive.lock().unwrap().push(4242);

        let recovery = Recovery::new(ctx.clone() as Arc<dyn RuntimeContext>, probe.clone());
        let report = recovery.reconcile_deployment(A).await;
        assert!(report.unverified_turns.is_empty());
        assert_eq!(report.live_turns, vec!["turn_1".to_string()]);
        assert_eq!(
            turns::read(ctx.as_ref(), A, "conv_1").unwrap().unwrap().generation,
            1,
            "a live turn's generation must not move — its commands are still current"
        );
    }

    #[tokio::test]
    async fn a_finished_turn_is_not_reopened_and_a_second_pass_marks_nothing_new() {
        let (ctx, probe) = fixture();
        conversation(&ctx, "conv_done");
        start_turn(&ctx, "conv_done", "turn_done");
        EventLog::new(ctx.clone() as Arc<dyn RuntimeContext>)
            .record(
                A,
                "conv_done",
                InnerEvent::TurnEnded(crate::runtime::protocol::TurnEnded {
                    conversation_id: "conv_done".into(),
                    generation: 0,
                    seq: 0,
                    emitted_at_ms: 0,
                    turn_id: "turn_done".into(),
                    command_id: "cmd_1".into(),
                    outcome: "completed".into(),
                    revision: 4,
                    usage: None,
                }),
            )
            .expect("record turn.ended");

        conversation(&ctx, "conv_open");
        start_turn(&ctx, "conv_open", "turn_open");

        let recovery = Recovery::new(ctx.clone() as Arc<dyn RuntimeContext>, probe.clone());
        let first = recovery.reconcile_deployment(A).await;
        assert_eq!(first.unverified_turns.len(), 1);
        assert_eq!(first.unverified_turns[0].conversation_id, "conv_open");

        // Two restarts in a row must not stack marks: the first `turn.unverified` closes the turn
        // for this pass's purposes.
        let second = recovery.reconcile_deployment(A).await;
        assert!(second.unverified_turns.is_empty(), "the pass is idempotent");
    }

    #[tokio::test]
    async fn an_accepted_command_with_no_result_is_counted_and_left_where_it_is() {
        let (ctx, probe) = fixture();
        let dedupe = crate::runtime::dedupe::Dedupe::new(ctx.clone() as Arc<dyn RuntimeContext>);
        let token = match dedupe.begin(A, "cmd_crash", "conv_1", "req_1").expect("begin") {
            crate::runtime::dedupe::Begin::Fresh(token) => token,
            other => panic!("expected a fresh reservation, got {other:?}"),
        };
        // The app dies here.
        drop(token);

        let recovery = Recovery::new(ctx.clone() as Arc<dyn RuntimeContext>, probe.clone());
        let report = recovery.reconcile_deployment(A).await;
        assert_eq!(report.unverified_commands, 1);

        // Still reserved afterwards, which is what makes the resend answer 확인 불가 rather than run.
        assert_eq!(accepted_without_result(ctx.as_ref(), A).unwrap(), 1);
    }

    #[tokio::test]
    async fn a_running_job_whose_pid_is_gone_fails_with_its_log_intact() {
        let (ctx, probe) = fixture();
        let dir = tempfile::tempdir().expect("temp dir");
        let log = dir.path().join("stdout.log");
        std::fs::write(&log, b"tool output\n").expect("write log");

        let jobs = JobStore::new(2);
        let mut job = jobs::Job::new(
            A.into(),
            "DEV-1".into(),
            jobs::JobMode::Execute,
            "rnr_1".into(),
            "sonnet".into(),
        );
        jobs::mark_started(&mut job);
        job.pid = Some(4242);
        job.stdout_log = Some(log.to_string_lossy().into_owned());
        let job_id = job.id.clone();
        jobs.insert(job).await;

        let recovery = Recovery::new(ctx.clone() as Arc<dyn RuntimeContext>, probe.clone())
            .with_jobs(jobs.clone());
        let report = recovery.reconcile_deployment(A).await;

        assert_eq!(report.failed_jobs, vec![job_id.clone()]);
        let after = jobs.get(A, &job_id).await.expect("job");
        assert_eq!(after.status, JobStatus::Failed);
        assert_eq!(after.error.as_deref(), Some(REASON_APP_RESTART));
        assert!(log.exists(), "the transcript is the only record of what ran");
        assert_eq!(
            std::fs::read_to_string(&log).unwrap(),
            "tool output\n",
            "and it is not rewritten either"
        );
    }

    #[test]
    fn a_wall_clock_jump_with_no_monotonic_time_is_a_sleep_and_a_small_one_is_not() {
        let ctx = InMemoryRuntimeContext::new();
        let mut detector = SleepDetector::new(&ctx);

        // Ten seconds of wall clock, no monotonic time to speak of: scheduling noise.
        ctx.advance_ms(10_000);
        assert_eq!(detector.check(&ctx), None);

        // Five minutes, same monotonic clock: the lid was shut.
        ctx.advance_ms(5 * 60_000);
        let drift = detector.check(&ctx).expect("a five-minute jump is a sleep");
        assert!(drift >= 5 * 60_000 - 1_000, "drift was {drift}ms");

        // Re-anchored, so the same jump is not reported twice.
        assert_eq!(detector.check(&ctx), None, "one suspend, one detection");
    }
}
