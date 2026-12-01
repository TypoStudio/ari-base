//! Persistent `(deploymentId, commandId)` de-duplication (RLY-2-6).
//!
//! Protocol §3.4 and design §7.3 ask for one property: **a command executes at most once, and a
//! resend gets the recorded result back instead of a second execution.** The key is the pair, never
//! the command id alone (D8) — two servers hand out ids independently, so a bare id would let
//! one customer's command suppress another's.
//!
//! It is persistent because the guarantee has to survive a restart: "수신 순번과 처리한 명령 ID는
//! 재시작 후에도 유지한다" (§7.3). The store is the `commands` table of RLY-1-2's SQLite file, whose
//! primary key is already that pair, and whose `result_blob` is sealed with the row's own AAD so a
//! recorded result cannot be moved to another command.
//!
//! ## The three answers, and why there are three rather than two
//!
//! [`begin`](Dedupe::begin) returns:
//!
//! - [`Begin::Fresh`] — the pair was reserved just now. The caller runs the command and must
//!   [`finish`](Dedupe::finish) with the outcome.
//! - [`Begin::Duplicate`] with [`Duplicate::Recorded`] — the command already ran. §3.4: hand back
//!   the recorded `command.completed` / `command.rejected`.
//! - [`Begin::Duplicate`] with [`Duplicate::InFlight`] or [`Duplicate::Unverified`] — the row says
//!   `accepted` and carries no result.
//!
//! The last two look identical in the database and mean opposite things, which is why this module
//! keeps an in-memory set of the tokens *this process* issued. A row in `accepted` whose token this
//! process holds is simply still running here. A row in `accepted` whose token nobody holds is the
//! case design §8 names: "앱이 CLI 동작 시작과 완료 기록 사이에 비정상 종료되면 외부 변경이 정확히
//! 한 번만 수행됐다고 보장할 수 없다. 해당 턴을 중단·확인 불가로 표시하고 … 프롬프트 자동 재실행이나
//! 다른 기기 재할당은 하지 않는다." The caller answers `command.rejected{code:
//! "unverified_after_restart"}` and a human decides.
//!
//! Distinguishing them by process rather than by a database column is deliberate: a column would
//! have to be written *before* the crash to be readable *after* it, which is the same problem one
//! level down. What the process knows for certain is which tokens it handed out.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};

use super::context::{RuntimeContext, RuntimeError};
use super::protocol::CONTROL_CONVERSATION_ID;

/// The `commands.state` value for a command that was accepted but has no result yet.
const STATE_ACCEPTED: &str = "accepted";
/// The `commands.state` value for a command whose result is recorded.
const STATE_DONE: &str = "done";
/// The table name `result_blob` is sealed under. Must match the schema, as it is part of the AAD.
const COMMANDS_TABLE: &str = "commands";

/// What a command turned into — the payload half of a [`RecordedResult`].
///
/// Deliberately *not* the whole `command.completed` event: the routing fields (`conversationId`,
/// `commandId`, `clientRequestId`) are already the key this is stored under, and storing them twice
/// invites the two copies to disagree. The event log's three numbers live beside this in
/// [`RecordedResult`], and the caller rebuilds the event from both halves.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum CommandResult {
    #[serde(rename_all = "camelCase")]
    Completed {
        outcome: String,
        revision: u32,
        result: serde_json::Value,
    },
    #[serde(rename_all = "camelCase")]
    Rejected {
        code: String,
        message: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        current_revision: Option<u32>,
        retryable: bool,
    },
}

impl CommandResult {
    pub fn rejected(code: &str, message: impl Into<String>) -> CommandResult {
        CommandResult::Rejected {
            code: code.to_string(),
            message: message.into(),
            current_revision: None,
            retryable: false,
        }
    }

    pub fn retryable(mut self, retryable: bool) -> CommandResult {
        if let CommandResult::Rejected { retryable: r, .. } = &mut self {
            *r = retryable;
        }
        self
    }

    pub fn with_revision(mut self, revision: u32) -> CommandResult {
        if let CommandResult::Rejected { current_revision, .. } = &mut self {
            *current_revision = Some(revision);
        }
        self
    }
}

/// A finished command as it is stored, and as a resend gets it back.
///
/// The `(generation, seq)` of the terminal event travels with the result because §3.4 says a repeat
/// is answered with "기록된 `command.completed` / `command.rejected` 를 **그대로**". The event's
/// identity is those two numbers; rebuilding it with fresh ones would put the same fact in the
/// transcript twice under a sequence number that was never issued.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordedResult {
    pub result: CommandResult,
    pub generation: u32,
    pub seq: u64,
    /// The `emittedAtMs` the terminal event went out with. Stored rather than re-read from the
    /// clock so that a replay is byte-identical: one `(generation, seq)` must not be seen carrying
    /// two different timestamps.
    pub emitted_at_ms: u64,
}

/// The receipt for a reserved `(deployment, command)` pair. Must be handed back to
/// [`Dedupe::finish`], which is the only thing that turns `accepted` into `done`.
///
/// Not `Clone`: two copies would mean two finishes, and the second would overwrite a recorded
/// result with a different one.
#[derive(Debug)]
pub struct CommandToken {
    deployment_id: String,
    command_id: String,
}

impl CommandToken {
    pub fn deployment_id(&self) -> &str {
        &self.deployment_id
    }

    pub fn command_id(&self) -> &str {
        &self.command_id
    }
}

/// Why a repeat of a pair is a repeat.
#[derive(Debug, Clone, PartialEq)]
pub enum Duplicate {
    /// The command ran and its outcome is recorded. §3.4 — return this, do not run again.
    Recorded(RecordedResult),
    /// Accepted by *this* process and still running. The browser's resend arrived before the first
    /// delivery finished; answer `command.accepted { duplicate: true }`.
    InFlight,
    /// Accepted by a run of the app that is no longer here. Design §8's 중단·확인 불가.
    Unverified,
}

/// One command's row as a reader sees it (RLY-5-1).
///
/// The two ids come back with the answer because rebuilding the terminal event needs them and the
/// caller does not have them: a browser asking "what happened to `cmd_…`" after a lost receipt knows
/// the command id and nothing else, and [`CommandCore::answer_duplicate`] is written against the
/// three values the row stores.
///
/// [`CommandCore::answer_duplicate`]: super::commands::CommandCore::answer_duplicate
#[derive(Debug)]
pub struct CommandStatus {
    pub conversation_id: String,
    pub client_request_id: String,
    pub duplicate: Duplicate,
}

/// The answer to "have I handled this pair before?".
#[derive(Debug)]
pub enum Begin {
    Fresh(CommandToken),
    Duplicate(Duplicate),
}

/// Something that stopped the pair from being reserved at all.
#[derive(Debug)]
pub enum DedupeError {
    /// The protected store is closed (design §7.2 — no plaintext fallback).
    Runtime(RuntimeError),
    /// The row could not be written or read.
    Sqlite(rusqlite::Error),
    /// A recorded result exists but does not open, or does not parse. Treated as an error rather
    /// than as "no result", because silently re-running is exactly what this module prevents.
    Corrupt,
}

impl std::fmt::Display for DedupeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DedupeError::Runtime(e) => write!(f, "{e}"),
            DedupeError::Sqlite(e) => write!(f, "{e}"),
            DedupeError::Corrupt => write!(f, "recorded command result unreadable"),
        }
    }
}

impl std::error::Error for DedupeError {}

impl From<RuntimeError> for DedupeError {
    fn from(e: RuntimeError) -> Self {
        DedupeError::Runtime(e)
    }
}

impl From<rusqlite::Error> for DedupeError {
    fn from(e: rusqlite::Error) -> Self {
        DedupeError::Sqlite(e)
    }
}

/// The de-duplication store.
///
/// Holds the context (for the database) and the set of pairs this process has open. Cheap to
/// clone — both halves are `Arc`s — so the transport and the core can hold the same one.
#[derive(Clone)]
pub struct Dedupe {
    ctx: Arc<dyn RuntimeContext>,
    /// Pairs reserved by this process and not yet finished. See the module documentation on why this, and
    /// not a column, is what tells a crash apart from a concurrent delivery.
    in_flight: Arc<Mutex<HashSet<(String, String)>>>,
}

impl Dedupe {
    pub fn new(ctx: Arc<dyn RuntimeContext>) -> Dedupe {
        Dedupe {
            ctx,
            in_flight: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    /// §5 step 5 — reserve the pair, or report why it is a repeat.
    ///
    /// The insert is what reserves it, and it is the *first* thing that happens to a command, before
    /// any execution: design §8, "새 앱은 명령을 영속 저장하고 수락한 뒤 실행한다". Ordering it the
    /// other way round would mean a crash mid-execution left no trace at all.
    pub fn begin(
        &self,
        deployment_id: &str,
        command_id: &str,
        conversation_id: &str,
        client_request_id: &str,
    ) -> Result<Begin, DedupeError> {
        let storage = self.ctx.storage()?;
        let conn = storage.conn();

        // INSERT first and let the primary key answer the question, rather than SELECT-then-INSERT:
        // the two statements would be a race, and the schema already states the constraint.
        let inserted = conn.execute(
            "INSERT OR IGNORE INTO commands
                 (origin, command_id, conversation_id, client_request_id, received_at, state)
             VALUES (?1, ?2, ?3, ?4, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), ?5)",
            rusqlite::params![
                deployment_id,
                command_id,
                conversation_id,
                client_request_id,
                STATE_ACCEPTED
            ],
        )?;

        if inserted == 1 {
            drop(storage);
            self.in_flight
                .lock()
                .expect("dedupe lock")
                .insert((deployment_id.to_string(), command_id.to_string()));
            return Ok(Begin::Fresh(CommandToken {
                deployment_id: deployment_id.to_string(),
                command_id: command_id.to_string(),
            }));
        }

        let row: Option<(String, Option<Vec<u8>>)> = conn
            .query_row(
                "SELECT state, result_blob FROM commands
                 WHERE origin = ?1 AND command_id = ?2",
                rusqlite::params![deployment_id, command_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;

        let Some((state, blob)) = row else {
            // `INSERT OR IGNORE` skipped the row and it is not there: the foreign key on
            // `deployments` refused it. The server is not registered, which is a scope failure, not
            // a duplicate.
            return Err(DedupeError::Sqlite(
                rusqlite::Error::StatementChangedRows(0),
            ));
        };

        if state == STATE_DONE {
            let blob = blob.ok_or(DedupeError::Corrupt)?;
            let plaintext = storage
                .decrypt_blob(COMMANDS_TABLE, "result_blob", &[deployment_id, command_id], &blob)
                .map_err(|_| DedupeError::Corrupt)?;
            let result: RecordedResult =
                serde_json::from_slice(&plaintext).map_err(|_| DedupeError::Corrupt)?;
            return Ok(Begin::Duplicate(Duplicate::Recorded(result)));
        }

        drop(storage);
        let ours = self
            .in_flight
            .lock()
            .expect("dedupe lock")
            .contains(&(deployment_id.to_string(), command_id.to_string()));
        Ok(Begin::Duplicate(if ours {
            Duplicate::InFlight
        } else {
            Duplicate::Unverified
        }))
    }

    /// The conversation a recorded command was sent on — the row's, not a resend's claim. `None`
    /// when there is no row or it cannot be read.
    pub fn stored_conversation(&self, deployment_id: &str, command_id: &str) -> Option<String> {
        let storage = self.ctx.storage().ok()?;
        storage
            .conn()
            .query_row(
                "SELECT conversation_id FROM commands WHERE origin = ?1 AND command_id = ?2",
                rusqlite::params![deployment_id, command_id],
                |row| row.get(0),
            )
            .optional()
            .ok()
            .flatten()
    }

    /// Records the outcome and releases the token. After this, a resend gets
    /// [`Duplicate::Recorded`].
    ///
    /// The blob is sealed with `(table, deployment_id, command_id)` as its AAD, so a result copied
    /// into another command's row — or into another server's row with the same command id — no
    /// longer opens (`storage::db::blob_aad`).
    pub fn finish(&self, token: CommandToken, result: &RecordedResult) -> Result<(), DedupeError> {
        let plaintext = serde_json::to_vec(result).map_err(|_| DedupeError::Corrupt)?;
        {
            let storage = self.ctx.storage()?;
            let blob = storage
                .encrypt_blob(
                    COMMANDS_TABLE, "result_blob",
                    &[&token.deployment_id, &token.command_id],
                    &plaintext,
                )
                .map_err(|_| DedupeError::Corrupt)?;
            storage.conn().execute(
                "UPDATE commands SET state = ?3, result_blob = ?4
                 WHERE origin = ?1 AND command_id = ?2",
                rusqlite::params![token.deployment_id, token.command_id, STATE_DONE, blob],
            )?;
        }
        self.in_flight
            .lock()
            .expect("dedupe lock")
            .remove(&(token.deployment_id.clone(), token.command_id.clone()));
        Ok(())
    }

    /// What happened to a pair, **without reserving it** (RLY-5-1).
    ///
    /// [`begin`](Dedupe::begin) answers the same question but its first act is an `INSERT`: asking it
    /// "did this run?" would reserve a pair that never arrived, and the next real delivery of that
    /// `commandId` would then be answered 확인 불가 by a row this read created. So the status query a
    /// browser makes after a lost receipt reads, and only reads.
    ///
    /// `None` is "no row" — the command never reached this app, and the browser may resend it under
    /// the same id. The three [`Duplicate`] answers mean exactly what they mean in `begin`, including
    /// the in-flight/unverified split that is decided by *this process's* token set rather than by a
    /// column (see the module documentation).
    pub fn peek(
        &self,
        deployment_id: &str,
        command_id: &str,
    ) -> Result<Option<CommandStatus>, DedupeError> {
        let storage = self.ctx.storage()?;
        let row: Option<(String, String, String, Option<Vec<u8>>)> = storage
            .conn()
            .query_row(
                "SELECT conversation_id, client_request_id, state, result_blob FROM commands
                 WHERE origin = ?1 AND command_id = ?2",
                rusqlite::params![deployment_id, command_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?;
        let Some((conversation_id, client_request_id, state, blob)) = row else {
            return Ok(None);
        };

        let duplicate = if state == STATE_DONE {
            let blob = blob.ok_or(DedupeError::Corrupt)?;
            let plaintext = storage
                .decrypt_blob(COMMANDS_TABLE, "result_blob", &[deployment_id, command_id], &blob)
                .map_err(|_| DedupeError::Corrupt)?;
            Duplicate::Recorded(
                serde_json::from_slice(&plaintext).map_err(|_| DedupeError::Corrupt)?,
            )
        } else {
            drop(storage);
            let ours = self
                .in_flight
                .lock()
                .expect("dedupe lock")
                .contains(&(deployment_id.to_string(), command_id.to_string()));
            if ours {
                Duplicate::InFlight
            } else {
                Duplicate::Unverified
            }
        };

        Ok(Some(CommandStatus {
            conversation_id,
            client_request_id,
            duplicate,
        }))
    }

    /// The recorded result for a pair, without reserving anything. For a caller that already knows
    /// the command is a repeat — the transport's step-5 hook, which asks before decrypting.
    pub fn recorded(
        &self,
        deployment_id: &str,
        command_id: &str,
    ) -> Result<Option<RecordedResult>, DedupeError> {
        let storage = self.ctx.storage()?;
        let blob: Option<Option<Vec<u8>>> = storage
            .conn()
            .query_row(
                "SELECT result_blob FROM commands
                 WHERE origin = ?1 AND command_id = ?2 AND state = ?3",
                rusqlite::params![deployment_id, command_id, STATE_DONE],
                |row| row.get(0),
            )
            .optional()?;
        let Some(Some(blob)) = blob else {
            return Ok(None);
        };
        let plaintext = storage
            .decrypt_blob(COMMANDS_TABLE, "result_blob", &[deployment_id, command_id], &blob)
            .map_err(|_| DedupeError::Corrupt)?;
        serde_json::from_slice(&plaintext)
            .map(Some)
            .map_err(|_| DedupeError::Corrupt)
    }

    /// Gives the pair back, unreserved, as though it had never arrived.
    ///
    /// For the one case where a command is authentic but never reaches execution: §5 verifies the
    /// signature (step 3) and de-duplicates (step 5) **before** opening the AEAD (step 6), so a
    /// frame whose key generation has moved on reserves its pair and then fails to open. That
    /// browser renegotiates and resends **the same `commandId`** (§3.4), and a reservation left
    /// behind would answer that resend with 확인 불가 forever. Recording a rejection would be worse
    /// still — it would make the failure permanent.
    pub fn release(&self, token: CommandToken) -> Result<(), DedupeError> {
        {
            let storage = self.ctx.storage()?;
            storage.conn().execute(
                "DELETE FROM commands
                 WHERE origin = ?1 AND command_id = ?2 AND state = ?3",
                rusqlite::params![token.deployment_id, token.command_id, STATE_ACCEPTED],
            )?;
        }
        self.in_flight
            .lock()
            .expect("dedupe lock")
            .remove(&(token.deployment_id.clone(), token.command_id.clone()));
        Ok(())
    }

    /// How many pairs this process has reserved and not finished. For tests and the settings screen.
    pub fn in_flight_count(&self) -> usize {
        self.in_flight.lock().expect("dedupe lock").len()
    }
}

/// How long a record outlives its conversation, or the control conversation's moment (P3
/// verification F2): long enough for a page that lost an answer to resend and be answered from the
/// record (§3.5), short enough that a result is not kept indefinitely.
pub const STALE_RECORD_HOURS: u32 = 24;

/// Drops what de-duplication no longer needs once [`STALE_RECORD_HOURS`] have passed: finished
/// `commands` rows of the control conversation `"-"` or of a conversation that no longer exists,
/// and the control conversation's recorded events. Run at start-up.
///
/// Each of those holds a command's whole `result` — `runners.ask` answers, `workspace.cli-sessions`
/// titles, a control attachment's preview — and nothing else ever removed them. The newest control
/// event of each origin is kept so the next one still gets the next `seq` (§4.3 numbers from
/// `MAX(seq) + 1`), which keeps a page's cursor meaningful. `accepted` rows stay: one with no token
/// is the 확인 불가 answer, and it carries no result.
pub fn prune_stale_records(ctx: &dyn RuntimeContext) -> Result<(usize, usize), RuntimeError> {
    let storage = ctx.storage()?;
    let conn = storage.conn();
    let cutoff = format!("-{STALE_RECORD_HOURS} hours");
    let commands = conn
        .execute(
            "DELETE FROM commands
             WHERE state = ?1
               AND received_at < strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?2)
               AND (conversation_id = ?3 OR NOT EXISTS (
                     SELECT 1 FROM conversations c
                     WHERE c.origin = commands.origin AND c.conversation_id = commands.conversation_id))",
            rusqlite::params![STATE_DONE, cutoff, CONTROL_CONVERSATION_ID],
        )
        .map_err(|source| sqlite("prune command records", source))?;
    let events = conn
        .execute(
            "DELETE FROM events
             WHERE conversation_id = ?1
               AND created_at < strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?2)
               AND seq < (SELECT MAX(e.seq) FROM events e
                          WHERE e.origin = events.origin AND e.conversation_id = ?1
                            AND e.generation = events.generation)",
            rusqlite::params![CONTROL_CONVERSATION_ID, cutoff],
        )
        .map_err(|source| sqlite("prune control events", source))?;
    Ok((commands, events))
}

fn sqlite(context: &str, source: rusqlite::Error) -> RuntimeError {
    RuntimeError::Storage(crate::storage::StorageError::Sqlite { context: context.to_string(), source })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::test_ctx::InMemoryRuntimeContext;
    use crate::storage::secrets::InMemorySecretStore;
    use crate::storage::Storage;
    use std::path::Path;
    use std::sync::Mutex as StdMutex;

    const A: &str = "https://issue.example-a.test";
    const B: &str = "http://localhost:5173";

    fn dedupe(ctx: &Arc<InMemoryRuntimeContext>) -> Dedupe {
        Dedupe::new(ctx.clone() as Arc<dyn RuntimeContext>)
    }

    fn fixture(servers: &[&str]) -> Arc<InMemoryRuntimeContext> {
        let ctx = Arc::new(InMemoryRuntimeContext::new());
        for server in servers {
            ctx.register_deployment(server);
        }
        ctx
    }

    fn completed(value: serde_json::Value) -> RecordedResult {
        RecordedResult {
            result: CommandResult::Completed {
                outcome: "ok".into(),
                revision: 4,
                result: value,
            },
            generation: 1,
            seq: 7,
            emitted_at_ms: 1_789_000_154_000,
        }
    }

    fn recorded(result: CommandResult) -> RecordedResult {
        RecordedResult {
            result,
            generation: 1,
            seq: 9,
            emitted_at_ms: 1_789_000_153_000,
        }
    }

    /// P3 verification F2: a finished record of the control conversation or of a conversation that
    /// is gone, and the control conversation's events, are dropped once a day old — and nothing else.
    #[test]
    fn stale_control_and_orphaned_records_are_pruned_and_live_ones_kept() {
        let ctx = fixture(&[A]);
        let d = dedupe(&ctx);
        crate::runtime::turns::create(
            ctx.as_ref(),
            &crate::runtime::turns::ConversationRow {
                deployment_id: A.into(),
                conversation_id: "conv_live".into(),
                run_path: "resident".into(),
                revision: 1,
                generation: 1,
            },
        )
        .expect("a live conversation");
        for (command, conversation) in [
            ("cmd_control_old", "-"),
            ("cmd_gone_old", "conv_gone"),
            ("cmd_live_old", "conv_live"),
            ("cmd_control_new", "-"),
        ] {
            let Begin::Fresh(token) = d.begin(A, command, conversation, "req_1").expect("begin") else {
                panic!("fresh");
            };
            d.finish(token, &completed(serde_json::json!({ "text": "answer" }))).expect("finish");
        }
        let Begin::Fresh(_unfinished) = d.begin(A, "cmd_control_unfinished", "-", "req_1").expect("begin") else {
            panic!("fresh");
        };
        let newest = {
            let storage = ctx.storage().expect("storage");
            let mut newest = 0;
            for _ in 0..3 {
                newest = storage.append_event(A, "-", "command.completed", b"{}").expect("event");
            }
            let conn = storage.conn();
            conn.execute(
                "UPDATE commands SET received_at = '2000-01-01T00:00:00.000Z' WHERE command_id <> 'cmd_control_new'",
                [],
            )
            .expect("age the records");
            conn.execute("UPDATE events SET created_at = '2000-01-01T00:00:00.000Z'", []).expect("age the events");
            newest
        };

        assert_eq!(prune_stale_records(ctx.as_ref()).expect("prune"), (2, 2));

        let storage = ctx.storage().expect("storage");
        let mut left: Vec<String> = storage
            .conn()
            .prepare("SELECT command_id FROM commands ORDER BY command_id")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        left.sort();
        assert_eq!(left, ["cmd_control_new", "cmd_control_unfinished", "cmd_live_old"]);
        let seqs: Vec<i64> = storage
            .conn()
            .prepare("SELECT seq FROM events WHERE conversation_id = '-'")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(seqs, [newest], "the newest control event is kept so numbering continues");
        assert_eq!(storage.append_event(A, "-", "command.completed", b"{}").expect("next"), newest + 1);
    }

    #[test]
    fn a_fresh_pair_is_reserved_and_a_resend_gets_the_recorded_result() {
        let ctx = fixture(&[A]);
        let d = dedupe(&ctx);

        let Begin::Fresh(token) = d.begin(A, "cmd_1", "conv_1", "req_1").expect("begin") else {
            panic!("first delivery must be fresh");
        };
        assert_eq!(d.in_flight_count(), 1);
        d.finish(token, &completed(serde_json::json!({ "ok": true })))
            .expect("finish");
        assert_eq!(d.in_flight_count(), 0, "finishing releases the token");

        // A different `clientRequestId` — a second browser tab resending the same command. §3.4:
        // the tab is not part of the key.
        match d.begin(A, "cmd_1", "conv_1", "req_OTHER").expect("resend") {
            Begin::Duplicate(Duplicate::Recorded(result)) => {
                assert_eq!(result, completed(serde_json::json!({ "ok": true })));
            }
            other => panic!("expected the recorded result, got {other:?}"),
        }
    }

    #[test]
    fn the_same_command_id_on_another_server_is_another_command() {
        let ctx = fixture(&[A, B]);
        let d = dedupe(&ctx);

        let Begin::Fresh(token) = d.begin(A, "cmd_1", "conv_1", "req_1").unwrap() else {
            panic!("fresh on A");
        };
        d.finish(token, &completed(serde_json::json!("a"))).unwrap();

        // D8 — the key is the pair.
        assert!(matches!(
            d.begin(B, "cmd_1", "conv_1", "req_1").unwrap(),
            Begin::Fresh(_)
        ));
        assert_eq!(
            d.recorded(A, "cmd_1").unwrap(),
            Some(completed(serde_json::json!("a")))
        );
        assert_eq!(d.recorded(B, "cmd_1").unwrap(), None, "B has not finished");
    }

    #[test]
    fn a_resend_while_the_first_delivery_is_still_running_is_in_flight_not_unverified() {
        let ctx = fixture(&[A]);
        let d = dedupe(&ctx);

        let Begin::Fresh(token) = d.begin(A, "cmd_1", "conv_1", "req_1").unwrap() else {
            panic!("fresh");
        };
        assert!(matches!(
            d.begin(A, "cmd_1", "conv_1", "req_1").unwrap(),
            Begin::Duplicate(Duplicate::InFlight)
        ));

        d.finish(token, &completed(serde_json::json!(null))).unwrap();
        assert!(matches!(
            d.begin(A, "cmd_1", "conv_1", "req_1").unwrap(),
            Begin::Duplicate(Duplicate::Recorded(_))
        ));
    }

    /// Design §8's 중단·확인 불가, spelled out as a real restart: the store is closed and reopened
    /// on the same directory with the same key, and the `Dedupe`'s in-memory set is gone with the
    /// process that held it.
    #[test]
    fn a_command_accepted_before_a_restart_and_never_finished_is_unverified() {
        let dir = tempfile::tempdir().expect("temp dir");
        let secrets = Arc::new(InMemorySecretStore::new());

        {
            let ctx = Arc::new(RestartableContext::open(dir.path(), secrets.clone()));
            ctx.register_deployment(A);
            let d = Dedupe::new(ctx as Arc<dyn RuntimeContext>);
            let Begin::Fresh(token) = d.begin(A, "cmd_1", "conv_1", "req_1").unwrap() else {
                panic!("fresh");
            };
            // The app dies here: the token is dropped without `finish`.
            drop(token);
        }

        let ctx = Arc::new(RestartableContext::open(dir.path(), secrets.clone()));
        let d = Dedupe::new(ctx as Arc<dyn RuntimeContext>);
        assert!(
            matches!(
                d.begin(A, "cmd_1", "conv_1", "req_1").unwrap(),
                Begin::Duplicate(Duplicate::Unverified)
            ),
            "a row left in `accepted` by a dead run must not be re-run"
        );
    }

    #[test]
    fn a_released_pair_can_be_delivered_again() {
        let ctx = fixture(&[A]);
        let d = dedupe(&ctx);

        let Begin::Fresh(token) = d.begin(A, "cmd_1", "conv_1", "req_1").unwrap() else {
            panic!("fresh");
        };
        // The AEAD did not open — §5 runs step 5 before step 6 — so the browser renegotiates and
        // resends the same command id.
        d.release(token).unwrap();
        assert_eq!(d.in_flight_count(), 0);

        assert!(
            matches!(d.begin(A, "cmd_1", "conv_1", "req_1").unwrap(), Begin::Fresh(_)),
            "a resend after a key renegotiation must still run"
        );
    }

    #[test]
    fn releasing_a_finished_pair_leaves_the_record_alone() {
        let ctx = fixture(&[A]);
        let d = dedupe(&ctx);

        let Begin::Fresh(token) = d.begin(A, "cmd_1", "conv_1", "req_1").unwrap() else {
            panic!("fresh");
        };
        d.finish(token, &completed(serde_json::json!("done"))).unwrap();

        // A second token for the same pair cannot exist, but the guard is in the SQL rather than in
        // the caller: only a row still in `accepted` is deleted.
        let stray = CommandToken {
            deployment_id: A.into(),
            command_id: "cmd_1".into(),
        };
        d.release(stray).unwrap();
        assert_eq!(
            d.recorded(A, "cmd_1").unwrap(),
            Some(completed(serde_json::json!("done")))
        );
    }

    #[test]
    fn a_recorded_rejection_is_replayed_as_a_rejection() {
        let ctx = fixture(&[A]);
        let d = dedupe(&ctx);

        let Begin::Fresh(token) = d.begin(A, "cmd_1", "conv_1", "req_1").unwrap() else {
            panic!("fresh");
        };
        let rejected = CommandResult::rejected(
            crate::runtime::protocol::reject::REVISION_CONFLICT,
            "대화가 이미 다른 탭에서 변경되었습니다.",
        )
        .with_revision(13)
        .retryable(true);
        let stored = recorded(rejected);
        d.finish(token, &stored).unwrap();

        assert_eq!(d.recorded(A, "cmd_1").unwrap(), Some(stored));
    }

    #[test]
    fn a_result_blob_moved_to_another_command_does_not_open() {
        let ctx = fixture(&[A]);
        let d = dedupe(&ctx);

        let Begin::Fresh(token) = d.begin(A, "cmd_1", "conv_1", "req_1").unwrap() else {
            panic!("fresh");
        };
        d.finish(token, &completed(serde_json::json!("secret"))).unwrap();

        let Begin::Fresh(token) = d.begin(A, "cmd_2", "conv_1", "req_2").unwrap() else {
            panic!("fresh");
        };
        drop(token);

        // Copy cmd_1's sealed result onto cmd_2's row and mark it done — what a tampered database
        // file would look like. The AAD binds the blob to its row, so it must refuse to open.
        {
            let storage = ctx.storage().unwrap();
            storage
                .conn()
                .execute(
                    "UPDATE commands SET state = 'done',
                        result_blob = (SELECT result_blob FROM commands
                                       WHERE origin = ?1 AND command_id = 'cmd_1')
                     WHERE origin = ?1 AND command_id = 'cmd_2'",
                    rusqlite::params![A],
                )
                .expect("move blob");
        }
        assert!(matches!(
            d.recorded(A, "cmd_2"),
            Err(DedupeError::Corrupt)
        ));
    }

    #[test]
    fn without_a_protected_store_nothing_is_reserved() {
        let ctx = Arc::new(InMemoryRuntimeContext::without_storage());
        let d = Dedupe::new(ctx as Arc<dyn RuntimeContext>);
        assert!(matches!(
            d.begin(A, "cmd_1", "conv_1", "req_1"),
            Err(DedupeError::Runtime(RuntimeError::StorageUnavailable))
        ));
    }

    // -----------------------------------------------------------------------
    // A context that can be closed and reopened on the same directory.
    //
    // `InMemoryRuntimeContext` owns its `TempDir` and drops it with itself, which is exactly wrong
    // for a restart test — the files have to outlive the first run. This is the same context with
    // the directory borrowed rather than owned.
    // -----------------------------------------------------------------------

    struct RestartableContext {
        dir: std::path::PathBuf,
        secrets: Arc<InMemorySecretStore>,
        storage: crate::runtime::context::SharedStorageSlot,
        events: crate::runtime::events::EventSink,
        ui: crate::runtime::test_ctx::ScriptedNativeUi,
    }

    impl RestartableContext {
        fn open(dir: &Path, secrets: Arc<InMemorySecretStore>) -> RestartableContext {
            let storage = Storage::open_in(dir, secrets.as_ref()).expect("open storage");
            RestartableContext {
                dir: dir.to_path_buf(),
                secrets,
                storage: Arc::new(StdMutex::new(Some(storage))),
                events: crate::runtime::events::EventSink::new(),
                ui: crate::runtime::test_ctx::ScriptedNativeUi::default(),
            }
        }

        fn register_deployment(&self, deployment_id: &str) {
            let storage = self.storage().expect("storage");
            storage
                .conn()
                .execute(
                    "INSERT OR IGNORE INTO origins (origin, label, trust_kind, added_at)
                     VALUES (?1, ?1, 'server', '2026-09-12T00:00:00.000Z')",
                    rusqlite::params![deployment_id],
                )
                .expect("register deployment");
        }
    }

    impl RuntimeContext for RestartableContext {
        fn events(&self) -> &crate::runtime::events::EventSink {
            &self.events
        }

        fn app_file(&self, f: crate::runtime::context::AppFile) -> std::path::PathBuf {
            crate::runtime::context::app_file_path(&self.dir, &f)
        }

        fn origin_file(
            &self,
            deployment_id: &str,
            f: crate::runtime::context::OriginFile,
        ) -> std::path::PathBuf {
            crate::runtime::context::origin_file_path(&self.dir, deployment_id, &f)
        }

        fn secrets(&self) -> &dyn crate::storage::secrets::SecretStore {
            self.secrets.as_ref()
        }

        fn storage(&self) -> Result<crate::runtime::context::StorageRef<'_>, RuntimeError> {
            crate::runtime::context::lock_storage(&self.storage)
        }

        fn ui(&self) -> &dyn crate::runtime::native::NativeUi {
            &self.ui
        }
    }
}
