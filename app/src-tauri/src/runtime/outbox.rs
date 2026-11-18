//! The event record, the delivery queue, and the snapshot/cursor pair (RLY-2-6).
//!
//! Design §8, second paragraph, is this whole file: "이벤트는 앱에서 **순번과 함께 저장**하고 서버
//! 수신 확인까지 **전송 대기 기록**을 유지한다. **스냅샷과 커서를 함께 읽어** 초기 로딩과 구독
//! 사이의 유실을 방지한다. 저장소·페이로드·첨부 크기를 제한하고, 출력 저장 공간이 부족하면 **중단 후
//! 알린다**."
//!
//! Three pieces, in that order:
//!
//! 1. [`EventLog`] — writes a conversation event into `storage.events` and hands the same event to
//!    the in-process subscribers, with the sequence number the row was given already inside the
//!    payload.
//! 2. [`Outbox`] — sealed envelopes waiting for a server to confirm receipt, with a per-deployment
//!    size cap. Over the cap, that server stops accepting new turns and a `runtime.error` says so.
//! 3. [`EventLog::snapshot`] — the conversation's state and the last N events *read under one
//!    storage lock*, with the cursor to continue from.
//!
//! ## Why the event is written here rather than through `RuntimeContext::emit`
//!
//! `emit` is the right call for everything the ported runtime emits, and it does record and fan out
//! exactly as this does. What it cannot do is put the assigned `seq` **inside** the payload, because
//! the number is only known once the row exists. §4.1 makes `seq` a field of every inner event and
//! §4.3 makes it the cursor, so a stored payload carrying `seq: 0` for the fortieth event would be
//! a lie a reconnecting browser reads. [`EventLog::record`] therefore takes the number first,
//! stamps it, and inserts — all under the one storage lock, so the number it stamped is the number
//! the row got.
//!
//! ## Why `seq` starts at 0 here and at 1 in `Storage::append_event`
//!
//! §4.3 fixes the protocol's counter at 0. `append_event` (RLY-1-2) numbers from 1 and is used by
//! the ported session/job modules, whose "conversations" are session and job ids rather than
//! protocol `conv_…` conversations. The two never number the same partition; where they would, the
//! primary key `(deployment, conversation, generation, seq)` turns the collision into an error
//! rather than a silent overwrite.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use rusqlite::OptionalExtension;

use super::context::{EventScope, RuntimeContext, RuntimeError};
use super::events::RuntimeEvent;
use super::protocol::{HistoryCursor, InnerEvent};
use crate::storage::{StorageError, EVENTS_TABLE};

/// The default per-deployment ceiling on un-acknowledged outbox bytes.
///
/// 64 MiB is a delivery backlog, not a transcript archive: the events themselves live in
/// `storage.events` and are replayed from there, so what sits here is only what one server has not
/// confirmed yet. A server that is unreachable for long enough to fill this is a server whose work
/// should stop rather than one whose backlog should keep growing (design §8).
pub const DEFAULT_MAX_OUTBOX_BYTES: u64 = 64 * 1024 * 1024;

/// The `outbox` table name, as used for the blob AAD. Must match the schema.
const OUTBOX_TABLE: &str = "outbox";

/// The cursor value meaning "before the first event". §4.3's `?after=` is a `u64` starting at 0, so
/// "nothing yet" needs a value below it.
pub const CURSOR_START: i64 = -1;

/// What [`EventLog::record`] wrote: the numbers it assigned and the event carrying them.
///
/// The event comes back because the caller usually has to send the same one somewhere else — the
/// command core puts it in the response frame — and a copy stamped with different numbers than the
/// row would be a second, wrong statement of the same fact.
#[derive(Debug, Clone, PartialEq)]
pub struct Recorded {
    pub seq: u64,
    pub generation: u32,
    pub event: InnerEvent,
}

/// One recorded event, as a reader gets it back.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredEvent {
    pub seq: u64,
    pub generation: u32,
    /// The event `type` string it was recorded under.
    pub kind: String,
    pub payload: serde_json::Value,
}

/// What a subscriber reads before it starts following the stream (§4.3).
#[derive(Debug, Clone, PartialEq)]
pub struct ConversationSnapshot {
    pub deployment_id: String,
    pub conversation_id: String,
    pub kind: String,
    pub project_id: Option<String>,
    pub issue_id: Option<String>,
    pub revision: u32,
    pub generation: u32,
    /// The tail of the transcript, oldest first.
    pub recent: Vec<StoredEvent>,
    /// The first sequence number **not** in `recent`, when the tail was cut short. §4.3's
    /// `truncatedBeforeSeq`.
    pub truncated_before_seq: Option<u64>,
}

#[derive(Debug)]
pub enum OutboxError {
    Runtime(RuntimeError),
    Storage(StorageError),
    Sqlite(rusqlite::Error),
    /// The un-acknowledged backlog for this deployment is at its ceiling. Design §8.
    StorageFull {
        deployment_id: String,
        pending_bytes: u64,
        max_bytes: u64,
    },
}

impl std::fmt::Display for OutboxError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OutboxError::Runtime(e) => write!(f, "{e}"),
            OutboxError::Storage(e) => write!(f, "{e}"),
            OutboxError::Sqlite(e) => write!(f, "{e}"),
            OutboxError::StorageFull {
                pending_bytes,
                max_bytes,
                ..
            } => write!(f, "출력 저장 공간 부족: {pending_bytes}/{max_bytes} bytes"),
        }
    }
}

impl std::error::Error for OutboxError {}

impl From<RuntimeError> for OutboxError {
    fn from(e: RuntimeError) -> Self {
        OutboxError::Runtime(e)
    }
}

impl From<StorageError> for OutboxError {
    fn from(e: StorageError) -> Self {
        OutboxError::Storage(e)
    }
}

impl From<rusqlite::Error> for OutboxError {
    fn from(e: rusqlite::Error) -> Self {
        OutboxError::Sqlite(e)
    }
}

// ---------------------------------------------------------------------------
// The event record
// ---------------------------------------------------------------------------

/// Writes conversation events and reads them back.
#[derive(Clone)]
pub struct EventLog {
    ctx: Arc<dyn RuntimeContext>,
    /// Where a **shared** conversation's events are queued for its server (RLY-4-3b).
    ///
    /// Here rather than at the call sites because there are a dozen of them and design §7's rule is
    /// about every event, not about the ones somebody remembered: "이때부터 공유 중인 대화는 직접 연결
    /// 중에도 동기화한다". One place that records an event is one place that syncs it.
    ///
    /// `None` — the default — syncs nothing, which is the right behaviour for a build with no relay
    /// and for every test about something else. An unshared conversation is skipped whether this is
    /// set or not: `share::record_event` reads the flag.
    share: Option<Outbox>,
}

impl EventLog {
    pub fn new(ctx: Arc<dyn RuntimeContext>) -> EventLog {
        EventLog { ctx, share: None }
    }

    /// Attaches the outbox a shared conversation's events are queued on (RLY-4-3b).
    ///
    /// The **core's** outbox, so a shared conversation's traffic counts against the same ceiling the
    /// core refuses new turns on (design §8) rather than against a second one nobody reads.
    pub fn with_share(mut self, outbox: Outbox) -> EventLog {
        self.share = Some(outbox);
        self
    }

    /// Records one event and hands it to every subscriber.
    ///
    /// The event arrives unstamped: the caller builds it with whatever `seq`, `generation` and
    /// `emittedAtMs` it likes, and this overwrites all three with what the log actually assigned.
    /// That is the only way §4.1's `seq` field and §4.3's cursor can be the same number.
    pub fn record(
        &self,
        deployment_id: &str,
        conversation_id: &str,
        mut event: InnerEvent,
    ) -> Result<Recorded, OutboxError> {
        let emitted_at_ms = self.ctx.now_ms();
        let kind = event.type_name().to_string();

        let (seq, generation, payload) = {
            // One guard across the read and the insert. `Storage` is not `Sync` and lives behind a
            // mutex, so holding the guard is what makes "the number I stamped is the number the row
            // got" true rather than hopeful.
            let storage = self.ctx.storage()?;
            let conn = storage.conn();

            let generation: i64 = conn
                .query_row(
                    "SELECT generation FROM conversations
                     WHERE deployment_id = ?1 AND conversation_id = ?2",
                    rusqlite::params![deployment_id, conversation_id],
                    |row| row.get(0),
                )
                .optional()?
                .unwrap_or(0);

            // §4.3 — from 0, no gaps. See the module note on the difference from `append_event`.
            let seq: i64 = conn.query_row(
                "SELECT COALESCE(MAX(seq) + 1, 0) FROM events
                 WHERE deployment_id = ?1 AND conversation_id = ?2 AND generation = ?3",
                rusqlite::params![deployment_id, conversation_id, generation],
                |row| row.get(0),
            )?;

            event.stamp(generation as u32, seq as u64, emitted_at_ms);
            let payload = serde_json::to_value(&event).unwrap_or(serde_json::Value::Null);
            let bytes = serde_json::to_vec(&payload).unwrap_or_else(|_| b"null".to_vec());

            let blob = storage.encrypt_blob(
                EVENTS_TABLE,
                &[
                    deployment_id,
                    conversation_id,
                    &generation.to_string(),
                    &seq.to_string(),
                ],
                &bytes,
            )?;

            conn.execute(
                "INSERT INTO events
                     (deployment_id, conversation_id, generation, seq, kind, payload_blob, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))",
                rusqlite::params![deployment_id, conversation_id, generation, seq, kind, blob],
            )?;

            (seq as u64, generation as u32, payload)
        };

        // RLY-4-3b — if this conversation is shared, the event is sealed with its record key and
        // queued for its server. Outside the storage lock, because the sharing check and the seal
        // take the lock themselves; after the row exists, because the `seq` that goes into the record
        // has to be the one the row got.
        //
        // A failure here does not fail the event. The event is recorded — that is the fact the app's
        // own history rests on — and a record that could not be queued is a delivery problem the
        // outbox and the drain already report (`storage_full`, `relay_delivery_failed`). Losing the
        // local event to protect the upload would be the wrong way round.
        if let Some(outbox) = self.share.as_ref() {
            if let Err(e) = super::share::record_event(
                self.ctx.as_ref(),
                outbox,
                deployment_id,
                conversation_id,
                generation,
                seq,
                &event,
            ) {
                eprintln!("[relay] 공유 중인 대화의 이벤트를 전송 대기열에 넣지 못했습니다: {e}");
            }
        }

        // Outside the storage lock: a subscriber's channel must never be able to block a database
        // guard. Same shape `RuntimeContext::emit` publishes, so a subscriber cannot tell which
        // path recorded the event.
        self.ctx.events().publish(RuntimeEvent {
            scope: EventScope::Conversation {
                deployment_id: deployment_id.to_string(),
                conversation_id: conversation_id.to_string(),
            },
            name: kind,
            payload,
            seq: Some(seq as i64),
        });
        Ok(Recorded {
            seq,
            generation,
            event,
        })
    }

    /// Events of the conversation's current generation after `after_seq`, oldest first.
    ///
    /// `after_seq` is [`CURSOR_START`] for "from the beginning". Scoped to one generation because
    /// §4.3 says a cursor is the pair `(generation, seq)` — comparing `seq` alone reads the previous
    /// process's transcript as if it were the current one's.
    pub fn events_after(
        &self,
        deployment_id: &str,
        conversation_id: &str,
        generation: u32,
        after_seq: i64,
    ) -> Result<Vec<StoredEvent>, OutboxError> {
        let storage = self.ctx.storage()?;
        let mut stmt = storage.conn().prepare(
            "SELECT seq, kind, payload_blob FROM events
             WHERE deployment_id = ?1 AND conversation_id = ?2 AND generation = ?3 AND seq > ?4
             ORDER BY seq",
        )?;
        let rows = stmt
            .query_map(
                rusqlite::params![deployment_id, conversation_id, generation as i64, after_seq],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?, row.get::<_, Vec<u8>>(2)?)),
            )?
            .collect::<Result<Vec<_>, _>>()?;

        let mut out = Vec::with_capacity(rows.len());
        for (seq, kind, blob) in rows {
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
            out.push(StoredEvent {
                seq: seq as u64,
                generation,
                kind,
                payload: serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null),
            });
        }
        Ok(out)
    }

    /// The newest `last_n` events of a conversation **across every generation** that come before
    /// `before` (or the newest overall when `None`), oldest first — plus the cursor of the first
    /// returned event when there are older ones still.
    ///
    /// A generation bump (a resume, or the restart cleanup marking a turn it cannot verify) starts
    /// the conversation's cursor over, but the exchange before it is still the conversation. The
    /// transcript read only the current generation, so after a bump a reload showed an empty
    /// dialog while every earlier event sat in the table. This is what the transcript reads now;
    /// [`snapshot`](Self::snapshot)'s `recent` and cursor stay on the current generation.
    ///
    /// IST-26 — the dialog pages backwards with the returned cursor, so a long conversation can be
    /// read to its first message. One more row than asked is read to tell "the page ended" from
    /// "the transcript ended" without a second query.
    pub fn history_page(
        &self,
        deployment_id: &str,
        conversation_id: &str,
        before: Option<HistoryCursor>,
        last_n: usize,
    ) -> Result<(Vec<StoredEvent>, Option<HistoryCursor>), OutboxError> {
        let storage = self.ctx.storage()?;
        let mut stmt = storage.conn().prepare(
            "SELECT generation, seq, kind, payload_blob FROM events
             WHERE deployment_id = ?1 AND conversation_id = ?2
               AND (?3 IS NULL OR generation < ?3 OR (generation = ?3 AND seq < ?4))
             ORDER BY generation DESC, seq DESC LIMIT ?5",
        )?;
        let mut rows = stmt
            .query_map(
                rusqlite::params![
                    deployment_id,
                    conversation_id,
                    before.map(|c| c.generation as i64),
                    before.map(|c| c.seq as i64),
                    last_n as i64 + 1,
                ],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, Vec<u8>>(3)?,
                    ))
                },
            )?
            .collect::<Result<Vec<_>, _>>()?;
        let more = rows.len() > last_n;
        rows.truncate(last_n);
        rows.reverse();

        let mut out = Vec::with_capacity(rows.len());
        for (generation, seq, kind, blob) in rows {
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
            out.push(StoredEvent {
                seq: seq as u64,
                generation: generation as u32,
                kind,
                payload: serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null),
            });
        }
        let next = if more {
            out.first().map(|e| HistoryCursor {
                generation: e.generation,
                seq: e.seq,
            })
        } else {
            None
        };
        Ok((out, next))
    }

    /// The state and the tail of a conversation, plus the cursor to subscribe from.
    ///
    /// Design §8: "스냅샷과 커서를 함께 읽어 초기 로딩과 구독 사이의 유실을 방지한다." Both halves are
    /// read under **one** storage guard, which is what makes the promise true: an event recorded
    /// while this runs waits for the guard, so it is either in `recent` or after the cursor, and
    /// never both or neither.
    pub fn snapshot(
        &self,
        deployment_id: &str,
        conversation_id: &str,
        last_n: usize,
    ) -> Result<(ConversationSnapshot, i64), OutboxError> {
        let storage = self.ctx.storage()?;
        let conn = storage.conn();

        let conversation: Option<(String, Option<String>, Option<String>, i64, i64)> = conn
            .query_row(
                "SELECT kind, project_id, issue_id, revision, generation FROM conversations
                 WHERE deployment_id = ?1 AND conversation_id = ?2",
                rusqlite::params![deployment_id, conversation_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
            )
            .optional()?;
        let (kind, project_id, issue_id, revision, generation) =
            conversation.unwrap_or_else(|| ("unknown".to_string(), None, None, 0, 0));

        // Newest `last_n` first, then reversed: `ORDER BY seq DESC LIMIT n` is the only way to take
        // a tail without reading the whole transcript.
        let mut stmt = conn.prepare(
            "SELECT seq, kind, payload_blob FROM events
             WHERE deployment_id = ?1 AND conversation_id = ?2 AND generation = ?3
             ORDER BY seq DESC LIMIT ?4",
        )?;
        let mut rows = stmt
            .query_map(
                rusqlite::params![deployment_id, conversation_id, generation, last_n as i64],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?, row.get::<_, Vec<u8>>(2)?)),
            )?
            .collect::<Result<Vec<_>, _>>()?;
        rows.reverse();

        let mut recent = Vec::with_capacity(rows.len());
        for (seq, event_kind, blob) in rows {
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
            recent.push(StoredEvent {
                seq: seq as u64,
                generation: generation as u32,
                kind: event_kind,
                payload: serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null),
            });
        }

        // §4.3 — the cut is marked rather than left to be inferred from a `seq` that does not start
        // at 0.
        let truncated_before_seq = recent.first().map(|e| e.seq).filter(|first| *first > 0);
        let cursor = recent.last().map(|e| e.seq as i64).unwrap_or(CURSOR_START);

        Ok((
            ConversationSnapshot {
                deployment_id: deployment_id.to_string(),
                conversation_id: conversation_id.to_string(),
                kind,
                project_id,
                issue_id,
                revision: revision as u32,
                generation: generation as u32,
                recent,
                truncated_before_seq,
            },
            cursor,
        ))
    }
}

// ---------------------------------------------------------------------------
// The delivery queue
// ---------------------------------------------------------------------------

/// One envelope waiting for its server.
#[derive(Debug, Clone, PartialEq)]
pub struct PendingEnvelope {
    pub seq: i64,
    /// The sealed envelope bytes, exactly as they were handed to [`Outbox::enqueue`].
    pub bytes: Vec<u8>,
}

/// Sealed envelopes waiting for a server to acknowledge them, per deployment.
///
/// D8: each server has its own queue, its own sequence counter and its own ceiling. One server
/// being unreachable must not stop another's work, which is why the "full" mark below is a set of
/// deployment ids rather than a single flag.
#[derive(Clone)]
pub struct Outbox {
    ctx: Arc<dyn RuntimeContext>,
    max_bytes: u64,
    /// Deployments whose backlog hit the ceiling. Kept in memory as well as derivable from the
    /// table so that the "stop accepting turns" answer costs no query on the hot path.
    full: Arc<Mutex<HashSet<String>>>,
}

impl Outbox {
    pub fn new(ctx: Arc<dyn RuntimeContext>) -> Outbox {
        Outbox::with_cap(ctx, DEFAULT_MAX_OUTBOX_BYTES)
    }

    pub fn with_cap(ctx: Arc<dyn RuntimeContext>, max_bytes: u64) -> Outbox {
        Outbox {
            ctx,
            max_bytes,
            full: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    pub fn max_bytes(&self) -> u64 {
        self.max_bytes
    }

    /// Queues one sealed envelope. Returns the per-deployment sequence number it was given.
    ///
    /// Over the ceiling this refuses, marks the deployment, and emits `runtime.error { code:
    /// "storage_full" }` — design §8's "출력 저장 공간이 부족하면 중단 후 알린다". The event goes out
    /// on the [`Deployment`](EventScope::Deployment) scope, which is *not* recorded: writing more
    /// rows to report that there is no room for rows is the one thing this must not do.
    pub fn enqueue(&self, deployment_id: &str, sealed: &[u8]) -> Result<i64, OutboxError> {
        let seq = {
            let storage = self.ctx.storage()?;
            let conn = storage.conn();

            let pending_bytes: i64 = conn.query_row(
                "SELECT COALESCE(SUM(LENGTH(envelope_blob)), 0) FROM outbox
                 WHERE deployment_id = ?1 AND acked_at IS NULL",
                rusqlite::params![deployment_id],
                |row| row.get(0),
            )?;
            let projected = pending_bytes as u64 + sealed.len() as u64;
            if projected > self.max_bytes {
                drop(storage);
                let first_time = self
                    .full
                    .lock()
                    .expect("outbox lock")
                    .insert(deployment_id.to_string());
                if first_time {
                    self.ctx.emit(
                        EventScope::Deployment(deployment_id.to_string()),
                        "runtime.error",
                        serde_json::json!({
                            "type": "runtime.error",
                            "code": super::protocol::reject::STORAGE_FULL,
                            "message": "출력 저장 공간이 부족해 새 작업을 받지 않습니다.",
                            "fatal": true,
                        }),
                    );
                }
                return Err(OutboxError::StorageFull {
                    deployment_id: deployment_id.to_string(),
                    pending_bytes: pending_bytes as u64,
                    max_bytes: self.max_bytes,
                });
            }

            // MAX over every row, acked or not: acknowledged rows below the high-water mark are
            // trimmed by `ack`, which keeps the mark itself. See `ack`.
            let seq: i64 = conn.query_row(
                "SELECT COALESCE(MAX(seq) + 1, 0) FROM outbox WHERE deployment_id = ?1",
                rusqlite::params![deployment_id],
                |row| row.get(0),
            )?;

            let blob = storage.encrypt_blob(
                OUTBOX_TABLE,
                &[deployment_id, &seq.to_string()],
                sealed,
            )?;
            conn.execute(
                "INSERT INTO outbox (deployment_id, seq, envelope_blob) VALUES (?1, ?2, ?3)",
                rusqlite::params![deployment_id, seq, blob],
            )?;
            seq
        };
        Ok(seq)
    }

    /// Un-acknowledged envelopes after `after_seq`, oldest first. [`CURSOR_START`] for all of them.
    pub fn pending(
        &self,
        deployment_id: &str,
        after_seq: i64,
    ) -> Result<Vec<PendingEnvelope>, OutboxError> {
        let storage = self.ctx.storage()?;
        let mut stmt = storage.conn().prepare(
            "SELECT seq, envelope_blob FROM outbox
             WHERE deployment_id = ?1 AND acked_at IS NULL AND seq > ?2
             ORDER BY seq",
        )?;
        let rows = stmt
            .query_map(rusqlite::params![deployment_id, after_seq], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut out = Vec::with_capacity(rows.len());
        for (seq, blob) in rows {
            let bytes =
                storage.decrypt_blob(OUTBOX_TABLE, &[deployment_id, &seq.to_string()], &blob)?;
            out.push(PendingEnvelope { seq, bytes });
        }
        // RLY-5-6 — 전송 적체, from the read the drain already does. Counting it in `enqueue`
        // instead would miss every row that a server stopped accepting: the backlog grows because
        // nothing is *leaving*, and this is the place that finds out.
        crate::metrics::of(deployment_id).set_outbox_pending(
            out.len() as u64,
            out.iter().map(|row| row.bytes.len() as u64).sum(),
        );
        Ok(out)
    }

    /// The server confirmed everything up to and including `up_to_seq`.
    ///
    /// Marks them acknowledged and then deletes the ones strictly below `up_to_seq`. The row *at*
    /// the mark stays: it is what `MAX(seq)` reads to keep the counter monotonic, and a counter that
    /// restarted after a full acknowledgement would make a server's stored cursor point past events
    /// it has not seen.
    ///
    /// Returns how many rows are left pending for this deployment.
    pub fn ack(&self, deployment_id: &str, up_to_seq: i64) -> Result<usize, OutboxError> {
        let left = {
            let storage = self.ctx.storage()?;
            let conn = storage.conn();
            conn.execute(
                "UPDATE outbox SET acked_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
                 WHERE deployment_id = ?1 AND seq <= ?2 AND acked_at IS NULL",
                rusqlite::params![deployment_id, up_to_seq],
            )?;
            conn.execute(
                "DELETE FROM outbox
                 WHERE deployment_id = ?1 AND acked_at IS NOT NULL AND seq < ?2",
                rusqlite::params![deployment_id, up_to_seq],
            )?;
            conn.query_row(
                "SELECT COUNT(*) FROM outbox WHERE deployment_id = ?1 AND acked_at IS NULL",
                rusqlite::params![deployment_id],
                |row| row.get::<_, i64>(0),
            )? as usize
        };

        // Room again. Clearing the mark here rather than on the next enqueue is what lets the tray
        // and the core see the deployment recover without a command having to fail first.
        if self.pending_bytes(deployment_id)? <= self.max_bytes {
            self.full.lock().expect("outbox lock").remove(deployment_id);
        }
        Ok(left)
    }

    /// Takes named records out of the queue without sending them (RLY-5-69).
    ///
    /// Only `share::disable` calls this, and only for the conversation being un-shared. Marking
    /// rather than deleting outright follows [`ack`]'s rule for the same reason: `enqueue` counts
    /// from `MAX(seq)`, so removing the highest row would let the counter walk backwards over
    /// numbers a server has already stored. Marked rows are invisible to `pending`, which is what
    /// the drain reads — they will never be uploaded.
    ///
    /// Answers how many were taken out.
    pub fn discard(&self, deployment_id: &str, seqs: &[i64]) -> Result<usize, OutboxError> {
        if seqs.is_empty() {
            return Ok(0);
        }
        let dropped = {
            let storage = self.ctx.storage()?;
            let conn = storage.conn();
            let mut dropped = 0usize;
            for seq in seqs {
                dropped += conn.execute(
                    "UPDATE outbox SET acked_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
                     WHERE deployment_id = ?1 AND seq = ?2 AND acked_at IS NULL",
                    rusqlite::params![deployment_id, seq],
                )?;
            }
            conn.execute(
                "DELETE FROM outbox
                  WHERE deployment_id = ?1 AND acked_at IS NOT NULL
                    AND seq < (SELECT MAX(seq) FROM outbox WHERE deployment_id = ?1)",
                rusqlite::params![deployment_id],
            )?;
            dropped
        };
        // The backlog just shrank, so a deployment held over the ceiling by these rows can accept
        // turns again — the same recovery `ack` performs.
        if self.pending_bytes(deployment_id)? <= self.max_bytes {
            self.full.lock().expect("outbox lock").remove(deployment_id);
        }
        Ok(dropped)
    }

    /// Bytes waiting for this deployment's server.
    pub fn pending_bytes(&self, deployment_id: &str) -> Result<u64, OutboxError> {
        let storage = self.ctx.storage()?;
        let bytes: i64 = storage.conn().query_row(
            "SELECT COALESCE(SUM(LENGTH(envelope_blob)), 0) FROM outbox
             WHERE deployment_id = ?1 AND acked_at IS NULL",
            rusqlite::params![deployment_id],
            |row| row.get(0),
        )?;
        Ok(bytes as u64)
    }

    /// Whether this deployment may still start new turns. Design §8 — over the ceiling the answer
    /// is no, and only for that server (D8).
    pub fn admits_new_turns(&self, deployment_id: &str) -> bool {
        !self
            .full
            .lock()
            .expect("outbox lock")
            .contains(deployment_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::events::EventFilter;
    use crate::runtime::protocol::{CommandAccepted, ConversationDelta};
    use crate::runtime::test_ctx::InMemoryRuntimeContext;
    use crate::runtime::turns;

    const A: &str = "https://issue.example-a.test";
    const B: &str = "http://localhost:5173";

    fn fixture(servers: &[&str]) -> Arc<InMemoryRuntimeContext> {
        let ctx = Arc::new(InMemoryRuntimeContext::new());
        for server in servers {
            ctx.register_deployment(server);
        }
        ctx
    }

    fn delta(text: &str) -> InnerEvent {
        InnerEvent::ConversationDelta(ConversationDelta {
            conversation_id: "conv_1".into(),
            generation: 0,
            seq: 0,
            emitted_at_ms: 0,
            turn_id: "turn_1".into(),
            channel: "assistant".into(),
            text_delta: text.into(),
        })
    }

    fn conversation(ctx: &InMemoryRuntimeContext, deployment: &str, generation: u32) {
        turns::create(
            ctx,
            &turns::ConversationRow {
                deployment_id: deployment.into(),
                conversation_id: "conv_1".into(),
                kind: "issue".into(),
                project_id: None,
                issue_id: None,
                revision: 0,
                generation,
            },
        )
        .expect("create conversation");
    }

    // ---------- the event record ----------

    #[test]
    fn recorded_events_carry_a_gapless_sequence_from_zero_inside_the_payload() {
        let ctx = fixture(&[A]);
        conversation(&ctx, A, 1);
        let log = EventLog::new(ctx.clone() as Arc<dyn RuntimeContext>);

        for i in 0..5 {
            assert_eq!(log.record(A, "conv_1", delta(&format!("d{i}"))).unwrap().seq, i);
        }

        let events = log.events_after(A, "conv_1", 1, CURSOR_START).unwrap();
        let seqs: Vec<u64> = events.iter().map(|e| e.seq).collect();
        assert_eq!(seqs, vec![0, 1, 2, 3, 4], "§4.3 — from 0, no gaps");
        // The number in the row and the number in the payload are the same number.
        for event in &events {
            assert_eq!(event.payload["seq"].as_u64(), Some(event.seq));
            assert_eq!(event.payload["generation"].as_u64(), Some(1));
        }
    }

    #[test]
    fn a_recorded_event_also_reaches_a_live_subscriber() {
        let ctx = fixture(&[A]);
        conversation(&ctx, A, 1);
        let mut sub = ctx.events().subscribe(EventFilter::Deployment(A.into()));
        let log = EventLog::new(ctx.clone() as Arc<dyn RuntimeContext>);

        log.record(A, "conv_1", delta("hello")).unwrap();

        let event = sub.try_recv().expect("subscriber hears it");
        assert_eq!(event.name, "conversation.delta");
        assert_eq!(event.seq, Some(0));
        assert_eq!(event.payload["textDelta"], "hello");
    }

    #[test]
    fn a_generation_change_restarts_the_counter_and_the_old_events_stay_put() {
        let ctx = fixture(&[A]);
        conversation(&ctx, A, 1);
        let log = EventLog::new(ctx.clone() as Arc<dyn RuntimeContext>);
        log.record(A, "conv_1", delta("gen1-a")).unwrap();
        log.record(A, "conv_1", delta("gen1-b")).unwrap();

        turns::set_generation(ctx.as_ref(), A, "conv_1", 2).unwrap();
        assert_eq!(log.record(A, "conv_1", delta("gen2-a")).unwrap().seq, 0, "§4.3");

        assert_eq!(log.events_after(A, "conv_1", 1, CURSOR_START).unwrap().len(), 2);
        assert_eq!(log.events_after(A, "conv_1", 2, CURSOR_START).unwrap().len(), 1);
    }

    /// IST-26 — paging backwards with the returned cursor reads every event exactly once, across a
    /// generation change, and stops with `None` at the start.
    #[test]
    fn history_pages_backwards_across_generations_to_the_start() {
        let ctx = fixture(&[A]);
        conversation(&ctx, A, 1);
        let log = EventLog::new(ctx.clone() as Arc<dyn RuntimeContext>);
        for i in 0..5 {
            log.record(A, "conv_1", delta(&format!("g1-{i}"))).unwrap();
        }
        turns::set_generation(ctx.as_ref(), A, "conv_1", 2).unwrap();
        for i in 0..4 {
            log.record(A, "conv_1", delta(&format!("g2-{i}"))).unwrap();
        }

        let text = |events: &[StoredEvent]| {
            events
                .iter()
                .map(|e| e.payload["textDelta"].as_str().unwrap().to_string())
                .collect::<Vec<_>>()
        };
        let (tail, before) = log.history_page(A, "conv_1", None, 3).unwrap();
        assert_eq!(text(&tail), ["g2-1", "g2-2", "g2-3"]);
        assert_eq!(before, Some(HistoryCursor { generation: 2, seq: 1 }));

        let (page, before) = log.history_page(A, "conv_1", before, 3).unwrap();
        assert_eq!(text(&page), ["g1-3", "g1-4", "g2-0"], "the page crosses the generation");
        assert_eq!(before, Some(HistoryCursor { generation: 1, seq: 3 }));

        let (page, before) = log.history_page(A, "conv_1", before, 3).unwrap();
        assert_eq!(text(&page), ["g1-0", "g1-1", "g1-2"]);
        assert_eq!(before, None, "an exact fit still knows it reached the start");
    }

    /// The property design §8 asks for: read the snapshot and the cursor together, then subscribe
    /// from the cursor, and lose nothing and see nothing twice.
    #[test]
    fn a_snapshot_and_its_cursor_leave_no_gap_and_no_duplicate() {
        let ctx = fixture(&[A]);
        conversation(&ctx, A, 1);
        let log = EventLog::new(ctx.clone() as Arc<dyn RuntimeContext>);
        for i in 0..10 {
            log.record(A, "conv_1", delta(&format!("before-{i}"))).unwrap();
        }

        let (snapshot, cursor) = log.snapshot(A, "conv_1", 4).unwrap();
        assert_eq!(snapshot.recent.len(), 4);
        assert_eq!(
            snapshot.recent.iter().map(|e| e.seq).collect::<Vec<_>>(),
            vec![6, 7, 8, 9]
        );
        assert_eq!(cursor, 9);
        assert_eq!(snapshot.truncated_before_seq, Some(6), "§4.3 marks the cut");
        assert_eq!(snapshot.generation, 1);

        // The subscription starts here.
        for i in 0..3 {
            log.record(A, "conv_1", delta(&format!("after-{i}"))).unwrap();
        }
        let after = log.events_after(A, "conv_1", snapshot.generation, cursor).unwrap();

        let seen: Vec<u64> = snapshot
            .recent
            .iter()
            .chain(after.iter())
            .map(|e| e.seq)
            .collect();
        assert_eq!(seen, vec![6, 7, 8, 9, 10, 11, 12]);
        let unique: std::collections::BTreeSet<u64> = seen.iter().copied().collect();
        assert_eq!(unique.len(), seen.len(), "no event is delivered twice");
    }

    #[test]
    fn a_snapshot_of_a_conversation_with_no_events_starts_the_cursor_before_zero() {
        let ctx = fixture(&[A]);
        conversation(&ctx, A, 1);
        let log = EventLog::new(ctx.clone() as Arc<dyn RuntimeContext>);

        let (snapshot, cursor) = log.snapshot(A, "conv_1", 50).unwrap();
        assert_eq!(cursor, CURSOR_START);
        assert!(snapshot.recent.is_empty());
        assert_eq!(snapshot.truncated_before_seq, None);

        log.record(A, "conv_1", delta("first")).unwrap();
        let after = log.events_after(A, "conv_1", 1, cursor).unwrap();
        assert_eq!(after.len(), 1, "the very first event is after the start cursor");
        assert_eq!(after[0].seq, 0);
    }

    #[test]
    fn one_servers_events_are_not_in_another_servers_snapshot() {
        let ctx = fixture(&[A, B]);
        conversation(&ctx, A, 1);
        conversation(&ctx, B, 1);
        let log = EventLog::new(ctx.clone() as Arc<dyn RuntimeContext>);

        log.record(A, "conv_1", delta("for-a")).unwrap();
        log.record(B, "conv_1", delta("for-b")).unwrap();

        // D8 — same conversation id on two servers.
        let (a, _) = log.snapshot(A, "conv_1", 50).unwrap();
        let (b, _) = log.snapshot(B, "conv_1", 50).unwrap();
        assert_eq!(a.recent.len(), 1);
        assert_eq!(a.recent[0].payload["textDelta"], "for-a");
        assert_eq!(b.recent[0].payload["textDelta"], "for-b");
    }

    #[test]
    fn a_stamped_event_keeps_its_own_fields() {
        let ctx = fixture(&[A]);
        conversation(&ctx, A, 2);
        let log = EventLog::new(ctx.clone() as Arc<dyn RuntimeContext>);

        log.record(
            A,
            "conv_1",
            InnerEvent::CommandAccepted(CommandAccepted {
                conversation_id: "conv_1".into(),
                generation: 99,
                seq: 999,
                emitted_at_ms: 1,
                command_id: "cmd_1".into(),
                client_request_id: "req_1".into(),
                revision: 3,
                duplicate: false,
            }),
        )
        .unwrap();

        let events = log.events_after(A, "conv_1", 2, CURSOR_START).unwrap();
        assert_eq!(events[0].payload["seq"], 0, "the log's number wins");
        assert_eq!(events[0].payload["generation"], 2, "the store's generation wins");
        assert_eq!(events[0].payload["commandId"], "cmd_1");
        assert_eq!(events[0].payload["revision"], 3);
    }

    // ---------- the outbox ----------

    #[test]
    fn envelopes_come_back_in_order_and_an_ack_trims_them() {
        let ctx = fixture(&[A]);
        let outbox = Outbox::new(ctx.clone() as Arc<dyn RuntimeContext>);

        for i in 0u8..5 {
            assert_eq!(outbox.enqueue(A, &[i; 32]).unwrap(), i as i64);
        }
        let pending = outbox.pending(A, CURSOR_START).unwrap();
        assert_eq!(pending.len(), 5);
        assert_eq!(pending[0].bytes, vec![0u8; 32], "the sealed bytes round-trip");
        assert_eq!(outbox.pending_bytes(A).unwrap(), 5 * (32 + 12 + 16));

        assert_eq!(outbox.ack(A, 2).unwrap(), 2, "3 and 4 are still waiting");
        let left = outbox.pending(A, CURSOR_START).unwrap();
        assert_eq!(left.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![3, 4]);

        // The counter does not restart: the acknowledged high-water mark is kept.
        assert_eq!(outbox.enqueue(A, &[9u8; 8]).unwrap(), 5);
        outbox.ack(A, 5).unwrap();
        assert_eq!(outbox.enqueue(A, &[9u8; 8]).unwrap(), 6);
    }

    #[test]
    fn each_server_has_its_own_queue_and_its_own_counter() {
        let ctx = fixture(&[A, B]);
        let outbox = Outbox::new(ctx.clone() as Arc<dyn RuntimeContext>);

        assert_eq!(outbox.enqueue(A, b"a0").unwrap(), 0);
        assert_eq!(outbox.enqueue(B, b"b0").unwrap(), 0, "D8 — separate counters");
        assert_eq!(outbox.enqueue(A, b"a1").unwrap(), 1);

        assert_eq!(outbox.pending(A, CURSOR_START).unwrap().len(), 2);
        assert_eq!(outbox.pending(B, CURSOR_START).unwrap().len(), 1);
        outbox.ack(A, 1).unwrap();
        assert_eq!(outbox.pending(B, CURSOR_START).unwrap().len(), 1, "B untouched");
    }

    #[test]
    fn a_full_outbox_stops_that_servers_turns_and_says_so_once() {
        let ctx = fixture(&[A, B]);
        // A ceiling small enough to hit in two writes. The sealed form adds a 12-byte nonce and a
        // 16-byte tag, which is why the payloads are sized against that rather than the raw length.
        let outbox = Outbox::with_cap(ctx.clone() as Arc<dyn RuntimeContext>, 200);

        outbox.enqueue(A, &[1u8; 128]).unwrap();
        assert!(outbox.admits_new_turns(A));

        let err = outbox.enqueue(A, &[2u8; 128]).expect_err("over the ceiling");
        assert!(matches!(err, OutboxError::StorageFull { .. }));
        assert!(!outbox.admits_new_turns(A), "design §8 — 중단 후 알린다");
        // D8 — one server's full disk is not another's.
        assert!(outbox.admits_new_turns(B));
        outbox.enqueue(B, &[3u8; 128]).expect("B is unaffected");

        let errors: Vec<_> = ctx
            .drain_emitted()
            .into_iter()
            .filter(|e| e.name == "runtime.error")
            .collect();
        assert_eq!(errors.len(), 1, "the alarm is raised once, not per attempt");
        assert_eq!(errors[0].payload["code"], "storage_full");
        assert_eq!(errors[0].scope, EventScope::Deployment(A.to_string()));
        assert_eq!(errors[0].seq, None, "not recorded — there is no room to record");

        // A repeat attempt does not repeat the alarm.
        assert!(outbox.enqueue(A, &[4u8; 128]).is_err());
        assert_eq!(
            ctx.drain_emitted()
                .into_iter()
                .filter(|e| e.name == "runtime.error")
                .count(),
            0
        );

        // Acknowledging makes room, and the server takes work again.
        outbox.ack(A, 0).unwrap();
        assert!(outbox.admits_new_turns(A));
        outbox.enqueue(A, &[5u8; 128]).expect("room again");
    }

    #[test]
    fn a_pending_cursor_skips_what_the_server_already_has() {
        let ctx = fixture(&[A]);
        let outbox = Outbox::new(ctx.clone() as Arc<dyn RuntimeContext>);
        for i in 0u8..4 {
            outbox.enqueue(A, &[i; 16]).unwrap();
        }
        let from_one = outbox.pending(A, 1).unwrap();
        assert_eq!(from_one.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![2, 3]);
    }
}
