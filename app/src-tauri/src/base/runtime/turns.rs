//! Per-conversation turn serialisation, revision and execution generation (RLY-2-6).
//!
//! Design §8: "대화별 턴 직렬화, 예상 리비전, 실행 세대, 영속 중복 제거를 두 연결 경로에 공통
//! 적용한다. **턴 중단·세션 종료는 대기 메시지보다 우선한다.**" This file is the first three of
//! those; `dedupe.rs` is the fourth.
//!
//! ## One lane per `(deployment, conversation)`
//!
//! A CLI conversation is a single-threaded thing: two prompts delivered at once would interleave in
//! the child's stdin and produce a transcript neither browser asked for. So each conversation gets a
//! [`ConversationLane`] with one tokio mutex, and a prompt waits its turn.
//!
//! The key is the pair, not the conversation id (D8). Two servers can hand out the same
//! `conv_…`, and a shared lane would make one customer's prompt wait behind another's.
//!
//! ## Interrupt and stop do not queue
//!
//! They are the two commands whose whole purpose is to stop what is running, so making them wait
//! for it would be a deadlock with extra steps. [`ConversationLane::preempt`] takes no lock: it
//! cancels every queued turn and returns, and the caller sends the interrupt to the runtime
//! directly. A queued prompt that was cancelled answers `command.rejected { code: "preempted" }`
//! rather than running after the session it was written for has already been stopped.
//!
//! ## Revision and generation are read from the store, not from memory
//!
//! `conversations.revision` and `conversations.generation` are the authority, because the check has
//! to give the same answer after a restart as before one. §3.3: the revision moves on every accepted
//! state-changing command; §1: the generation moves every time the conversation's CLI process is
//! started again.

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use rusqlite::OptionalExtension;

use super::context::{RuntimeContext, RuntimeError};

// ---------------------------------------------------------------------------
// The stored conversation
// ---------------------------------------------------------------------------

/// One row of `conversations`, as this module reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationRow {
    pub deployment_id: String,
    pub conversation_id: String,
    /// `resident` or `oneshot`, chosen once at `conversation.start` (plan P3 §1.7).
    pub run_path: String,
    /// §3.3 — bumped on every accepted state-changing command.
    pub revision: u32,
    /// §1 — bumped every time the conversation's CLI process is started again.
    pub generation: u32,
}

/// What the §5 step 8/9 gate refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GateError {
    /// §3.3 — the browser's `expectedRevision` is not the current one.
    RevisionConflict { current: u32 },
    /// The command names an execution generation that is not current.
    StaleGeneration { current: u32 },
    /// A `conversation.*` command for a conversation this app has never started.
    NoConversation,
}

/// How strictly a command's `generation` has to match.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GenerationRule {
    /// Everything but `conversation.resume`: the command is for the process that is running now.
    Exact,
    /// `conversation.resume` carries the generation it is *creating* (the fixture resumes into
    /// generation 2 from generation 1), so anything not older than the current one is in order.
    AtLeast,
    /// `conversation.start` and the control-envelope commands: there is nothing to compare against.
    Ignore,
}

/// §5 steps 8 and 9's generation half, against a conversation that may not exist yet.
///
/// Split out of the store access so it can be read as a rule rather than as SQL, and so the core
/// can apply it to a row it already has.
pub fn gate(
    row: Option<&ConversationRow>,
    expected_revision: Option<u32>,
    generation: u32,
    rule: GenerationRule,
) -> Result<(), GateError> {
    let Some(row) = row else {
        // No row. Only `conversation.start` and the control envelope get here legitimately, and
        // both pass `Ignore`; anything else is naming a conversation that does not exist.
        return match (rule, expected_revision) {
            (GenerationRule::Ignore, _) => Ok(()),
            _ => Err(GateError::NoConversation),
        };
    };

    // Generation before revision: a command from a dead process should be told *that*, not told its
    // revision is stale — which would send the browser to re-read a snapshot and try again.
    match rule {
        GenerationRule::Ignore => {}
        GenerationRule::Exact if generation != row.generation => {
            return Err(GateError::StaleGeneration {
                current: row.generation,
            })
        }
        GenerationRule::AtLeast if generation < row.generation => {
            return Err(GateError::StaleGeneration {
                current: row.generation,
            })
        }
        _ => {}
    }

    // §3.3 — `null` is "run unconditionally".
    if let Some(expected) = expected_revision {
        if expected != row.revision {
            return Err(GateError::RevisionConflict {
                current: row.revision,
            });
        }
    }
    Ok(())
}

/// Reads one conversation, or `None` when this server has never started it.
pub fn read(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    conversation_id: &str,
) -> Result<Option<ConversationRow>, RuntimeError> {
    let storage = ctx.storage()?;
    let row = storage
        .conn()
        .query_row(
            "SELECT run_path, revision, generation FROM conversations
             WHERE origin = ?1 AND conversation_id = ?2",
            rusqlite::params![deployment_id, conversation_id],
            |row| {
                Ok(ConversationRow {
                    deployment_id: deployment_id.to_string(),
                    conversation_id: conversation_id.to_string(),
                    run_path: row.get(0)?,
                    revision: row.get::<_, i64>(1)? as u32,
                    generation: row.get::<_, i64>(2)? as u32,
                })
            },
        )
        .optional()
        .map_err(|e| RuntimeError::Storage(crate::storage::StorageError::Sqlite {
            context: "read conversation".into(),
            source: e,
        }))?;
    Ok(row)
}

/// Creates the conversation row `conversation.start` needs, or leaves an existing one alone.
///
/// Idempotent on purpose: a `conversation.start` that is retried with the same `commandId` never
/// reaches here (dedupe answers first), but one retried with a *new* command id must not reset a
/// conversation that is already running.
///
/// Answers whether this call made the row: `false` when the conversation already existed. That is
/// how two `conversation.start`s of one id at once are told apart — only the one that made the row
/// runs; the other is refused before anything of it is stored or launched.
pub fn create(ctx: &dyn RuntimeContext, row: &ConversationRow) -> Result<bool, RuntimeError> {
    create_with(ctx, row, None)
}

/// [`create`], with the start record (`conversations::StartMeta`, sealed as
/// `conversations::save_start` seals it) in the same `INSERT` — so a conversation is never on record
/// without the account it was started as (security review M3): a spawn still running, a start that
/// failed later, or a start refused between the gate and the run leave a row its own account owns,
/// not one the app's own account would read as its own. Answers whether this call made the row, as
/// [`create`] does.
pub fn create_started(
    ctx: &dyn RuntimeContext,
    row: &ConversationRow,
    start: &super::conversations::StartMeta,
) -> Result<bool, RuntimeError> {
    let blob = super::conversations::seal_start(ctx, &row.deployment_id, &row.conversation_id, start)?;
    create_with(ctx, row, Some(blob))
}

fn create_with(ctx: &dyn RuntimeContext, row: &ConversationRow, start_blob: Option<Vec<u8>>) -> Result<bool, RuntimeError> {
    let storage = ctx.storage()?;
    let made = storage
        .conn()
        .execute(
            "INSERT OR IGNORE INTO conversations
                 (origin, conversation_id, run_path, revision, generation, start_blob, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6,
                     strftime('%Y-%m-%dT%H:%M:%fZ', 'now'),
                     strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))",
            rusqlite::params![
                row.deployment_id,
                row.conversation_id,
                row.run_path,
                row.revision as i64,
                row.generation as i64,
                start_blob,
            ],
        )
        .map_err(|e| RuntimeError::Storage(crate::storage::StorageError::Sqlite {
            context: "create conversation".into(),
            source: e,
        }))?;
    Ok(made == 1)
}

/// §3.3 — "상태를 바꾸는 명령이 수락될 때마다 +1". Returns the new revision.
pub fn bump_revision(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    conversation_id: &str,
) -> Result<u32, RuntimeError> {
    let storage = ctx.storage()?;
    let revision: i64 = storage
        .conn()
        .query_row(
            "UPDATE conversations
                SET revision = revision + 1,
                    updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
              WHERE origin = ?1 AND conversation_id = ?2
          RETURNING revision",
            rusqlite::params![deployment_id, conversation_id],
            |row| row.get(0),
        )
        .map_err(|e| RuntimeError::Storage(crate::storage::StorageError::Sqlite {
            context: "bump revision".into(),
            source: e,
        }))?;
    Ok(revision as u32)
}

/// Sets the execution generation, which `conversation.resume` and a restart-driven restore do.
///
/// Never lowers it: a generation that went backwards would make a command from the *current*
/// process look stale, and §4.3's cursor rule (`(generation, seq)`) would read past events as
/// future ones.
pub fn set_generation(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    conversation_id: &str,
    generation: u32,
) -> Result<u32, RuntimeError> {
    let storage = ctx.storage()?;
    let generation: i64 = storage
        .conn()
        .query_row(
            "UPDATE conversations
                SET generation = MAX(generation, ?3),
                    updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
              WHERE origin = ?1 AND conversation_id = ?2
          RETURNING generation",
            rusqlite::params![deployment_id, conversation_id, generation as i64],
            |row| row.get(0),
        )
        .map_err(|e| RuntimeError::Storage(crate::storage::StorageError::Sqlite {
            context: "set generation".into(),
            source: e,
        }))?;
    Ok(generation as u32)
}

// ---------------------------------------------------------------------------
// The lane
// ---------------------------------------------------------------------------

/// `(deploymentId, conversationId)` — D8's rule that no id is a key on its own.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LaneKey {
    pub deployment_id: String,
    pub conversation_id: String,
}

impl LaneKey {
    pub fn new(deployment_id: &str, conversation_id: &str) -> LaneKey {
        LaneKey {
            deployment_id: deployment_id.to_string(),
            conversation_id: conversation_id.to_string(),
        }
    }
}

/// What a queued turn ended up as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Turn<T> {
    Ran(T),
    /// An interrupt or a stop arrived while this turn was waiting. Design §8.
    Preempted,
}

struct Waiter {
    command_id: String,
    cancelled: Arc<AtomicBool>,
    /// Wakes the waiter out of its park on [`ConversationLane::turn`].
    ///
    /// The flag alone is not enough: a turn parked on the mutex stays parked until the *running*
    /// turn lets go, so a prompt cancelled by an interrupt would sit there until the thing it was
    /// cancelled ahead of finished — which is the opposite of design §8's priority. `notify_one`
    /// rather than `notify_waiters` because the permit has to survive the gap between this waiter
    /// being registered and its future being polled.
    wake: Arc<tokio::sync::Notify>,
}

/// One conversation's turn queue.
#[derive(Default)]
pub struct ConversationLane {
    /// Held for the length of a turn. A tokio mutex rather than a std one because the body of a
    /// turn awaits the CLI.
    turn: tokio::sync::Mutex<()>,
    /// Everything queued behind the running turn, in arrival order. A std mutex: it is taken for
    /// the length of a `Vec` push and never across an await.
    waiting: Mutex<Vec<Waiter>>,
}

impl ConversationLane {
    pub fn new() -> ConversationLane {
        ConversationLane::default()
    }

    /// Queues `body` behind whatever is running on this conversation.
    ///
    /// The cancellation flag is registered *before* the lock is awaited, which is the whole point:
    /// an interrupt that arrives while this call is parked has something to find. It is checked
    /// again after the lock is acquired, because a turn cancelled while waiting must not run just
    /// because its turn finally came.
    pub async fn run<F, Fut, T>(&self, command_id: &str, body: F) -> Turn<T>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = T>,
    {
        let cancelled = Arc::new(AtomicBool::new(false));
        let wake = Arc::new(tokio::sync::Notify::new());
        self.waiting.lock().expect("lane lock").push(Waiter {
            command_id: command_id.to_string(),
            cancelled: Arc::clone(&cancelled),
            wake: Arc::clone(&wake),
        });

        // `biased` so that a turn which is both cancelled and next in line is cancelled. The other
        // order would run a message after the stop it was meant to lose to.
        let turn = tokio::select! {
            biased;
            _ = wake.notified() => {
                self.forget(&cancelled);
                return Turn::Preempted;
            }
            turn = self.turn.lock() => turn,
        };

        self.forget(&cancelled);
        // Checked again: a `preempt` that lands between the lock being granted and this line has
        // already set the flag, and the turn must still not run.
        if cancelled.load(Ordering::SeqCst) {
            return Turn::Preempted;
        }
        let out = body().await;
        drop(turn);
        Turn::Ran(out)
    }

    fn forget(&self, cancelled: &Arc<AtomicBool>) {
        self.waiting
            .lock()
            .expect("lane lock")
            .retain(|w| !Arc::ptr_eq(&w.cancelled, cancelled));
    }

    /// Jumps the queue: cancels every waiting turn and returns their command ids.
    ///
    /// Takes no lock on [`turn`](ConversationLane::turn), so it returns while a turn is still
    /// running — which is what lets the caller send the interrupt to the process that is running.
    ///
    /// [`turn`]: ConversationLane::turn
    pub fn preempt(&self) -> Vec<String> {
        let mut waiting = self.waiting.lock().expect("lane lock");
        let cancelled: Vec<String> = waiting.iter().map(|w| w.command_id.clone()).collect();
        for waiter in waiting.iter() {
            waiter.cancelled.store(true, Ordering::SeqCst);
            waiter.wake.notify_one();
        }
        waiting.clear();
        cancelled
    }

    /// How many turns are waiting. For tests and the settings screen.
    pub fn queued(&self) -> usize {
        self.waiting.lock().expect("lane lock").len()
    }
}

/// Every conversation's lane, created on first use.
#[derive(Default)]
pub struct ConversationLanes {
    lanes: Mutex<HashMap<LaneKey, Arc<ConversationLane>>>,
}

impl ConversationLanes {
    pub fn new() -> ConversationLanes {
        ConversationLanes::default()
    }

    pub fn lane(&self, key: &LaneKey) -> Arc<ConversationLane> {
        let mut lanes = self.lanes.lock().expect("lanes lock");
        Arc::clone(
            lanes
                .entry(key.clone())
                .or_insert_with(|| Arc::new(ConversationLane::new())),
        )
    }

    /// Forgets a conversation's lane. Called when a conversation ends; a lane held by a running
    /// turn stays alive through its `Arc` until that turn returns.
    pub fn forget(&self, key: &LaneKey) {
        self.lanes.lock().expect("lanes lock").remove(key);
    }

    pub fn len(&self) -> usize {
        self.lanes.lock().expect("lanes lock").len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::test_ctx::InMemoryRuntimeContext;
    use std::sync::atomic::AtomicUsize;
    use std::time::Duration;

    const A: &str = "https://issue.example-a.test";
    const B: &str = "http://localhost:5173";

    fn row(revision: u32, generation: u32) -> ConversationRow {
        ConversationRow {
            deployment_id: A.into(),
            conversation_id: "conv_1".into(),
            run_path: "resident".into(),
            revision,
            generation,
        }
    }

    // ---------- the gate ----------

    #[test]
    fn a_matching_revision_passes_and_a_stale_one_reports_the_current_value() {
        let r = row(7, 1);
        assert_eq!(gate(Some(&r), Some(7), 1, GenerationRule::Exact), Ok(()));
        assert_eq!(
            gate(Some(&r), Some(6), 1, GenerationRule::Exact),
            Err(GateError::RevisionConflict { current: 7 }),
            "§3.3 — the browser needs the current value to re-read the snapshot"
        );
        // §3.3 — `null` runs unconditionally.
        assert_eq!(gate(Some(&r), None, 1, GenerationRule::Exact), Ok(()));
    }

    #[test]
    fn a_command_from_a_past_generation_is_stale_before_its_revision_is_even_looked_at() {
        let r = row(7, 3);
        assert_eq!(
            gate(Some(&r), Some(7), 2, GenerationRule::Exact),
            Err(GateError::StaleGeneration { current: 3 })
        );
        // Both wrong: the generation is reported, because "re-read and retry" is the wrong advice
        // for a command addressed to a process that no longer exists.
        assert_eq!(
            gate(Some(&r), Some(1), 2, GenerationRule::Exact),
            Err(GateError::StaleGeneration { current: 3 })
        );
    }

    #[test]
    fn resume_may_carry_the_generation_it_is_creating() {
        let r = row(5, 1);
        assert_eq!(gate(Some(&r), Some(5), 2, GenerationRule::AtLeast), Ok(()));
        assert_eq!(gate(Some(&r), Some(5), 1, GenerationRule::AtLeast), Ok(()));
        assert_eq!(
            gate(Some(&r), Some(5), 0, GenerationRule::AtLeast),
            Err(GateError::StaleGeneration { current: 1 })
        );
    }

    #[test]
    fn a_conversation_command_for_a_conversation_that_was_never_started_is_refused() {
        assert_eq!(
            gate(None, Some(1), 1, GenerationRule::Exact),
            Err(GateError::NoConversation)
        );
        // `conversation.start` and the control envelope have nothing to compare against.
        assert_eq!(gate(None, None, 0, GenerationRule::Ignore), Ok(()));
    }

    // ---------- the store ----------

    #[test]
    fn a_conversation_is_created_once_and_its_revision_and_generation_move_forward() {
        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment(A);

        assert_eq!(read(&ctx, A, "conv_1").unwrap(), None);
        create(&ctx, &row(0, 1)).unwrap();
        assert_eq!(read(&ctx, A, "conv_1").unwrap(), Some(row(0, 1)));

        assert_eq!(bump_revision(&ctx, A, "conv_1").unwrap(), 1);
        assert_eq!(bump_revision(&ctx, A, "conv_1").unwrap(), 2);
        assert_eq!(read(&ctx, A, "conv_1").unwrap().unwrap().revision, 2);

        // A second start must not reset a running conversation.
        create(&ctx, &row(0, 9)).unwrap();
        let stored = read(&ctx, A, "conv_1").unwrap().unwrap();
        assert_eq!((stored.revision, stored.generation), (2, 1));
    }

    #[test]
    fn a_generation_never_goes_backwards() {
        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment(A);
        create(&ctx, &row(0, 1)).unwrap();

        assert_eq!(set_generation(&ctx, A, "conv_1", 3).unwrap(), 3);
        assert_eq!(
            set_generation(&ctx, A, "conv_1", 2).unwrap(),
            3,
            "§4.3 — a cursor compares (generation, seq); lowering it would re-read the past"
        );
    }

    #[test]
    fn the_same_conversation_id_on_two_servers_is_two_conversations() {
        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment(A);
        ctx.register_deployment(B);

        create(&ctx, &row(0, 1)).unwrap();
        let mut other = row(0, 1);
        other.deployment_id = B.into();
        create(&ctx, &other).unwrap();

        bump_revision(&ctx, A, "conv_1").unwrap();
        assert_eq!(read(&ctx, A, "conv_1").unwrap().unwrap().revision, 1);
        assert_eq!(read(&ctx, B, "conv_1").unwrap().unwrap().revision, 0, "D8");
    }

    // ---------- the lane ----------

    #[tokio::test]
    async fn two_turns_on_one_conversation_do_not_overlap() {
        let lane = Arc::new(ConversationLane::new());
        let live = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));

        let mut handles = Vec::new();
        for i in 0..4 {
            let (lane, live, peak) = (Arc::clone(&lane), Arc::clone(&live), Arc::clone(&peak));
            handles.push(tokio::spawn(async move {
                lane.run(&format!("cmd_{i}"), || async {
                    let now = live.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(now, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(5)).await;
                    live.fetch_sub(1, Ordering::SeqCst);
                })
                .await
            }));
        }
        for h in handles {
            assert_eq!(h.await.unwrap(), Turn::Ran(()));
        }
        assert_eq!(peak.load(Ordering::SeqCst), 1, "turns must be serialised");
    }

    #[tokio::test]
    async fn an_interrupt_jumps_the_queue_and_cancels_the_prompts_waiting_behind_it() {
        let lane = Arc::new(ConversationLane::new());
        let ran = Arc::new(AtomicUsize::new(0));

        // One turn holds the lane...
        let holding = {
            let (lane, ran) = (Arc::clone(&lane), Arc::clone(&ran));
            tokio::spawn(async move {
                lane.run("cmd_running", || async {
                    ran.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(40)).await;
                })
                .await
            })
        };
        // ...while two prompts queue behind it.
        tokio::time::sleep(Duration::from_millis(5)).await;
        let mut queued = Vec::new();
        for i in 0..2 {
            let (lane, ran) = (Arc::clone(&lane), Arc::clone(&ran));
            queued.push(tokio::spawn(async move {
                lane.run(&format!("cmd_queued_{i}"), || async {
                    ran.fetch_add(1, Ordering::SeqCst);
                })
                .await
            }));
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
        assert_eq!(lane.queued(), 2);

        // The interrupt does not wait for the running turn — it returns immediately, with the ids
        // it cancelled.
        let cancelled = lane.preempt();
        assert_eq!(cancelled, vec!["cmd_queued_0", "cmd_queued_1"]);
        assert_eq!(lane.queued(), 0);

        // Answered before the running turn finishes: a cancelled message must not wait for the one
        // it was cancelled ahead of.
        for h in queued {
            assert_eq!(
                tokio::time::timeout(Duration::from_millis(15), h)
                    .await
                    .expect("a preempted turn returns without waiting for the lane")
                    .unwrap(),
                Turn::Preempted,
                "design §8 — a message waiting behind a stop must not run after it"
            );
        }
        assert_eq!(holding.await.unwrap(), Turn::Ran(()));
        assert_eq!(ran.load(Ordering::SeqCst), 1, "only the running turn ran");
    }

    #[tokio::test]
    async fn two_conversations_progress_independently() {
        let lanes = ConversationLanes::new();
        let first = lanes.lane(&LaneKey::new(A, "conv_1"));
        let second = lanes.lane(&LaneKey::new(A, "conv_2"));
        // D8 — same conversation id, other server, other lane.
        let other_server = lanes.lane(&LaneKey::new(B, "conv_1"));
        assert_eq!(lanes.len(), 3);
        assert!(!Arc::ptr_eq(&first, &other_server));
        assert!(Arc::ptr_eq(&first, &lanes.lane(&LaneKey::new(A, "conv_1"))));

        // conv_1 is blocked for a while; conv_2 must not wait for it.
        let blocked = {
            let first = Arc::clone(&first);
            tokio::spawn(async move {
                first
                    .run("cmd_slow", || async {
                        tokio::time::sleep(Duration::from_millis(60)).await;
                    })
                    .await
            })
        };
        tokio::time::sleep(Duration::from_millis(5)).await;

        let quick = tokio::time::timeout(
            Duration::from_millis(30),
            second.run("cmd_quick", || async {}),
        )
        .await
        .expect("conv_2 must not be held up by conv_1");
        assert_eq!(quick, Turn::Ran(()));

        // Stopping conv_1 leaves conv_2's lane untouched.
        assert!(first.preempt().is_empty());
        assert_eq!(blocked.await.unwrap(), Turn::Ran(()));

        lanes.forget(&LaneKey::new(A, "conv_1"));
        assert_eq!(lanes.len(), 2);
    }

    #[tokio::test]
    async fn a_preempt_with_nothing_queued_cancels_nothing() {
        let lane = ConversationLane::new();
        assert!(lane.preempt().is_empty());
        assert_eq!(lane.run("cmd_a", || async { 7 }).await, Turn::Ran(7));
    }
}
