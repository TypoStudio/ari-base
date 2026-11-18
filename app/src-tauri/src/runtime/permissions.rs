//! The permission table (RLY-2-7) — opaque ids out, the CLI's own request id in.
//!
//! Design §8: "로컬 도구 권한은 원본 요청·해시·턴·세대·만료·허용 선택지를 앱이 다시 검증한다.
//! 첫 응답만 적용하고 다른 탭에는 결정 상태를 전달한다. … 브라우저를 닫아도 승인은 대기하며 만료
//! 시 거부된다."
//!
//! ## Why the CLI's request id never leaves this table
//!
//! §4.2 is explicit — "CLI 원본 요청 ID 는 앱 내부에만 둔다" — and §1 gives the browser a
//! `perm_` + 22 char opaque id instead. The reason is that the CLI's id is a *capability*: whoever
//! holds it can answer the agent's control request directly, and the agent has no way to tell that
//! answer apart from the app's. So the id is sealed into `internal_ref_blob` (migration v3), and
//! the only thing that can turn a `perm_…` back into it is [`PermissionTable::internal_ref`],
//! which is reached only after the decision has already been claimed.
//!
//! ## First answer wins, and it is the database that decides
//!
//! §3.3 settles a permission race with "첫 응답만 적용" rather than with `expectedRevision`. Two
//! tabs answering at once is the ordinary case, not the exotic one, so the claim is a conditional
//! `UPDATE … WHERE decision IS NULL` — one statement, so the loser sees zero rows changed and is
//! told `permission_already_decided`. Checking and then writing would leave a window where both
//! tabs read "undecided".

use std::sync::Arc;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use rand_core::{OsRng, RngCore};
use rusqlite::OptionalExtension;
use sha2::{Digest, Sha256};

use super::context::{RuntimeContext, RuntimeError};
use super::outbox::EventLog;
use super::protocol::{reject, Decision, InnerEvent, PermissionDecided, PermissionOption, PermissionRequested};

/// The table name, as used for the blob AAD. Must match the schema.
const PERMISSIONS_TABLE: &str = "permissions";

/// Appended to the row's key for `questions_blob`, so it seals under different associated data than
/// `internal_ref_blob` in the same row and neither blob can be read back as the other.
const QUESTIONS_AAD_PART: &str = "questions";

/// `permissionId`'s prefix (§1).
const PERMISSION_ID_PREFIX: &str = "perm_";

/// `decidedBy` on the `permission.decided` that closes a prompt nobody can answer any more.
pub const DECIDED_BY_CLOSED: &str = "closed";

/// Why a `permission.respond` was refused. Each maps to one `command.rejected.code`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermissionError {
    /// No such prompt under `(deployment, conversation)`. One answer for "never existed", "another
    /// conversation's" and "another server's" — telling them apart is a probe (D8).
    NotFound,
    /// §3.3 — someone else answered first.
    AlreadyDecided,
    /// The echoed `requestHash` or `turnId` is not the one the prompt was raised with.
    Mismatch,
    /// The chosen `optionId` is not one of the offered ones.
    OptionUnknown,
    /// The prompt needs this computer's own dialog (RLY-4-7, design §8's last line). No browser can
    /// answer it — not a relayed one, and not a loopback one either: the point of the question is
    /// that the person at this machine agreed.
    NativeOnly,
    Storage(String),
}

impl PermissionError {
    pub fn code(&self) -> &'static str {
        match self {
            PermissionError::NotFound => reject::PERMISSION_NOT_FOUND,
            PermissionError::AlreadyDecided => reject::PERMISSION_ALREADY_DECIDED,
            PermissionError::Mismatch => reject::PERMISSION_REQUEST_MISMATCH,
            PermissionError::OptionUnknown => reject::PERMISSION_OPTION_UNKNOWN,
            PermissionError::NativeOnly => reject::NATIVE_CONFIRM_REQUIRED,
            PermissionError::Storage(_) => reject::STORAGE_UNAVAILABLE,
        }
    }

    /// The text that travels in `command.rejected.message`. No ids and no tool arguments: a
    /// refusal is read by a page, and design §7.1 keeps business data out of one.
    pub fn message(&self) -> String {
        match self {
            PermissionError::NotFound => "이 권한 요청을 찾을 수 없습니다.".into(),
            PermissionError::AlreadyDecided => "이 권한 요청은 이미 처리되었습니다.".into(),
            PermissionError::Mismatch => "권한 요청의 내용이 달라졌습니다. 다시 확인해 주세요.".into(),
            PermissionError::OptionUnknown => "제시되지 않은 선택지입니다.".into(),
            PermissionError::NativeOnly => {
                "대상 컴퓨터에서 확인해야 하는 요청입니다. 원격으로 승인할 수 없습니다.".into()
            }
            PermissionError::Storage(e) => e.clone(),
        }
    }
}

impl std::fmt::Display for PermissionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.code())
    }
}

impl From<RuntimeError> for PermissionError {
    fn from(e: RuntimeError) -> Self {
        PermissionError::Storage(e.to_string())
    }
}

/// One prompt the CLI raised, on its way into the table.
#[derive(Debug, Clone)]
pub struct RaisedPermission {
    /// The turn this prompt belongs to, when the runtime knows one. Empty means "not tracked", and
    /// then the turn is not re-verified on the way back — a check that compares against nothing
    /// would refuse every honest answer.
    pub turn_id: String,
    pub tool_name: String,
    pub summary: String,
    pub options: Vec<PermissionOption>,
    /// The CLI's own JSON-RPC request id. Sealed; never sent.
    pub internal_ref: serde_json::Value,
    /// What `requestHash` is taken over — the original request as the runtime received it.
    pub request: serde_json::Value,
    /// This prompt can only be answered at this computer (RLY-4-7).
    ///
    /// Design §8's last line — "대상 컴퓨터의 네이티브 확인이 필요한 동작은 원격 승인으로 우회하지
    /// 않는다" — is a statement about the *question*, not about the transport, so it is recorded with
    /// the question rather than decided by whoever reads it later. A browser is told (the flag rides
    /// on `permission.requested` and on the snapshot record) and draws no approve button; the answer
    /// comes from this machine's own dialog, which arrives through `claim_by_internal_ref`.
    ///
    /// Hiding the button is not the enforcement — [`decide`](PermissionTable::decide) refuses every
    /// `permission.respond` for such a prompt with `native_confirm_required`, because a UI rule can
    /// be skipped by sending the frame directly. The app's own answer is unaffected: it arrives
    /// through [`claim_by_internal_ref`](PermissionTable::claim_by_internal_ref), not as a command.
    pub native: bool,
}

/// One waiting prompt as [`pending_records`](PermissionTable::pending_records) reads it back.
///
/// The same seven values `permission.requested` put on the wire — which is why it converts straight
/// into [`protocol::PendingPermission`](super::protocol::PendingPermission) and carries nothing
/// this table holds privately.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingRecord {
    pub permission_id: String,
    pub turn_id: String,
    pub request_hash: String,
    pub tool_name: String,
    pub summary: String,
    pub options: Vec<PermissionOption>,
    /// Always `0` from this app — a prompt waits until it is answered or closed (IST-22). Kept on
    /// the wire because the browser reads `0` as "no expiry".
    pub expires_at_ms: u64,
    /// Answerable only at this computer — see [`RaisedPermission::native`].
    pub native: bool,
    /// `AskUserQuestion`'s choices, when the prompt is one.
    pub questions: Option<serde_json::Value>,
}

/// A claimed decision, on its way to the CLI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Claimed {
    pub permission_id: String,
    pub turn_id: String,
    pub option_id: String,
    pub decision: Decision,
}

/// `permissions`, keyed by `(deploymentId, permissionId)` and always read with the conversation.
#[derive(Clone)]
pub struct PermissionTable {
    ctx: Arc<dyn RuntimeContext>,
}

impl PermissionTable {
    pub fn new(ctx: Arc<dyn RuntimeContext>) -> PermissionTable {
        PermissionTable { ctx }
    }

    /// Records a prompt and returns the `permission.requested` event for it.
    ///
    /// The event carries the opaque id, the hash and the offered options — and nothing else of the
    /// original request (§4.2).
    ///
    /// No expiry (IST-22). An expiry was only ever checked when an answer arrived, and nothing handed
    /// an expired prompt back to the CLI as a refusal — so a late answer was refused while the CLI
    /// kept waiting, and the conversation stalled for good. A prompt now waits until it is answered,
    /// or until [`close_pending`](PermissionTable::close_pending) closes it because the turn or the
    /// process behind it is gone. `expiresAtMs` stays on the wire as `0`, which browsers read as
    /// "no expiry". The caller records it through [`EventLog`], which is
    /// what gives it a `seq` and hands it to every attached tab.
    pub fn raise(
        &self,
        deployment_id: &str,
        conversation_id: &str,
        raised: RaisedPermission,
    ) -> Result<InnerEvent, RuntimeError> {
        let permission_id = opaque_id();
        let request_hash = hash_request(&raised.request);
        let expires_at_ms: u64 = 0;
        let options_json = serde_json::to_string(&raised.options).unwrap_or_else(|_| "[]".into());
        let internal = serde_json::to_vec(&raised.internal_ref).unwrap_or_else(|_| b"null".to_vec());
        // Only `AskUserQuestion` has these; every other prompt is an allow/deny on its options.
        let questions = raised
            .request
            .get("questions")
            .filter(|q| q.is_array())
            .cloned();

        {
            let storage = self.ctx.storage()?;
            let blob = storage.encrypt_blob(
                PERMISSIONS_TABLE,
                &[deployment_id, &permission_id],
                &internal,
            )?;
            let questions_blob = match &questions {
                Some(q) => Some(storage.encrypt_blob(
                    PERMISSIONS_TABLE,
                    &[deployment_id, &permission_id, QUESTIONS_AAD_PART],
                    &serde_json::to_vec(q).unwrap_or_else(|_| b"null".to_vec()),
                )?),
                None => None,
            };
            storage
                .conn()
                .execute(
                    "INSERT INTO permissions
                         (deployment_id, conversation_id, permission_id, request_hash, options_json,
                          decision, expires_at, turn_id, internal_ref_blob, option_id,
                          expires_at_ms, decided_at, tool_name, summary, native, questions_blob)
                     VALUES (?1, ?2, ?3, ?4, ?5, NULL, NULL, ?6, ?7, NULL, ?8, NULL, ?9, ?10, ?11, ?12)",
                    rusqlite::params![
                        deployment_id,
                        conversation_id,
                        permission_id,
                        request_hash,
                        options_json,
                        raised.turn_id,
                        blob,
                        expires_at_ms as i64,
                        raised.tool_name,
                        raised.summary,
                        raised.native as i64,
                        questions_blob,
                    ],
                )
                .map_err(|e| sql("insert permission", e))?;
        }

        Ok(InnerEvent::PermissionRequested(PermissionRequested {
            conversation_id: conversation_id.to_string(),
            generation: 0,
            seq: 0,
            emitted_at_ms: 0,
            permission_id,
            turn_id: raised.turn_id,
            request_hash,
            tool_name: raised.tool_name,
            summary: raised.summary,
            options: raised.options,
            expires_at_ms,
            native: raised.native,
            questions,
        }))
    }

    /// The open prompts of one conversation — §4.2's `pendingPermissionIds`.
    pub fn pending(
        &self,
        deployment_id: &str,
        conversation_id: &str,
    ) -> Result<Vec<String>, RuntimeError> {
        let storage = self.ctx.storage()?;
        let mut stmt = storage
            .conn()
            .prepare(
                "SELECT permission_id FROM permissions
                  WHERE deployment_id = ?1 AND conversation_id = ?2 AND decision IS NULL
                  ORDER BY rowid",
            )
            .map_err(|e| sql("prepare pending permissions", e))?;
        let rows = stmt
            .query_map(
                rusqlite::params![deployment_id, conversation_id],
                |row| row.get::<_, String>(0),
            )
            .map_err(|e| sql("read pending permissions", e))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| sql("read pending permissions", e))?;
        Ok(rows)
    }

    /// The same open prompts as [`pending`](PermissionTable::pending), as whole records
    /// (RLY-3-11, D-8).
    ///
    /// This is what closes the defect. The ids alone told a browser *that* something was waiting and
    /// gave it nothing to draw or to echo back, and the detail only ever existed on the
    /// `permission.requested` event — which a tab that opened afterwards never received. The table
    /// is the durable copy, so it answers from here and `conversation.snapshot` carries it.
    ///
    /// `internal_ref_blob` is deliberately not read: §4.2 keeps the CLI's own request id inside the
    /// app, and a function whose answer goes on the wire must not be able to reach it.
    pub fn pending_records(
        &self,
        deployment_id: &str,
        conversation_id: &str,
    ) -> Result<Vec<PendingRecord>, RuntimeError> {
        let storage = self.ctx.storage()?;
        let mut stmt = storage
            .conn()
            .prepare(
                "SELECT permission_id, turn_id, request_hash, tool_name, summary, options_json,
                        native, questions_blob
                   FROM permissions
                  WHERE deployment_id = ?1 AND conversation_id = ?2 AND decision IS NULL
                  ORDER BY rowid",
            )
            .map_err(|e| sql("prepare pending permission records", e))?;
        let rows = stmt
            .query_map(
                rusqlite::params![deployment_id, conversation_id],
                |row| {
                    let options: String = row.get(5)?;
                    Ok((PendingRecord {
                        permission_id: row.get(0)?,
                        turn_id: row.get(1)?,
                        request_hash: row.get(2)?,
                        tool_name: row.get(3)?,
                        summary: row.get(4)?,
                        // A row whose `options_json` cannot be read answers with no choices rather
                        // than failing the whole snapshot: the prompt is still worth showing, and
                        // the answer would be refused by `decide` anyway.
                        options: serde_json::from_str(&options).unwrap_or_default(),
                        // Rows written before IST-22 still hold an expiry; it no longer means
                        // anything, and a stale number would draw the prompt as closed.
                        expires_at_ms: 0,
                        native: row.get::<_, i64>(6)? != 0,
                        questions: None,
                    }, row.get::<_, Option<Vec<u8>>>(7)?))
                },
            )
            .map_err(|e| sql("read pending permission records", e))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| sql("read pending permission records", e))?;
        // Opened after the rows are read: the blob is keyed by the row, and a question that cannot
        // be opened leaves the prompt as an allow/deny rather than failing the whole snapshot.
        Ok(rows
            .into_iter()
            .map(|(mut record, blob)| {
                record.questions = blob.and_then(|blob| {
                    storage
                        .decrypt_blob(
                            PERMISSIONS_TABLE,
                            &[deployment_id, &record.permission_id, QUESTIONS_AAD_PART],
                            &blob,
                        )
                        .ok()
                        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                });
                record
            })
            .collect())
    }

    /// §5 step 9 for a `permission.respond`, and the claim that makes it the first answer.
    ///
    /// Every check design §8 lists except the generation, which the command core has already
    /// gated (`GenerationRule::Exact`) before this is reached.
    pub fn decide(
        &self,
        deployment_id: &str,
        conversation_id: &str,
        permission_id: &str,
        request_hash: &str,
        turn_id: &str,
        option_id: &str,
        decision: Decision,
    ) -> Result<Claimed, PermissionError> {
        let storage = self.ctx.storage()?;
        let conn = storage.conn();

        let row: Option<(String, String, String, Option<String>, i64)> = conn
            .query_row(
                "SELECT turn_id, request_hash, options_json, decision, native
                   FROM permissions
                  WHERE deployment_id = ?1 AND conversation_id = ?2 AND permission_id = ?3",
                rusqlite::params![deployment_id, conversation_id, permission_id],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                },
            )
            .optional()
            .map_err(|e| PermissionError::Storage(sql("read permission", e).to_string()))?;

        let Some((stored_turn, stored_hash, options_json, stored_decision, native)) = row else {
            return Err(PermissionError::NotFound);
        };
        if stored_decision.is_some() {
            return Err(PermissionError::AlreadyDecided);
        }
        if stored_hash != request_hash {
            return Err(PermissionError::Mismatch);
        }
        // An untracked turn (empty) compares against nothing, so it is not compared.
        if !stored_turn.is_empty() && stored_turn != turn_id {
            return Err(PermissionError::Mismatch);
        }
        let options: Vec<PermissionOption> =
            serde_json::from_str(&options_json).unwrap_or_default();
        if !options.iter().any(|o| o.option_id == option_id) {
            return Err(PermissionError::OptionUnknown);
        }
        // RLY-4-7, design §8's last line. Last of the checks and not first: an altered answer
        // is refused for what is actually wrong with it, and a native prompt is only reached by an answer that was otherwise correct. The refusal is the same for loopback and relay —
        // "원격으로 우회하지 않는다" is about the question, and no browser is the machine's own dialog.
        if native != 0 {
            return Err(PermissionError::NativeOnly);
        }

        // The claim. One statement, so two tabs cannot both read "undecided" and both write.
        let changed = conn
            .execute(
                "UPDATE permissions
                    SET decision = ?4, option_id = ?5,
                        decided_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
                  WHERE deployment_id = ?1 AND conversation_id = ?2 AND permission_id = ?3
                    AND decision IS NULL",
                rusqlite::params![
                    deployment_id,
                    conversation_id,
                    permission_id,
                    decision_str(decision),
                    option_id,
                ],
            )
            .map_err(|e| PermissionError::Storage(sql("claim permission", e).to_string()))?;
        if changed == 0 {
            return Err(PermissionError::AlreadyDecided);
        }

        Ok(Claimed {
            permission_id: permission_id.to_string(),
            turn_id: stored_turn,
            option_id: option_id.to_string(),
            decision,
        })
    }

    /// The CLI's own request id for a prompt. The one place the opaque id is mapped back.
    pub fn internal_ref(
        &self,
        deployment_id: &str,
        conversation_id: &str,
        permission_id: &str,
    ) -> Result<Option<serde_json::Value>, RuntimeError> {
        let storage = self.ctx.storage()?;
        let blob: Option<Option<Vec<u8>>> = storage
            .conn()
            .query_row(
                "SELECT internal_ref_blob FROM permissions
                  WHERE deployment_id = ?1 AND conversation_id = ?2 AND permission_id = ?3",
                rusqlite::params![deployment_id, conversation_id, permission_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| sql("read permission ref", e))?;
        let Some(Some(blob)) = blob else {
            return Ok(None);
        };
        let bytes = storage.decrypt_blob(
            PERMISSIONS_TABLE,
            &[deployment_id, permission_id],
            &blob,
        )?;
        Ok(serde_json::from_slice(&bytes).ok())
    }

    /// Claims the open prompt whose CLI request id is `internal_ref`, for a decision that was taken
    /// at this machine rather than through a `permission.respond`.
    ///
    /// `Ok(None)` covers both "no such prompt" and "already decided", which is what stops one
    /// decision from being announced twice: an answer that came through a command has already
    /// claimed the row by the time the runtime's own "resolved" event arrives.
    ///
    /// The lookup decrypts the open rows of one conversation, because the sealed column cannot be
    /// compared in SQL. That is a handful of rows — a CLI blocks on one prompt at a time — and the
    /// alternative is storing the CLI's id in the clear, which §4.2 forbids.
    pub fn claim_by_internal_ref(
        &self,
        deployment_id: &str,
        conversation_id: &str,
        internal_ref: &serde_json::Value,
    ) -> Result<Option<Claimed>, RuntimeError> {
        let open = self.pending(deployment_id, conversation_id)?;
        for permission_id in open {
            let stored = self.internal_ref(deployment_id, conversation_id, &permission_id)?;
            if stored.as_ref() != Some(internal_ref) {
                continue;
            }
            let (turn_id, option_id) = {
                let storage = self.ctx.storage()?;
                let row: (String, String) = storage
                    .conn()
                    .query_row(
                        "SELECT turn_id, options_json FROM permissions
                          WHERE deployment_id = ?1 AND conversation_id = ?2 AND permission_id = ?3",
                        rusqlite::params![deployment_id, conversation_id, permission_id],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .map_err(|e| sql("read permission", e))?;
                let options: Vec<PermissionOption> =
                    serde_json::from_str(&row.1).unwrap_or_default();
                // The app answered; which option it picked is not in the runtime's "resolved"
                // event, so the record says only that it was answered. `allow` is the first
                // offered option, and the decision the browser is told is what the CLI was
                // actually sent — the app's own dialog is the one that sent it.
                let option_id = options
                    .first()
                    .map(|o| o.option_id.clone())
                    .unwrap_or_else(|| "allow".to_string());
                (row.0, option_id)
            };

            let storage = self.ctx.storage()?;
            let changed = storage
                .conn()
                .execute(
                    "UPDATE permissions
                        SET decision = 'allow', option_id = ?4,
                            decided_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
                      WHERE deployment_id = ?1 AND conversation_id = ?2 AND permission_id = ?3
                        AND decision IS NULL",
                    rusqlite::params![deployment_id, conversation_id, permission_id, option_id],
                )
                .map_err(|e| sql("claim permission locally", e))?;
            if changed == 0 {
                return Ok(None);
            }
            return Ok(Some(Claimed {
                permission_id,
                turn_id,
                option_id,
                decision: Decision::Allow,
            }));
        }
        Ok(None)
    }

    /// Closes every open prompt of one conversation as refused, and returns what was closed.
    ///
    /// For prompts nobody can answer any more: the turn that raised them ended, or the CLI process
    /// behind them is gone (IST-22). While prompts had an expiry, the 10-minute filter also hid these
    /// rows; without one they would stay open for good, each holding a box whose only possible
    /// answer reaches no one. The caller announces each with [`decided_event`](Self::decided_event)
    /// so every tab takes the box down.
    ///
    /// The same conditional `UPDATE … WHERE decision IS NULL` as [`decide`](Self::decide), so an
    /// answer racing the close is either the one that wins or is told `permission_already_decided`.
    pub fn close_pending(
        &self,
        deployment_id: &str,
        conversation_id: &str,
    ) -> Result<Vec<Claimed>, RuntimeError> {
        let open: Vec<(String, String)> = {
            let storage = self.ctx.storage()?;
            let mut stmt = storage
                .conn()
                .prepare(
                    "SELECT permission_id, turn_id FROM permissions
                      WHERE deployment_id = ?1 AND conversation_id = ?2 AND decision IS NULL
                      ORDER BY rowid",
                )
                .map_err(|e| sql("prepare open permissions", e))?;
            let rows = stmt
                .query_map(rusqlite::params![deployment_id, conversation_id], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })
                .map_err(|e| sql("read open permissions", e))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| sql("read open permissions", e))?;
            rows
        };
        let storage = self.ctx.storage()?;
        let mut closed = Vec::new();
        for (permission_id, turn_id) in open {
            let changed = storage
                .conn()
                .execute(
                    "UPDATE permissions
                        SET decision = 'deny', option_id = '',
                            decided_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
                      WHERE deployment_id = ?1 AND conversation_id = ?2 AND permission_id = ?3
                        AND decision IS NULL",
                    rusqlite::params![deployment_id, conversation_id, permission_id],
                )
                .map_err(|e| sql("close permission", e))?;
            if changed == 1 {
                closed.push(Claimed {
                    permission_id,
                    turn_id,
                    option_id: String::new(),
                    decision: Decision::Deny,
                });
            }
        }
        Ok(closed)
    }

    /// Every `(deployment, conversation)` with an open prompt, across all servers.
    ///
    /// For start-up: no CLI child outlives the app, so a prompt still open when the app starts has
    /// nobody waiting for its answer, and [`close_pending`](Self::close_pending) closes it.
    pub fn conversations_with_open_prompts(&self) -> Result<Vec<(String, String)>, RuntimeError> {
        let storage = self.ctx.storage()?;
        let mut stmt = storage
            .conn()
            .prepare(
                "SELECT DISTINCT deployment_id, conversation_id FROM permissions
                  WHERE decision IS NULL",
            )
            .map_err(|e| sql("prepare open prompt conversations", e))?;
        let rows = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(|e| sql("read open prompt conversations", e))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| sql("read open prompt conversations", e))?;
        Ok(rows)
    }

    /// Marks a prompt answered at this machine rather than through a command, and returns the
    /// `permission.decided` that tells the tabs.
    ///
    /// The app's own settings window can answer a prompt, and design §8 wants every tab to learn
    /// the outcome whoever produced it. `commandId` is empty because no command exists.
    pub fn decided_event(
        &self,
        conversation_id: &str,
        claimed: &Claimed,
        command_id: &str,
        decided_by: &str,
    ) -> InnerEvent {
        InnerEvent::PermissionDecided(PermissionDecided {
            conversation_id: conversation_id.to_string(),
            generation: 0,
            seq: 0,
            emitted_at_ms: 0,
            permission_id: claimed.permission_id.clone(),
            turn_id: claimed.turn_id.clone(),
            decision: claimed.decision,
            option_id: claimed.option_id.clone(),
            decided_by: decided_by.to_string(),
            command_id: command_id.to_string(),
        })
    }

    /// Records an event on this conversation through the shared log.
    pub fn record(
        &self,
        deployment_id: &str,
        conversation_id: &str,
        event: InnerEvent,
    ) -> Option<u64> {
        match EventLog::new(Arc::clone(&self.ctx)).record(deployment_id, conversation_id, event) {
            Ok(recorded) => Some(recorded.seq),
            Err(e) => {
                eprintln!("[relay] permission event not recorded: {e}");
                None
            }
        }
    }
}

fn decision_str(decision: Decision) -> &'static str {
    match decision {
        Decision::Allow => "allow",
        Decision::Deny => "deny",
    }
}

fn sql(context: &str, e: rusqlite::Error) -> RuntimeError {
    RuntimeError::Storage(crate::storage::StorageError::Sqlite {
        context: context.to_string(),
        source: e,
    })
}

/// `perm_` + 22 base64url characters = 128 bits (§1).
fn opaque_id() -> String {
    let mut raw = [0u8; 16];
    OsRng.fill_bytes(&mut raw);
    format!("{PERMISSION_ID_PREFIX}{}", URL_SAFE_NO_PAD.encode(raw))
}

/// `requestHash` — base64url of `SHA-256` over the request as `serde_json` prints it.
///
/// `serde_json::Value` keeps object keys sorted (its map is a `BTreeMap` unless the
/// `preserve_order` feature is on, which this build does not enable), so the same request hashes
/// the same on both sides of a restart. The hash is what lets the browser show *what* it is
/// approving and lets the app check that the answer is to the question it asked.
pub fn hash_request(request: &serde_json::Value) -> String {
    let bytes = serde_json::to_vec(request).unwrap_or_else(|_| b"null".to_vec());
    URL_SAFE_NO_PAD.encode(Sha256::digest(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::test_ctx::InMemoryRuntimeContext;
    use crate::runtime::turns::{self, ConversationRow};

    const A: &str = "https://issue.example-a.test";
    const B: &str = "http://localhost:5173";
    const CONV: &str = "conv_eBDSuDrJ2V6vMAmsykyHJg";

    fn table() -> (Arc<InMemoryRuntimeContext>, PermissionTable) {
        let ctx = Arc::new(InMemoryRuntimeContext::new());
        ctx.register_deployment(A);
        ctx.register_deployment(B);
        for deployment in [A, B] {
            turns::create(
                ctx.as_ref(),
                &ConversationRow {
                    deployment_id: deployment.into(),
                    conversation_id: CONV.into(),
                    kind: "issue".into(),
                    project_id: None,
                    issue_id: None,
                    revision: 1,
                    generation: 1,
                },
            )
            .expect("create conversation");
        }
        let table = PermissionTable::new(ctx.clone() as Arc<dyn RuntimeContext>);
        (ctx, table)
    }

    fn options() -> Vec<PermissionOption> {
        vec![
            PermissionOption {
                option_id: "allow".into(),
                label: "허용".into(),
            },
            PermissionOption {
                option_id: "deny".into(),
                label: "거부".into(),
            },
        ]
    }

    fn raised() -> RaisedPermission {
        RaisedPermission {
            turn_id: "turn_1".into(),
            tool_name: "Bash".into(),
            summary: "git status".into(),
            options: options(),
            internal_ref: serde_json::json!("req-42"),
            request: serde_json::json!({ "toolName": "Bash", "input": { "command": "git status" } }),
            native: false,
        }
    }

    /// An `AskUserQuestion` prompt carries its choices on the event and again in the snapshot's
    /// record, so a tab opened after the question draws them too. Before, both said only 허용/거부.
    #[test]
    fn a_question_keeps_its_choices_on_the_event_and_in_the_snapshot() {
        let (_ctx, table) = table();
        let questions = serde_json::json!([{
            "question": "어떻게 할까요?",
            "options": [{ "label": "버리고 삭제" }, { "label": "커밋 후 삭제" }],
        }]);
        let mut asked = raised();
        asked.tool_name = "AskUserQuestion".into();
        asked.request = serde_json::json!({ "toolName": "AskUserQuestion", "questions": questions.clone() });
        let InnerEvent::PermissionRequested(event) = table.raise(A, CONV, asked).expect("raise") else {
            panic!("not a permission.requested");
        };
        assert_eq!(event.questions.as_ref(), Some(&questions));

        let records = table.pending_records(A, CONV).expect("pending");
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].questions.as_ref(), Some(&questions));
    }

    /// The negative control: an ordinary prompt has no questions anywhere, so its wire shape and
    /// every recorded fixture stay as they were.
    #[test]
    fn an_ordinary_prompt_has_no_questions() {
        let (_ctx, table) = table();
        let InnerEvent::PermissionRequested(event) = table.raise(A, CONV, raised()).expect("raise") else {
            panic!("not a permission.requested");
        };
        assert!(event.questions.is_none());
        assert!(table.pending_records(A, CONV).expect("pending")[0].questions.is_none());
    }

    fn raise(table: &PermissionTable, deployment: &str) -> (String, String) {
        let event = table.raise(deployment, CONV, raised()).expect("raise");
        let InnerEvent::PermissionRequested(e) = &event else {
            panic!("permission.requested");
        };
        (e.permission_id.clone(), e.request_hash.clone())
    }

    #[test]
    fn the_raised_event_carries_the_opaque_id_and_never_the_cli_request_id() {
        let (_ctx, table) = table();
        let event = table.raise(A, CONV, raised()).expect("raise");
        let json = serde_json::to_string(&event).expect("serialise");

        assert!(json.contains("perm_"), "{json}");
        assert!(
            !json.contains("req-42"),
            "§4.2: the CLI's own request id must not travel: {json}"
        );
        assert!(!json.contains("git status") || json.contains("summary"));
    }

    #[test]
    fn the_cli_request_id_comes_back_only_through_the_table() {
        let (_ctx, table) = table();
        let (permission_id, _) = raise(&table, A);
        assert_eq!(
            table.internal_ref(A, CONV, &permission_id).expect("ref"),
            Some(serde_json::json!("req-42"))
        );
        // D8, and the conversation check: the same id under another server or another
        // conversation is not found at all.
        assert_eq!(table.internal_ref(B, CONV, &permission_id).expect("ref"), None);
        assert_eq!(
            table.internal_ref(A, "conv_other", &permission_id).expect("ref"),
            None
        );
    }

    #[test]
    fn the_first_answer_wins_and_the_second_is_told_so() {
        let (_ctx, table) = table();
        let (permission_id, hash) = raise(&table, A);

        let claimed = table
            .decide(A, CONV, &permission_id, &hash, "turn_1", "allow", Decision::Allow)
            .expect("first answer");
        assert_eq!(claimed.option_id, "allow");

        let again = table.decide(A, CONV, &permission_id, &hash, "turn_1", "deny", Decision::Deny);
        assert_eq!(again, Err(PermissionError::AlreadyDecided));
        assert_eq!(
            again.unwrap_err().code(),
            reject::PERMISSION_ALREADY_DECIDED
        );
    }

    #[test]
    fn an_option_that_was_never_offered_is_refused() {
        let (_ctx, table) = table();
        let (permission_id, hash) = raise(&table, A);
        assert_eq!(
            table.decide(A, CONV, &permission_id, &hash, "turn_1", "allow_always", Decision::Allow),
            Err(PermissionError::OptionUnknown)
        );
        // And the prompt is still open afterwards — a refused answer is not an answer.
        assert_eq!(table.pending(A, CONV).expect("pending"), vec![permission_id]);
    }

    #[test]
    fn a_changed_request_hash_or_turn_is_refused() {
        let (_ctx, table) = table();
        let (permission_id, hash) = raise(&table, A);
        assert_eq!(
            table.decide(A, CONV, &permission_id, "not-the-hash", "turn_1", "allow", Decision::Allow),
            Err(PermissionError::Mismatch)
        );
        assert_eq!(
            table.decide(A, CONV, &permission_id, &hash, "turn_9", "allow", Decision::Allow),
            Err(PermissionError::Mismatch)
        );
    }

    /// IST-22: a prompt waits until it is answered. A day later it is still pending, still in the
    /// snapshot with no expiry, and the answer is still accepted.
    #[test]
    fn a_prompt_can_still_be_answered_after_any_amount_of_time() {
        let (ctx, table) = table();
        let InnerEvent::PermissionRequested(event) = table.raise(A, CONV, raised()).expect("raise") else {
            panic!("not a permission.requested");
        };
        assert_eq!(event.expires_at_ms, 0, "0 is \"no expiry\" on the wire");

        ctx.advance_ms(24 * 60 * 60 * 1000);
        assert_eq!(table.pending(A, CONV).expect("pending"), vec![event.permission_id.clone()]);
        assert_eq!(table.pending_records(A, CONV).expect("records")[0].expires_at_ms, 0);
        table
            .decide(A, CONV, &event.permission_id, &event.request_hash, "turn_1", "allow", Decision::Allow)
            .expect("a late answer is still an answer");
    }

    /// A prompt nobody can answer any more is closed as refused, once, and only in its own
    /// conversation and server.
    #[test]
    fn closing_refuses_the_open_prompts_of_one_conversation_only() {
        let (_ctx, table) = table();
        let (open_a, hash_a) = raise(&table, A);
        let (answered_a, answered_hash) = raise(&table, A);
        let (open_b, _) = raise(&table, B);
        table
            .decide(A, CONV, &answered_a, &answered_hash, "turn_1", "allow", Decision::Allow)
            .expect("answer");

        let closed = table.close_pending(A, CONV).expect("close");
        assert_eq!(closed.len(), 1, "the answered prompt is not closed again");
        assert_eq!(closed[0].permission_id, open_a);
        assert_eq!(closed[0].decision, Decision::Deny);
        assert!(table.pending(A, CONV).expect("pending").is_empty());
        assert_eq!(table.pending(B, CONV).expect("pending"), vec![open_b]);

        // A closed prompt is decided: an answer racing the close is told so.
        assert_eq!(
            table.decide(A, CONV, &open_a, &hash_a, "turn_1", "allow", Decision::Allow),
            Err(PermissionError::AlreadyDecided)
        );
        assert!(table.close_pending(A, CONV).expect("close").is_empty());
        assert_eq!(
            table.conversations_with_open_prompts().expect("open"),
            vec![(B.to_string(), CONV.to_string())]
        );
    }

    #[test]
    fn a_prompt_of_another_server_is_not_found_rather_than_refused() {
        let (_ctx, table) = table();
        let (permission_id, hash) = raise(&table, A);
        assert_eq!(
            table.decide(B, CONV, &permission_id, &hash, "turn_1", "allow", Decision::Allow),
            Err(PermissionError::NotFound)
        );
        // A's prompt is untouched by B's attempt.
        assert_eq!(table.pending(A, CONV).expect("pending"), vec![permission_id]);
    }

    #[test]
    fn answering_clears_it_from_the_pending_list() {
        let (_ctx, table) = table();
        let (permission_id, hash) = raise(&table, A);
        table
            .decide(A, CONV, &permission_id, &hash, "turn_1", "deny", Decision::Deny)
            .expect("answer");
        assert!(table.pending(A, CONV).expect("pending").is_empty());
    }

    #[test]
    fn the_hash_is_over_the_request_and_changes_with_it() {
        let one = hash_request(&serde_json::json!({ "a": 1, "b": 2 }));
        // Same content, written in the other order: `serde_json::Value` sorts its keys, so the
        // hash a browser echoes cannot depend on how the CLI happened to print the request.
        let same = hash_request(&serde_json::json!({ "b": 2, "a": 1 }));
        let other = hash_request(&serde_json::json!({ "a": 1, "b": 3 }));
        assert_eq!(one, same);
        assert_ne!(one, other);
        assert_eq!(one.len(), 43, "base64url of 32 bytes, no padding");
    }
}
