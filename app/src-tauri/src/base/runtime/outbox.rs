//! The event record and the snapshot/cursor pair (RLY-2-6).
//!
//! Design §8, second paragraph, is this whole file: "이벤트는 앱에서 **순번과 함께 저장**하고 서버
//! 수신 확인까지 **전송 대기 기록**을 유지한다. **스냅샷과 커서를 함께 읽어** 초기 로딩과 구독
//! 사이의 유실을 방지한다. 저장소·페이로드·첨부 크기를 제한하고, 출력 저장 공간이 부족하면 **중단 후
//! 알린다**."
//!
//! Two pieces:
//!
//! 1. [`EventLog`] — writes a conversation event into `storage.events` and hands the same event to
//!    the in-process subscribers, with the sequence number the row was given already inside the
//!    payload.
//! 2. [`EventLog::snapshot`] — the conversation's state and the last N events *read under one
//!    storage lock*, with the cursor to continue from.
//!
//! The delivery queue that used to sit beside them (`Outbox`, sealed envelopes waiting for a relay
//! server's receipt) was never written in production and went with the schema restart (plan P3
//! §2.2): on the loopback the event table *is* the record a reconnecting page replays.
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

use std::sync::Arc;

use rusqlite::OptionalExtension;

use super::context::{EventScope, RuntimeContext, RuntimeError};
use super::events::RuntimeEvent;
use super::protocol::{HistoryCursor, InnerEvent};
use crate::storage::{StorageError, EVENTS_TABLE};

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
    /// `resident` or `oneshot` (plan P3 §1.7); `unknown` when there is no row.
    pub run_path: String,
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
}

impl std::fmt::Display for OutboxError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OutboxError::Runtime(e) => write!(f, "{e}"),
            OutboxError::Storage(e) => write!(f, "{e}"),
            OutboxError::Sqlite(e) => write!(f, "{e}"),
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
}

impl EventLog {
    pub fn new(ctx: Arc<dyn RuntimeContext>) -> EventLog {
        EventLog { ctx }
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
                     WHERE origin = ?1 AND conversation_id = ?2",
                    rusqlite::params![deployment_id, conversation_id],
                    |row| row.get(0),
                )
                .optional()?
                .unwrap_or(0);

            // §4.3 — from 0, no gaps. See the module documentation on the difference from `append_event`.
            let seq: i64 = conn.query_row(
                "SELECT COALESCE(MAX(seq) + 1, 0) FROM events
                 WHERE origin = ?1 AND conversation_id = ?2 AND generation = ?3",
                rusqlite::params![deployment_id, conversation_id, generation],
                |row| row.get(0),
            )?;

            event.stamp(generation as u32, seq as u64, emitted_at_ms);
            let payload = serde_json::to_value(&event).unwrap_or(serde_json::Value::Null);
            let bytes = serde_json::to_vec(&payload).unwrap_or_else(|_| b"null".to_vec());

            let blob = storage.encrypt_blob(
                EVENTS_TABLE, "payload_blob",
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
                     (origin, conversation_id, generation, seq, kind, payload_blob, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))",
                rusqlite::params![deployment_id, conversation_id, generation, seq, kind, blob],
            )?;

            (seq as u64, generation as u32, payload)
        };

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
             WHERE origin = ?1 AND conversation_id = ?2 AND generation = ?3 AND seq > ?4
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
                EVENTS_TABLE, "payload_blob",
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

    /// The results and turn ends recorded after `after` — every later generation included — oldest
    /// first, handed to `visit` one at a time until it answers `false`. Chosen by the `kind` column,
    /// so only these rows are decrypted. For a history page whose calls and turns end on a newer
    /// page ([`crate::runtime::conversations::history`]).
    pub fn completions_after(
        &self,
        deployment_id: &str,
        conversation_id: &str,
        after: HistoryCursor,
        mut visit: impl FnMut(StoredEvent) -> bool,
    ) -> Result<(), OutboxError> {
        let storage = self.ctx.storage()?;
        let mut stmt = storage.conn().prepare(
            "SELECT generation, seq, kind, payload_blob FROM events
             WHERE origin = ?1 AND conversation_id = ?2
               AND (generation > ?3 OR (generation = ?3 AND seq > ?4))
               AND kind IN ('conversation.tool-result', 'turn.ended')
             ORDER BY generation ASC, seq ASC",
        )?;
        let rows = stmt.query_map(
            rusqlite::params![deployment_id, conversation_id, after.generation as i64, after.seq as i64],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?, row.get::<_, String>(2)?, row.get::<_, Vec<u8>>(3)?)),
        )?;
        for row in rows {
            let (generation, seq, kind, blob) = row?;
            let bytes = storage.decrypt_blob(
                EVENTS_TABLE, "payload_blob",
                &[deployment_id, conversation_id, &generation.to_string(), &seq.to_string()],
                &blob,
            )?;
            let event = StoredEvent {
                seq: seq as u64,
                generation: generation as u32,
                kind,
                payload: serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null),
            };
            if !visit(event) {
                break;
            }
        }
        Ok(())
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
             WHERE origin = ?1 AND conversation_id = ?2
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
                EVENTS_TABLE, "payload_blob",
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

        let conversation: Option<(String, i64, i64)> = conn
            .query_row(
                "SELECT run_path, revision, generation FROM conversations
                 WHERE origin = ?1 AND conversation_id = ?2",
                rusqlite::params![deployment_id, conversation_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let (run_path, revision, generation) =
            conversation.unwrap_or_else(|| ("unknown".to_string(), 0, 0));

        // Newest `last_n` first, then reversed: `ORDER BY seq DESC LIMIT n` is the only way to take
        // a tail without reading the whole transcript.
        let mut stmt = conn.prepare(
            "SELECT seq, kind, payload_blob FROM events
             WHERE origin = ?1 AND conversation_id = ?2 AND generation = ?3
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
                EVENTS_TABLE, "payload_blob",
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
                run_path,
                revision: revision as u32,
                generation: generation as u32,
                recent,
                truncated_before_seq,
            },
            cursor,
        ))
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
                run_path: "resident".into(),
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
}
