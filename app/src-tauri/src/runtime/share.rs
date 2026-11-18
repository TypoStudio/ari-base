//! Conversation sharing (RLY-4-3b) — whether a conversation's records may be copied to its server.
//!
//! Design §7, and `desktop/protocol/README.md`'s 대화 공유 section: **원격 접근을 켰다고 기존 로컬 대화를
//! 전부 업로드하지 않는다.** Turning remote access on lets a browser elsewhere *reach* this machine;
//! it does not put anything of this machine's on the server. `conversation.share { enabled }` is the
//! separate, per-conversation decision, and an unshared conversation has no row, no event and no key
//! envelope on the server — it is absent, not filtered out of a list.
//!
//! The command goes to the app rather than the browser because the plaintext is only here. Enabling
//! means sealing the backlog with the conversation's record key and uploading it; disabling means
//! **stopping the upload first and then** asking the server to delete its copy. A browser could do
//! neither half honestly: it would be reporting a delivery as an outcome (design §8, "브라우저의 전달
//! 완료 표시는 실행 완료와 구분한다"), and it could not order the stop against the delete — reversed,
//! the next outbox drain re-uploads what was just deleted.
//!
//! ## Two keys, and which one is used here
//!
//! [`crypto::records`](crate::crypto::records) splits them (design §7.2, "통신용 세션 키와 보관 기록용
//! 키는 분리한다"):
//!
//! - the **record key** seals a stored record — one event, one snapshot — and is what this module
//!   uses. Every browser the app has wrapped that key for can open it, which is what makes a shared
//!   transcript readable by a second tab and by a browser that joins later;
//! - the **command keys** (`derive_command_keys`) seal one command and its answer. Those belong to
//!   the relayed command path in `transport::remote`, not here.
//!
//! ## What goes on the wire
//!
//! `POST /api/agent/devices/:id/events` takes `{ conversationId, seq, generation?, envelope }` and
//! stores `envelope` verbatim as an opaque string. [`SealedRecord`] is what this module puts in it:
//! the [`RecordHeader`] fields — every one of which is in the record's associated data — plus the
//! base64url ciphertext. Nothing else. The three fields beside it are the server's routing copy and
//! the browser **must** re-check them against the decrypted payload, exactly as
//! `envelope::check_inner_binding` does for a command frame (§7.1: 바깥 메타데이터를 내부와 대조한다).
//!
//! `(conversationId, generation, seq)` is the server's uniqueness key, so re-sharing a conversation
//! re-uploads the same records at the same coordinates and the server counts them as duplicates
//! rather than appending a second copy. That is why `seq`/`generation` here are the event's own
//! §4.1 numbers and not the outbox row's — the outbox counter is a delivery counter, it never
//! restarts, and using it would make every re-share a second transcript.
//!
//! ## The snapshot and the `kind`
//!
//! Enabling uploads the conversation's snapshot **and** the event backlog, which is what the README
//! asks for: the snapshot is what a browser joining a long conversation reads instead of replaying
//! every event, and the backlog is what it tails from there.
//!
//! Both are records, and a snapshot's `seq` is defined as "the highest event `seq` it covers" — the
//! same coordinate the event at that `seq` already occupies. They do not collide because `kind` is
//! part of the server's key (`(conversationId, generation, seq, kind)`, RLY-4-2) as well as of the
//! record's associated data and its nonce tag (`RecordKind::nonce_tag`, RLY-4-4). All three layers
//! had to agree for a snapshot to be uploadable at all; until they did, this module sent only the
//! backlog, because a snapshot on a colliding key would have replaced an event and lost it.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde::{Deserialize, Serialize};

use crate::crypto::records::{seal_record, RecordHeader, RecordKind};
use crate::crypto::PROTOCOL_VERSION;
use crate::storage::records as record_store;

use crate::transport::remote::DeliveryEvent;

use super::context::{RuntimeContext, RuntimeError};
use super::outbox::{EventLog, Outbox, CURSOR_START};
use super::protocol::InnerEvent;

/// One sealed record, as it travels inside the events route's `envelope` string.
///
/// The header fields are flattened rather than nested because every one of them is already in the
/// record's associated data: a reader rebuilds the AAD from these exact fields, and a nested `header`
/// object would invite rebuilding it from the JSON text instead — which is the mistake
/// `desktop/protocol/README.md` §2.1 warns about for the session envelope ("AAD 는 JSON 이 아니라 위
/// 바이트 배치에서 다시 만든다").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SealedRecord {
    #[serde(flatten)]
    pub header: RecordHeader,
    /// base64url of `ct ‖ 16-byte tag`.
    pub ciphertext: String,
}

/// Why a share command could not be carried out.
#[derive(Debug)]
pub enum ShareError {
    Runtime(RuntimeError),
    Record(record_store::RecordStoreError),
    /// The record was sealed but could not be queued — a full outbox, or a closed store. The event
    /// itself is still recorded locally; what failed is the delivery.
    Outbox(super::outbox::OutboxError),
    /// Sealing failed, which means the key material is unusable. Never becomes a plaintext upload.
    Seal,
    /// The server would not delete its copy. Sharing is already off locally and nothing more is
    /// uploaded, so the browser is told the truth: stopped here, not yet deleted there.
    Delete(String),
}

impl std::fmt::Display for ShareError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ShareError::Runtime(e) => write!(f, "{e}"),
            ShareError::Record(e) => write!(f, "{e}"),
            ShareError::Outbox(e) => write!(f, "{e}"),
            ShareError::Seal => write!(f, "기록을 봉인할 수 없습니다"),
            ShareError::Delete(why) => write!(f, "서버 사본을 지우지 못했습니다: {why}"),
        }
    }
}

impl From<RuntimeError> for ShareError {
    fn from(e: RuntimeError) -> Self {
        ShareError::Runtime(e)
    }
}

impl From<record_store::RecordStoreError> for ShareError {
    fn from(e: record_store::RecordStoreError) -> Self {
        ShareError::Record(e)
    }
}

impl From<super::outbox::OutboxError> for ShareError {
    fn from(e: super::outbox::OutboxError) -> Self {
        ShareError::Outbox(e)
    }
}

/// What `conversation.share` answers with — `command.completed.result`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShareResult {
    pub enabled: bool,
    /// How many records the backfill queued. Zero on disable, and zero on an enable that was already
    /// on — re-sharing an already-shared conversation is not a reason to queue the transcript twice.
    pub queued: u32,
    /// Whether the app asked the server to delete its copy. `false` on enable, and `false` on a
    /// disable where the app has no credential for that server — in which case the local upload has
    /// still stopped, which is the half that matters and the half only the app can do.
    pub server_delete_requested: bool,
    /// From the server's own answer to the delete. `None` when nothing was deleted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backup_retention_days: Option<u32>,
}

/// The one call this module makes to a deployment server.
///
/// A trait so the state machine can be tested without a socket — and so the one place the app uses a
/// *human* credential rather than its device signature is named rather than buried. The delete route
/// is under `requireHumanActor` (`api/src/routes/agentRoutes.js`), so it is the stored login token
/// that authenticates it, not `Relay-Device`.
pub trait ShareApi: Send + Sync {
    /// `DELETE /api/agent/relay/conversations/:id`. Answers the server's backup retention in days.
    fn delete_conversation<'a>(
        &'a self,
        deployment_id: &'a str,
        token: &'a str,
        conversation_id: &'a str,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<u32, String>> + Send + 'a>,
    >;
}

/// [`ShareApi`] over HTTPS against the deployment server.
///
/// The only call in this app that uses the **owner's** credential rather than the device signature.
/// `DELETE /api/agent/relay/conversations/:id` is under `requireHumanActor`, so a `Relay-Device`
/// header would be refused — and rightly, because deleting a conversation's server copy is the
/// owner's decision, not a machine's.
pub struct HttpShareApi;

impl ShareApi for HttpShareApi {
    fn delete_conversation<'a>(
        &'a self,
        deployment_id: &'a str,
        token: &'a str,
        conversation_id: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<u32, String>> + Send + 'a>> {
        Box::pin(async move {
            // The same rule every other call in this app follows: `http` only to loopback.
            let base = crate::auth::pairing::HttpPairingApi::base(deployment_id)
                .map_err(|e| e.to_string())?;
            let client = crate::http::builder()
                .timeout(std::time::Duration::from_secs(20))
                .build()
                .map_err(|e| e.to_string())?;
            let response = client
                .delete(format!(
                    "{base}/api/agent/relay/conversations/{conversation_id}"
                ))
                .header("Authorization", format!("Bearer {token}"))
                .send()
                .await
                .map_err(|e| e.to_string())?;
            let status = response.status().as_u16();
            if !(200..300).contains(&status) {
                // The body is not read. It is this server's error envelope and can quote what it
                // refused (design §7.1 — no plaintext business data in error paths).
                return Err(format!("HTTP {status}"));
            }
            let body: serde_json::Value = response.json().await.map_err(|e| e.to_string())?;
            Ok(body
                .get("data")
                .and_then(|d| d.get("backupRetentionDays"))
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as u32)
        })
    }
}

/// Whether this conversation's records may be copied to its server.
pub fn is_shared(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    conversation_id: &str,
) -> Result<bool, RuntimeError> {
    let storage = ctx.storage()?;
    let shared: Option<i64> = rusqlite::OptionalExtension::optional(storage.conn().query_row(
        "SELECT shared FROM conversations WHERE deployment_id = ?1 AND conversation_id = ?2",
        rusqlite::params![deployment_id, conversation_id],
        |row| row.get(0),
    ))
    .map_err(|e| {
        RuntimeError::Storage(crate::storage::StorageError::Sqlite {
            context: "read conversation share".into(),
            source: e,
        })
    })?;
    Ok(shared.unwrap_or(0) != 0)
}

fn set_shared(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    conversation_id: &str,
    shared: bool,
) -> Result<(), RuntimeError> {
    let storage = ctx.storage()?;
    storage
        .conn()
        .execute(
            "UPDATE conversations SET shared = ?3,
                    updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
             WHERE deployment_id = ?1 AND conversation_id = ?2",
            rusqlite::params![deployment_id, conversation_id, i64::from(shared)],
        )
        .map_err(|e| {
            RuntimeError::Storage(crate::storage::StorageError::Sqlite {
                context: "set conversation share".into(),
                source: e,
            })
        })?;
    Ok(())
}

/// Whether an event of this `type` may be copied to the server (RLY-5-66).
///
/// Only tool output is held back. Carrying it would be *allowed* — §7.1 counts 로그·diff·파일 내용
/// as end-to-end encrypted content, so the server would see ciphertext either way. It is left out
/// because it is the bulkiest thing a turn produces and the least use to a browser on another
/// computer: the call still travels, so a remote reader sees **what** was run, just not the file it
/// printed. The loopback reads the event log directly and is unaffected.
///
/// Both roads onto the server go through this — the live one below and `enable`'s backfill — or
/// turning sharing on would upload the very results every later event withholds.
fn travels_relayed(event_type: &str) -> bool {
    event_type != "conversation.tool-result"
}

/// Seals one already-recorded event and queues it for its server, if the conversation is shared.
///
/// Called on every recorded event, which is design §7's "이때부터 공유 중인 대화는 **직접 연결 중에도**
/// 동기화한다" — the browser being on the same machine right now is not a reason to stop syncing, as
/// the tab reading it may be somewhere else five seconds later.
///
/// Not an error when the conversation is unshared: that is the ordinary case and the answer is
/// "nothing to do", not a failure. Answers whether a record was queued.
pub fn record_event(
    ctx: &dyn RuntimeContext,
    outbox: &Outbox,
    deployment_id: &str,
    conversation_id: &str,
    generation: u32,
    seq: u64,
    event: &InnerEvent,
) -> Result<bool, ShareError> {
    if !is_shared(ctx, deployment_id, conversation_id)? {
        return Ok(false);
    }
    if !travels_relayed(event.type_name()) {
        return Ok(false);
    }
    let plaintext = serde_json::to_vec(event).map_err(|_| ShareError::Seal)?;
    queue_record(
        ctx,
        outbox,
        deployment_id,
        conversation_id,
        generation,
        seq,
        RecordKind::Event,
        &plaintext,
    )?;
    Ok(true)
}

/// Seals `plaintext` as this conversation's record at `(generation, seq)` and puts it in the outbox.
///
/// Public because the relayed command path uses it for a command outcome: an outcome *is* an event of
/// that conversation, and a browser that was not holding the ack's HTTP response has nowhere else to
/// read it.
pub fn queue_record(
    ctx: &dyn RuntimeContext,
    outbox: &Outbox,
    deployment_id: &str,
    conversation_id: &str,
    generation: u32,
    seq: u64,
    kind: RecordKind,
    plaintext: &[u8],
) -> Result<(), ShareError> {
    let now_iso = now_iso(ctx);
    let key = {
        let storage = ctx.storage()?;
        record_store::current_key(&storage, deployment_id, conversation_id, &now_iso)?
    };

    let header = RecordHeader {
        protocol_version: PROTOCOL_VERSION,
        deployment_id: deployment_id.to_string(),
        conversation_id: conversation_id.to_string(),
        key_generation: key.key_generation,
        seq,
        kind,
    };
    let ciphertext = seal_record(&key.key, &header, plaintext).map_err(|_| ShareError::Seal)?;
    let record = SealedRecord {
        header,
        ciphertext: URL_SAFE_NO_PAD.encode(&ciphertext),
    };

    // The delivery metadata the events route carries beside the envelope. `generation` is the
    // **execution** generation (§4.1), not the key generation: it and `seq` together are §4.3's
    // cursor, and they are what keeps a generation bump — which restarts `seq` at 0 — from colliding
    // with the previous run's events in the server's `(conversationId, generation, seq)` key.
    // The row is the delivery item itself, so the drain reads it back with no translation step —
    // see [`DeliveryEvent`]. `seq`/`generation` are the record's own §4.1 numbers, which is what makes
    // the server's `(conversationId, generation, seq, kind)` key idempotent across a re-share.
    //
    // `kind` travels beside the envelope as well as inside it. Inside is what makes it authenticated
    // — it is in the associated data and it picks the nonce tag; outside is what keeps the server's
    // key from putting a snapshot on top of the event at the same `seq`. The browser compares the
    // two, like every other outer field.
    let item = DeliveryEvent {
        conversation_id: conversation_id.to_string(),
        seq,
        generation,
        kind: kind.as_str().to_string(),
        envelope: serde_json::to_string(&record).map_err(|_| ShareError::Seal)?,
    };
    let bytes = serde_json::to_vec(&item).map_err(|_| ShareError::Seal)?;
    outbox.enqueue(deployment_id, &bytes)?;
    Ok(())
}

/// Turns sharing on: records the decision, then queues every event of the current generation.
///
/// The decision is written **first**. A crash between the flag and the backfill leaves a shared
/// conversation whose backlog has not gone up yet, and the next event to be recorded goes up on its
/// own — which is a gap a re-share repairs. The other order leaves a conversation whose transcript is
/// on the server and whose flag says it is private, and nothing repairs that.
pub fn enable(
    ctx: &std::sync::Arc<dyn RuntimeContext>,
    events: &EventLog,
    outbox: &Outbox,
    deployment_id: &str,
    conversation_id: &str,
) -> Result<ShareResult, ShareError> {
    let already = is_shared(ctx.as_ref(), deployment_id, conversation_id)?;
    set_shared(ctx.as_ref(), deployment_id, conversation_id, true)?;
    if already {
        // Re-sharing what is already shared queues nothing. The records are at fixed coordinates, so
        // a second upload is a no-op on the server; what it is not worth is the bytes.
        return Ok(ShareResult {
            enabled: true,
            queued: 0,
            server_delete_requested: false,
            backup_retention_days: None,
        });
    }

    // Scoped to the current execution generation, because that is what §4.3's cursor is scoped to
    // and it is what a browser attaching now will page through. Earlier generations are this app's
    // own history of a process that has ended; uploading them would put a transcript on the server
    // that no browser asks for and that the 30-day retention would then hold.
    let generation = super::turns::read(ctx.as_ref(), deployment_id, conversation_id)?
        .map(|row| row.generation)
        .unwrap_or(0);

    let mut queued = 0u32;

    // The snapshot first, so a browser that starts reading immediately has the conversation's state
    // before it has the transcript. It is a *read* of the log rather than an entry in it — the same
    // event `GET /v1/conversations/:id` answers with — so uploading it adds nothing to this app's own
    // history and re-sharing replaces it in place rather than appending a second one.
    if let Some((event, cursor)) = super::conversations::snapshot(ctx, deployment_id, conversation_id)?
    {
        let plaintext = serde_json::to_vec(&event).map_err(|_| ShareError::Seal)?;
        queue_record(
            ctx.as_ref(),
            outbox,
            deployment_id,
            conversation_id,
            generation,
            cursor.max(0) as u64,
            RecordKind::Snapshot,
            &plaintext,
        )?;
        queued += 1;
    }

    let backlog = events.events_after(deployment_id, conversation_id, generation, CURSOR_START)?;
    for stored in backlog.iter().filter(|stored| travels_relayed(&stored.kind)) {
        let plaintext = serde_json::to_vec(&stored.payload).map_err(|_| ShareError::Seal)?;
        queue_record(
            ctx.as_ref(),
            outbox,
            deployment_id,
            conversation_id,
            stored.generation,
            stored.seq,
            RecordKind::Event,
            &plaintext,
        )?;
        queued += 1;
    }

    Ok(ShareResult {
        enabled: true,
        queued,
        server_delete_requested: false,
        backup_retention_days: None,
    })
}

/// Turns sharing off: stops the upload, then asks the server to delete its copy.
///
/// That order is the whole point and it is stated twice — design §7 ("공유 해제 후에는 업로드를
/// 중단하고 서버 복사본 삭제를 요청하며") and the protocol README. Reversed, the outbox's next drain
/// re-uploads what was just deleted, and the user is told their copy is gone while it is being put
/// back.
///
/// Already-queued records are **not** pulled out of the outbox. They are records of a conversation
/// that was shared when they were written, the delete removes them from the server a moment later,
/// and reaching into a delivery queue to unsend is a race with the drain that is already running.
pub async fn disable(
    ctx: &dyn RuntimeContext,
    api: &dyn ShareApi,
    outbox: &Outbox,
    deployment_id: &str,
    conversation_id: &str,
) -> Result<ShareResult, ShareError> {
    set_shared(ctx, deployment_id, conversation_id, false)?;
    // What is already queued is taken back (RLY-5-69). The flag only stops *new* records from being
    // queued; the ones already in the outbox are uploaded whenever the remote loop next runs, which
    // may be days later — the loop only runs while 원격 접근 is on for this server. So a
    // conversation could be un-shared, the server asked to delete its copy, and then more of that
    // same conversation arrive **after** the deletion. 더 이상 공유하지 않는다 has to mean the
    // ones in the queue too.
    drop_queued(outbox, deployment_id, conversation_id)?;

    // The delete route is a human-actor route, so it needs the stored login token rather than the
    // device signature every other server call in this app uses. Without one the app has stopped
    // uploading — the half only it can do — and says plainly that it did not delete.
    // The conversation's own account (IST-75) — the one whose records these are.
    let account = super::conversations::account_of(ctx, deployment_id, conversation_id);
    let Some(token) = ctx.account_token(deployment_id, &account) else {
        return Ok(ShareResult {
            enabled: false,
            queued: 0,
            server_delete_requested: false,
            backup_retention_days: None,
        });
    };

    match api
        .delete_conversation(deployment_id, &token, conversation_id)
        .await
    {
        Ok(days) => Ok(ShareResult {
            enabled: false,
            queued: 0,
            server_delete_requested: true,
            backup_retention_days: Some(days),
        }),
        Err(why) => Err(ShareError::Delete(why)),
    }
}

/// Takes this conversation's not-yet-sent records out of the queue.
///
/// The queue is per server and holds every conversation's records together, so the rows are read
/// and matched on the `conversationId` each delivery carries beside its envelope — the same field
/// the server keys on. A row whose bytes will not parse is left alone: it belongs to nobody that
/// can be named, and the drain already discards it on its own terms.
fn drop_queued(
    outbox: &Outbox,
    deployment_id: &str,
    conversation_id: &str,
) -> Result<usize, ShareError> {
    let queued = outbox.pending(deployment_id, CURSOR_START)?;
    let mine: Vec<i64> = queued
        .iter()
        .filter(|row| {
            serde_json::from_slice::<DeliveryEvent>(&row.bytes)
                .map(|event| event.conversation_id == conversation_id)
                .unwrap_or(false)
        })
        .map(|row| row.seq)
        .collect();
    Ok(outbox.discard(deployment_id, &mine)?)
}

fn now_iso(ctx: &dyn RuntimeContext) -> String {
    chrono::DateTime::from_timestamp_millis(ctx.now_ms() as i64)
        .unwrap_or_else(chrono::Utc::now)
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::runtime::protocol::ConversationDelta;
    use crate::runtime::test_ctx::InMemoryRuntimeContext;
    use crate::runtime::turns::{self, ConversationRow};

    const A: &str = "https://issue.example-a.test";
    const CONV: &str = "conv_eBDSuDrJ2V6vMAmsykyHJg";

    struct DeletingApi {
        calls: std::sync::Mutex<Vec<(String, String, String)>>,
        answer: Result<u32, String>,
    }

    impl DeletingApi {
        fn ok() -> DeletingApi {
            DeletingApi {
                calls: std::sync::Mutex::new(Vec::new()),
                answer: Ok(30),
            }
        }

        fn refusing() -> DeletingApi {
            DeletingApi {
                calls: std::sync::Mutex::new(Vec::new()),
                answer: Err("HTTP 503".into()),
            }
        }
    }

    impl ShareApi for DeletingApi {
        fn delete_conversation<'a>(
            &'a self,
            deployment_id: &'a str,
            token: &'a str,
            conversation_id: &'a str,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<u32, String>> + Send + 'a>>
        {
            Box::pin(async move {
                self.calls.lock().unwrap().push((
                    deployment_id.to_string(),
                    token.to_string(),
                    conversation_id.to_string(),
                ));
                self.answer.clone()
            })
        }
    }

    /// The context twice: concrete, for the test's own reads, and as the `Arc<dyn RuntimeContext>`
    /// `enable` takes — it reads a snapshot, and `conversations::snapshot` needs the trait object.
    fn fixture() -> (Arc<InMemoryRuntimeContext>, Arc<dyn RuntimeContext>, EventLog, Outbox) {
        let ctx = Arc::new(InMemoryRuntimeContext::new());
        ctx.register_deployment(A);
        turns::create(
            ctx.as_ref(),
            &ConversationRow {
                deployment_id: A.into(),
                conversation_id: CONV.into(),
                kind: "issue".into(),
                project_id: None,
                issue_id: None,
                revision: 0,
                generation: 0,
            },
        )
        .expect("create conversation");
        let shared = ctx.clone() as Arc<dyn RuntimeContext>;
        let events = EventLog::new(shared.clone());
        let outbox = Outbox::new(shared.clone());
        (ctx, shared, events, outbox)
    }

    /// The terminal event a relayed command produces.
    fn completed(command_id: &str) -> InnerEvent {
        InnerEvent::CommandCompleted(crate::runtime::protocol::CommandCompleted {
            conversation_id: CONV.into(),
            generation: 0,
            seq: 0,
            emitted_at_ms: 0,
            command_id: command_id.into(),
            client_request_id: format!("req_{command_id}"),
            outcome: "ok".into(),
            revision: 0,
            result: serde_json::json!({ "ok": true }),
        })
    }

    fn delta(text: &str) -> InnerEvent {
        InnerEvent::ConversationDelta(ConversationDelta {
            conversation_id: CONV.into(),
            generation: 0,
            seq: 0,
            emitted_at_ms: 0,
            turn_id: "turn_1".into(),
            channel: "assistant".into(),
            text_delta: text.into(),
        })
    }

    fn tool_call() -> InnerEvent {
        InnerEvent::ConversationToolCall(crate::runtime::protocol::ConversationToolCall {
            conversation_id: CONV.into(),
            generation: 0,
            seq: 0,
            emitted_at_ms: 0,
            turn_id: "turn_1".into(),
            tool_use_id: "toolu_1".into(),
            name: "Read".into(),
            input: serde_json::json!({ "file_path": "/Users/x/src/main.rs" }),
            input_truncated: false,
        })
    }

    fn tool_result() -> InnerEvent {
        InnerEvent::ConversationToolResult(crate::runtime::protocol::ConversationToolResult {
            conversation_id: CONV.into(),
            generation: 0,
            seq: 0,
            emitted_at_ms: 0,
            turn_id: "turn_1".into(),
            tool_use_id: "toolu_1".into(),
            ok: true,
            text: "fn main() {}".into(),
            truncated: false,
        })
    }

    /// RLY-5-66 — 서버는 결과 생략하고 로컬은 보여지게. The call goes up so a browser elsewhere
    /// still sees what ran; the output it printed does not.
    #[test]
    fn a_tool_call_is_shared_and_its_output_is_not() {
        let (ctx, shared, events, outbox) = fixture();
        enable(&shared, &events, &outbox, A, CONV).expect("enable");
        let before = outbox.pending(A, CURSOR_START).unwrap().len();

        for event in [tool_call(), tool_result()] {
            let recorded = events.record(A, CONV, event).expect("record");
            let queued = record_event(
                ctx.as_ref(),
                &outbox,
                A,
                CONV,
                recorded.generation,
                recorded.seq,
                &recorded.event,
            )
            .expect("record_event");
            assert_eq!(
                queued,
                matches!(recorded.event, InnerEvent::ConversationToolCall(_)),
                "the call travels, the result does not"
            );
        }

        let pending = outbox.pending(A, CURSOR_START).unwrap();
        assert_eq!(pending.len(), before + 1, "one of the two was queued");
        // Both are in the local log all the same — the loopback road reads it and is unaffected.
        let logged = events
            .events_after(A, CONV, 0, CURSOR_START)
            .expect("events_after");
        assert!(logged.iter().any(|e| e.kind == "conversation.tool-result"));
    }

    /// The same rule on the other road onto the server. Filtering only the live path left the
    /// backfill free to upload every result recorded before sharing was turned on.
    #[test]
    fn enabling_leaves_recorded_tool_output_behind() {
        let (_ctx, shared, events, outbox) = fixture();
        events.record(A, CONV, delta("before")).expect("record");
        events.record(A, CONV, tool_call()).expect("record");
        events.record(A, CONV, tool_result()).expect("record");

        let result = enable(&shared, &events, &outbox, A, CONV).expect("enable");
        assert_eq!(result.queued, 3, "the snapshot, the text and the call");

        let types: Vec<String> = outbox
            .pending(A, CURSOR_START)
            .unwrap()
            .iter()
            .map(|item| {
                let delivery: DeliveryEvent = serde_json::from_slice(&item.bytes).unwrap();
                delivery.kind
            })
            .collect();
        assert_eq!(types, vec!["snapshot", "event", "event"]);
    }

    /// Design §7 — turning remote access on uploads nothing. Only this command does.
    #[test]
    fn nothing_is_queued_until_the_conversation_is_shared() {
        let (ctx, _shared, events, outbox) = fixture();
        for text in ["one", "two"] {
            events.record(A, CONV, delta(text)).expect("record");
            let queued = record_event(
                ctx.as_ref(),
                &outbox,
                A,
                CONV,
                0,
                0,
                &delta(text),
            )
            .expect("record_event");
            assert!(!queued, "unshared, so nothing goes up");
        }
        assert!(outbox.pending(A, CURSOR_START).unwrap().is_empty());
        assert!(!is_shared(ctx.as_ref(), A, CONV).unwrap());
    }

    /// Enabling queues the backlog, sealed with the conversation's record key and addressed by the
    /// event's own §4.1 coordinates.
    #[test]
    fn enabling_queues_the_backlog_sealed_with_the_record_key() {
        let (ctx, shared, events, outbox) = fixture();
        for text in ["one", "two", "three"] {
            events.record(A, CONV, delta(text)).expect("record");
        }

        let result = enable(&shared, &events, &outbox, A, CONV).expect("enable");
        assert_eq!(result.enabled, true);
        assert_eq!(result.queued, 4, "one snapshot and three events");
        assert!(is_shared(ctx.as_ref(), A, CONV).unwrap());

        let pending = outbox.pending(A, CURSOR_START).unwrap();
        assert_eq!(pending.len(), 4);

        // The snapshot first, so a browser that starts reading has the state before the transcript.
        let snapshot: DeliveryEvent = serde_json::from_slice(&pending[0].bytes).unwrap();
        assert_eq!(snapshot.kind, "snapshot", "beside the envelope, for the server's key");
        let snapshot_record: SealedRecord = serde_json::from_str(&snapshot.envelope).unwrap();
        assert_eq!(snapshot_record.header.kind, RecordKind::Snapshot, "and inside it, in the AAD");
        assert_eq!(snapshot_record.header.seq, 2, "the last event it covers");

        let first: DeliveryEvent = serde_json::from_slice(&pending[1].bytes).unwrap();
        assert_eq!(first.generation, 0, "the execution generation, for §4.3's cursor");
        assert_eq!(first.kind, "event");
        assert_eq!(first.conversation_id, CONV);
        assert_eq!(first.seq, 0);
        let record: SealedRecord = serde_json::from_str(&first.envelope).unwrap();
        assert_eq!(record.header.conversation_id, CONV);
        assert_eq!(record.header.seq, 0);
        assert_eq!(record.header.kind, RecordKind::Event);
        assert_eq!(record.header.deployment_id, A, "D8 is in the associated data");
        assert!(!record.ciphertext.is_empty());

        // The snapshot and the event at the same `seq` are two records, not one overwriting the
        // other: `kind` separates them in the nonce, in the associated data and in the server's key.
        assert_eq!(
            snapshot_record.header.seq, 2,
            "which is also the seq of the last event"
        );
        let last_event: DeliveryEvent = serde_json::from_slice(&pending[3].bytes).unwrap();
        let last_record: SealedRecord = serde_json::from_str(&last_event.envelope).unwrap();
        assert_eq!(last_record.header.seq, 2);
        assert_ne!(
            last_record.ciphertext, snapshot_record.ciphertext,
            "different nonce tags, so no reuse at one seq"
        );

        // It really is sealed with the conversation's record key — the same key `crypto::records`
        // would hand any browser an envelope for, not the session key.
        let storage = ctx.storage().unwrap();
        let key = record_store::live_key(&storage, A, CONV).unwrap().expect("a live key");
        let raw = URL_SAFE_NO_PAD.decode(&record.ciphertext).unwrap();
        let plaintext =
            crate::crypto::records::open_record(&key.key, &record.header, &raw).expect("open");
        let opened: serde_json::Value = serde_json::from_slice(&plaintext).unwrap();
        assert_eq!(opened["type"], "conversation.delta");
        assert_eq!(opened["textDelta"], "one");
    }

    /// §7 again — "이때부터 공유 중인 대화는 직접 연결 중에도 동기화한다". A shared conversation keeps
    /// syncing, and a re-share does not queue the transcript a second time.
    #[test]
    fn a_shared_conversation_keeps_syncing_and_a_re_share_queues_nothing() {
        let (ctx, shared, events, outbox) = fixture();
        events.record(A, CONV, delta("before")).expect("record");
        enable(&shared, &events, &outbox, A, CONV).expect("enable");
        assert_eq!(
            outbox.pending(A, CURSOR_START).unwrap().len(),
            2,
            "the snapshot and the one event"
        );

        let recorded = events.record(A, CONV, delta("after")).expect("record");
        let queued = record_event(
            ctx.as_ref(),
            &outbox,
            A,
            CONV,
            recorded.generation,
            recorded.seq,
            &recorded.event,
        )
        .expect("record_event");
        assert!(queued);
        assert_eq!(outbox.pending(A, CURSOR_START).unwrap().len(), 3);

        let again = enable(&shared, &events, &outbox, A, CONV).expect("enable");
        assert_eq!(again.queued, 0, "already shared");
        assert_eq!(outbox.pending(A, CURSOR_START).unwrap().len(), 3);
    }

    /// The wiring, not the helper: `CommandCore` builds its event log `with_share(outbox)`, so every
    /// event it records — a relayed command's `command.completed` included — is sealed and queued
    /// without any call site having to remember to.
    ///
    /// This is what RLY-4-5's `sendCommand` resolves from: the outcome is on the conversation's event
    /// stream because it is an event of that conversation, readable by every browser holding a key
    /// envelope rather than only by the one that happened to hold the ack's HTTP response.
    #[test]
    fn the_event_log_queues_a_shared_conversations_command_outcome_by_itself() {
        let (ctx, shared, plain_events, outbox) = fixture();
        let events = EventLog::new(ctx.clone() as Arc<dyn RuntimeContext>)
            .with_share(outbox.clone());

        // Unshared: recording changes nothing on the server.
        events
            .record(A, CONV, completed("cmd_before"))
            .expect("record");
        assert!(outbox.pending(A, CURSOR_START).unwrap().is_empty());

        enable(&shared, &plain_events, &outbox, A, CONV).expect("enable");
        let backlog = outbox.pending(A, CURSOR_START).unwrap().len();

        // Shared: the next outcome goes up on its own.
        let recorded = events
            .record(A, CONV, completed("cmd_after"))
            .expect("record");
        let pending = outbox.pending(A, CURSOR_START).unwrap();
        assert_eq!(pending.len(), backlog + 1, "the outcome was queued");

        let queued: DeliveryEvent =
            serde_json::from_slice(&pending.last().unwrap().bytes).unwrap();
        let record: SealedRecord = serde_json::from_str(&queued.envelope).unwrap();
        assert_eq!(record.header.seq, recorded.seq, "at the event's own §4.1 seq");
        assert_eq!(queued.generation, recorded.generation);
        assert_eq!(queued.kind, "event");

        let storage = ctx.storage().unwrap();
        let key = record_store::live_key(&storage, A, CONV).unwrap().expect("a live key");
        let raw = URL_SAFE_NO_PAD.decode(&record.ciphertext).unwrap();
        let opened: serde_json::Value = serde_json::from_slice(
            &crate::crypto::records::open_record(&key.key, &record.header, &raw).expect("open"),
        )
        .unwrap();
        assert_eq!(opened["type"], "command.completed");
        assert_eq!(opened["commandId"], "cmd_after");
    }

    /// RLY-5-69. Turning sharing off used to leave the backlog in the queue, and the queue is only
    /// drained while 원격 접근 is on for that server — which can be days later. The conversation
    /// would then arrive at the server **after** the app had asked it to delete its copy.
    #[tokio::test]
    async fn disabling_takes_back_what_is_still_queued() {
        let (ctx, shared, events, outbox) = fixture();
        for text in ["one", "two"] {
            events.record(A, CONV, delta(text)).expect("record");
        }
        enable(&shared, &events, &outbox, A, CONV).expect("enable");
        assert!(
            outbox.pending(A, CURSOR_START).unwrap().len() >= 3,
            "the snapshot and both events are waiting"
        );

        let api = DeletingApi::ok();
        disable(ctx.as_ref(), &api, &outbox, A, CONV).await.expect("disable");

        assert!(
            outbox.pending(A, CURSOR_START).unwrap().is_empty(),
            "nothing of this conversation is left to upload"
        );
        // The local record is untouched — un-sharing is about the server's copy, and the loopback
        // reads the event log.
        assert_eq!(
            events.events_after(A, CONV, 0, CURSOR_START).unwrap().len(),
            2
        );
    }

    /// Negative control for the sweep above: another conversation's records are not this one's to
    /// take back. The queue is per **server** and holds every conversation together.
    #[tokio::test]
    async fn un_sharing_one_conversation_leaves_another_queued() {
        let (ctx, shared, events, outbox) = fixture();
        const OTHER: &str = "conv_9TBEMHXhTwmrPAXSRnWUEQ";
        turns::create(
            ctx.as_ref(),
            &ConversationRow {
                deployment_id: A.into(),
                conversation_id: OTHER.into(),
                kind: "issue".into(),
                project_id: None,
                issue_id: None,
                revision: 0,
                generation: 0,
            },
        )
        .expect("second conversation");

        events.record(A, CONV, delta("mine")).expect("record");
        enable(&shared, &events, &outbox, A, CONV).expect("enable");
        enable(&shared, &events, &outbox, A, OTHER).expect("enable other");
        let other_queued = outbox
            .pending(A, CURSOR_START)
            .unwrap()
            .iter()
            .filter(|row| {
                serde_json::from_slice::<DeliveryEvent>(&row.bytes)
                    .map(|event| event.conversation_id == OTHER)
                    .unwrap_or(false)
            })
            .count();
        assert!(other_queued > 0, "the other conversation has something waiting");

        let api = DeletingApi::ok();
        disable(ctx.as_ref(), &api, &outbox, A, CONV).await.expect("disable");

        let left = outbox.pending(A, CURSOR_START).unwrap();
        assert_eq!(left.len(), other_queued, "only the un-shared one was removed");
        for row in &left {
            let event: DeliveryEvent = serde_json::from_slice(&row.bytes).unwrap();
            assert_eq!(event.conversation_id, OTHER);
        }
    }

    /// Disabling stops the upload first and only then asks the server to delete — and the retention
    /// the server answers with is what reaches the browser.
    #[tokio::test]
    async fn disabling_stops_the_upload_before_it_asks_the_server_to_delete() {
        let (ctx, shared, events, outbox) = fixture();
        events.record(A, CONV, delta("one")).expect("record");
        enable(&shared, &events, &outbox, A, CONV).expect("enable");
        // The conversation's own account's credential (IST-75).
        crate::runtime::conversations::set_account(ctx.as_ref(), A, CONV, "u_alice")
            .expect("account");
        crate::storage::secrets::SecretStore::put(
            ctx.secret_store(),
            crate::storage::secrets::SecretScope::Deployment(A),
            &format!("{}/u_alice", crate::storage::secrets::NAME_LOGIN_TOKEN),
            "itk_tid_secret",
        )
        .expect("store a login token");

        let api = DeletingApi::ok();
        let result = disable(ctx.as_ref(), &api, &outbox, A, CONV).await.expect("disable");
        assert_eq!(result.enabled, false);
        assert!(result.server_delete_requested);
        assert_eq!(result.backup_retention_days, Some(30));
        assert_eq!(
            api.calls.lock().unwrap().as_slice(),
            &[(A.to_string(), "itk_tid_secret".to_string(), CONV.to_string())]
        );

        // The flag was already off when the delete went out, so a drain that runs during it adds
        // nothing behind the server's back.
        assert!(!is_shared(ctx.as_ref(), A, CONV).unwrap());
        let recorded = events.record(A, CONV, delta("after")).expect("record");
        let queued = record_event(
            ctx.as_ref(),
            &outbox,
            A,
            CONV,
            recorded.generation,
            recorded.seq,
            &recorded.event,
        )
        .expect("record_event");
        assert!(!queued, "nothing new is uploaded once sharing is off");
    }

    /// No credential for that server: the upload still stops — the half only the app can do — and the
    /// answer says plainly that the server copy was not deleted rather than claiming it was.
    #[tokio::test]
    async fn without_a_login_token_the_upload_stops_and_the_answer_says_so() {
        let (ctx, shared, events, outbox) = fixture();
        enable(&shared, &events, &outbox, A, CONV).expect("enable");

        let api = DeletingApi::ok();
        let result = disable(ctx.as_ref(), &api, &outbox, A, CONV).await.expect("disable");
        assert_eq!(result.enabled, false);
        assert!(!result.server_delete_requested);
        assert_eq!(result.backup_retention_days, None);
        assert!(api.calls.lock().unwrap().is_empty(), "nothing was called");
        assert!(!is_shared(ctx.as_ref(), A, CONV).unwrap(), "but sharing is off");
    }

    /// A server that will not delete is an error the browser has to see — but sharing is off here
    /// either way, so the upload has stopped whatever the server says.
    #[tokio::test]
    async fn a_refused_delete_is_reported_and_still_leaves_sharing_off() {
        let (ctx, shared, events, outbox) = fixture();
        enable(&shared, &events, &outbox, A, CONV).expect("enable");
        // The conversation's own account's credential (IST-75).
        crate::runtime::conversations::set_account(ctx.as_ref(), A, CONV, "u_alice")
            .expect("account");
        crate::storage::secrets::SecretStore::put(
            ctx.secret_store(),
            crate::storage::secrets::SecretScope::Deployment(A),
            &format!("{}/u_alice", crate::storage::secrets::NAME_LOGIN_TOKEN),
            "itk_tid_secret",
        )
        .expect("store a login token");

        let api = DeletingApi::refusing();
        let error = disable(ctx.as_ref(), &api, &outbox, A, CONV).await.unwrap_err();
        assert!(matches!(error, ShareError::Delete(_)));
        assert!(!is_shared(ctx.as_ref(), A, CONV).unwrap());
    }
}
