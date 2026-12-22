//! The conversation record: its start arguments, its CLI-session join, and its snapshot (RLY-2-7).
//!
//! `turns.rs` owns the three columns the command core gates on — `revision`, `generation`, and the
//! row's existence. This file owns the rest of the same row, which is everything the *read* routes
//! need and nothing the gate does:
//!
//! - [`StartMeta`] — the `conversation.start` arguments, sealed into `conversations.start_blob`.
//!   §4.2 makes `runnerId`, `model`, `mode` and `title` fields of `conversation.snapshot` (with
//!   `workspaceId` and `context` when given), and **no recorded event carries them**: the transcript holds
//!   `command.accepted`/`command.completed`, not the command's arguments. Without this column a
//!   snapshot read after a restart could only guess, so the start writes them down once.
//! - the **join** between a protocol `conv_…` and the session id `sessions::start` minted. It was
//!   a `HashMap` in `RuntimeBackend` until now (the `TODO(RLY-2-7)` there), which meant a restart
//!   lost the link between a stored conversation and the CLI session `sessions::restore` brings
//!   back — every follow-up prompt answered "이 대화의 실행 세션을 찾을 수 없습니다".
//! - [`snapshot`] — `EventLog::snapshot` plus the two things it cannot know (the start arguments
//!   and the open permission prompts), assembled into the §4.2 event and its cursor.
//!
//! D8 runs through every function: the key is `(deploymentId, conversationId)`, never the
//! conversation id alone.

use std::sync::Arc;

use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};

use super::context::{RuntimeContext, RuntimeError};
use super::outbox::EventLog;
use super::permissions::PermissionTable;
use super::protocol::{
    ConversationSnapshot, HistoryCursor, InnerEvent, PendingPermission, TurnPart, TurnSummary,
};

/// The table name, as used for the blob AAD. Must match the schema.
const CONVERSATIONS_TABLE: &str = "conversations";

/// How many trailing events a snapshot's `turns` are built from, and how many each older page of
/// [`history`] reads. Enough for a browser to render the tail of a conversation without replaying a
/// whole transcript; anything older is paged in from `historyBefore` as the dialog scrolls up
/// (IST-26).
pub const SNAPSHOT_EVENTS: usize = 200;

/// What `conversation.start` said, kept so a snapshot can state it afterwards.
///
/// Serialised into one sealed column rather than into columns of its own: none of these is queried
/// on, and every one of them is business data (design §7.1). A column per field would be six more
/// plaintext values in the file for no lookup.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartMeta {
    /// The `wks_` id the conversation was started in; empty is the app's default folder.
    #[serde(default)]
    pub workspace_id: String,
    pub runner_id: String,
    pub model: String,
    pub mode: String,
    /// Thinking effort picked in the composer (IST-111). `None` leaves the runner's own default.
    /// Not a `conversation.start` argument — it is set afterwards with `conversation.set-effort`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// `conversation.start.context`. Sealed in `conversations.context_blob`, not in `start_blob`
    /// (plan P3 §2.2): written once at the start by [`save_context`], read back by [`load_start`].
    #[serde(skip)]
    pub context: Option<super::protocol::ConversationContext>,
    /// `conversation.start.instructions`, beside `context`. Applied by each run path (`runtime::instructions`, plan P4 §4.4).
    #[serde(skip)]
    pub instructions: Option<super::protocol::Instructions>,
    /// The account the page that started it acts as (`transport::ApprovedBrowser::principal`) — not
    /// a `conversation.start` argument: the approval of the key that sent it says so. What the
    /// conversation's tools act as on a server that has several accounts connected
    /// (`shell::server_trust`). `None` for a conversation started before it was recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub principal: Option<String>,
    /// The app's feature runs this conversation itself (`FeatureProtocol::claims_context_kind`):
    /// the base never launches a runner or a one-shot turn for it, and a build whose feature does
    /// not claim it refuses its commands. Written with the row, in the same `INSERT`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub run_by_feature: bool,
}

/// What `conversations.context_blob` holds: the page's own `context` and `instructions`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct ContextBlob {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    context: Option<super::protocol::ConversationContext>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    instructions: Option<super::protocol::Instructions>,
}

impl StartMeta {
    /// What `conversation.start` said, before the runner's defaults are applied.
    pub fn of(start: &super::protocol::ConversationStart) -> StartMeta {
        StartMeta {
            workspace_id: start
                .workspace_id
                .as_ref()
                .map(|w| w.to_string())
                .unwrap_or_default(),
            runner_id: start.runner_id.to_string(),
            model: start.model.clone(),
            mode: start.mode.clone(),
            effort: None,
            title: start.title.clone(),
            context: start.context.clone(),
            instructions: start.instructions.clone(),
            principal: None,
            run_by_feature: false,
        }
    }

    /// The title a list or a snapshot shows: the start's own, else the context's.
    pub fn shown_title(&self) -> Option<String> {
        self.title
            .clone()
            .or_else(|| self.context.as_ref().and_then(|c| c.title.clone()))
    }

    /// `None` for the default folder, as the wire says it.
    pub fn workspace(&self) -> Option<String> {
        Some(self.workspace_id.clone()).filter(|w| !w.is_empty())
    }
}

/// One conversation as `GET /v1/conversations` lists it.
#[derive(Debug, Clone, PartialEq)]
pub struct ConversationRecord {
    pub conversation_id: String,
    pub revision: u32,
    pub generation: u32,
    pub updated_at: String,
    /// The last event recorded in the current generation, `-1` for none (RLY-5-120). The row's
    /// `state` describes the conversation as of this event, so a browser replaying the history
    /// knows which events are already reflected in it — otherwise an old `turn.ended` turned an
    /// exited session back into 대기.
    pub last_seq: i64,
    pub start: StartMeta,
    /// The live CLI session's status, when the backend could supply one. `None` means "this app is
    /// not running a child for it right now", which is a different fact from any status value.
    pub state: Option<String>,
}

impl ConversationRecord {
    /// The masked record the browser reads. Field names are §4.2's, so one decoder handles both
    /// this and a `conversation.snapshot`.
    ///
    /// No absolute path and no session id: the CLI session id is a local handle the protocol has no
    /// identifier for (§1), and handing it out would give a page a second name for a conversation
    /// that no ownership check is written against.
    pub fn to_json(&self) -> serde_json::Value {
        // README §8: `workspaceId`, `effort` and `context` only when there is one; `lastSeq`
        // always (RLY-5-120), `title` as the snapshot gives it.
        let mut row = serde_json::json!({
            "conversationId": self.conversation_id,
            "revision": self.revision,
            "generation": self.generation,
            "updatedAt": self.updated_at,
            "lastSeq": self.last_seq,
            "runnerId": self.start.runner_id,
            "model": self.start.model,
            "mode": self.start.mode,
            "title": self.start.shown_title(),
            "state": self.state.clone().unwrap_or_else(|| "unknown".to_string()),
        });
        if let Some(object) = row.as_object_mut() {
            if let Some(workspace) = self.start.workspace() {
                object.insert("workspaceId".into(), serde_json::json!(workspace));
            }
            if let Some(effort) = &self.start.effort {
                object.insert("effort".into(), serde_json::json!(effort));
            }
            if let Some(context) = &self.start.context {
                object.insert("context".into(), serde_json::json!(context));
            }
        }
        row
    }
}

/// `OutboxError` as a `RuntimeError`.
fn outbox_error(e: super::outbox::OutboxError) -> RuntimeError {
    use super::outbox::OutboxError;
    match e {
        OutboxError::Runtime(e) => e,
        OutboxError::Storage(e) => RuntimeError::Storage(e),
        OutboxError::Sqlite(e) => storage_error("read events", e),
    }
}

fn storage_error(context: &str, e: rusqlite::Error) -> RuntimeError {
    RuntimeError::Storage(crate::storage::StorageError::Sqlite {
        context: context.to_string(),
        source: e,
    })
}

/// Records the start arguments of a conversation (and rewrites them on `set-model`, `set-mode`,
/// `set-effort`). `context` and `instructions` are not part of this blob — see [`save_context`].
pub fn save_start(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    conversation_id: &str,
    start: &StartMeta,
) -> Result<(), RuntimeError> {
    let blob = seal_start(ctx, deployment_id, conversation_id, start)?;
    let storage = ctx.storage()?;
    storage
        .conn()
        .execute(
            "UPDATE conversations SET start_blob = ?3
              WHERE origin = ?1 AND conversation_id = ?2",
            rusqlite::params![deployment_id, conversation_id, blob],
        )
        .map_err(|e| storage_error("save conversation start", e))?;
    Ok(())
}

/// `start` sealed as `conversations.start_blob` holds it (AAD: table, column, origin, id).
pub(crate) fn seal_start(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    conversation_id: &str,
    start: &StartMeta,
) -> Result<Vec<u8>, RuntimeError> {
    let bytes = serde_json::to_vec(start).unwrap_or_else(|_| b"{}".to_vec());
    Ok(ctx
        .storage()?
        .encrypt_blob(CONVERSATIONS_TABLE, "start_blob", &[deployment_id, conversation_id], &bytes)?)
}

/// Seals the page's `context` and `instructions` into `context_blob`, **once**, at the start: a
/// blob is written even when both are absent, and only where none is stored yet, so a conversation
/// whose context was stored refuses a second write — nothing after its start (a later
/// `conversation.start`, any other command) can change what the app's session rule reads. A row from
/// before this rule with no blob reads as "none", as before.
pub fn save_context(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    conversation_id: &str,
    start: &StartMeta,
) -> Result<(), RuntimeError> {
    let storage = ctx.storage()?;
    let bytes = serde_json::to_vec(&ContextBlob {
        context: start.context.clone(),
        instructions: start.instructions.clone(),
    })
    .unwrap_or_else(|_| b"{}".to_vec());
    let blob = storage.encrypt_blob(CONVERSATIONS_TABLE, "context_blob", &[deployment_id, conversation_id], &bytes)?;
    let written = storage
        .conn()
        .execute(
            "UPDATE conversations SET context_blob = ?3
              WHERE origin = ?1 AND conversation_id = ?2 AND context_blob IS NULL",
            rusqlite::params![deployment_id, conversation_id, blob],
        )
        .map_err(|e| storage_error("save conversation context", e))?;
    if written != 1 {
        return Err(RuntimeError::Storage(crate::storage::StorageError::Schema(
            "the conversation's context is already stored, or the conversation does not exist".into(),
        )));
    }
    Ok(())
}

/// The start arguments, or the empty ones for a conversation started before this column existed.
///
/// A missing or unreadable blob is `StartMeta::default()` rather than an error: §4.2 needs the
/// fields to be *present*, and a snapshot that fails outright would make one unreadable row hide a
/// whole conversation's transcript.
pub fn load_start(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    conversation_id: &str,
) -> Result<StartMeta, RuntimeError> {
    read_start(ctx, deployment_id, conversation_id, false)
}

/// [`load_start`] for the paths that apply the conversation's instructions: a sealed blob that is
/// there but cannot be opened or read is an error, not an empty field — a relaunch or a turn must
/// not carry on without the role the conversation was started with. A conversation with no blob
/// (nothing stored) is not an error.
pub fn load_start_strict(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    conversation_id: &str,
) -> Result<StartMeta, RuntimeError> {
    read_start(ctx, deployment_id, conversation_id, true)
}

fn read_start(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    conversation_id: &str,
    strict: bool,
) -> Result<StartMeta, RuntimeError> {
    let storage = ctx.storage()?;
    Ok(read_start_in(&storage, deployment_id, conversation_id, strict)?.unwrap_or_default())
}

/// [`load_start_strict`] on a store already open — for a tool host, which holds the store and not
/// the context. `None` when there is no such conversation.
pub fn load_start_strict_in(
    storage: &crate::storage::Storage,
    deployment_id: &str,
    conversation_id: &str,
) -> Result<Option<StartMeta>, RuntimeError> {
    read_start_in(storage, deployment_id, conversation_id, true)
}

fn read_start_in(
    storage: &crate::storage::Storage,
    deployment_id: &str,
    conversation_id: &str,
    strict: bool,
) -> Result<Option<StartMeta>, RuntimeError> {
    let blobs: Option<(Option<Vec<u8>>, Option<Vec<u8>>)> = storage
        .conn()
        .query_row(
            "SELECT start_blob, context_blob FROM conversations
              WHERE origin = ?1 AND conversation_id = ?2",
            rusqlite::params![deployment_id, conversation_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(|e| storage_error("read conversation start", e))?;
    let Some((start_blob, context_blob)) = blobs else {
        return Ok(None);
    };
    let unreadable = |column: &str| RuntimeError::Storage(crate::storage::StorageError::Schema(format!("conversation {column} not readable")));
    let open = |column: &str, blob: Option<Vec<u8>>| -> Result<Option<Vec<u8>>, RuntimeError> {
        let Some(blob) = blob else { return Ok(None) };
        match storage.decrypt_blob(CONVERSATIONS_TABLE, column, &[deployment_id, conversation_id], &blob) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(e) if strict => Err(RuntimeError::Storage(e)),
            Err(e) => {
                eprintln!("[relay] conversation {column} not readable: {e}");
                Ok(None)
            }
        }
    };
    let mut start: StartMeta = match open("start_blob", start_blob)?.map(|bytes| serde_json::from_slice(&bytes)) {
        Some(Ok(start)) => start,
        Some(Err(_)) if strict => return Err(unreadable("start_blob")),
        _ => StartMeta::default(),
    };
    match open("context_blob", context_blob)?.map(|bytes| serde_json::from_slice::<ContextBlob>(&bytes)) {
        Some(Ok(blob)) => {
            start.context = blob.context;
            start.instructions = blob.instructions;
        }
        Some(Err(_)) if strict => return Err(unreadable("context_blob")),
        _ => {}
    }
    Ok(Some(start))
}

/// Records which CLI session is running this conversation.
pub fn set_session_id(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    conversation_id: &str,
    session_id: &str,
) -> Result<(), RuntimeError> {
    let storage = ctx.storage()?;
    storage
        .conn()
        .execute(
            "UPDATE conversations SET session_id = ?3, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
              WHERE origin = ?1 AND conversation_id = ?2",
            rusqlite::params![deployment_id, conversation_id, session_id],
        )
        .map_err(|e| storage_error("set conversation session", e))?;
    Ok(())
}

/// The CLI session of one conversation.
pub fn session_id(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    conversation_id: &str,
) -> Result<Option<String>, RuntimeError> {
    let storage = ctx.storage()?;
    let id: Option<Option<String>> = storage
        .conn()
        .query_row(
            "SELECT session_id FROM conversations
              WHERE origin = ?1 AND conversation_id = ?2",
            rusqlite::params![deployment_id, conversation_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| storage_error("read conversation session", e))?;
    Ok(id.flatten().filter(|s| !s.is_empty()))
}

/// The run path of one conversation (`resident` / `oneshot`), or `None` when there is no such row.
pub fn run_path(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    conversation_id: &str,
) -> Result<Option<String>, RuntimeError> {
    let storage = ctx.storage()?;
    let path: Option<String> = storage
        .conn()
        .query_row(
            "SELECT run_path FROM conversations
              WHERE origin = ?1 AND conversation_id = ?2",
            rusqlite::params![deployment_id, conversation_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| storage_error("read conversation run path", e))?;
    Ok(path)
}

/// The conversation a CLI session belongs to — the direction the permission bridge reads.
pub fn conversation_of_session(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    session_id: &str,
) -> Result<Option<String>, RuntimeError> {
    let storage = ctx.storage()?;
    let id: Option<String> = storage
        .conn()
        .query_row(
            "SELECT conversation_id FROM conversations
              WHERE origin = ?1 AND session_id = ?2",
            rusqlite::params![deployment_id, session_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| storage_error("read session conversation", e))?;
    Ok(id)
}

/// Every `(conversationId, sessionId)` pair of one server. What a restart reloads the in-memory
/// map from.
pub fn session_joins(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
) -> Result<Vec<(String, String)>, RuntimeError> {
    let storage = ctx.storage()?;
    let mut stmt = storage
        .conn()
        .prepare(
            "SELECT conversation_id, session_id FROM conversations
              WHERE origin = ?1 AND session_id IS NOT NULL AND session_id <> ''",
        )
        .map_err(|e| storage_error("prepare session joins", e))?;
    let rows = stmt
        .query_map(rusqlite::params![deployment_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(|e| storage_error("read session joins", e))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| storage_error("read session joins", e))?;
    Ok(rows)
}

/// Whether this server owns this conversation. The durable half of
/// [`ScopeCheck::owns_conversation`](super::commands::ScopeCheck::owns_conversation).
pub fn exists(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    conversation_id: &str,
) -> Result<bool, RuntimeError> {
    let storage = ctx.storage()?;
    let found: Option<i64> = storage
        .conn()
        .query_row(
            "SELECT 1 FROM conversations WHERE origin = ?1 AND conversation_id = ?2",
            rusqlite::params![deployment_id, conversation_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| storage_error("conversation exists", e))?;
    Ok(found.is_some())
}

/// Whether a conversation recorded under `owner` is seen by a page acting as `principal`.
///
/// A conversation with an owner is seen by that account only. One with none — started before the
/// account was recorded, when every window acted as the app's own account — is seen by the app's
/// own account only (`origins::LOCAL_ACCOUNT`), so a server account never inherits it.
pub fn seen_by(owner: Option<&str>, principal: &str) -> bool {
    owner.filter(|o| !o.is_empty()).unwrap_or(super::origins::LOCAL_ACCOUNT) == principal
}

/// Whether this server has `conversation_id` **and** a page acting as `principal` may see it
/// ([`seen_by`]). `false` for both a missing and a foreign conversation — the caller answers the two
/// alike.
pub fn visible_to(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    conversation_id: &str,
    principal: &str,
) -> Result<bool, RuntimeError> {
    if !exists(ctx, deployment_id, conversation_id)? {
        return Ok(false);
    }
    let start = load_start(ctx, deployment_id, conversation_id)?;
    Ok(seen_by(start.principal.as_deref(), principal))
}

/// Forgets one conversation: its row, its recorded events and its permission prompts (RLY-3-11).
///
/// `Ok(false)` when there is no such conversation under this server — including when the id is
/// another server's, which is the same answer for the reason D8 gives everywhere else: telling the
/// two apart is a probe.
///
/// One delete per table, because none of them has a foreign key to `conversations` (they hang off
/// `origins`), so nothing cascades on its own. The `commands` de-duplication rows of its finished
/// commands go too (P3 verification F2): each holds its command's whole `result` — an
/// `attachment.preview` is file text — and a resend of one would replay it. The remove's own row is
/// still `accepted` here and is kept: §3.5 says a resend is answered from the record, and dropping it
/// would turn a retried `conversation.remove` into a second removal that reports "not found" rather
/// than the recorded success. [`super::dedupe::prune_stale_records`] takes it a day later.
///
/// The session and its transcript on disk are `sessions::remove`'s half of the job and are done by
/// the caller — this function owns the store and not the filesystem.
pub fn remove(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    conversation_id: &str,
) -> Result<bool, RuntimeError> {
    if !exists(ctx, deployment_id, conversation_id)? {
        return Ok(false);
    }
    let storage = ctx.storage()?;
    let conn = storage.conn();
    for sql in [
        "DELETE FROM events WHERE origin = ?1 AND conversation_id = ?2",
        "DELETE FROM permissions WHERE origin = ?1 AND conversation_id = ?2",
        "DELETE FROM commands WHERE origin = ?1 AND conversation_id = ?2 AND state = 'done'",
        // The tool loop's history (plan P4 §2.6). The usage ledger is kept: it is about money spent.
        "DELETE FROM model_messages WHERE origin = ?1 AND conversation_id = ?2",
        "DELETE FROM conversations WHERE origin = ?1 AND conversation_id = ?2",
    ] {
        conn.execute(sql, rusqlite::params![deployment_id, conversation_id])
            .map_err(|e| storage_error("remove conversation", e))?;
    }
    drop(storage);
    // Its attachments go with it (S-18) rather than waiting for the next start-up sweep.
    if let Err(e) = super::attachments::remove_conversation(ctx, deployment_id, conversation_id) {
        eprintln!("[relay] conversation attachments not removed: {e}");
    }
    Ok(true)
}

/// Every conversation of one server, most recently updated first.
///
/// Scoped by `deployment_id` in the query rather than filtered afterwards: D8's rule is that a
/// server's rows are never *read* by another, and a filter is something a later edit can drop.
pub fn list(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
) -> Result<Vec<ConversationRecord>, RuntimeError> {
    let rows: Vec<ConversationRecord> = {
        let storage = ctx.storage()?;
        let mut stmt = storage
            .conn()
            .prepare(
                "SELECT c.conversation_id, c.revision, c.generation, c.updated_at,
                        COALESCE((SELECT MAX(e.seq) FROM events e
                                   WHERE e.origin = c.origin
                                     AND e.conversation_id = c.conversation_id
                                     AND e.generation = c.generation), -1)
                   FROM conversations c
                  WHERE c.origin = ?1
                  ORDER BY c.updated_at DESC, c.conversation_id",
            )
            .map_err(|e| storage_error("prepare conversation list", e))?;
        let rows = stmt
            .query_map(rusqlite::params![deployment_id], |row| {
                Ok(ConversationRecord {
                    conversation_id: row.get(0)?,
                    revision: row.get::<_, i64>(1)? as u32,
                    generation: row.get::<_, i64>(2)? as u32,
                    updated_at: row.get(3)?,
                    last_seq: row.get(4)?,
                    start: StartMeta::default(),
                    state: None,
                })
            })
            .map_err(|e| storage_error("read conversation list", e))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| storage_error("read conversation list", e))?;
        rows
    };

    // The guard is taken again per row rather than held across the loop: `load_start` needs it,
    // and holding one `MutexGuard` while asking for another is the deadlock this store is one
    // process away from.
    let mut out = Vec::with_capacity(rows.len());
    for mut record in rows {
        record.start = load_start(ctx, deployment_id, &record.conversation_id)?;
        record.state = last_event_kind(ctx, deployment_id, &record.conversation_id)?
            .map(|kind| state_of(&kind));
        out.push(record);
    }
    Ok(out)
}

/// Folds the recorded events of one conversation back into turns.
///
/// What the log holds per turn is `turn.started`, some `conversation.delta`, then `turn.ended`. A
/// turn's text is its assistant deltas joined in order; `tool` and `thought` channels are the
/// working-out and are left out of a transcript, as is `system`.
///
/// `parts` keeps the same text split where a `conversation.tool-call` came between, with the call
/// in its place and its result's `ok` folded into it (IST-37) — the shape the live view drew.
///
/// The user's own prompts are here too, as `user` deltas under the prompt command's id — one turn
/// each, recorded by the `conversation.prompt` arm (RLY-5-61). They are **not** streamed live: the
/// tab that asked already drew its own bubble, so forwarding them would show the question twice.
///
/// A conversation from before that landed has no `user` deltas and restores as the agent's half.
/// Nothing can be done about those: only what was recorded can come back.
fn turns_of(recent: &[super::outbox::StoredEvent]) -> Vec<TurnSummary> {
    let mut turns: Vec<TurnSummary> = Vec::new();
    for event in recent {
        let payload = &event.payload;
        let field = |name: &str| payload.get(name).and_then(|v| v.as_str()).unwrap_or("");
        match event.kind.as_str() {
            "turn.started" => turns.push(TurnSummary {
                turn_id: field("turnId").to_string(),
                role: {
                    let role = field("role");
                    if role.is_empty() { "assistant".to_string() } else { role.to_string() }
                },
                started_at_ms: payload.get("emittedAtMs").and_then(|v| v.as_u64()).unwrap_or(0),
                ended_at_ms: None,
                text: String::new(),
                parts: Vec::new(),
                outcome: None,
            }),
            "conversation.delta" => {
                let channel = field("channel");
                // The question and the answer. `tool` and `thought` are the working-out and do not
                // belong in a transcript, and `system` is diagnostics.
                if channel != "assistant" && channel != "user" {
                    continue;
                }
                let turn_id = field("turnId").to_string();
                // Deltas can outlive their `turn.started` when the snapshot window cut it off, so a
                // turn is opened for one that names a turn we have not seen. Only the turn directly
                // before joins: a reply recorded under a turn left open before the question that
                // started it would otherwise move above that question (IST-86-11). The browser's
                // live merge is adjacent-only too, so this keeps a reload in arrival order.
                let slot = match turns.last_mut().filter(|t| t.turn_id == turn_id) {
                    Some(found) => found,
                    None => {
                        turns.push(TurnSummary {
                            turn_id,
                            role: if channel == "user" { "user" } else { "assistant" }.to_string(),
                            started_at_ms: payload
                                .get("emittedAtMs")
                                .and_then(|v| v.as_u64())
                                .unwrap_or(0),
                            ended_at_ms: None,
                            text: String::new(),
                            parts: Vec::new(),
                            outcome: None,
                        });
                        turns.last_mut().expect("just pushed")
                    }
                };
                let delta = field("textDelta");
                // A sub-agent's text is kept in `parts` as its own piece, under the call that
                // started it, and is not the turn's answer: `text` is the main agent's alone.
                let parent = payload.get("parentToolUseId").and_then(|v| v.as_str()).filter(|p| !p.is_empty());
                if parent.is_none() {
                    slot.text.push_str(delta);
                }
                match slot.parts.last_mut() {
                    Some(TurnPart::Text { text, parent_tool_use_id }) if parent_tool_use_id.as_deref() == parent => {
                        text.push_str(delta)
                    }
                    _ => slot.parts.push(TurnPart::Text {
                        text: delta.to_string(),
                        parent_tool_use_id: parent.map(str::to_string),
                    }),
                }
            }
            "conversation.tool-call" => {
                let turn_id = field("turnId").to_string();
                let part = TurnPart::ToolCall {
                    tool_use_id: field("toolUseId").to_string(),
                    name: field("name").to_string(),
                    input: payload.get("input").cloned().unwrap_or(serde_json::Value::Null),
                    input_truncated: payload
                        .get("inputTruncated")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false),
                    ok: None,
                    source: payload.get("source").and_then(|v| v.as_str()).map(str::to_string),
                    subagent: payload.get("subagent").and_then(|v| v.as_bool()).unwrap_or(false),
                    parent_tool_use_id: payload
                        .get("parentToolUseId")
                        .and_then(|v| v.as_str())
                        .filter(|p| !p.is_empty())
                        .map(str::to_string),
                };
                match turns.last_mut().filter(|t| t.turn_id == turn_id) {
                    Some(slot) => slot.parts.push(part),
                    // Same as a delta whose `turn.started` the window cut off, or one that follows
                    // a question (see the delta arm above).
                    None => turns.push(TurnSummary {
                        turn_id,
                        role: "assistant".to_string(),
                        started_at_ms: payload.get("emittedAtMs").and_then(|v| v.as_u64()).unwrap_or(0),
                        ended_at_ms: None,
                        text: String::new(),
                        parts: vec![part],
                        outcome: None,
                    }),
                }
            }
            "conversation.tool-result" => {
                let (turn_id, id) = (field("turnId"), field("toolUseId"));
                let ok = payload.get("ok").and_then(|v| v.as_bool()).unwrap_or(true);
                // A result whose call fell outside the window has no row to mark, and is dropped.
                // Looked for in its own turn first, then anywhere: a sub-agent's report can come in
                // a later turn than the call that started it.
                let is_call = |p: &TurnPart| matches!(p, TurnPart::ToolCall { tool_use_id, .. } if tool_use_id == id);
                let in_turn = turns.iter().any(|t| t.turn_id == turn_id && t.parts.iter().any(is_call));
                let call = turns
                    .iter_mut()
                    .rev()
                    .filter(|t| !in_turn || t.turn_id == turn_id)
                    .flat_map(|t| t.parts.iter_mut())
                    .find(|p| is_call(p));
                if let Some(TurnPart::ToolCall { ok: slot, .. }) = call {
                    *slot = Some(ok);
                }
            }
            "turn.ended" => {
                let turn_id = field("turnId");
                if let Some(slot) = turns.iter_mut().rev().find(|t| t.turn_id == turn_id) {
                    slot.ended_at_ms =
                        Some(payload.get("emittedAtMs").and_then(|v| v.as_u64()).unwrap_or(0));
                    slot.outcome = payload.get("outcome").and_then(|v| v.as_str()).map(str::to_string);
                }
            }
            _ => {}
        }
    }
    // A turn that produced no text and called nothing is not worth a bubble.
    turns.retain(|turn| {
        !turn.text.trim().is_empty()
            || turn.parts.iter().any(|p| match p {
                TurnPart::ToolCall { .. } => true,
                TurnPart::Text { text, .. } => !text.trim().is_empty(),
            })
    });
    turns
}

/// §4.3's snapshot and cursor, as the `conversation.snapshot` event plus the number to subscribe
/// from.
///
/// `None` when this server has no such conversation — the caller turns that into a 404 rather than
/// an empty snapshot, because an empty snapshot is a statement about a conversation that exists.
///
/// The returned event is **not recorded**. It is a read of the log, not an entry in it; recording
/// it would give every reload a new `seq` and push the transcript forward for nobody.
pub fn snapshot(
    ctx: &Arc<dyn RuntimeContext>,
    deployment_id: &str,
    conversation_id: &str,
) -> Result<Option<(InnerEvent, i64)>, RuntimeError> {
    snapshot_at(ctx, deployment_id, conversation_id, false)
}

/// [`snapshot`] taken while a command that starts no turn is being handled (`set-model`,
/// `set-mode` on a conversation with no live session): its own `command.accepted` is the last thing
/// in the log at that moment, and read as any other it would say a turn is on its way. The page
/// would then show the conversation as working, with nothing to end it. Here the state is that of
/// the turns alone.
pub fn snapshot_between_turns(
    ctx: &Arc<dyn RuntimeContext>,
    deployment_id: &str,
    conversation_id: &str,
) -> Result<Option<(InnerEvent, i64)>, RuntimeError> {
    snapshot_at(ctx, deployment_id, conversation_id, true)
}

fn snapshot_at(
    ctx: &Arc<dyn RuntimeContext>,
    deployment_id: &str,
    conversation_id: &str,
    between_turns: bool,
) -> Result<Option<(InnerEvent, i64)>, RuntimeError> {
    if !exists(ctx.as_ref(), deployment_id, conversation_id)? {
        return Ok(None);
    }

    let events = EventLog::new(Arc::clone(ctx));
    let (snapshot, cursor) = events
        .snapshot(deployment_id, conversation_id, SNAPSHOT_EVENTS)
        .map_err(outbox_error)?;
    let (history, history_before) = events
        .history_page(deployment_id, conversation_id, None, SNAPSHOT_EVENTS)
        .map_err(outbox_error)?;
    let start = load_start(ctx.as_ref(), deployment_id, conversation_id)?;
    // RLY-3-11 / D-8 — both shapes of the same list, from one read. The ids are §4.2's original
    // field; the records are what a tab that was not listening when the prompt was raised needs in
    // order to draw it and answer it, and there is nowhere else for it to get them.
    let permissions = PermissionTable::new(Arc::clone(ctx));
    let pending_records = permissions.pending_records(deployment_id, conversation_id)?;
    let pending: Vec<String> = pending_records
        .iter()
        .map(|record| record.permission_id.clone())
        .collect();

    let event = InnerEvent::ConversationSnapshot(ConversationSnapshot {
        conversation_id: conversation_id.to_string(),
        generation: snapshot.generation,
        // §4.2 — "`seq` 는 이 스냅샷이 반영한 마지막 이벤트 번호". A conversation with no events
        // yet has no such number; 0 with `truncatedBeforeSeq: null` says "nothing before the
        // first", and `?after=` starts from `CURSOR_START` in that case rather than from this.
        seq: cursor.max(0) as u64,
        emitted_at_ms: ctx.now_ms(),
        revision: snapshot.revision,
        // `recent` is the base's events only (`EventLog::snapshot`): a feature's event after a
        // failure or a pending question leaves the state where the base left it (README §4.5).
        state: snapshot
            .recent
            .iter()
            .rev()
            // A recorded snapshot — the bridge pushes one when the mode changes — says nothing
            // about where the turn is; a mode switch mid-turn would otherwise read as idle.
            .find(|e| e.kind != "conversation.snapshot" && !(between_turns && e.kind == "command.accepted"))
            .map(|e| state_of(&e.kind))
            .unwrap_or_else(|| "new".to_string()),
        workspace_id: start.workspace(),
        title: start.shown_title(),
        runner_id: start.runner_id,
        model: start.model,
        mode: start.mode,
        effort: start.effort,
        context: start.context,
        // Assembled from the events that are actually in the log (RLY-5-60).
        //
        // This was `Vec::new()` with a comment saying nothing records `turn.started`/`turn.ended`
        // yet. Something does — the bridge has recorded both, and the deltas between them, since
        // RLY-2-7 — and the comment outlived its truth. The cost was a reload: the browser builds a
        // restored transcript out of `turns` and nothing else, so every refresh came back to an
        // empty conversation while the whole exchange sat in the table underneath.
        // Every generation, not only the current one: after a resume or a restart cleanup the
        // current generation starts empty, and the dialog came back blank.
        turns: turns_of(&history),
        pending_permission_ids: pending,
        pending_permissions: pending_records
            .into_iter()
            .map(|record| PendingPermission {
                permission_id: record.permission_id,
                turn_id: record.turn_id,
                request_hash: record.request_hash,
                tool_name: record.tool_name,
                summary: record.summary,
                options: record.options,
                expires_at_ms: record.expires_at_ms,
                native: record.native,
                questions: record.questions,
                change: record.change,
            })
            .collect(),
        truncated_before_seq: snapshot.truncated_before_seq,
        history_before,
    });
    Ok(Some((event, cursor)))
}

/// The turns recorded before `before`, one page of [`SNAPSHOT_EVENTS`] events, and the cursor of
/// the page before that — `None` once the page reaches the start (IST-26).
///
/// `None` overall when this server has no such conversation, as [`snapshot`] does.
///
/// A turn can straddle a page boundary: its `turn.started` and first deltas on the older page, the
/// rest on the newer one. Each half comes out as a turn with the same `turnId`, and the browser
/// joins them, the same way it joins the deltas of a live turn. What ends a call or a turn of this
/// page is never left on the newer one: a result or a turn end recorded later is folded into this
/// page too, so its half still says the call's `ok` and the turn's `endedAtMs` and `outcome`.
pub fn history(
    ctx: &Arc<dyn RuntimeContext>,
    deployment_id: &str,
    conversation_id: &str,
    before: Option<HistoryCursor>,
) -> Result<Option<(Vec<TurnSummary>, Option<HistoryCursor>)>, RuntimeError> {
    if !exists(ctx.as_ref(), deployment_id, conversation_id)? {
        return Ok(None);
    }
    let log = EventLog::new(Arc::clone(ctx));
    let (events, next) = log
        .history_page(deployment_id, conversation_id, before, SNAPSHOT_EVENTS)
        .map_err(outbox_error)?;
    Ok(Some((turns_of_page(&log, deployment_id, conversation_id, events)?, next)))
}

/// [`turns_of`] over one history page, with the later results and turn ends that complete its
/// calls and turns (read until every open one is found). A user's turn never ends and is not
/// looked for; an agent turn that never ended (the app stopped mid-turn) is looked for to the end.
fn turns_of_page(
    log: &EventLog,
    deployment_id: &str,
    conversation_id: &str,
    mut events: Vec<super::outbox::StoredEvent>,
) -> Result<Vec<TurnSummary>, RuntimeError> {
    let folded = turns_of(&events);
    let mut open_turns: std::collections::HashSet<String> = folded
        .iter()
        .filter(|t| t.ended_at_ms.is_none() && t.role != "user")
        .map(|t| t.turn_id.clone())
        .collect();
    let mut open_calls: std::collections::HashSet<String> = folded
        .iter()
        .flat_map(|t| {
            t.parts.iter().filter_map(|p| match p {
                TurnPart::ToolCall { tool_use_id, ok: None, .. } => Some(tool_use_id.clone()),
                _ => None,
            })
        })
        .collect();
    let Some(last) = events.last().map(|e| HistoryCursor { generation: e.generation, seq: e.seq }) else {
        return Ok(folded);
    };
    if open_turns.is_empty() && open_calls.is_empty() {
        return Ok(folded);
    }
    let mut found = Vec::new();
    log.completions_after(deployment_id, conversation_id, last, |event| {
        let field = |name: &str| event.payload.get(name).and_then(|v| v.as_str()).unwrap_or("").to_string();
        let wanted = match event.kind.as_str() {
            "turn.ended" => open_turns.remove(&field("turnId")),
            // By the call id alone: a sub-agent's report can be recorded under a later turn.
            _ => open_calls.remove(&field("toolUseId")),
        };
        if wanted {
            found.push(event);
        }
        !(open_turns.is_empty() && open_calls.is_empty())
    })
    .map_err(outbox_error)?;
    if found.is_empty() {
        return Ok(folded);
    }
    events.extend(found);
    Ok(turns_of(&events))
}

/// The `kind` of the newest base event of a conversation's current generation. An app feature's
/// events (README §4.5) are passed over: they say nothing about where the turn is.
///
/// `kind` is a plain column, so this costs one indexed row read and no decryption — which is why
/// the list can afford it per conversation and why it does not go through `EventLog::snapshot`.
fn last_event_kind(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    conversation_id: &str,
) -> Result<Option<String>, RuntimeError> {
    let storage = ctx.storage()?;
    let kind: Option<String> = storage
        .conn()
        .query_row(
            &format!(
                "SELECT kind FROM events
                  WHERE origin = ?1 AND conversation_id = ?2
                    AND generation = (SELECT generation FROM conversations
                                       WHERE origin = ?1 AND conversation_id = ?2)
                    AND kind IN ({})
                  ORDER BY seq DESC LIMIT 1",
                super::outbox::base_kinds_sql()
            ),
            rusqlite::params![deployment_id, conversation_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| storage_error("read last event kind", e))?;
    Ok(kind)
}

/// A coarse conversation state, read off the end of the transcript.
///
/// Deliberately derived rather than stored: the authoritative "is a child running" answer belongs
/// to the session store and reaches the list through
/// [`CommandBackend::conversation_state`](super::commands::CommandBackend::conversation_state),
/// which overrides this. What is here is the answer for a conversation whose child is gone —
/// after a restart, say — where the only thing left to say is how the transcript ended.
fn state_of(last_kind: &str) -> String {
    match last_kind {
        "" => "new".into(),
        "command.accepted" | "turn.started" | "conversation.delta" => "running".into(),
        "permission.requested" => "awaiting_permission".into(),
        "runtime.error" => "failed".into(),
        _ => "idle".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::test_ctx::InMemoryRuntimeContext;
    use crate::runtime::turns::{self, ConversationRow};

    const A: &str = "https://issue.example-a.test";
    const B: &str = "http://localhost:5173";

    fn ctx() -> Arc<InMemoryRuntimeContext> {
        let ctx = Arc::new(InMemoryRuntimeContext::new());
        ctx.register_deployment(A);
        ctx.register_deployment(B);
        ctx
    }

    fn conversation(ctx: &InMemoryRuntimeContext, deployment: &str, id: &str) {
        turns::create(
            ctx,
            &ConversationRow {
                deployment_id: deployment.into(),
                conversation_id: id.into(),
                run_path: "resident".into(),
                revision: 1,
                generation: 1,
            },
        )
        .expect("create");
    }

    fn start() -> StartMeta {
        StartMeta {
            workspace_id: "wks_1".into(),
            runner_id: "rnr_claude".into(),
            model: "sonnet".into(),
            mode: "default".into(),
            effort: None,
            title: Some("토큰 만료".into()),
            context: None,
            instructions: None,
            principal: None,
            run_by_feature: false,
        }
    }

    /// Plan P3 §1.4/§2.2. `context` and `instructions` are stored sealed and come back on the
    /// snapshot and the list; neither appears in clear anywhere in the store's files.
    #[test]
    fn context_and_instructions_are_sealed_and_returned_by_snapshot_and_list() {
        const CONTEXT_CANARY: &str = "CONTEXT-CANARY-71f3";
        const INSTRUCTIONS_CANARY: &str = "INSTRUCTIONS-CANARY-9c2e";
        let ctx = ctx();
        conversation(&ctx, A, "conv_1");
        let context: crate::runtime::protocol::ConversationContext = serde_json::from_value(serde_json::json!({
            "kind": "issue",
            "id": CONTEXT_CANARY,
            "title": "문맥 제목",
            "meta": { "remark": CONTEXT_CANARY },
        }))
        .expect("a valid context");
        let start = StartMeta {
            title: None,
            context: Some(context.clone()),
            instructions: Some(INSTRUCTIONS_CANARY.to_string().try_into().expect("short")),
            ..start()
        };
        save_start(ctx.as_ref(), A, "conv_1", &start).expect("save");
        save_context(ctx.as_ref(), A, "conv_1", &start).expect("save context");
        let shared: Arc<dyn RuntimeContext> = ctx.clone();

        let (event, _) = snapshot(&shared, A, "conv_1").expect("snapshot").expect("some");
        let InnerEvent::ConversationSnapshot(s) = &event else {
            panic!("a snapshot event");
        };
        assert_eq!(s.context.as_ref(), Some(&context));
        assert_eq!(s.title.as_deref(), Some("문맥 제목"), "the context's title stands in for none");
        let listed = list(ctx.as_ref(), A).expect("list");
        assert_eq!(listed[0].to_json()["context"]["id"], CONTEXT_CANARY);
        assert_eq!(load_start(ctx.as_ref(), A, "conv_1").expect("load").instructions, start.instructions);

        // Not in clear in any file the store wrote — the database, its journal, anything beside it.
        let mut stack = vec![ctx.dir().to_path_buf()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).expect("read dir").flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                    continue;
                }
                let bytes = std::fs::read(&path).unwrap_or_default();
                for canary in [CONTEXT_CANARY, INSTRUCTIONS_CANARY] {
                    assert!(
                        !bytes.windows(canary.len()).any(|w| w == canary.as_bytes()),
                        "{canary} is in clear in {path:?}"
                    );
                }
            }
        }
    }

    /// RLY-5-60. A reload rebuilds the transcript out of `snapshot.turns` and nothing else, so an
    /// empty list there is an empty conversation on screen — while the whole exchange sits in the
    /// event table underneath.
    fn stored(seq: u64, kind: &str, payload: serde_json::Value) -> super::super::outbox::StoredEvent {
        super::super::outbox::StoredEvent {
            seq,
            generation: 1,
            kind: kind.to_string(),
            payload,
        }
    }

    #[test]
    fn a_reload_gets_the_agent_s_replies_back_out_of_the_log() {
        let events = vec![
            stored(3, "turn.started", serde_json::json!({ "turnId": "turn_1", "role": "assistant", "emittedAtMs": 10 })),
            stored(4, "conversation.delta", serde_json::json!({ "turnId": "turn_1", "channel": "assistant", "textDelta": "현재 폴더는 " })),
            // The working-out is not the transcript.
            stored(5, "conversation.delta", serde_json::json!({ "turnId": "turn_1", "channel": "tool", "textDelta": "Read · /x" })),
            stored(6, "conversation.delta", serde_json::json!({ "turnId": "turn_1", "channel": "assistant", "textDelta": "/Users/me/work 입니다." })),
            stored(7, "turn.ended", serde_json::json!({ "turnId": "turn_1", "emittedAtMs": 99 })),
        ];

        let turns = turns_of(&events);

        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].turn_id, "turn_1");
        assert_eq!(turns[0].role, "assistant");
        assert_eq!(turns[0].text, "현재 폴더는 /Users/me/work 입니다.");
        assert_eq!(turns[0].ended_at_ms, Some(99));
    }

    /// IST-86-11. A prompt that arrives while an earlier turn is still open (the CLI started that
    /// turn on its own and never closed it) gets its reply recorded under the open turn's id. The
    /// reply stays below the question: an event joins only the turn directly before it.
    #[test]
    fn a_reply_under_a_still_open_turn_stays_below_the_question_that_started_it() {
        let events = vec![
            stored(1, "turn.started", serde_json::json!({ "turnId": "turn_1", "role": "assistant" })),
            stored(2, "conversation.delta", serde_json::json!({ "turnId": "turn_1", "channel": "assistant", "textDelta": "a" })),
            stored(3, "conversation.delta", serde_json::json!({ "turnId": "cmd_2", "channel": "user", "textDelta": "계속해" })),
            stored(4, "conversation.delta", serde_json::json!({ "turnId": "turn_1", "channel": "assistant", "textDelta": "b" })),
            stored(5, "conversation.tool-call", serde_json::json!({ "turnId": "turn_1", "toolUseId": "tu_1", "name": "Bash" })),
            stored(6, "conversation.tool-result", serde_json::json!({ "turnId": "turn_1", "toolUseId": "tu_1", "ok": true })),
            stored(7, "turn.ended", serde_json::json!({ "turnId": "turn_1", "emittedAtMs": 9 })),
        ];

        let turns = turns_of(&events);

        let shape: Vec<(&str, &str)> = turns.iter().map(|t| (t.role.as_str(), t.text.as_str())).collect();
        assert_eq!(shape, vec![("assistant", "a"), ("user", "계속해"), ("assistant", "b")]);
        assert!(matches!(turns[2].parts.last(), Some(TurnPart::ToolCall { ok: Some(true), .. })));
        assert_eq!(turns[2].ended_at_ms, Some(9));
    }

    /// RLY-5-61. The question, above the answer it started. Recorded as a `user` delta under the
    /// prompt's own command id, so it is its own turn rather than part of the reply's.
    #[test]
    fn the_question_comes_back_above_the_answer() {
        let events = vec![
            stored(0, "command.accepted", serde_json::json!({ "commandId": "cmd_1" })),
            stored(1, "conversation.delta", serde_json::json!({ "turnId": "cmd_1", "channel": "user", "textDelta": "현재 폴더가 뭐야?", "emittedAtMs": 5 })),
            stored(2, "turn.started", serde_json::json!({ "turnId": "turn_1", "role": "assistant", "emittedAtMs": 10 })),
            stored(3, "conversation.delta", serde_json::json!({ "turnId": "turn_1", "channel": "assistant", "textDelta": "/Users/me 입니다." })),
            stored(4, "turn.ended", serde_json::json!({ "turnId": "turn_1", "emittedAtMs": 99 })),
        ];

        let turns = turns_of(&events);

        assert_eq!(turns.len(), 2);
        assert_eq!(turns[0].role, "user");
        assert_eq!(turns[0].text, "현재 폴더가 뭐야?");
        assert_eq!(turns[1].role, "assistant");
        assert_eq!(turns[1].text, "/Users/me 입니다.");
    }

    /// A sub-agent's text is kept in `parts` under the call that started it — never joined to the
    /// main agent's text beside it or to another sub-agent's — and is not the turn's `text`. Its
    /// calls keep their parent; the launcher keeps its mark; a report recorded under a later turn
    /// still settles the launcher.
    #[test]
    fn a_sub_agents_parts_stay_apart_and_out_of_the_answer() {
        let delta = |seq, turn: &str, text: &str, parent: Option<&str>| {
            let mut payload = serde_json::json!({ "turnId": turn, "channel": "assistant", "textDelta": text });
            if let Some(parent) = parent {
                payload["parentToolUseId"] = parent.into();
            }
            stored(seq, "conversation.delta", payload)
        };
        let events = vec![
            stored(0, "turn.started", serde_json::json!({ "turnId": "turn_1", "role": "assistant" })),
            delta(1, "turn_1", "Starting two. ", None),
            stored(2, "conversation.tool-call", serde_json::json!({ "turnId": "turn_1", "toolUseId": "tu_a", "name": "Agent", "input": { "description": "Read a" }, "subagent": true })),
            stored(3, "conversation.tool-call", serde_json::json!({ "turnId": "turn_1", "toolUseId": "tu_b", "name": "Agent", "input": { "description": "Read b" }, "subagent": true })),
            delta(4, "turn_1", "a is ", Some("tu_a")),
            delta(5, "turn_1", "alpha.", Some("tu_a")),
            delta(6, "turn_1", "b is beta.", Some("tu_b")),
            stored(7, "conversation.tool-call", serde_json::json!({ "turnId": "turn_1", "toolUseId": "tu_r", "name": "Read", "input": {}, "parentToolUseId": "tu_b" })),
            delta(8, "turn_1", "Waiting.", None),
            stored(9, "turn.ended", serde_json::json!({ "turnId": "turn_1", "outcome": "completed" })),
            stored(10, "turn.started", serde_json::json!({ "turnId": "turn_2", "role": "assistant" })),
            stored(11, "conversation.tool-result", serde_json::json!({ "turnId": "turn_2", "toolUseId": "tu_a", "ok": true, "text": "alpha" })),
            delta(12, "turn_2", "Done.", None),
        ];

        let turns = turns_of(&events);

        assert_eq!(turns[0].text, "Starting two. Waiting.", "a sub-agent's text is not the answer");
        let text = |p: &TurnPart| match p {
            TurnPart::Text { text, parent_tool_use_id } => Some((text.clone(), parent_tool_use_id.clone())),
            TurnPart::ToolCall { .. } => None,
        };
        let texts: Vec<_> = turns[0].parts.iter().filter_map(text).collect();
        assert_eq!(
            texts,
            vec![
                ("Starting two. ".to_string(), None),
                ("a is alpha.".to_string(), Some("tu_a".to_string())),
                ("b is beta.".to_string(), Some("tu_b".to_string())),
                ("Waiting.".to_string(), None),
            ]
        );
        let calls: Vec<_> = turns[0]
            .parts
            .iter()
            .filter_map(|p| match p {
                TurnPart::ToolCall { tool_use_id, subagent, parent_tool_use_id, ok, .. } => Some((tool_use_id.as_str(), *subagent, parent_tool_use_id.as_deref(), *ok)),
                TurnPart::Text { .. } => None,
            })
            .collect();
        assert_eq!(calls, vec![("tu_a", true, None, Some(true)), ("tu_b", true, None, None), ("tu_r", false, Some("tu_b"), None)]);
        let wire = serde_json::to_value(&turns[0].parts[3]).unwrap();
        assert_eq!(wire, serde_json::json!({ "kind": "text", "text": "a is alpha.", "parentToolUseId": "tu_a" }));
        assert!(serde_json::to_value(&turns[0].parts[0]).unwrap().get("parentToolUseId").is_none(), "absent when there is none");
    }

    /// The snapshot keeps a tail, so the `turn.started` that opened the oldest turn may have been
    /// cut off. Its deltas still belong to a turn.
    #[test]
    fn deltas_whose_turn_start_fell_outside_the_window_still_make_a_turn() {
        let events = vec![stored(
            0,
            "conversation.delta",
            serde_json::json!({ "turnId": "turn_old", "channel": "assistant", "textDelta": "잘렸지만 남은 말" }),
        )];

        let turns = turns_of(&events);

        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].text, "잘렸지만 남은 말");
        assert_eq!(turns[0].ended_at_ms, None, "still running as far as this window knows");
    }

    /// IST-37. The text around a tool call stays in two pieces with the call between them, and the
    /// call carries whether its result succeeded — but not the result's text.
    #[test]
    fn tool_calls_split_the_text_and_keep_their_place() {
        let events = vec![
            stored(0, "turn.started", serde_json::json!({ "turnId": "turn_1", "role": "assistant" })),
            stored(1, "conversation.delta", serde_json::json!({ "turnId": "turn_1", "channel": "assistant", "textDelta": "Template " })),
            stored(2, "conversation.delta", serde_json::json!({ "turnId": "turn_1", "channel": "assistant", "textDelta": "first:" })),
            stored(3, "conversation.tool-call", serde_json::json!({ "turnId": "turn_1", "toolUseId": "tu_1", "name": "Edit", "input": { "file_path": "/a.vue" } })),
            stored(4, "conversation.tool-result", serde_json::json!({ "turnId": "turn_1", "toolUseId": "tu_1", "ok": false, "text": "no match" })),
            stored(5, "conversation.tool-call", serde_json::json!({ "turnId": "turn_1", "toolUseId": "tu_2", "name": "Bash", "input": { "command": "ls" }, "inputTruncated": true })),
            stored(6, "conversation.delta", serde_json::json!({ "turnId": "turn_1", "channel": "assistant", "textDelta": "Now the script:" })),
            stored(7, "turn.ended", serde_json::json!({ "turnId": "turn_1" })),
        ];

        let turns = turns_of(&events);

        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].text, "Template first:Now the script:", "the old field is unchanged");
        assert_eq!(
            turns[0].parts,
            vec![
                TurnPart::Text { text: "Template first:".into(), parent_tool_use_id: None },
                TurnPart::ToolCall {
                    tool_use_id: "tu_1".into(),
                    name: "Edit".into(),
                    input: serde_json::json!({ "file_path": "/a.vue" }),
                    input_truncated: false,
                    ok: Some(false),
                    source: None,
                    subagent: false,
                    parent_tool_use_id: None,
                },
                TurnPart::ToolCall {
                    tool_use_id: "tu_2".into(),
                    name: "Bash".into(),
                    input: serde_json::json!({ "command": "ls" }),
                    input_truncated: true,
                    ok: None,
                    source: None,
                    subagent: false,
                    parent_tool_use_id: None,
                },
                TurnPart::Text { text: "Now the script:".into(), parent_tool_use_id: None },
            ]
        );
        let wire = serde_json::to_value(&turns[0].parts[1]).unwrap();
        assert_eq!(
            wire,
            serde_json::json!({ "kind": "toolCall", "toolUseId": "tu_1", "name": "Edit", "input": { "file_path": "/a.vue" }, "ok": false }),
            "no result text on the wire"
        );
    }

    /// A turn that only called tools is still a turn — live, it drew rows.
    #[test]
    fn a_turn_with_only_tool_calls_is_kept() {
        let events = vec![
            stored(0, "turn.started", serde_json::json!({ "turnId": "turn_1", "role": "assistant" })),
            stored(1, "conversation.tool-call", serde_json::json!({ "turnId": "turn_1", "toolUseId": "tu_1", "name": "Read", "input": {} })),
        ];

        let turns = turns_of(&events);

        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].parts.len(), 1);
    }

    /// A host tool's call keeps its `source`, and an ended turn carries its `outcome` — so a reload
    /// can tell the app's own tool from the runner's and a finished turn's end from a running one.
    #[test]
    fn a_tool_call_keeps_its_source_and_an_ended_turn_its_outcome() {
        let events = vec![
            stored(0, "turn.started", serde_json::json!({ "turnId": "turn_1", "role": "assistant" })),
            stored(1, "conversation.tool-call", serde_json::json!({ "turnId": "turn_1", "toolUseId": "tu_1", "name": "add_item", "input": {}, "source": "host" })),
            stored(2, "conversation.tool-call", serde_json::json!({ "turnId": "turn_1", "toolUseId": "tu_2", "name": "Read", "input": {} })),
            stored(3, "turn.ended", serde_json::json!({ "turnId": "turn_1", "outcome": "interrupted", "emittedAtMs": 9 })),
            stored(4, "turn.started", serde_json::json!({ "turnId": "turn_2", "role": "assistant" })),
            stored(5, "conversation.delta", serde_json::json!({ "turnId": "turn_2", "channel": "assistant", "textDelta": "still going" })),
        ];

        let turns = turns_of(&events);

        let sources: Vec<Option<&str>> = turns[0]
            .parts
            .iter()
            .map(|p| match p {
                TurnPart::ToolCall { source, .. } => source.as_deref(),
                TurnPart::Text { .. } => panic!("no text in this turn"),
            })
            .collect();
        assert_eq!(sources, vec![Some("host"), None]);
        assert_eq!(turns[0].outcome.as_deref(), Some("interrupted"));
        assert_eq!(turns[1].outcome, None, "absent while the turn runs");
        let wire = serde_json::to_value(&turns[1]).unwrap();
        assert!(wire.get("outcome").is_none(), "not written while absent: {wire}");
        let wire = serde_json::to_value(&turns[0].parts[1]).unwrap();
        assert!(wire.get("source").is_none(), "a runner's own tool has none: {wire}");
    }

    /// A turn that said nothing is not a bubble, and `command.*` are not turns at all.
    #[test]
    fn turns_with_no_text_and_plain_command_events_are_left_out() {
        let events = vec![
            stored(0, "command.accepted", serde_json::json!({ "commandId": "cmd_1" })),
            stored(1, "turn.started", serde_json::json!({ "turnId": "turn_quiet", "role": "assistant" })),
            stored(2, "turn.ended", serde_json::json!({ "turnId": "turn_quiet" })),
        ];

        assert!(turns_of(&events).is_empty());
    }

    #[test]
    fn the_start_arguments_round_trip_through_the_sealed_column() {
        let ctx = ctx();
        conversation(&ctx, A, "conv_1");
        save_start(ctx.as_ref(), A, "conv_1", &start()).expect("save");
        assert_eq!(load_start(ctx.as_ref(), A, "conv_1").expect("load"), start());
    }

    /// An owned conversation is its owner's only; one with no owner is the app's own
    /// account's only; a missing one is no one's.
    #[test]
    fn a_conversation_is_visible_to_its_own_account_only() {
        use super::super::origins::LOCAL_ACCOUNT;
        let ctx = ctx();
        conversation(&ctx, A, "conv_owned");
        save_start(ctx.as_ref(), A, "conv_owned", &StartMeta { principal: Some("alice".into()), ..start() }).unwrap();
        conversation(&ctx, A, "conv_legacy");
        save_start(ctx.as_ref(), A, "conv_legacy", &StartMeta { principal: None, ..start() }).unwrap();
        conversation(&ctx, A, "conv_bare");

        let sees = |conversation: &str, principal: &str| visible_to(ctx.as_ref(), A, conversation, principal).unwrap();
        assert!(sees("conv_owned", "alice"));
        assert!(!sees("conv_owned", "bob"));
        assert!(!sees("conv_owned", LOCAL_ACCOUNT));
        for legacy in ["conv_legacy", "conv_bare"] {
            assert!(sees(legacy, LOCAL_ACCOUNT), "{legacy}");
            assert!(!sees(legacy, "alice"), "{legacy}");
        }
        assert!(!sees("conv_missing", "alice"));
        assert!(!sees("conv_missing", LOCAL_ACCOUNT));
        assert!(!seen_by(Some(""), "alice") && seen_by(Some(""), LOCAL_ACCOUNT), "an empty owner is no owner");
    }

    #[test]
    fn a_conversation_without_a_start_row_reads_as_empty_rather_than_failing() {
        let ctx = ctx();
        conversation(&ctx, A, "conv_1");
        assert_eq!(
            load_start(ctx.as_ref(), A, "conv_1").expect("load"),
            StartMeta::default()
        );
    }

    #[test]
    fn the_session_join_works_in_both_directions_and_is_per_server() {
        let ctx = ctx();
        conversation(&ctx, A, "conv_1");
        conversation(&ctx, B, "conv_1");
        set_session_id(ctx.as_ref(), A, "conv_1", "sess-a").expect("set");

        assert_eq!(
            session_id(ctx.as_ref(), A, "conv_1").expect("read"),
            Some("sess-a".into())
        );
        assert_eq!(
            conversation_of_session(ctx.as_ref(), A, "sess-a").expect("read"),
            Some("conv_1".into())
        );
        // D8: the same conversation id on another server is another conversation, and its join is
        // empty even though A's is set.
        assert_eq!(session_id(ctx.as_ref(), B, "conv_1").expect("read"), None);
        assert_eq!(
            conversation_of_session(ctx.as_ref(), B, "sess-a").expect("read"),
            None
        );
        assert_eq!(
            session_joins(ctx.as_ref(), A).expect("joins"),
            vec![("conv_1".to_string(), "sess-a".to_string())]
        );
        assert!(session_joins(ctx.as_ref(), B).expect("joins").is_empty());
    }

    #[test]
    fn the_list_is_one_servers_conversations_with_their_start_arguments() {
        let ctx = ctx();
        conversation(&ctx, A, "conv_1");
        conversation(&ctx, B, "conv_other");
        save_start(ctx.as_ref(), A, "conv_1", &start()).expect("save");

        let list = list(ctx.as_ref(), A).expect("list");
        assert_eq!(list.len(), 1, "B's conversation is not A's to list");
        assert_eq!(list[0].conversation_id, "conv_1");
        assert_eq!(list[0].start.runner_id, "rnr_claude");
        assert_eq!(list[0].to_json()["model"], "sonnet");
        assert!(
            list[0].to_json().get("sessionId").is_none(),
            "the CLI session id stays app-internal"
        );
    }

    #[test]
    fn a_snapshot_of_a_conversation_this_server_does_not_have_is_none() {
        let ctx = ctx();
        conversation(&ctx, B, "conv_1");
        let ctx: Arc<dyn RuntimeContext> = ctx;
        assert!(snapshot(&ctx, A, "conv_1").expect("snapshot").is_none());
    }

    #[test]
    fn a_snapshot_states_the_start_arguments_and_the_cursor() {
        let ctx = ctx();
        conversation(&ctx, A, "conv_1");
        save_start(ctx.as_ref(), A, "conv_1", &start()).expect("save");
        let shared: Arc<dyn RuntimeContext> = ctx.clone();

        let (event, cursor) = snapshot(&shared, A, "conv_1").expect("snapshot").expect("some");
        assert_eq!(cursor, crate::runtime::outbox::CURSOR_START, "no events yet");
        let InnerEvent::ConversationSnapshot(s) = &event else {
            panic!("a snapshot event");
        };
        assert_eq!(s.workspace_id.as_deref(), Some("wks_1"));
        assert_eq!(s.revision, 1);
        assert_eq!(s.seq, 0);
        assert_eq!(s.state, "new");
        assert!(s.truncated_before_seq.is_none());
        assert!(s.history_before.is_none(), "nothing older to page in");
    }

    /// README §4.5 — an app feature's events say nothing about where the turn is. After a failure or
    /// a pending question, a feature event leaves the state the base's events give, in the snapshot
    /// and in the list, as a restart reads it; and a run of them uses up none of the snapshot's
    /// window of turns.
    #[test]
    fn a_feature_event_moves_neither_the_state_nor_the_turns() {
        use crate::runtime::feature_protocol::test_feature::{BOARD, MOVED};
        let base_event = |file: &str| -> InnerEvent {
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../protocol/fixtures").join(file);
            let mut inner = serde_json::from_str::<serde_json::Value>(&std::fs::read_to_string(path).unwrap()).unwrap()["inner"].clone();
            inner["conversationId"] = "conv_1".into();
            serde_json::from_value(inner).expect("a base event")
        };
        for (file, state) in [("runtime.error.json", "failed"), ("permission.requested.json", "awaiting_permission")] {
            let ctx = ctx();
            conversation(&ctx, A, "conv_1");
            save_start(ctx.as_ref(), A, "conv_1", &start()).expect("save");
            let shared: Arc<dyn RuntimeContext> = ctx.clone();
            let log = EventLog::new(Arc::clone(&shared));
            log.record(A, "conv_1", base_event("turn.started.json")).expect("record");
            log.record(A, "conv_1", base_event("conversation.delta.json")).expect("record");
            log.record(A, "conv_1", base_event(file)).expect("record");
            for _ in 0..=SNAPSHOT_EVENTS {
                log.record_feature(&BOARD, A, "conv_1", MOVED, serde_json::Map::new()).expect("feature event");
            }

            let (event, cursor) = snapshot(&shared, A, "conv_1").expect("snapshot").expect("some");
            let InnerEvent::ConversationSnapshot(s) = &event else { panic!("a snapshot event") };
            assert_eq!(s.state, state, "{file}");
            assert_eq!(s.turns.len(), 1, "{file}: the turn is still in the window");
            assert_eq!(cursor, SNAPSHOT_EVENTS as i64 + 3, "{file}: the cursor is past the feature's events");
            assert!(s.truncated_before_seq.is_none(), "{file}: no base event was cut");
            let listed = list(ctx.as_ref(), A).expect("list");
            assert_eq!(listed[0].state.as_deref(), Some(state), "{file}");
        }
    }

    /// A restart cleanup (or a resume) moves the conversation to a new generation, and the new
    /// generation starts with no events. The transcript read only the current one, so the dialog
    /// reopened blank while the whole exchange sat in generation 1.
    #[test]
    fn the_transcript_survives_a_generation_bump() {
        use crate::runtime::protocol::{ConversationDelta, TurnEnded, TurnStarted};
        let ctx = ctx();
        conversation(&ctx, A, "conv_1");
        save_start(ctx.as_ref(), A, "conv_1", &start()).expect("save");
        let shared: Arc<dyn RuntimeContext> = ctx.clone();
        let log = EventLog::new(Arc::clone(&shared));
        let record = |event| {
            log.record(A, "conv_1", event).expect("record");
        };
        record(InnerEvent::TurnStarted(TurnStarted {
            conversation_id: "conv_1".into(),
            generation: 0,
            seq: 0,
            emitted_at_ms: 0,
            turn_id: "turn_1".into(),
            command_id: "cmd_1".into(),
            role: "assistant".into(),
            revision: 1,
        }));
        record(InnerEvent::ConversationDelta(ConversationDelta {
            conversation_id: "conv_1".into(),
            generation: 0,
            seq: 0,
            emitted_at_ms: 0,
            turn_id: "turn_1".into(),
            channel: "assistant".into(),
            text_delta: "이전 답변".into(),
            from_app: false,
            parent_tool_use_id: None,
        }));
        record(InnerEvent::TurnEnded(TurnEnded {
            conversation_id: "conv_1".into(),
            generation: 0,
            seq: 0,
            emitted_at_ms: 0,
            turn_id: "turn_1".into(),
            command_id: "cmd_1".into(),
            outcome: "completed".into(),
            revision: 1,
            usage: None,
        }));
        turns::set_generation(ctx.as_ref(), A, "conv_1", 2).expect("bump");

        let (event, cursor) = snapshot(&shared, A, "conv_1").expect("snapshot").expect("some");
        let InnerEvent::ConversationSnapshot(s) = &event else {
            panic!("a snapshot event");
        };
        assert_eq!(s.generation, 2);
        // The cursor is still the new generation's — nothing there yet …
        assert_eq!(cursor, crate::runtime::outbox::CURSOR_START);
        // … but the conversation's transcript is not.
        assert_eq!(s.turns.len(), 1, "{:?}", s.turns);
        assert_eq!(s.turns[0].text, "이전 답변");
    }

    /// IST-26 — a conversation longer than the snapshot window can be read back to its first
    /// message by following `historyBefore`, and a turn cut by a page boundary comes back as two
    /// halves under one `turnId` that join into the whole text.
    #[test]
    fn a_long_transcript_pages_back_to_its_first_message() {
        use crate::runtime::protocol::{ConversationDelta, TurnStarted};
        let ctx = ctx();
        conversation(&ctx, A, "conv_1");
        save_start(ctx.as_ref(), A, "conv_1", &start()).expect("save");
        let shared: Arc<dyn RuntimeContext> = ctx.clone();
        let log = EventLog::new(Arc::clone(&shared));
        let delta = |turn: &str, channel: &str, text: String| {
            InnerEvent::ConversationDelta(ConversationDelta {
                conversation_id: "conv_1".into(),
                generation: 0,
                seq: 0,
                emitted_at_ms: 0,
                turn_id: turn.into(),
                channel: channel.into(),
                text_delta: text,
                from_app: false,
                parent_tool_use_id: None,
            })
        };
        log.record(A, "conv_1", delta("turn_q", "user", "첫 질문".into()))
            .expect("record");
        log.record(
            A,
            "conv_1",
            InnerEvent::TurnStarted(TurnStarted {
                conversation_id: "conv_1".into(),
                generation: 0,
                seq: 0,
                emitted_at_ms: 0,
                turn_id: "turn_a".into(),
                command_id: "cmd_1".into(),
                role: "assistant".into(),
                revision: 1,
            }),
        )
        .expect("record");
        let total = SNAPSHOT_EVENTS + 50;
        for i in 0..total {
            log.record(A, "conv_1", delta("turn_a", "assistant", format!("{i},")))
                .expect("record");
        }

        let (event, _) = snapshot(&shared, A, "conv_1").expect("snapshot").expect("some");
        let InnerEvent::ConversationSnapshot(s) = &event else {
            panic!("a snapshot event");
        };
        let mut before = s.history_before;
        assert!(before.is_some(), "the window was cut, so there is more to read");
        let mut turns = s.turns.clone();
        while let Some(cursor) = before {
            let (older, next) = history(&shared, A, "conv_1", Some(cursor))
                .expect("history")
                .expect("some");
            turns.splice(0..0, older);
            before = next;
        }

        assert_eq!(turns.first().map(|t| t.text.as_str()), Some("첫 질문"));
        let answer: String = turns
            .iter()
            .filter(|t| t.turn_id == "turn_a")
            .map(|t| t.text.as_str())
            .collect();
        let expected: String = (0..total).map(|i| format!("{i},")).collect();
        assert_eq!(answer, expected, "the halves join into the whole turn, nothing twice");
        assert!(history(&shared, B, "conv_1", None).expect("history").is_none(), "D8");
    }
    /// A page boundary never splits a call from its result or a turn from its end in what a page
    /// receives: the older page's half of a turn whose result and end were recorded on the newer
    /// page still says the call's `ok`, the turn's `endedAtMs` and its `outcome`.
    #[test]
    fn paging_never_splits_a_call_from_its_result_or_a_turn_from_its_end() {
        use crate::runtime::protocol::{ConversationDelta, ConversationToolCall, ConversationToolResult, TurnEnded, TurnStarted};
        let ctx = ctx();
        conversation(&ctx, A, "conv_1");
        save_start(ctx.as_ref(), A, "conv_1", &start()).expect("save");
        let shared: Arc<dyn RuntimeContext> = ctx.clone();
        let log = EventLog::new(Arc::clone(&shared));
        let record = |event: InnerEvent| {
            log.record(A, "conv_1", event).expect("record");
        };
        let delta = |turn: &str, channel: &str, text: String| {
            InnerEvent::ConversationDelta(ConversationDelta {
                conversation_id: "conv_1".into(), generation: 0, seq: 0, emitted_at_ms: 0,
                turn_id: turn.into(), channel: channel.into(), text_delta: text, from_app: false, parent_tool_use_id: None,
            })
        };
        record(delta("cmd_q", "user", "할 일 남겨줘".into()));
        record(InnerEvent::TurnStarted(TurnStarted {
            conversation_id: "conv_1".into(), generation: 0, seq: 0, emitted_at_ms: 0,
            turn_id: "turn_a".into(), command_id: "cmd_q".into(), role: "assistant".into(), revision: 1,
        }));
        record(InnerEvent::ConversationToolCall(ConversationToolCall {
            conversation_id: "conv_1".into(), generation: 0, seq: 0, emitted_at_ms: 0,
            turn_id: "turn_a".into(), tool_use_id: "tu_1".into(), name: "add_item".into(),
            input: serde_json::json!({ "title": "x" }), input_truncated: false, source: Some("host".into()), subagent: false, parent_tool_use_id: None,
        }));
        // Enough of the answer that the call is on the older page and its result on the newer one.
        for i in 0..SNAPSHOT_EVENTS {
            record(delta("turn_a", "assistant", format!("{i},")));
        }
        record(InnerEvent::ConversationToolResult(ConversationToolResult {
            conversation_id: "conv_1".into(), generation: 0, seq: 0, emitted_at_ms: 0,
            turn_id: "turn_a".into(), tool_use_id: "tu_1".into(), ok: true, text: "added".into(), truncated: false,
        }));
        record(InnerEvent::TurnEnded(TurnEnded {
            conversation_id: "conv_1".into(), generation: 0, seq: 0, emitted_at_ms: 0,
            turn_id: "turn_a".into(), command_id: "cmd_q".into(), outcome: "completed".into(), revision: 2, usage: None,
        }));

        let (event, _) = snapshot(&shared, A, "conv_1").expect("snapshot").expect("some");
        let InnerEvent::ConversationSnapshot(s) = &event else { panic!("a snapshot event") };
        let (older, _) = history(&shared, A, "conv_1", s.history_before).expect("history").expect("some");
        let half = older.iter().find(|t| t.turn_id == "turn_a").expect("the older half of the turn");
        let call = half.parts.iter().find_map(|p| match p {
            TurnPart::ToolCall { tool_use_id, ok, .. } if tool_use_id == "tu_1" => Some(*ok),
            _ => None,
        });
        assert_eq!(call, Some(Some(true)), "the call on the older page has its result");
        assert!(half.ended_at_ms.is_some(), "the older half knows its turn ended");
        assert_eq!(half.outcome.as_deref(), Some("completed"));
        // The newer half is unchanged: it ended there and has no call of its own.
        let newer = s.turns.iter().find(|t| t.turn_id == "turn_a").expect("the newer half");
        assert!(newer.ended_at_ms.is_some());
        assert!(newer.parts.iter().all(|p| matches!(p, TurnPart::Text { .. })));
    }

    /// Plan P4 §2.6: the tool loop's history goes with its conversation, and with nothing else's.
    #[test]
    fn removing_a_conversation_removes_its_model_history_only() {
        let ctx = ctx();
        conversation(&ctx, A, "conv_1");
        conversation(&ctx, A, "conv_2");
        {
            let storage = ctx.storage().expect("storage");
            for id in ["conv_1", "conv_2"] {
                storage
                    .conn()
                    .execute(
                        "INSERT INTO model_messages (origin, conversation_id, idx, body_blob) VALUES (?1, ?2, 0, x'00')",
                        rusqlite::params![A, id],
                    )
                    .expect("insert");
            }
        }
        assert!(remove(ctx.as_ref(), A, "conv_1").expect("remove"));
        let storage = ctx.storage().expect("storage");
        let left: Vec<String> = storage
            .conn()
            .prepare("SELECT conversation_id FROM model_messages")
            .expect("prepare")
            .query_map([], |r| r.get(0))
            .expect("query")
            .collect::<Result<_, _>>()
            .expect("rows");
        assert_eq!(left, ["conv_2"]);
    }
}
