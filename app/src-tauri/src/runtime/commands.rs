//! The command core (RLY-2-6) — the one handler both connection paths share.
//!
//! Design §8, first paragraph: "새 앱은 명령을 **영속 저장하고 수락한 뒤 실행**한다. 대화별 턴
//! 직렬화, 예상 리비전, 실행 세대, 영속 중복 제거를 **두 연결 경로에 공통 적용**한다." The loopback
//! transport and (later) the remote relay both decode a frame and then hand the plaintext here; the
//! two paths differ in how bytes arrive and in nothing else.
//!
//! ## Where this sits in §5's verification order
//!
//! Steps 1–4 (protocol version, deployment binding, signature, expiry) and step 6 (AEAD) are the
//! transport's — `crypto::frame::verify_and_open`. Step 7's cross-check between the signed frame
//! and the plaintext is `transport::envelope::check_inner_binding`. What is left, and what this
//! file does, is:
//!
//! | step | check | here |
//! |---|---|---|
//! | 5 | `(deploymentId, commandId)` already handled? | [`Dedupe::begin`] |
//! | 7 | the plaintext matches its `type`'s schema | [`InnerCommand`] — already parsed by the caller |
//! | 9 | ownership and scope | [`ScopeCheck`] |
//! | 8 | `expectedRevision` | [`turns::gate`] |
//!
//! **Steps 8 and 9 are run in the other order, on purpose.** §5 numbers the revision check before
//! ownership, but a conversation this deployment does not own has no row, so the revision check
//! could only answer "there is no such conversation" — which tells the caller whether an id exists
//! here, and that is the probe D8 exists to prevent. Running ownership first gives one
//! indistinguishable `scope` refusal for "not yours", "not this server's" and "never existed".
//!
//! ## Every outcome is an event
//!
//! §4.2 separates three things a browser must not merge: HTTP 200 is "delivered",
//! `command.accepted` is "received and stored", `command.completed` is "executed". So a fresh
//! command produces two recorded events — an acceptance and a terminal one — and a rejection
//! produces one. All of them go through [`EventLog::record`], which is what gives them §4.3's
//! gapless `seq`.
//!
//! ## What is not wired yet
//!
//! `workspace.*` and `attachment.put` parse, de-duplicate, gate and record exactly like the rest,
//! and then answer `command.rejected { code: "not_routed_yet" }`. They are held back because each
//! needs an identifier this app cannot yet resolve — a `wks_` workspace id, an `att_` attachment
//! id — and inventing a mapping here would be a second, wrong answer to a question RLY-3-2/3-5
//! have to answer once. See [`RuntimeBackend::run`].

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use crate::auth::lease::{AlwaysActive, LeaseGate};
use crate::transport::PausedDeployments;

use super::context::RuntimeContext;
use super::dedupe::{Begin, CommandResult, CommandToken, Dedupe, DedupeError, Duplicate, RecordedResult};
use super::outbox::{EventLog, Outbox, Recorded};
use super::permissions::PermissionTable;
use super::protocol::{
    reject, CommandAccepted, CommandCompleted, CommandRejected, InnerCommand, InnerEvent,
    CONTROL_CONVERSATION_ID,
};
use super::turns::{self, ConversationLanes, ConversationRow, GateError, GenerationRule, LaneKey, Turn};

/// A future a [`CommandBackend`] returns. Written out rather than pulled in through an
/// `async-trait` dependency: one boxed future in one trait does not justify a proc macro.
pub type BackendFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// What the transport knows about a command that the plaintext does not say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandMeta {
    /// The approved browser key that signed the frame (§5 step 9). Not a claim from the payload —
    /// the session it arrived on is bound to this key.
    pub browser_key_id: String,
    /// The device id the frame was addressed to, for the record.
    pub device_id: String,
    /// The account the signing browser acts as on this server (IST-75), from its approval — not a
    /// claim from the payload. A conversation it starts runs as this account.
    pub account_user_id: String,
    /// Whether this came in over the loopback, i.e. from a browser on **this** computer
    /// (RLY-5-55). What design §5 withholds is a *remote* absolute path, so the answer to "where is
    /// this checkout" depends on which road asked.
    pub local: bool,
}

// ---------------------------------------------------------------------------
// Scope
// ---------------------------------------------------------------------------

/// §5 step 9 — does this browser, on this server, get to touch this conversation?
///
/// A trait because the durable answer lives in `storage.enrollments` and the approved-browser
/// registry, neither of which is filled in yet.
pub trait ScopeCheck: Send + Sync {
    /// Whether `browser_key_id` is an approved key of `deployment_id`.
    fn browser_approved(&self, deployment_id: &str, browser_key_id: &str) -> bool;

    /// Whether `conversation_id` is a conversation of `deployment_id`.
    ///
    /// The control conversation (`"-"`, §2.3) is never asked about — it belongs to no conversation
    /// by definition, and the core answers it from `browser_approved` alone.
    fn owns_conversation(&self, deployment_id: &str, conversation_id: &str) -> bool;

    /// Records a conversation this app just started, so later commands for it pass.
    fn remember_conversation(&self, deployment_id: &str, conversation_id: &str);
}

/// The in-memory implementation, for a test that wants to state both halves by hand.
///
/// **Not what the app runs** — that is [`RegistryScope`], whose two answers come from the one
/// approved-browser registry and the `conversations` table. This one is kept because a unit test
/// about the core should be able to say "this key is approved, this conversation exists" without
/// a pairing and a database.
#[derive(Default)]
pub struct InMemoryScope {
    /// `deploymentId -> approved browser key ids`. D8: never a flat set of key ids.
    browsers: Mutex<HashMap<String, HashSet<String>>>,
    /// `deploymentId -> conversation ids`.
    conversations: Mutex<HashMap<String, HashSet<String>>>,
}

impl InMemoryScope {
    pub fn new() -> InMemoryScope {
        InMemoryScope::default()
    }

    pub fn approve_browser(&self, deployment_id: &str, browser_key_id: &str) {
        self.browsers
            .lock()
            .expect("scope lock")
            .entry(deployment_id.to_string())
            .or_default()
            .insert(browser_key_id.to_string());
    }

    pub fn revoke_browser(&self, deployment_id: &str, browser_key_id: &str) {
        if let Some(set) = self.browsers.lock().expect("scope lock").get_mut(deployment_id) {
            set.remove(browser_key_id);
        }
    }
}

impl ScopeCheck for InMemoryScope {
    fn browser_approved(&self, deployment_id: &str, browser_key_id: &str) -> bool {
        self.browsers
            .lock()
            .expect("scope lock")
            .get(deployment_id)
            .is_some_and(|set| set.contains(browser_key_id))
    }

    fn owns_conversation(&self, deployment_id: &str, conversation_id: &str) -> bool {
        self.conversations
            .lock()
            .expect("scope lock")
            .get(deployment_id)
            .is_some_and(|set| set.contains(conversation_id))
    }

    fn remember_conversation(&self, deployment_id: &str, conversation_id: &str) {
        self.conversations
            .lock()
            .expect("scope lock")
            .entry(deployment_id.to_string())
            .or_default()
            .insert(conversation_id.to_string());
    }
}

/// The scope check the app runs: the pairing registry and the `conversations` table (RLY-2-7).
///
/// Closes the `TODO(RLY-2-4)` that stood here, and the matching one in `lib.rs` that kept a second
/// list of approved keys in step by hand. There is now **one** place a browser key is approved and
/// revoked — [`ApprovedBrowsers`], which `auth::enrollment` fills at startup and pairing updates —
/// so a key revoked while the app runs stops passing the core's §5 step 9 on the next command, for
/// the same reason and at the same moment that it stops opening sessions (`transport::guard`).
///
/// The conversation half reads `conversations` rather than an in-memory set, which is what makes
/// ownership survive a restart: the set was empty on the run after a reboot, so every follow-up
/// command on an existing conversation was refused with `scope` until it was started again.
/// [`remember_conversation`](ScopeCheck::remember_conversation) is therefore a no-op — the row
/// `turns::create` wrote in the same execution path *is* the record.
pub struct RegistryScope {
    ctx: Arc<dyn RuntimeContext>,
    browsers: Arc<crate::transport::ApprovedBrowsers>,
}

impl RegistryScope {
    pub fn new(
        ctx: Arc<dyn RuntimeContext>,
        browsers: Arc<crate::transport::ApprovedBrowsers>,
    ) -> RegistryScope {
        RegistryScope { ctx, browsers }
    }
}

impl ScopeCheck for RegistryScope {
    fn browser_approved(&self, deployment_id: &str, browser_key_id: &str) -> bool {
        self.browsers.find(deployment_id, browser_key_id).is_some()
    }

    fn owns_conversation(&self, deployment_id: &str, conversation_id: &str) -> bool {
        // A store that cannot be read answers "not yours". The alternative — treating an
        // unreadable store as ownership — would run a command against a conversation nothing
        // could confirm, and design §7.2 has no plaintext-ish fallback for this either.
        super::conversations::exists(self.ctx.as_ref(), deployment_id, conversation_id)
            .unwrap_or(false)
    }

    fn remember_conversation(&self, _deployment_id: &str, _conversation_id: &str) {}
}

// ---------------------------------------------------------------------------
// The backend seam
// ---------------------------------------------------------------------------

/// One command, on its way to the ported runtime.
#[derive(Debug, Clone)]
pub struct BackendRequest {
    pub deployment_id: String,
    pub command: InnerCommand,
    /// The approved browser key whose signature carried this frame (§5 step 9), not a claim from
    /// the payload. Needed by the arms whose *subject* is the sender rather than a conversation —
    /// `browser.register-agreement` (RLY-4-4) is the first: a claim that named its own subject
    /// would let one approved browser register a record key for another.
    pub browser_key_id: String,
    /// The account that browser acts as (IST-75) — see [`CommandMeta::account_user_id`].
    pub account_user_id: String,
    /// Whether a browser on **this** computer asked (RLY-5-55). Only the arms whose answer is a
    /// local path read it — design §5 withholds a *remote* absolute path, which is a question about
    /// the road, not about the command.
    pub local: bool,
}

/// Where a gated, de-duplicated command actually runs.
///
/// The seam exists so a test can drive the whole core — dedupe, lanes, revisions, generations,
/// events — without a CLI child process. `runtime::sessions::start` spawns one and there is no
/// argument that makes it not; this is the smallest place to cut.
///
/// One method rather than one per command: the enum is already the discriminator, and a dozen
/// boxed-future signatures would have to be repeated in every fake.
pub trait CommandBackend: Send + Sync {
    /// Runs the command and returns the `command.completed.result` body, or the reason it failed.
    fn run<'a>(&'a self, request: BackendRequest) -> BackendFuture<'a, Result<serde_json::Value, String>>;

    /// The live state of a conversation's CLI child, for `GET /v1/conversations` (RLY-2-7).
    ///
    /// `None` — the default — means "this backend runs no children", which is the honest answer
    /// for every fake and for a conversation whose process is gone. The list then falls back to
    /// what the transcript says (`conversations::state_of`); the two are different facts and the
    /// route prefers this one because a running child is not something a stored row can know.
    fn conversation_state<'a>(
        &'a self,
        _deployment_id: &'a str,
        _conversation_id: &'a str,
    ) -> BackendFuture<'a, Option<String>> {
        Box::pin(async { None })
    }
}

// ---------------------------------------------------------------------------
// The core
// ---------------------------------------------------------------------------

/// What a command turned into, ready for the transport to seal.
#[derive(Debug, Clone, PartialEq)]
pub struct CommandOutcome {
    /// The inner event that goes back in the response frame (§3.4).
    pub response: InnerEvent,
    /// The `seq` the terminal event was recorded under, when one was recorded. `None` for a
    /// duplicate, which records nothing — replaying a recorded event under a new sequence number
    /// would put the same fact in the transcript twice.
    pub seq: Option<u64>,
}

impl CommandOutcome {
    /// The `command.rejected.code`, when this outcome is a rejection.
    pub fn rejected_code(&self) -> Option<&str> {
        match &self.response {
            InnerEvent::CommandRejected(e) => Some(&e.code),
            _ => None,
        }
    }

    pub fn is_accepted(&self) -> bool {
        matches!(self.response, InnerEvent::CommandAccepted(_))
    }
}

/// The shared handler.
pub struct CommandCore {
    ctx: Arc<dyn RuntimeContext>,
    dedupe: Dedupe,
    events: EventLog,
    outbox: Outbox,
    lanes: ConversationLanes,
    scope: Arc<dyn ScopeCheck>,
    backend: Arc<dyn CommandBackend>,
    /// RLY-2-11. Defaults to [`AlwaysActive`] so a build with no remote connection — and every
    /// test about something else — behaves exactly as it did before leases existed.
    lease_gate: Arc<dyn LeaseGate>,
    /// RLY-5-4. The settings window's 연결 일시 중지, read on every turn. Empty by default, which is a table
    /// that pauses nothing — the same arrangement as `lease_gate`'s [`AlwaysActive`]. Shared with
    /// the loopback guard so a pause is one fact with two answers (503, `command.rejected`) rather
    /// than two flags that can disagree.
    pauses: Arc<PausedDeployments>,
    /// RLY-2-7. The core owns the *verification and the claim* of a permission answer, not the
    /// delivery: design §8's "첫 응답만 적용" is a race between two commands, and settling it
    /// anywhere but in front of the execution would let both of them run.
    permissions: PermissionTable,
}

impl CommandCore {
    pub fn new(
        ctx: Arc<dyn RuntimeContext>,
        scope: Arc<dyn ScopeCheck>,
        backend: Arc<dyn CommandBackend>,
    ) -> CommandCore {
        // One outbox, shared by the ceiling check below and by the event log's sharing hook
        // (RLY-4-3b): a shared conversation's uploads and a turn's room are the same budget.
        let outbox = Outbox::new(Arc::clone(&ctx));
        CommandCore {
            dedupe: Dedupe::new(Arc::clone(&ctx)),
            events: EventLog::new(Arc::clone(&ctx)).with_share(outbox.clone()),
            outbox,
            lanes: ConversationLanes::new(),
            permissions: PermissionTable::new(Arc::clone(&ctx)),
            ctx,
            scope,
            backend,
            lease_gate: Arc::new(AlwaysActive),
            pauses: Arc::new(PausedDeployments::new()),
        }
    }

    /// Replaces the outbox, for a caller that wants a different size cap.
    ///
    /// The event log's sharing hook is re-pointed at the same one, or the cap a caller asked for would
    /// apply to turns and not to a shared conversation's uploads.
    pub fn with_outbox(mut self, outbox: Outbox) -> CommandCore {
        self.events = EventLog::new(Arc::clone(&self.ctx)).with_share(outbox.clone());
        self.outbox = outbox;
        self
    }

    /// Attaches the permission lease (RLY-2-11). A builder rather than a `new` parameter because
    /// the gate is optional by construction: the loopback path works on a machine that has never
    /// registered a server, and that path must not have to invent a lease to say so.
    pub fn with_lease_gate(mut self, gate: Arc<dyn LeaseGate>) -> CommandCore {
        self.lease_gate = gate;
        self
    }

    /// Attaches the app's pause table (RLY-5-4). Optional for the same reason the lease gate is: a
    /// build with no tray to pause from must not have to invent one.
    pub fn with_pause_gate(mut self, pauses: Arc<PausedDeployments>) -> CommandCore {
        self.pauses = pauses;
        self
    }

    /// The context the core reads storage through. The `/v1` read routes (RLY-2-7) list
    /// conversations and snapshots from the same store the core writes, and handing them the core's
    /// context is what keeps that from being a second connection with a second idea of the schema.
    pub fn ctx(&self) -> &Arc<dyn RuntimeContext> {
        &self.ctx
    }

    pub fn permissions(&self) -> &PermissionTable {
        &self.permissions
    }

    pub fn backend(&self) -> &Arc<dyn CommandBackend> {
        &self.backend
    }

    pub fn dedupe(&self) -> &Dedupe {
        &self.dedupe
    }

    pub fn events(&self) -> &EventLog {
        &self.events
    }

    pub fn outbox(&self) -> &Outbox {
        &self.outbox
    }

    pub fn scope(&self) -> &Arc<dyn ScopeCheck> {
        &self.scope
    }

    pub fn lanes(&self) -> &ConversationLanes {
        &self.lanes
    }

    /// §5 steps 5 and 7–9, then execution. The whole of a command's life.
    pub async fn handle(
        &self,
        deployment_id: &str,
        inner: InnerCommand,
        meta: CommandMeta,
    ) -> CommandOutcome {
        let (command_id, client_request_id, conversation_id) = {
            let common = inner.common();
            (
                common.command_id.to_string(),
                common.client_request_id.to_string(),
                common.conversation_id.to_string(),
            )
        };

        // ---- step 5: de-duplication (§3.4). Before anything is executed, and before anything is
        // gated — a resend of a command that was already refused gets the same refusal, not a fresh
        // evaluation against a conversation that has moved on since.
        let token = match self
            .dedupe
            .begin(deployment_id, &command_id, &conversation_id, &client_request_id)
        {
            Ok(Begin::Fresh(token)) => token,
            Ok(Begin::Duplicate(duplicate)) => {
                return self.answer_duplicate(&command_id, &client_request_id, &conversation_id, duplicate)
            }
            Err(e) => {
                // Nothing was reserved, so nothing has to be released. The refusal is not recorded
                // for the same reason: there is no row to record it in.
                let code = match e {
                    DedupeError::Runtime(_) => reject::STORAGE_UNAVAILABLE,
                    _ => reject::SCOPE,
                };
                return self
                    .reject_unrecorded(&command_id, &client_request_id, &conversation_id, code, e.to_string());
            }
        };

        self.handle_prepared(deployment_id, inner, meta, token).await
    }

    /// [`handle`](CommandCore::handle) for a caller that already reserved the pair.
    ///
    /// The loopback transport is that caller: §5 puts de-duplication at step 5, *inside*
    /// `verify_and_open` and before the AEAD, so by the time the plaintext exists the pair is
    /// already taken. Calling [`handle`](CommandCore::handle) there would reserve it a second time
    /// and read its own reservation as a duplicate.
    pub async fn handle_prepared(
        &self,
        deployment_id: &str,
        inner: InnerCommand,
        meta: CommandMeta,
        token: CommandToken,
    ) -> CommandOutcome {
        self.run_gated(deployment_id, inner, meta, token).await
    }

    /// Everything after the pair is reserved. Split out so that every exit finishes the token.
    async fn run_gated(
        &self,
        deployment_id: &str,
        inner: InnerCommand,
        meta: CommandMeta,
        token: CommandToken,
    ) -> CommandOutcome {
        // RLY-5-6 — where design §9's 명령부터 첫 이벤트까지의 지연 starts. Monotonic, like every
        // other interval in this app: a wall-clock correction must not be able to produce a
        // negative latency or a ten-minute one.
        let taken_in = self.ctx.monotonic();
        let (command_id, client_request_id, conversation_id, generation, expected_revision) = {
            let c = inner.common();
            (
                c.command_id.to_string(),
                c.client_request_id.to_string(),
                c.conversation_id.to_string(),
                c.generation,
                c.expected_revision,
            )
        };
        let control = conversation_id == CONTROL_CONVERSATION_ID;

        // ---- step 9: ownership and scope. Ahead of step 8 — see the module note.
        if !self.scope.browser_approved(deployment_id, &meta.browser_key_id)
            || (!control
                && !matches!(inner, InnerCommand::ConversationStart(_))
                && (!self.scope.owns_conversation(deployment_id, &conversation_id)
                    || !super::conversations::visible_to(
                        self.ctx.as_ref(),
                        deployment_id,
                        &conversation_id,
                        &meta.account_user_id,
                    )))
        {
            return self
                .finish(
                    token,
                    deployment_id,
                    &conversation_id,
                    CommandResult::rejected(reject::SCOPE, "이 대화에 대한 권한이 없습니다."),
                    &command_id,
                    &client_request_id,
                    0,
                    false,
                )
                .await;
        }

        // ---- RLY-5-4: 연결 일시 중지. Design §8 — "신규 요청을 차단하되 실행 중 작업을 임의로
        // 끊지 않으며, 전체 작업 중단은 별도 메뉴다". Ahead of the lease check because a pause is the
        // user's own decision and should be the reason they are told about; gated on the same
        // `starts_a_turn` predicate, so a stop or an interrupt still reaches a paused server — that
        // is the separate menu item's business and the way out of a pause.
        if starts_a_turn(&inner) && self.pauses.is_paused(deployment_id) {
            return self
                .finish(
                    token,
                    deployment_id,
                    &conversation_id,
                    CommandResult::rejected(
                        reject::PAUSED,
                        "이 서버의 연결이 일시 중지되어 새 작업을 받지 않습니다.",
                    )
                    .retryable(true),
                    &command_id,
                    &client_request_id,
                    0,
                    true,
                )
                .await;
        }

        // ---- RLY-2-11: the permission lease. Design §8 — "서버에 연결할 수 없으면 새 작업·자동
        // 재개를 거부한다", and 기기 회수·탈퇴·조직 접근 상실 refuse new work immediately. Gated on
        // the same predicate as the outbox check below, so `conversation.resume` — auto-resume — is
        // covered without naming it twice. Reads, stops and interrupts stay open: the way out of a
        // dead lease is to look and to stop.
        if starts_a_turn(&inner) && !self.lease_gate.is_active(deployment_id) {
            return self
                .finish(
                    token,
                    deployment_id,
                    &conversation_id,
                    CommandResult::rejected(
                        reject::LEASE_INACTIVE,
                        "이 서버의 권한 임대가 유효하지 않아 새 작업을 받지 않습니다.",
                    )
                    .retryable(true),
                    &command_id,
                    &client_request_id,
                    0,
                    true,
                )
                .await;
        }

        // ---- design §8: "출력 저장 공간이 부족하면 중단 후 알린다". Only turns are stopped; a read
        // and a stop still work, because the way out of a full outbox is to look and to stop.
        if starts_a_turn(&inner) && !self.outbox.admits_new_turns(deployment_id) {
            return self
                .finish(
                    token,
                    deployment_id,
                    &conversation_id,
                    CommandResult::rejected(
                        reject::STORAGE_FULL,
                        "출력 저장 공간이 부족해 새 작업을 받지 않습니다.",
                    )
                    .retryable(true),
                    &command_id,
                    &client_request_id,
                    0,
                    true,
                )
                .await;
        }

        // ---- step 8: `expectedRevision`, and the execution generation.
        let row = if control {
            None
        } else {
            match turns::read(self.ctx.as_ref(), deployment_id, &conversation_id) {
                Ok(row) => row,
                Err(e) => {
                    return self
                        .finish(
                            token,
                            deployment_id,
                            &conversation_id,
                            CommandResult::rejected(reject::STORAGE_UNAVAILABLE, e.to_string())
                                .retryable(true),
                            &command_id,
                            &client_request_id,
                            0,
                            true,
                        )
                        .await
                }
            }
        };
        let current_revision = row.as_ref().map(|r| r.revision).unwrap_or(0);

        if let Err(gate) = turns::gate(
            row.as_ref(),
            expected_revision,
            generation,
            generation_rule(&inner, control),
        ) {
            let result = match gate {
                GateError::RevisionConflict { current } => CommandResult::rejected(
                    reject::REVISION_CONFLICT,
                    "대화가 이미 다른 탭에서 변경되었습니다.",
                )
                .with_revision(current)
                .retryable(true),
                GateError::StaleGeneration { current } => CommandResult::rejected(
                    reject::STALE_GENERATION,
                    "이 대화는 이후 다시 시작되었습니다.",
                )
                .with_revision(current),
                GateError::NoConversation => {
                    CommandResult::rejected(reject::NO_CONVERSATION, "대화를 찾을 수 없습니다.")
                }
            };
            return self
                .finish(
                    token,
                    deployment_id,
                    &conversation_id,
                    result,
                    &command_id,
                    &client_request_id,
                    current_revision,
                    true,
                )
                .await;
        }

        // ---- RLY-2-7: `conversation.start` creates its row *here*, before its own acceptance is
        // recorded, rather than during execution.
        //
        // `EventLog::record` numbers an event within the conversation's current generation, so a
        // row created after the acceptance left that acceptance stranded in generation 0 while
        // every later event of the same conversation was numbered from 0 again under generation 1.
        // A browser reading `?after=` never saw the acceptance of the command that started the
        // conversation it is watching. Both events of the start now land in the generation the
        // conversation actually has.
        //
        // The row starts at revision 0 and the acceptance below bumps it to 1 (§3.3, "수락될 때마다
        // +1"), which is the same value the old order reached by creating it at 1 and skipping the
        // bump — stated once now instead of twice.
        let row = if let InnerCommand::ConversationStart(start) = &inner {
            let created = turns::create(
                self.ctx.as_ref(),
                &ConversationRow {
                    deployment_id: deployment_id.to_string(),
                    conversation_id: conversation_id.clone(),
                    kind: match start.kind {
                        super::protocol::ConversationKind::Issue => "issue".into(),
                        super::protocol::ConversationKind::Quick => "quick".into(),
                    },
                    project_id: start.project_id.clone(),
                    issue_id: start.issue_code.clone(),
                    revision: 0,
                    generation: start.generation.max(1),
                },
            );
            if let Err(e) = created {
                return self
                    .finish(
                        token,
                        deployment_id,
                        &conversation_id,
                        CommandResult::rejected(reject::STORAGE_UNAVAILABLE, e.to_string())
                            .retryable(true),
                        &command_id,
                        &client_request_id,
                        current_revision,
                        false,
                    )
                    .await;
            }
            // The account it runs as (IST-75): the starting browser's. Every later credential lookup
            // for this conversation — its agent session, quick-chat calls, uploads — reads it here.
            if let Err(e) = super::conversations::set_account(
                self.ctx.as_ref(),
                deployment_id,
                &conversation_id,
                &meta.account_user_id,
            ) {
                eprintln!("[relay] conversation account not stored: {e}");
            }
            self.scope
                .remember_conversation(deployment_id, &conversation_id);
            turns::read(self.ctx.as_ref(), deployment_id, &conversation_id).unwrap_or(None)
        } else {
            row
        };
        let current_revision = row.as_ref().map(|r| r.revision).unwrap_or(current_revision);

        // ---- RLY-2-7: `permission.respond` is settled before it is accepted.
        //
        // Design §8 re-verifies the prompt here — "원본 요청·해시·턴·세대·만료·허용 선택지를 앱이
        // 다시 검증한다" — and §3.3 settles two tabs answering at once with "첫 응답만 적용" rather
        // than with `expectedRevision`, so the claim is what decides which of them runs. It is
        // ahead of the acceptance on purpose: a refused answer produces one `command.rejected` and
        // no acceptance, exactly like a revision conflict, and a claimed one cannot be claimed
        // again by the command that follows it.
        let claimed = match &inner {
            InnerCommand::PermissionRespond(respond) => {
                match self.permissions.decide(
                    deployment_id,
                    &conversation_id,
                    &respond.permission_id,
                    &respond.request_hash,
                    &respond.turn_id,
                    &respond.option_id,
                    respond.decision,
                ) {
                    Ok(claimed) => Some(claimed),
                    Err(e) => {
                        return self
                            .finish(
                                token,
                                deployment_id,
                                &conversation_id,
                                CommandResult::rejected(e.code(), e.message())
                                    .with_revision(current_revision),
                                &command_id,
                                &client_request_id,
                                current_revision,
                                true,
                            )
                            .await
                    }
                }
            }
            _ => None,
        };

        // ---- accepted. §3.3: a state-changing command bumps the revision as it is accepted, and
        // `command.accepted` carries the new value.
        let revision = if changes_state(&inner) && !control && row.is_some() {
            turns::bump_revision(self.ctx.as_ref(), deployment_id, &conversation_id)
                .unwrap_or(current_revision)
        } else {
            current_revision
        };

        self.record(
            deployment_id,
            &conversation_id,
            InnerEvent::CommandAccepted(CommandAccepted {
                conversation_id: conversation_id.clone(),
                generation: 0,
                seq: 0,
                emitted_at_ms: 0,
                command_id: command_id.clone(),
                client_request_id: client_request_id.clone(),
                revision,
                duplicate: false,
            }),
        );

        // …and where it ends. `command.accepted` is the **first event** a browser can see for this
        // command (§4.2, and the module note above: accepted is "received and stored"), so this is
        // the number design §9 asks for and the one `docs/relay-rollout.md` gates a stage on.
        // Recorded here rather than after execution on purpose — the gate is about the connection
        // being responsive, not about how long an agent then takes to think.
        crate::metrics::of(deployment_id).record_first_event_ms(
            self.ctx
                .monotonic()
                .saturating_duration_since(taken_in)
                .as_millis() as u64,
        );

        // §3.3 — "그 권한 요청의 결정 상태는 `permission.decided` 로 모든 탭에 전달된다". Recorded
        // as soon as the claim is taken rather than after the CLI has been told, because the
        // decision *is* taken at that point: a second tab must be refused from here on whatever
        // the child process then does with it.
        if let Some(claimed) = &claimed {
            self.record(
                deployment_id,
                &conversation_id,
                self.permissions
                    .decided_event(&conversation_id, claimed, &command_id, &meta.browser_key_id),
            );
        }

        // ---- execution.
        let outcome = self
            .execute(
                deployment_id,
                &inner,
                &meta.browser_key_id,
                &meta.account_user_id,
                meta.local,
            )
            .await;

        let result = match outcome {
            Executed::Ok(value) => CommandResult::Completed {
                outcome: "ok".into(),
                revision,
                result: value,
            },
            Executed::Failed(message) => {
                CommandResult::rejected(reject::RUNTIME, message).with_revision(revision)
            }
            Executed::NotRouted(message) => {
                CommandResult::rejected(reject::NOT_ROUTED_YET, message).with_revision(revision)
            }
            Executed::Rejected { code, message } => {
                CommandResult::rejected(&code, message).with_revision(revision)
            }
            Executed::Preempted => CommandResult::rejected(
                reject::PREEMPTED,
                "중단 또는 종료 요청이 먼저 처리되어 이 메시지는 실행되지 않았습니다.",
            )
            .with_revision(revision),
        };

        self.finish(
            token,
            deployment_id,
            &conversation_id,
            result,
            &command_id,
            &client_request_id,
            revision,
            true,
        )
        .await
    }

    /// Runs the command, on its lane when it has one.
    async fn execute(
        &self,
        deployment_id: &str,
        inner: &InnerCommand,
        browser_key_id: &str,
        account_user_id: &str,
        // Whether the asker is a browser on this computer — see `CommandMeta::local`.
        local: bool,
    ) -> Executed {
        let conversation_id = inner.common().conversation_id.to_string();
        let command_id = inner.common().command_id.to_string();

        // `conversation.start`'s row is created before its acceptance is recorded — see
        // `run_gated` — so by the time execution begins the conversation is already this server's
        // and the very next command finds it owned and gated.

        // Design §8 — "턴 중단·세션 종료는 대기 메시지보다 우선한다". These two take no lane lock;
        // they cancel what is queued and go straight to the runtime.
        if inner.preempts_queue() {
            self.lanes
                .lane(&LaneKey::new(deployment_id, &conversation_id))
                .preempt();
            return self.call_backend(deployment_id, inner, browser_key_id, account_user_id, local).await;
        }

        // A `conversation.resume` moves the generation forward before it runs, so that events of
        // the new process number from 0 (§4.3) and commands for the old one read as stale.
        if let InnerCommand::ConversationResume(resume) = inner {
            let _ = turns::set_generation(
                self.ctx.as_ref(),
                deployment_id,
                &conversation_id,
                resume.generation,
            );
        }

        if !inner.is_conversation_scoped() || inner.is_attachment() {
            // The control envelope carries no turn: capabilities, runners, templates, jobs and
            // attachments are not a conversation's business and must not queue behind one.
            //
            // An `attachment.*` command names a conversation — that is what its quota is counted
            // against and what its ownership check is — but it is still not a turn, so it takes
            // the same lane-free path. Otherwise uploading a screenshot while the agent is
            // answering would block until the answer finished (RLY-3-5).
            return self.call_backend(deployment_id, inner, browser_key_id, account_user_id, local).await;
        }

        let lane = self.lanes.lane(&LaneKey::new(deployment_id, &conversation_id));
        match lane
            .run(&command_id, || {
                self.call_backend(deployment_id, inner, browser_key_id, account_user_id, local)
            })
            .await
        {
            Turn::Ran(executed) => executed,
            Turn::Preempted => Executed::Preempted,
        }
    }

    async fn call_backend(
        &self,
        deployment_id: &str,
        inner: &InnerCommand,
        browser_key_id: &str,
        account_user_id: &str,
        local: bool,
    ) -> Executed {
        match self
            .backend
            .run(BackendRequest {
                deployment_id: deployment_id.to_string(),
                command: inner.clone(),
                browser_key_id: browser_key_id.to_string(),
                account_user_id: account_user_id.to_string(),
                local,
            })
            .await
        {
            Ok(value) => Executed::Ok(value),
            Err(message) if message == reject::NOT_ROUTED_YET => Executed::NotRouted(format!(
                "`{}` 은 아직 이 경로로 연결되지 않았습니다.",
                inner.type_name()
            )),
            Err(message) => match split_coded(&message) {
                Some((code, text)) => Executed::Rejected {
                    code: code.to_string(),
                    message: text.to_string(),
                },
                None => Executed::Failed(message),
            },
        }
    }

    // ---- recording ----

    /// Records the terminal event, stores the result for a resend, and builds the response.
    ///
    /// `record_event` is false for exactly one case: a refusal on a conversation this deployment
    /// does not own. Writing that refusal into `events` would let an approved browser put rows in
    /// any conversation partition it can name, and design §7 is explicit that a conversation's
    /// record is not touched before ownership is established. The refusal still travels in the
    /// response frame, and the `commands` row still records it, so a resend is answered from the
    /// store rather than re-evaluated.
    #[allow(clippy::too_many_arguments)]
    async fn finish(
        &self,
        token: CommandToken,
        deployment_id: &str,
        conversation_id: &str,
        result: CommandResult,
        command_id: &str,
        client_request_id: &str,
        revision: u32,
        record_event: bool,
    ) -> CommandOutcome {
        let event = event_for(&result, conversation_id, command_id, client_request_id, revision);
        let recorded = if record_event {
            self.record(deployment_id, conversation_id, event.clone())
        } else {
            None
        };
        let (response, generation, seq) = match recorded {
            Some(r) => (r.event, r.generation, Some(r.seq)),
            None => (event, 0, None),
        };
        let emitted_at_ms = response.common().emitted_at_ms;

        let stored = RecordedResult {
            result,
            generation,
            seq: seq.unwrap_or(0),
            emitted_at_ms,
        };
        if let Err(e) = self.dedupe.finish(token, &stored) {
            // The command ran; only the receipt failed. Saying so is the honest answer — the next
            // resend will read the row as `accepted` with no result and be told 확인 불가, which is
            // design §8's rule and not something to paper over.
            eprintln!("[relay] command result not recorded: {e}");
        }
        CommandOutcome { response, seq }
    }

    /// §3.4 — a repeat is answered from the record, and nothing runs.
    ///
    /// Public because step 5 happens in the transport (see `transport::envelope::run_command`):
    /// the pair is found to be a repeat before the plaintext exists, so the transport holds the
    /// [`Duplicate`] and asks the core to turn it into the event that answers it.
    pub fn answer_duplicate(
        &self,
        command_id: &str,
        client_request_id: &str,
        conversation_id: &str,
        duplicate: Duplicate,
    ) -> CommandOutcome {
        let response = match duplicate {
            Duplicate::Recorded(stored) => {
                // §3.4 — "그대로 돌려준다". The numbers are the ones the event was recorded under,
                // not new ones.
                let mut event = event_for(
                    &stored.result,
                    conversation_id,
                    command_id,
                    client_request_id,
                    revision_of(&stored.result),
                );
                event.stamp(stored.generation, stored.seq, stored.emitted_at_ms);
                event
            }
            Duplicate::InFlight => InnerEvent::CommandAccepted(CommandAccepted {
                conversation_id: conversation_id.to_string(),
                generation: 0,
                seq: 0,
                emitted_at_ms: 0,
                command_id: command_id.to_string(),
                client_request_id: client_request_id.to_string(),
                revision: 0,
                duplicate: true,
            }),
            // Design §8 — 중단·확인 불가. The row stays in `accepted`, so every later resend gets
            // this same answer rather than a fresh attempt.
            Duplicate::Unverified => InnerEvent::CommandRejected(CommandRejected {
                conversation_id: conversation_id.to_string(),
                generation: 0,
                seq: 0,
                emitted_at_ms: 0,
                command_id: command_id.to_string(),
                client_request_id: client_request_id.to_string(),
                code: reject::UNVERIFIED_AFTER_RESTART.into(),
                message: "이 명령은 앱이 중단되어 실행 여부를 확인할 수 없습니다.".into(),
                current_revision: None,
                retryable: false,
            }),
        };
        CommandOutcome { response, seq: None }
    }

    /// A refusal with no row behind it — the store is closed, or the server is not registered.
    fn reject_unrecorded(
        &self,
        command_id: &str,
        client_request_id: &str,
        conversation_id: &str,
        code: &str,
        message: String,
    ) -> CommandOutcome {
        CommandOutcome {
            response: InnerEvent::CommandRejected(CommandRejected {
                conversation_id: conversation_id.to_string(),
                generation: 0,
                seq: 0,
                emitted_at_ms: 0,
                command_id: command_id.to_string(),
                client_request_id: client_request_id.to_string(),
                code: code.to_string(),
                message,
                current_revision: None,
                retryable: code == reject::STORAGE_UNAVAILABLE,
            }),
            seq: None,
        }
    }

    /// Records an event and hands back what the log stamped it with.
    ///
    /// `None` is not fatal: the live copy still reached the browser through the sink, and §4.3
    /// already says a gap in `seq` means "re-read the snapshot".
    fn record(
        &self,
        deployment_id: &str,
        conversation_id: &str,
        event: InnerEvent,
    ) -> Option<Recorded> {
        match self.events.record(deployment_id, conversation_id, event) {
            Ok(recorded) => Some(recorded),
            Err(e) => {
                eprintln!("[relay] command event not recorded: {e}");
                None
            }
        }
    }
}

/// The result of running one command.
enum Executed {
    Ok(serde_json::Value),
    Failed(String),
    NotRouted(String),
    /// The backend refused and named the `command.rejected.code` itself — see [`coded_rejection`].
    Rejected { code: String, message: String },
    Preempted,
}

/// The separator that marks a backend error as carrying its own rejection code.
///
/// `CommandBackend::run` answers `Result<Value, String>`, and until RLY-3-2 every `Err` meant the
/// same thing: `runtime_error` with that text. Some refusals need to be told apart by a browser —
/// a workspace that is not this server's (`workspace_not_found`) is a different thing from a
/// folder dialog nobody answered (`native_confirm_required`) — so the code travels in the string.
///
/// U+0001 rather than a printable marker: it cannot occur in a message meant for a person, so an
/// ordinary error can never be mistaken for a coded one.
const CODED_REJECTION: char = '\u{1}';

/// A backend error that names the `command.rejected.code` it should become.
pub fn coded_rejection(code: &str, message: impl Into<String>) -> String {
    format!("{CODED_REJECTION}{code}{CODED_REJECTION}{}", message.into())
}

/// Splits [`coded_rejection`] back into `(code, message)`.
fn split_coded(message: &str) -> Option<(&str, &str)> {
    message.strip_prefix(CODED_REJECTION)?.split_once(CODED_REJECTION)
}

/// §3.3 — which commands move the conversation's revision.
///
/// The reads do not, and neither does `permission.respond`: its races are settled by "first answer
/// wins", so bumping the revision would make a second tab's *unrelated* prompt fail for the wrong
/// reason.
fn changes_state(inner: &InnerCommand) -> bool {
    matches!(
        inner,
        InnerCommand::ConversationStart(_)
            | InnerCommand::ConversationPrompt(_)
            | InnerCommand::ConversationInterrupt(_)
            | InnerCommand::ConversationStop(_)
            | InnerCommand::ConversationResume(_)
            | InnerCommand::ConversationSetModel(_)
            | InnerCommand::ConversationSetMode(_)
            | InnerCommand::ConversationSetEffort(_)
            | InnerCommand::TemplatesPut(_)
    )
}

/// Which commands start work the outbox has to have room for (design §8).
fn starts_a_turn(inner: &InnerCommand) -> bool {
    matches!(
        inner,
        InnerCommand::ConversationStart(_)
            | InnerCommand::ConversationPrompt(_)
            | InnerCommand::ConversationResume(_)
            | InnerCommand::JobDispatch(_)
    )
}

fn generation_rule(inner: &InnerCommand, control: bool) -> GenerationRule {
    if control || matches!(inner, InnerCommand::ConversationStart(_)) {
        GenerationRule::Ignore
    } else if matches!(inner, InnerCommand::ConversationResume(_)) {
        GenerationRule::AtLeast
    } else {
        GenerationRule::Exact
    }
}

fn revision_of(result: &CommandResult) -> u32 {
    match result {
        CommandResult::Completed { revision, .. } => *revision,
        CommandResult::Rejected { current_revision, .. } => current_revision.unwrap_or(0),
    }
}

/// Turns a stored result back into the event §4.2 defines for it.
///
/// Built fresh rather than stored whole, because `seq`, `generation` and `emittedAtMs` belong to
/// the event log and a replayed event must not claim numbers that were never issued.
fn event_for(
    result: &CommandResult,
    conversation_id: &str,
    command_id: &str,
    client_request_id: &str,
    revision: u32,
) -> InnerEvent {
    match result {
        CommandResult::Completed {
            outcome,
            revision: recorded,
            result,
        } => InnerEvent::CommandCompleted(CommandCompleted {
            conversation_id: conversation_id.to_string(),
            generation: 0,
            seq: 0,
            emitted_at_ms: 0,
            command_id: command_id.to_string(),
            client_request_id: client_request_id.to_string(),
            outcome: outcome.clone(),
            revision: *recorded.max(&revision),
            result: result.clone(),
        }),
        CommandResult::Rejected {
            code,
            message,
            current_revision,
            retryable,
        } => InnerEvent::CommandRejected(CommandRejected {
            conversation_id: conversation_id.to_string(),
            generation: 0,
            seq: 0,
            emitted_at_ms: 0,
            command_id: command_id.to_string(),
            client_request_id: client_request_id.to_string(),
            code: code.clone(),
            message: message.clone(),
            current_revision: *current_revision,
            retryable: *retryable,
        }),
    }
}

// ---------------------------------------------------------------------------
// The real backend
// ---------------------------------------------------------------------------

/// [`CommandBackend`] over the ported runtime — `sessions`, `dispatch`, `runners`.
///
/// The protocol's `conversationId` and the session store's id are different namespaces: the browser
/// proposes a `conv_…` and `sessions::start` mints its own uuid. The map below joins them, and
/// since RLY-2-7 `conversations.session_id` is the durable copy of the same join. Since IST-48 the
/// column is read first (the trigger worker relaunches conversations behind this map's back) and
/// the map is the fallback when it has no answer, so a follow-up prompt after a restart reaches the
/// session `sessions::restore` brought back instead of answering "이 대화의 실행 세션을 찾을 수 없습니다".
pub struct RuntimeBackend {
    ctx: super::SharedRuntime,
    sessions: super::sessions::SessionStore,
    jobs: super::jobs::JobStore,
    /// `(deploymentId, conversationId) -> session id`. D8: keyed on the pair.
    session_ids: Mutex<HashMap<(String, String), String>>,
    /// The quick-chat coordinator (RLY-3-6), attached after construction for the same reason the
    /// trigger worker is: it is built from this backend's session store and job locks. `None` in a
    /// build that never started one, and then a `quick.*` command is refused rather than silently
    /// doing nothing.
    quickchat: Mutex<Option<Arc<super::quickchat::QuickChat>>>,
    /// The personal-trigger worker (RLY-3-7), attached after construction because it is built
    /// *from* this backend's session store and job locks — `trigger.list` is a read of its state.
    /// `None` in a build that never started one, and then the command is refused rather than
    /// answered with an empty list that would read as "nothing is waiting for approval".
    triggers: Mutex<Option<Arc<super::triggers::TriggerWorker>>>,
    /// What `conversation.share` needs (RLY-4-3b): the **core's** outbox, so a backfill counts against
    /// the same ceiling the core refuses new turns on, and the one call that deletes a server copy.
    ///
    /// Attached after construction, like the two above, because the outbox belongs to the
    /// `CommandCore` that is built *from* this backend. Unset, `conversation.share` is refused with
    /// `not_routed_yet` rather than answered — a build that cannot upload must not report that it
    /// shared something.
    share: Mutex<Option<(super::outbox::Outbox, Arc<dyn super::share::ShareApi>)>>,
    /// What `attachment.put-remote` needs (RLY-4-6): the presign route and the object store, both
    /// behind traits so a test drives them without a socket.
    ///
    /// Attached after construction like the three above, and for the same reason: the presign is
    /// signed with this device's key, which is not known until a server has been paired. Unset, the
    /// command is refused — an app that cannot fetch the object cannot re-run the checks, and design
    /// §7.1 puts the checks on this side.
    remote_attachments: Mutex<
        Option<(
            Arc<dyn super::remote_attachments::PresignApi>,
            Arc<dyn super::remote_attachments::ObjectStore>,
        )>,
    >,
}

/// How many jobs may run at once. The desktop app's number, kept so a port does not change
/// behaviour.
const MAX_CONCURRENT_JOBS: usize = 2;

/// `workspace.cli-sessions` with no `limit`. The desktop caller's own default.
const DEFAULT_CLI_SESSIONS: u32 = 30;

/// The most `workspace.cli-sessions` will answer with, whatever is asked for.
///
/// A ceiling rather than a preference: every entry costs a file open to read its first user message,
/// and the number is chosen by a remote page. Same reasoning as `job.log`'s tail cap.
const MAX_CLI_SESSIONS: usize = 100;

impl RuntimeBackend {
    pub fn new(ctx: super::SharedRuntime) -> RuntimeBackend {
        RuntimeBackend {
            ctx,
            sessions: super::sessions::SessionStore::new(),
            jobs: super::jobs::JobStore::new(MAX_CONCURRENT_JOBS),
            session_ids: Mutex::new(HashMap::new()),
            triggers: Mutex::new(None),
            quickchat: Mutex::new(None),
            share: Mutex::new(None),
            remote_attachments: Mutex::new(None),
        }
    }

    /// Hands the backend what `attachment.put-remote` needs (RLY-4-6). Replaces any previous pair.
    pub fn set_remote_attachments(
        &self,
        presign: Arc<dyn super::remote_attachments::PresignApi>,
        objects: Arc<dyn super::remote_attachments::ObjectStore>,
    ) {
        *self.remote_attachments.lock().expect("remote attachment lock") = Some((presign, objects));
    }

    /// Hands the backend what `conversation.share` needs (RLY-4-3b). Replaces any previous pair.
    pub fn set_share(
        &self,
        outbox: super::outbox::Outbox,
        api: Arc<dyn super::share::ShareApi>,
    ) {
        *self.share.lock().expect("share lock") = Some((outbox, api));
    }

    /// Hands the backend the trigger worker, once it exists. Replaces any previous one.
    pub fn set_triggers(&self, worker: Arc<super::triggers::TriggerWorker>) {
        *self.triggers.lock().expect("trigger worker lock") = Some(worker);
    }

    /// Hands the backend the quick-chat coordinator (RLY-3-6). Replaces any previous one.
    pub fn set_quickchat(&self, quickchat: Arc<super::quickchat::QuickChat>) {
        *self.quickchat.lock().expect("quickchat lock") = Some(quickchat);
    }

    /// The coordinator, when this conversation is a quick chat and one is attached.
    ///
    /// Read off the stored `kind` rather than off the command, because the command cannot be
    /// trusted to say which kind of conversation it is talking to — `conversation.start` fixed
    /// that at creation and the row is what remembers it.
    fn quickchat_for(&self, deployment_id: &str, conversation_id: &str) -> Option<Arc<super::quickchat::QuickChat>> {
        let quick = turns::read(self.ctx.as_ref(), deployment_id, conversation_id)
            .ok()
            .flatten()
            .is_some_and(|row| row.kind == "quick");
        if !quick {
            return None;
        }
        self.quickchat.lock().expect("quickchat lock").as_ref().map(Arc::clone)
    }

    /// The coordinator for a `quick.*` command, or the refusal that says why not.
    fn quickchat_required(
        &self,
        deployment_id: &str,
        conversation_id: &str,
    ) -> Result<Arc<super::quickchat::QuickChat>, String> {
        self.quickchat_for(deployment_id, conversation_id).ok_or_else(|| {
            coded_rejection(
                super::quickchat::CODE_NOT_QUICK,
                "이 대화는 빠른대화가 아닙니다.",
            )
        })
    }

    pub fn sessions(&self) -> &super::sessions::SessionStore {
        &self.sessions
    }

    pub fn jobs(&self) -> &super::jobs::JobStore {
        &self.jobs
    }

    /// Brings one server's sessions back after a restart, and with them the conversation join.
    ///
    /// Two halves that have to happen together: `sessions::restore` reads the session index from
    /// disk (the children are gone, so the records come back `Exited` and resumable), and
    /// `conversations::session_joins` reads which conversation each of them belongs to. Restoring
    /// only the first leaves a session nothing can name; only the second leaves a name pointing at
    /// no session.
    ///
    /// Returns how many sessions were restored.
    pub async fn restore(&self, deployment_id: &str) -> Result<usize, String> {
        let restored =
            super::sessions::restore(self.ctx.as_ref(), &self.sessions, deployment_id).await?;
        match super::conversations::session_joins(self.ctx.as_ref(), deployment_id) {
            Ok(joins) => {
                let mut map = self.session_ids.lock().expect("session map lock");
                for (conversation_id, session_id) in joins {
                    map.insert((deployment_id.to_string(), conversation_id), session_id);
                }
            }
            Err(e) => eprintln!("[relay] conversation↔session join not restored: {e}"),
        }
        Ok(restored)
    }

    /// Records the join in both places. The row is the truth; the map is the copy that costs no
    /// query on the hot path.
    fn join(&self, deployment_id: &str, conversation_id: &str, session_id: &str) {
        self.session_ids.lock().expect("session map lock").insert(
            (deployment_id.to_string(), conversation_id.to_string()),
            session_id.to_string(),
        );
        if let Err(e) =
            super::conversations::set_session_id(self.ctx.as_ref(), deployment_id, conversation_id, session_id)
        {
            // The session is running either way; what is lost is the link across a restart. Said
            // out loud rather than swallowed, because the symptom later is a conversation that
            // cannot be prompted and no reason for it.
            eprintln!("[relay] conversation↔session join not stored: {e}");
        }
    }

    /// The CLI session a conversation is running on, or `None`. The read-only half of the join,
    /// for a caller that wants to know rather than to act — the `/v1` routes and the tests.
    pub fn session_for(&self, deployment_id: &str, conversation_id: &str) -> Option<String> {
        self.session_id(deployment_id, conversation_id).ok()
    }

    /// The checkout a `wks_` id names (RLY-3-3).
    ///
    /// One helper for all six `workspace.git-*` arms so that the resolve and the way a refusal is
    /// spelled cannot differ between them: `workspace_not_found` for an id that is not this
    /// server's, `native_confirm_required` for a workspace nobody has chosen a folder for yet.
    /// `sandbox::root_for` runs the registry's answer through `ensure_allowed_cwd`, so a mapping
    /// that was removed after registration is refused here rather than read from.
    /// The directory a conversation should open in, for the workspace it names (RLY-5-62).
    ///
    /// Through [`workspace_root`](RuntimeBackend::workspace_root), which is `sandbox::root_for` —
    /// the same resolution the 작업 commands use, so a conversation opens in a directory that has
    /// passed the same check rather than one this arm looked up for itself.
    ///
    /// `None` when the conversation names no workspace, when the id names nothing, or when the
    /// mapping has no folder chosen yet. All three mean the same thing to `sessions::start`: the
    /// app decides, which is its configured default. Not an error — a quick chat legitimately
    /// carries no workspace at all.
    /// The session a prompt should go to, starting a new one when the old one is gone (RLY-5-63).
    ///
    /// A CLI child does not outlive much — the app restarting, an idle timeout, its own crash. The
    /// conversation survives all three: its transcript is in the log and its start arguments are on
    /// the row. But `send_prompt` refused a session whose status is `Exited`, so the answer to a
    /// perfectly ordinary "carry on" was `세션이 종료되었습니다` — and the conversation showed 대기
    /// while being unable to accept anything, because a conversation's state comes from its last
    /// event and no event says "the child died".
    ///
    /// So a dead session is replaced rather than reported. `resumeSessionId` carries the CLI's own
    /// id, which is what lets the runner pick the thread up instead of starting a stranger; the
    /// runner, model, mode and folder come from the row the conversation was started with, so the
    /// replacement is the same session in every respect the user can see.
    ///
    /// Not a silent retry of the *prompt*: this replaces the process, and the prompt is then sent
    /// once, by the caller, exactly as it would have been.
    async fn session_for_prompt(
        &self,
        deployment_id: &str,
        conversation_id: &str,
    ) -> Result<String, String> {
        if let Some(id) = self.live_session_id(deployment_id, conversation_id).await {
            return Ok(id);
        }
        let current = self.session_id(deployment_id, conversation_id).ok();

        let start = super::conversations::load_start(self.ctx.as_ref(), deployment_id, conversation_id)
            .map_err(|e| e.to_string())?;
        if start.runner_id.trim().is_empty() {
            // Nothing to start one *from*. The old message is the honest answer here.
            return Err("세션이 종료되었습니다".to_string());
        }
        // The CLI's own id, so the runner continues the thread rather than opening a new one.
        let native = match current.as_deref() {
            Some(id) => self
                .sessions
                .get(deployment_id, id)
                .await
                .and_then(|session| session.native_session_id),
            None => None,
        };
        let session = super::sessions::start(
            &self.ctx,
            &self.sessions,
            super::sessions::StartInput {
                issue_code: String::new(),
                issue_title: start.title.clone(),
                deployment_id: deployment_id.to_string(),
                title: start.title.clone(),
                runner_id: start.runner_id.clone(),
                model: start.model.clone(),
                cwd: self.start_cwd(deployment_id, &start.workspace_id).await,
                resume_session_id: native,
                permission_mode: Some(start.mode.clone()),
                effort: start.effort.clone(),
                isolated: false,
                connect_mcp: None,
                job_token: None,
                job_lease: None,
                // The replacement runs as the conversation's own account (IST-75).
                account_user_id: super::conversations::account_of(
                    self.ctx.as_ref(),
                    deployment_id,
                    conversation_id,
                ),
            },
        )
        .await?;
        // The conversation now points at the new child, for this run and the next restart.
        self.session_ids.lock().expect("session map lock").insert(
            (deployment_id.to_string(), conversation_id.to_string()),
            session.id.clone(),
        );
        if let Err(e) = super::conversations::set_session_id(
            self.ctx.as_ref(),
            deployment_id,
            conversation_id,
            &session.id,
        ) {
            eprintln!("[relay] 대화-세션 연결을 저장하지 못했습니다: {e}");
        }
        eprintln!(
            "[relay] {conversation_id} 의 세션이 종료되어 새로 시작했습니다 ({})",
            session.id
        );
        Ok(session.id)
    }

    /// The conversation's session, when its child is still running.
    async fn live_session_id(&self, deployment_id: &str, conversation_id: &str) -> Option<String> {
        let id = self.session_id(deployment_id, conversation_id).ok()?;
        let alive = self
            .sessions
            .get(deployment_id, &id)
            .await
            .is_some_and(|session| {
                !matches!(
                    session.status,
                    super::sessions::SessionStatus::Exited | super::sessions::SessionStatus::Failed
                )
            });
        alive.then_some(id)
    }

    /// Writes a model or mode into the start record — what `session_for_prompt` relaunches from —
    /// and pushes the result as a snapshot, which is how every tab learns of it (IST-35).
    ///
    /// An ended conversation has no child to tell, so this *is* the change there: the next prompt
    /// restarts it with the value picked. `false` when there is no start record to write to.
    fn update_start(
        &self,
        deployment_id: &str,
        conversation_id: &str,
        edit: impl FnOnce(&mut super::conversations::StartMeta),
    ) -> Result<bool, String> {
        let mut start =
            super::conversations::load_start(self.ctx.as_ref(), deployment_id, conversation_id)
                .map_err(|e| e.to_string())?;
        // Same rule as the bridge: an empty record is not a start record to fill in.
        if start.runner_id.trim().is_empty() {
            return Ok(false);
        }
        let before = start.clone();
        edit(&mut start);
        if start == before {
            return Ok(true);
        }
        super::conversations::save_start(self.ctx.as_ref(), deployment_id, conversation_id, &start)
            .map_err(|e| e.to_string())?;
        match super::conversations::snapshot(&self.ctx, deployment_id, conversation_id) {
            Ok(Some((event, _))) => {
                if let Err(e) = super::outbox::EventLog::new(self.ctx.clone()).record(
                    deployment_id,
                    conversation_id,
                    event,
                ) {
                    eprintln!("[relay] conversation snapshot not recorded: {e}");
                }
            }
            Ok(None) => {}
            Err(e) => eprintln!("[relay] conversation snapshot not built: {e}"),
        }
        Ok(true)
    }

    async fn start_cwd(&self, deployment_id: &str, workspace_id: &str) -> Option<String> {
        if workspace_id.trim().is_empty() {
            return None;
        }
        self.workspace_root(deployment_id, workspace_id)
            .await
            .ok()
            .map(|path| path.display().to_string())
    }

    async fn workspace_root(
        &self,
        deployment_id: &str,
        workspace_id: &str,
    ) -> Result<std::path::PathBuf, String> {
        super::sandbox::root_for(self.ctx.as_ref(), deployment_id, workspace_id)
            .await
            .map_err(workspace_rejection)
    }

    fn session_id(&self, deployment_id: &str, conversation_id: &str) -> Result<String, String> {
        let key = (deployment_id.to_string(), conversation_id.to_string());
        // The column first: the trigger worker relaunches a conversation it continues (IST-48)
        // and writes only the column, so a map entry can name a child that has been replaced.
        // The map answers when the column has nothing or cannot be read.
        match super::conversations::session_id(self.ctx.as_ref(), deployment_id, conversation_id) {
            Ok(Some(id)) => {
                self.session_ids
                    .lock()
                    .expect("session map lock")
                    .insert(key, id.clone());
                return Ok(id);
            }
            Ok(None) => {}
            Err(e) => eprintln!("[relay] conversation session not read: {e}"),
        }
        self.session_ids
            .lock()
            .expect("session map lock")
            .get(&key)
            .cloned()
            .ok_or_else(|| "이 대화의 실행 세션을 찾을 수 없습니다".to_string())
    }
}

impl CommandBackend for RuntimeBackend {
    fn run<'a>(
        &'a self,
        request: BackendRequest,
    ) -> BackendFuture<'a, Result<serde_json::Value, String>> {
        Box::pin(async move {
            let deployment = request.deployment_id;
            let conversation = request.command.common().conversation_id.to_string();
            // RLY-3-6 — the one argument a quick-chat arm needs from §3.0 rather than from its own
            // fields: `quick.start-issue-work` dispatches once per `commandId`, so the id has to
            // reach the coordinator.
            let command_id = request.command.common().command_id.to_string();
            option_values_ok(&request.command)?;

            match request.command {
                InnerCommand::ConversationStart(start) => {
                    // RLY-3-6. A quick chat starts no child here. Its model call belongs to a
                    // turn, and which transport answers it — a resident CLI session or one HTTP
                    // request — is the coordinator's to decide when the first prompt arrives. A
                    // conversation on an HTTP runner has no session at all, and spawning one for
                    // it at `start` would fail the whole command for a process it never needed.
                    let quick = matches!(start.kind, super::protocol::ConversationKind::Quick)
                        && self.quickchat.lock().expect("quickchat lock").is_some();
                    let start_cwd = self.start_cwd(&deployment, &start.workspace_id).await;
                    // IST-111 — the project's default effort, else the runner's.
                    let project_effort = super::workspaces::resolve(
                        self.ctx.as_ref(),
                        &deployment,
                        &start.workspace_id,
                    )
                    .ok()
                    .and_then(|w| w.default_effort);
                    let effort = super::sessions::initial_effort(
                        self.ctx.as_ref(),
                        &start.runner_id,
                        project_effort.as_deref(),
                    )
                    .await;
                    // IST-111 — no mode asked for: the runner's default.
                    let mode =
                        super::sessions::initial_mode(self.ctx.as_ref(), &start.runner_id, &start.mode)
                            .await;
                    let session = if quick {
                        None
                    } else {
                        Some(super::sessions::start(
                            &self.ctx,
                            &self.sessions,
                            super::sessions::StartInput {
                                issue_code: start.issue_code.clone().unwrap_or_default(),
                                issue_title: start.title.clone(),
                                deployment_id: deployment.clone(),
                                title: start.title.clone(),
                                runner_id: start.runner_id.clone(),
                                model: start.model.clone(),
                                // No absolute path crosses the protocol (design §5) — the browser
                                // names a `workspaceId` and **this side** turns it into a
                                // directory, which is the whole point of the registry. That
                                // resolution was never written: this field said `None` with a note
                                // that it would arrive "until then", RLY-3-2 landed, and the note
                                // outlived it. Every conversation ran in the app's default folder,
                                // so a project whose source had been registered still opened
                                // somewhere else and the agent reported a directory nobody chose.
                                cwd: start_cwd.clone(),
                                resume_session_id: None,
                                permission_mode: Some(mode.clone()),
                                effort: effort.clone(),
                                isolated: false,
                                connect_mcp: None,
                                job_token: None,
                                job_lease: None,
                                // The starting browser's account (IST-75), which the core has
                                // already recorded on the conversation row.
                                account_user_id: request.account_user_id.clone(),
                            },
                        )
                        .await?)
                    };
                    if let Some(session) = &session {
                        self.join(&deployment, &conversation, &session.id);
                    }
                    // §4.2 makes these required fields of `conversation.snapshot` and no recorded
                    // event carries them, so the start is the one moment they can be written down.
                    if let Err(e) = super::conversations::save_start(
                        self.ctx.as_ref(),
                        &deployment,
                        &conversation,
                        &super::conversations::StartMeta {
                            org_id: start.org_id.clone(),
                            workspace_id: start.workspace_id.clone(),
                            runner_id: start.runner_id.clone(),
                            model: start.model.clone(),
                            mode: mode.clone(),
                            effort: effort.clone(),
                            title: start.title.clone(),
                        },
                    ) {
                        eprintln!("[relay] conversation start arguments not stored: {e}");
                    }
                    Ok(serde_json::json!({ "state": if quick { "idle" } else { "running" } }))
                }
                InnerCommand::ConversationPrompt(prompt) => {
                    // The question, written down (RLY-5-61).
                    //
                    // Nothing recorded it before: `command.accepted` carries ids and a revision,
                    // never the text. So a reload rebuilt the agent's replies out of the log and
                    // had nothing to put above them — answers with no questions. It goes in ahead
                    // of the turn it starts, so the order on screen is the order it happened in,
                    // and it carries the **typed** text rather than the attachment-augmented copy
                    // the runner gets: what the user asked is what should come back.
                    //
                    // `turnId` is this command's id. A question is its own turn, not part of the
                    // answer's, and the command id is already unique per prompt.
                    super::outbox::EventLog::new(self.ctx.clone())
                        .record(
                            &deployment,
                            &conversation,
                            InnerEvent::ConversationDelta(super::protocol::ConversationDelta {
                                conversation_id: conversation.clone(),
                                generation: 0,
                                seq: 0,
                                emitted_at_ms: 0,
                                turn_id: command_id.clone(),
                                channel: "user".into(),
                                text_delta: prompt.text.clone(),
                            }),
                        )
                        .map_err(|e| e.to_string())?;
                    // RLY-3-5. The browser names attachment **ids**; the runner opens **paths**.
                    // This is the one place the two meet, and it is the same shape the desktop app
                    // sent: the staged files are listed above the question so the CLI reads them
                    // itself (`agentAskStore`'s "[첨부 파일 …]" block). No new `sessions` entry
                    // point — `send_prompt` is the path a prompt takes, attachments or not.
                    // Resolved before the quick-chat branch so a quick chat gets them too (IST-7).
                    let text = match prompt.attachment_ids.as_deref() {
                        None | Some([]) => prompt.text.clone(),
                        Some(ids) => {
                            let paths = super::attachments::paths_for(
                                self.ctx.as_ref(),
                                &deployment,
                                &conversation,
                                ids,
                            )
                            .map_err(attachment_rejection)?;
                            with_attachments(&prompt.text, &paths)
                        }
                    };
                    // RLY-3-6. A quick chat's turn is the app's own model↔tool loop, not a prompt
                    // handed to a CLI — so it is routed before the session lookup, which a quick
                    // conversation on an HTTP runner does not have an answer for.
                    if let Some(quick) = self.quickchat_for(&deployment, &conversation) {
                        return quick.prompt(
                            &deployment,
                            &conversation,
                            super::quickchat::PromptInput {
                                command_id: command_id.clone(),
                                text,
                                browser_tab_id: prompt.browser_tab_id.clone(),
                            },
                        );
                    }
                    // Held until the prompt is in, so the trigger worker cannot swap the child
                    // in between (IST-48).
                    let _held = self.sessions.lock_conversation(&deployment, &conversation).await;
                    let id = self.session_for_prompt(&deployment, &conversation).await?;
                    super::sessions::send_prompt(
                        self.ctx.as_ref(),
                        &self.sessions,
                        &deployment,
                        &id,
                        &text,
                    )
                    .await?;
                    Ok(serde_json::json!({ "delivered": true }))
                }
                InnerCommand::ConversationInterrupt(_) => {
                    // RLY-3-6. Stopping a quick chat is stopping the loop, not only the child: the
                    // lane pre-emption ahead of this arm cancels what is queued, and the
                    // coordinator's flag is what ends the turn already running.
                    if let Some(quick) = self.quickchat_for(&deployment, &conversation) {
                        return quick.interrupt(&deployment, &conversation).await;
                    }
                    let id = self.session_id(&deployment, &conversation)?;
                    super::sessions::interrupt(&self.sessions, &deployment, &id).await?;
                    Ok(serde_json::json!({ "interrupted": true }))
                }
                InnerCommand::ConversationStop(_) => {
                    // RLY-3-6. A quick chat on an HTTP runner has no child to stop, and one on a
                    // CLI runner has a session the coordinator owns. Either way, ending it is
                    // ending the loop — the alternative here is a session lookup that answers
                    // "이 대화의 실행 세션을 찾을 수 없습니다" for a conversation that is working.
                    if let Some(quick) = self.quickchat_for(&deployment, &conversation) {
                        quick.interrupt(&deployment, &conversation).await?;
                        return Ok(serde_json::json!({ "stopped": true }));
                    }
                    let id = self.session_id(&deployment, &conversation)?;
                    super::sessions::stop(&self.sessions, &deployment, &id).await?;
                    Ok(serde_json::json!({ "stopped": true }))
                }
                InnerCommand::ConversationResume(resume) => {
                    let id = self.session_id(&deployment, &conversation)?;
                    let session = super::sessions::resume(
                        &self.ctx,
                        &self.sessions,
                        &deployment,
                        &id,
                        None,
                    )
                    .await?;
                    let _ = resume;
                    Ok(serde_json::json!({ "state": format!("{:?}", session.status) }))
                }
                InnerCommand::ConversationSetModel(set) => {
                    let model = set.model.trim().to_string();
                    match self.live_session_id(&deployment, &conversation).await {
                        Some(id) => {
                            super::sessions::set_model(
                                self.ctx.as_ref(),
                                &self.sessions,
                                &deployment,
                                &id,
                                &set.model,
                            )
                            .await?;
                            // Kept for the next relaunch too — without it a model switched in place
                            // went back to the launch one as soon as the child restarted.
                            if let Err(e) =
                                self.update_start(&deployment, &conversation, |s| s.model = model)
                            {
                                eprintln!("[relay] conversation model not stored: {e}");
                            }
                        }
                        None => {
                            if !self.update_start(&deployment, &conversation, |s| s.model = model)? {
                                return Err("세션이 종료되었습니다".to_string());
                            }
                        }
                    }
                    Ok(serde_json::json!({ "model": set.model }))
                }
                InnerCommand::ConversationSetMode(set) => {
                    match self.live_session_id(&deployment, &conversation).await {
                        // The bridge writes a live session's mode to the start record once the
                        // session reports it (`bridge::on_mode`).
                        Some(id) => {
                            super::sessions::set_mode(
                                self.ctx.as_ref(),
                                &self.sessions,
                                &deployment,
                                &id,
                                &set.mode,
                            )
                            .await?;
                        }
                        None => {
                            let mode = set.mode.clone();
                            if !self.update_start(&deployment, &conversation, |s| s.mode = mode)? {
                                return Err("세션이 종료되었습니다".to_string());
                            }
                        }
                    }
                    Ok(serde_json::json!({ "mode": set.mode }))
                }
                // IST-111. Same shape as `set-model`: told to a live child, and written into the start
                // record either way so the next relaunch starts at the same effort.
                InnerCommand::ConversationSetEffort(set) => {
                    let effort = set.effort.trim().to_string();
                    let stored = (!effort.is_empty()).then(|| effort.clone());
                    if let Some(id) = self.live_session_id(&deployment, &conversation).await {
                        super::sessions::set_effort(
                            self.ctx.as_ref(),
                            &self.sessions,
                            &deployment,
                            &id,
                            &effort,
                        )
                        .await?;
                    }
                    if !self.update_start(&deployment, &conversation, |s| s.effort = stored)? {
                        return Err("세션이 종료되었습니다".to_string());
                    }
                    Ok(serde_json::json!({ "effort": effort }))
                }
                // RLY-4-5 — 원격 공유. The whole of it is `runtime::share`; what belongs here is only
                // the refusal for a build that cannot upload. Answering "shared" from a build with no
                // outbox would be reporting a decision whose consequence never happens.
                InnerCommand::ConversationShare(share) => {
                    let Some((outbox, api)) = self.share.lock().expect("share lock").clone() else {
                        return Err(coded_rejection(
                            reject::NOT_ROUTED_YET,
                            "이 앱은 대화를 서버에 공유할 수 없습니다.",
                        ));
                    };
                    let events = super::outbox::EventLog::new(self.ctx.clone());
                    let result = if share.enabled {
                        super::share::enable(
                            &self.ctx,
                            &events,
                            &outbox,
                            &deployment,
                            &conversation,
                        )
                    } else {
                        super::share::disable(
                            self.ctx.as_ref(),
                            api.as_ref(),
                            &outbox,
                            &deployment,
                            &conversation,
                        )
                        .await
                    };
                    let result = result.map_err(|e| e.to_string())?;
                    Ok(serde_json::to_value(result).unwrap_or(serde_json::Value::Null))
                }
                // RLY-3-11 — the delete the 에이전트 관리 screen had greyed out. Two halves that have
                // to happen together: the session (its child, its supervision and its transcript
                // directory) and the conversation record (its row, its events, its open prompts).
                //
                // A conversation with no session is the ordinary case — a quick chat on an HTTP
                // runner never had one, and one restored from disk may have lost it — so a missing
                // session is not an error here. What would be an error is the row surviving, and
                // `conversations::remove` reports whether it was there.
                InnerCommand::ConversationRemove(_) => {
                    if let Ok(id) = self.session_id(&deployment, &conversation) {
                        // Best effort on purpose: the record goes either way, and leaving a row a
                        // browser was told is gone is worse than leaving a stopped child.
                        let _ = super::sessions::remove(
                            self.ctx.as_ref(),
                            &self.sessions,
                            &deployment,
                            &id,
                        )
                        .await;
                        self.session_ids
                            .lock()
                            .expect("session map lock")
                            .remove(&(deployment.clone(), conversation.clone()));
                    }
                    let removed = super::conversations::remove(
                        self.ctx.as_ref(),
                        &deployment,
                        &conversation,
                    )
                    .map_err(|e| e.to_string())?;
                    if !removed {
                        return Err(coded_rejection(
                            reject::NO_CONVERSATION,
                            "이 대화가 없습니다.",
                        ));
                    }
                    Ok(serde_json::json!({ "removed": true }))
                }
                InnerCommand::PermissionRespond(respond) => {
                    let id = self.session_id(&deployment, &conversation)?;
                    // The opaque `permissionId` is what the browser holds; the CLI's own request
                    // id stays inside the runtime (§4.2). This is the one place the table maps the
                    // two, and it is reached only after `CommandCore` has verified the prompt and
                    // claimed it — so an answer that gets here is the first one and is known to
                    // match the question that was asked.
                    let internal_ref = super::permissions::PermissionTable::new(self.ctx.clone())
                        .internal_ref(&deployment, &conversation, &respond.permission_id)
                        .map_err(|e| e.to_string())?
                        .ok_or_else(|| "이 권한 요청의 원본을 찾을 수 없습니다".to_string())?;
                    super::sessions::respond_permission(
                        self.ctx.as_ref(),
                        &self.sessions,
                        &deployment,
                        &id,
                        internal_ref,
                        &respond.option_id,
                        respond.answers.clone(),
                    )
                    .await?;
                    Ok(serde_json::json!({ "decision": respond.decision }))
                }
                // RLY-3-4. The directory is `workspaceId` resolved here and nowhere else: the
                // command has no `cwd` field, so `sandbox::root_for` is the only way this reaches a
                // path, and the path never travels back — the job record carries the id instead.
                InnerCommand::JobDispatch(job) => {
                    let root = super::sandbox::root_for(
                        self.ctx.as_ref(),
                        &deployment,
                        &job.workspace_id,
                    )
                    .await
                    .map_err(workspace_rejection)?;
                    let mode = match job.job_kind.as_str() {
                        "design" => super::jobs::JobMode::Design,
                        _ => super::jobs::JobMode::Execute,
                    };
                    let dispatched = super::dispatch::dispatch(
                        &self.ctx,
                        &self.jobs,
                        super::dispatch::DispatchInput {
                            issue_code: job
                                .issue_code
                                .clone()
                                .or_else(|| job.task_name.clone())
                                .unwrap_or_default(),
                            mode,
                            runner_id: job.runner_id.clone(),
                            model: job.model.clone().unwrap_or_default(),
                            prompt: job.prompt.clone().unwrap_or_default(),
                            cwd: Some(root.display().to_string()),
                            messages: Vec::new(),
                            previous_session_id: job.previous_session_id.clone(),
                            deployment_id: deployment.clone(),
                            workspace_id: Some(job.workspace_id.clone()),
                        },
                    )
                    .await?;
                    Ok(serde_json::json!({ "jobId": dispatched.id }))
                }
                InnerCommand::JobCancel(cancel) => {
                    // `job_not_found` for an id this server does not have, which is the code
                    // `job.get` already answers and the one README §8 lists — and, for the reason D8
                    // gives everywhere, also the answer for another server's job. Checked here
                    // because `JobStore::request_cancel` spells both "no such job" and "nothing to
                    // signal" as one plain string, and a browser has to tell them apart: one is a
                    // stale id it should stop showing, the other is worth a retry.
                    if self.jobs.get(&deployment, &cancel.job_id).await.is_none() {
                        return Err(job_not_found(&cancel.job_id));
                    }
                    super::dispatch::cancel_job(&self.jobs, &deployment, &cancel.job_id).await?;
                    Ok(serde_json::json!({ "cancelled": true }))
                }
                // The three reads of the 작업 group. Masked by [`masked_job`], which is the only
                // place a `Job` becomes something the browser sees.
                InnerCommand::JobList(_) => {
                    let jobs = self.jobs.list(&deployment).await;
                    Ok(serde_json::json!({
                        "jobs": jobs.iter().map(masked_job).collect::<Vec<_>>(),
                    }))
                }
                InnerCommand::JobGet(get) => {
                    let job = self
                        .jobs
                        .get(&deployment, &get.job_id)
                        .await
                        .ok_or_else(|| job_not_found(&get.job_id))?;
                    Ok(masked_job(&job))
                }
                // The log file's path comes off the job record. There is no path argument and no
                // way to make one — `docs/relay-command-map.md`, 작업.
                InnerCommand::JobLog(log) => {
                    let job = self
                        .jobs
                        .get(&deployment, &log.job_id)
                        .await
                        .ok_or_else(|| job_not_found(&log.job_id))?;
                    let path = match log.stream.as_str() {
                        "stderr" => job.stderr_log.clone(),
                        _ => job.stdout_log.clone(),
                    };
                    // No file yet is not an error: a queued job has produced nothing, and an empty
                    // answer says that without inventing a failure.
                    let Some(path) = path else {
                        return Ok(serde_json::json!({ "text": "", "truncated": false }));
                    };
                    read_job_log(std::path::Path::new(&path), log.tail_bytes).await
                }
                // RLY-3-4 — one of the project's own commands, checked before anything spawns.
                InnerCommand::WorkspaceRunTask(task) => {
                    let root = super::sandbox::root_for(
                        self.ctx.as_ref(),
                        &deployment,
                        &task.workspace_id,
                    )
                    .await
                    .map_err(workspace_rejection)?;
                    // Ahead of `tasks::run_task` on purpose: the refusal has to carry a code, and
                    // it has to be decided before a child could exist.
                    super::tasks::ensure_allowed(&task.command, &root)
                        .await
                        .map_err(|message| {
                            coded_rejection(reject::TASK_NOT_ALLOWED, message)
                        })?;
                    let result = super::tasks::run_task(
                        self.ctx.as_ref(),
                        &deployment,
                        &task.command,
                        &root.display().to_string(),
                    )
                    .await?;
                    // `TaskResult` carries `command` and `cwd`; the second is a path, so the answer
                    // is built field by field rather than serialised whole.
                    Ok(serde_json::json!({
                        "exitCode": result.exit_code,
                        "stdout": result.stdout,
                        "stderr": result.stderr,
                        "truncated": result.truncated,
                        "durationMs": result.duration_ms,
                        "timedOut": result.timed_out,
                    }))
                }
                InnerCommand::WorkspaceCreateBranch(branch) => {
                    let root = super::sandbox::root_for(
                        self.ctx.as_ref(),
                        &deployment,
                        &branch.workspace_id,
                    )
                    .await
                    .map_err(workspace_rejection)?;
                    for name in [Some(&branch.name), branch.base.as_ref()].into_iter().flatten() {
                        super::gitwrite::ensure_valid_branch_name(name).map_err(|message| {
                            coded_rejection(reject::BRANCH_NAME_INVALID, message)
                        })?;
                    }
                    let created = super::gitwrite::create_branch(
                        self.ctx.as_ref(),
                        &deployment,
                        &root.display().to_string(),
                        &branch.name,
                        branch.base.as_deref(),
                    )
                    .await?;
                    // No `cwd`: `BranchResult` has one and the browser must not.
                    Ok(serde_json::json!({
                        "branch": created.branch,
                        "base": created.base,
                        "alreadyExisted": created.already_existed,
                    }))
                }
                // 제안과 적용의 구분 (설계서 §3): this reads and diffs, and there is no
                // `workspace.apply-file-change` in v1 — applying stays on the desktop/native path
                // until a ticket gives it its own approval.
                InnerCommand::WorkspaceProposeFileChange(propose) => {
                    let root = super::sandbox::root_for(
                        self.ctx.as_ref(),
                        &deployment,
                        &propose.workspace_id,
                    )
                    .await
                    .map_err(workspace_rejection)?;
                    super::filediff::ensure_within(&root, &propose.path).map_err(|message| {
                        coded_rejection(reject::PATH_OUTSIDE_WORKSPACE, message)
                    })?;
                    let proposal = super::filediff::propose_file_change(
                        self.ctx.as_ref(),
                        &deployment,
                        &root.display().to_string(),
                        &propose.path,
                        &propose.content,
                    )
                    .await?;
                    // `applied: false` is stated rather than implied: a browser that assumed a
                    // proposal had been written is the failure this whole split exists to prevent.
                    // `resolvedPath` is left out — it is the absolute path of the target.
                    Ok(serde_json::json!({
                        "path": proposal.path,
                        "diff": proposal.diff,
                        "applied": false,
                        "addedLines": proposal.added_lines,
                        "removedLines": proposal.removed_lines,
                        "isNew": proposal.is_new,
                    }))
                }
                // RLY-4-4. The browser hands over the long-term ECDH key it wants its record keys
                // wrapped to. Everything load-bearing about this arm is a refusal:
                //
                //  - the **subject** is `request.browser_key_id`, the approved key the transport
                //    saw sign this frame, never a field of the payload. Otherwise one approved
                //    browser could register a key for another and read its records;
                //  - the **claim** is verified against the identity key this app approved under a
                //    compared SAS (`records::verify_agreement_claim`, inside `register_agreement_key`).
                //    A key that arrives without a signature the approved browser would make is not
                //    stored — design §7.2's "서버가 보내 준 공개 키만으로 새 상대를 자동 신뢰하거나
                //    키 변경을 자동 수락하지 않는다", which applies to this path too even though it
                //    is the loopback: the browser's page is served by that same server (§7.4).
                //
                // The answer says nothing the caller did not send. It is an acknowledgement, not a
                // grant: whether envelopes follow depends on what the *user* approved, and saying
                // so here would be the app asserting a scope it does not decide.
                InnerCommand::BrowserRegisterAgreement(register) => {
                    let claim = crate::auth::browser_approval::AgreementKeyClaim {
                        browser_key_id: request.browser_key_id.clone(),
                        agreement_public_key: register.agree_public_jwk.clone(),
                        signature: register.claim.clone(),
                    };
                    let storage = self.ctx.storage().map_err(|e| e.to_string())?;
                    crate::auth::browser_approval::register_agreement_key(
                        storage.conn(),
                        &deployment,
                        &claim,
                        &chrono::DateTime::from_timestamp_millis(self.ctx.now_ms() as i64)
                            .unwrap_or_else(chrono::Utc::now)
                            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                    )
                    .map_err(|e| match e {
                        // Two different next steps for the browser, so two codes rather than one
                        // sentence: re-sign, or pair again.
                        crate::auth::browser_approval::ApprovalError::Record(_) => coded_rejection(
                            reject::SCOPE,
                            "합의 키 서명이 이 브라우저의 신원 키와 맞지 않습니다.".to_string(),
                        ),
                        other => other.to_string(),
                    })?;
                    Ok(serde_json::json!({ "registered": true }))
                }
                InnerCommand::RunnersList(_) => {
                    // §3.2 — the API key never leaves; a machine's binary paths and base URLs are
                    // not something a page on a server needs in order to pick a runner. So the
                    // protocol gets its own projection — `runners::masked_list` — fed from `load`
                    // rather than `list_runners`: the latter is the settings window's view and
                    // swaps every env value for a placeholder, and the page's env editor needs the
                    // stored values (README §3.2, 러너) or it overwrites them with nothing.
                    let runners = super::runners::load(self.ctx.as_ref()).await?;
                    Ok(super::runners::masked_list(&runners))
                }
                // RLY-3-1. Discovery reads *this* machine — PATH, the package managers' bin
                // directories, the local model servers' ports — so it is `direct` rather than
                // native (nothing is being consented to; nothing is written). What makes that safe
                // is the masking: `runners::masked_candidates` drops every binary path, which is
                // the only thing in a candidate that design §5 keeps off the wire.
                InnerCommand::RunnersProbe(_) => {
                    let candidates = super::probe::probe_all().await;
                    Ok(super::runners::masked_candidates(&candidates))
                }
                // `direct` to call, and then §3.4's runtime elevation decides: `runners::vet`
                // rewrites a preset to the shipped command line and answers `Preset`, or it hands
                // back the exact text to put in front of the person at this computer. The three
                // ways that ends — nobody to ask, asked and refused, credential store shut — are
                // three codes, because they are three different next steps for the user.
                InnerCommand::RunnersAdd(add) => {
                    let runner = super::runners::from_spec(&add.runner, None);
                    let stored = super::runners::add_runner(&self.ctx, &deployment, runner)
                        .await
                        .map_err(runner_rejection)?;
                    Ok(super::runners::masked(&stored))
                }
                InnerCommand::RunnersUpdate(update) => {
                    let runner =
                        super::runners::from_spec(&update.runner, Some(&update.runner_id));
                    let stored = super::runners::update_runner(
                        &self.ctx,
                        &deployment,
                        update.runner_id.clone(),
                        runner,
                    )
                    .await
                    .map_err(runner_rejection)?;
                    Ok(super::runners::masked(&stored))
                }
                // RLY-5-74. A read, and a masked one: the answer is model names, which are the
                // vendor's own vocabulary and say nothing about this machine. The child runs with
                // the runner's binary and environment and is killed as soon as it has answered.
                InnerCommand::RunnersModels(ask) => {
                    let models = super::runners::models_of(self.ctx.as_ref(), &ask.runner_id)
                        .await
                        .map_err(runner_rejection)?;
                    Ok(serde_json::json!({ "models": models }))
                }
                // RLY-5-106. The files are this server's uploads to the control conversation, checked
                // the way a prompt's are; a missing or half-uploaded one refuses the whole question.
                InnerCommand::RunnersAsk(ask) => {
                    let runner = super::runners::find(self.ctx.as_ref(), &ask.runner_id)
                        .await
                        .map_err(runner_rejection)?;
                    let paths = match ask.attachment_ids.as_deref() {
                        None | Some([]) => Vec::new(),
                        Some(ids) => super::attachments::paths_for(self.ctx.as_ref(), &deployment, &conversation, ids)
                            .map_err(attachment_rejection)?,
                    };
                    let text = super::runner_ask::ask(
                        self.ctx.as_ref(),
                        &deployment,
                        &runner,
                        ask.model.as_deref().unwrap_or(""),
                        ask.effort.as_deref(),
                        &ask.prompt,
                        &paths,
                    )
                    .await?;
                    Ok(serde_json::json!({ "text": text }))
                }
                // Direct, with no dialog: the desktop original has none either, and a delete
                // cannot turn into "run this program". The secrets go with the record.
                InnerCommand::RunnersRemove(remove) => {
                    super::runners::remove_runner(self.ctx.as_ref(), remove.runner_id.clone())
                        .await
                        .map_err(runner_rejection)?;
                    Ok(serde_json::json!({ "removed": true }))
                }
                // `probe::test_runner`'s `detail` is a program's own output — a version banner, a
                // spawn error naming the binary, a URL in a connection failure. None of that may
                // leave the machine, so the message is this app's own sentence and the detail
                // stays in the log.
                InnerCommand::RunnersTest(test) => {
                    let runner = super::runners::find(self.ctx.as_ref(), &test.runner_id)
                        .await
                        .map_err(runner_rejection)?;
                    let result = super::probe::test_runner(&runner).await;
                    if !result.ok {
                        eprintln!("[relay] runner test failed: {}", result.detail);
                    }
                    Ok(serde_json::json!({
                        "ok": result.ok,
                        "message": if result.ok {
                            "러너가 응답했습니다."
                        } else {
                            "러너가 응답하지 않았습니다. 대상 컴퓨터의 앱에서 자세한 내용을 확인하세요."
                        },
                    }))
                }
                // App-wide, not per server (D8): these are preferences about this machine's
                // agents, and every server's page reads and writes the same file.
                InnerCommand::SettingsGet(_) => {
                    let settings = super::sessions::get_session_settings(self.ctx.as_ref()).await?;
                    // RLY-3-8: `connectMcp` is what the user asked for; this is whether the target
                    // computer can actually deliver it. A page cannot change it — the credential
                    // comes from a login that finishes in this computer's own browser.
                    Ok(session_settings_json(
                        &settings,
                        super::mcp::configured(self.ctx.as_ref(), &deployment, &request.account_user_id),
                        request.local,
                    ))
                }
                // Read-modify-write, so that the one field the protocol does not carry —
                // `defaultCwd`, an absolute path (design §5) — survives a browser saving the two
                // it does. `sessions::save_settings` does the same for the keys other modules own
                // in that file, `device.name` among them.
                InnerCommand::SettingsPut(put) => {
                    let mut settings =
                        super::sessions::get_session_settings(self.ctx.as_ref()).await?;
                    settings.idle_timeout_min = put.session.idle_timeout_min;
                    settings.connect_mcp = put.session.connect_mcp;
                    settings.default_runner_id = put.session.default_runner_id.clone();
                    super::sessions::set_session_settings(self.ctx.as_ref(), settings.clone())
                        .await?;
                    Ok(session_settings_json(
                        &settings,
                        super::mcp::configured(self.ctx.as_ref(), &deployment, &request.account_user_id),
                        request.local,
                    ))
                }
                // RLY-5-122 — the one session field `settings.put` cannot carry. The dialog runs on
                // **this** machine (design §8), exactly as for `workspace.register-root`, so a
                // cancelled or impossible dialog is `native_confirm_required` and a root too broad to
                // work in (`/`, the home directory) is refused even though the user chose it.
                InnerCommand::SettingsPickDefaultCwd(pick) => {
                    let mut settings =
                        super::sessions::get_session_settings(self.ctx.as_ref()).await?;
                    settings.default_cwd = if pick.clear {
                        None
                    } else {
                        let chosen = self
                            .ctx
                            .ui()
                            .pick_folder("기본 작업 폴더 선택")
                            .ok_or_else(|| {
                                workspace_rejection(super::workspaces::WorkspaceError::NeedsTargetComputer)
                            })?;
                        let chosen = chosen.to_string_lossy().into_owned();
                        super::picked::remember(&chosen);
                        let root = super::picked::accept_root(&chosen, None).map_err(|e| {
                            workspace_rejection(super::workspaces::WorkspaceError::Rejected(e))
                        })?;
                        Some(root.display().to_string())
                    };
                    super::sessions::set_session_settings(self.ctx.as_ref(), settings.clone())
                        .await?;
                    Ok(session_settings_json(
                        &settings,
                        super::mcp::configured(self.ctx.as_ref(), &deployment, &request.account_user_id),
                        request.local,
                    ))
                }
                // The index `templates.get` reads from. `hasCustom` is what a settings screen
                // needs in order to offer "revert to the shipped text" only when there is
                // something to revert.
                InnerCommand::TemplatesList(_) => {
                    let templates =
                        super::templates::list(self.ctx.as_ref(), &deployment).map(|entry| {
                            serde_json::json!({
                                "templateId": format!("tpl_{}", entry.kind),
                                "kind": entry.kind,
                                "hasCustom": entry.has_custom,
                            })
                        });
                    Ok(serde_json::json!({ "templates": templates.collect::<Vec<_>>() }))
                }
                // RLY-1-6's answer, which is `capabilities::capabilities()` — the feature table the
                // browser gates its UI on, plus the protocol versions §7 has both sides advertise.
                // The same body `GET /v1/capabilities` seals, minus the two fields only a session
                // knows (`deploymentId`, `deviceId`).
                InnerCommand::CapabilitiesGet(_) => {
                    let mut body = serde_json::to_value(crate::capabilities::capabilities())
                        .map_err(|e| e.to_string())?;
                    if let Some(object) = body.as_object_mut() {
                        object.insert(
                            "commands".into(),
                            serde_json::json!(InnerCommand::type_names()),
                        );
                    }
                    Ok(body)
                }
                // RLY-5-6. The numbers for **this** server only. `deployment` is the id the frame
                // was opened under, not a claim from the payload — the command has no arguments
                // precisely so there is nothing to claim — so one browser cannot read another
                // deployment's diagnostics through a command it is allowed to send.
                InnerCommand::MetricsGet(_) => {
                    serde_json::to_value(crate::metrics::of(&deployment).snapshot())
                        .map_err(|e| e.to_string())
                }
                // §3.2's `templateId` is a `tpl_` identifier; `templates::read`/`write` are keyed
                // by a *kind* (`execute`). The map is the prefix: `tpl_execute` is the `execute`
                // template. Deliberately the whole mapping and not a table — there is one kind, and
                // a lookup table for one row is a thing to keep in step for nothing. RLY-3-1 owns
                // the settings surface and may refine this into named template ids; until then an
                // unknown kind is refused by `templates::read` itself, before any path is built.
                InnerCommand::TemplatesGet(get) => {
                    let kind = template_kind(&get.template_id);
                    // `fallbackToDefault` is not "use the default if there is no file" — `read`
                    // already does that. It is **"give me the shipped text"**, which is the one
                    // question an edited template makes unanswerable any other way, and it is what
                    // a settings screen's 기본값 불러오기 needs (RLY-3-1).
                    let body = if get.fallback_to_default.unwrap_or(false) {
                        super::templates::default_text(&kind)?.to_string()
                    } else {
                        super::templates::read(self.ctx.as_ref(), &deployment, &kind).await?
                    };
                    Ok(serde_json::json!({ "templateId": get.template_id, "body": body }))
                }
                InnerCommand::TemplatesPut(put) => {
                    let kind = template_kind(&put.template_id);
                    super::templates::write(self.ctx.as_ref(), &deployment, &kind, &put.body)
                        .await?;
                    Ok(serde_json::json!({ "templateId": put.template_id, "saved": true }))
                }
                // RLY-3-2 — the registry. `workspace.list` carries no path (design §5): the
                // browser is told `hasRoot`, and the directory stays here.
                InnerCommand::WorkspaceList(_) => {
                    let list = super::workspaces::load_all(self.ctx.as_ref(), &deployment)
                        .await
                        .map_err(workspace_rejection)?;
                    Ok(serde_json::json!({
                        "workspaces": list
                            .iter()
                            .map(|w| w.to_json_for(request.local))
                            .collect::<Vec<_>>(),
                    }))
                }
                InnerCommand::WorkspaceSetDefaults(set) => {
                    let updated = super::workspaces::set_defaults(
                        self.ctx.as_ref(),
                        &deployment,
                        &set.workspace_id,
                        &super::workspaces::Defaults {
                            default_runner_id: set.default_runner_id.clone(),
                            default_model: set.default_model.clone(),
                            extra_prompt: set.extra_prompt.clone(),
                            default_effort: set.default_effort.clone(),
                        },
                    )
                    .await
                    .map_err(workspace_rejection)?;
                    Ok(updated.to_json())
                }
                // The folder dialog runs on **this** machine and nowhere else (design §8). A
                // cancelled or impossible dialog comes back as `native_confirm_required`, which the
                // browser shows as 대상 컴퓨터에서 폴더 선택 필요 and offers no way around.
                InnerCommand::WorkspaceRegisterRoot(register) => {
                    // By id when there is one, otherwise by prefix — which is how a mapping that
                    // does not exist yet gets its first root (RLY-5-53). `ensure` only creates the
                    // registry row; the folder still comes from the dialog below, so nothing here
                    // grants a path.
                    let workspace_id = match register.workspace_id.clone() {
                        Some(id) => id,
                        None => super::workspaces::ensure(
                            self.ctx.as_ref(),
                            &deployment,
                            register.org_id.as_deref(),
                            register.project_prefix.as_deref().unwrap_or_default(),
                        )
                        .await
                        .map_err(workspace_rejection)?
                        .workspace_id,
                    };
                    let updated = super::workspaces::register_root(
                        self.ctx.as_ref(),
                        &deployment,
                        &workspace_id,
                    )
                    .await
                    .map_err(workspace_rejection)?;
                    // The same road rule as `workspace.list`: this computer's own browser is told
                    // where the folder is, so the screen can show what was just chosen without a
                    // second round trip (RLY-5-55).
                    Ok(updated.to_json_for(request.local))
                }
                // IST-6 — the quick chat's 폴더 선택. Same dialog rule as above; the answer is a
                // `fld_` id, and the folder's name only for this computer's own browser.
                InnerCommand::WorkspacePickFolder(_) => {
                    let folder = super::quick_folders::pick(self.ctx.as_ref(), &deployment)
                        .map_err(workspace_rejection)?;
                    let mut answer = serde_json::json!({ "folderId": folder.folder_id });
                    if request.local {
                        answer["name"] = serde_json::json!(folder.name);
                    }
                    Ok(answer)
                }
                InnerCommand::WorkspaceRemove(remove) => {
                    super::workspaces::remove(self.ctx.as_ref(), &deployment, &remove.workspace_id)
                        .await
                        .map_err(workspace_rejection)?;
                    Ok(serde_json::json!({ "removed": true }))
                }
                // RLY-3-11 — the CLI's own conversations for one approved checkout.
                //
                // The desktop command took a `cwd` and checked nothing, so the titles and opening
                // messages of *any* directory's CLI history were readable by whoever asked
                // (RLY-0-1's finding). Here the argument is a `wks_` id and the directory comes from
                // `workspace_root` — the same `sandbox::root_for` every git read goes through — so an
                // unregistered workspace is `native_confirm_required` and another server's is
                // `workspace_not_found`. The path is in neither the request nor the answer.
                InnerCommand::WorkspaceCliSessions(list) => {
                    let root = self.workspace_root(&deployment, &list.workspace_id).await?;
                    let limit = (list.limit.unwrap_or(DEFAULT_CLI_SESSIONS) as usize)
                        .clamp(1, MAX_CLI_SESSIONS);
                    let sessions = super::sessions::list_cli_sessions(
                        &root.to_string_lossy(),
                        limit,
                    )
                    .await;
                    Ok(serde_json::json!({ "sessions": sessions }))
                }
                // RLY-3-3 — the six git reads. Each one resolves its `wks_` id to a checkout
                // through `sandbox::root_for` first, which is the only way a directory is reached
                // here, and hands the root to `gitroutes`. The path never travels in either
                // direction: it is not in the command, and `gitroutes` masks it out of the answer.
                InnerCommand::WorkspaceGitStatus(status) => {
                    let root = self.workspace_root(&deployment, &status.workspace_id).await?;
                    super::gitroutes::status(
                        &root,
                        &status.issue_code,
                        status.fetch.unwrap_or(false),
                    )
                    .await
                }
                InnerCommand::WorkspaceGitDiff(diff) => {
                    let root = self.workspace_root(&deployment, &diff.workspace_id).await?;
                    super::gitroutes::workspace_diff(
                        &root,
                        diff.git_ref.as_deref(),
                        diff.path.as_deref(),
                        diff.staged.unwrap_or(false),
                        diff.max_bytes,
                    )
                    .await
                }
                InnerCommand::WorkspaceGitStages(stages) => {
                    let root = self.workspace_root(&deployment, &stages.workspace_id).await?;
                    // The one arm that needs more than the directory: a batch from a list screen
                    // mixes projects, and a code this workspace is not for must be left out rather
                    // than answered against the wrong checkout.
                    let workspace = super::workspaces::resolve(
                        self.ctx.as_ref(),
                        &deployment,
                        &stages.workspace_id,
                    )
                    .map_err(workspace_rejection)?;
                    super::gitroutes::stages(
                        &root,
                        &workspace.project_prefix,
                        stages.issue_codes.clone(),
                        stages.release_branches.as_deref().unwrap_or_default(),
                    )
                    .await
                }
                InnerCommand::WorkspaceGitChanges(changes) => {
                    let root = self.workspace_root(&deployment, &changes.workspace_id).await?;
                    super::gitroutes::changes(&root, &changes.issue_code).await
                }
                InnerCommand::WorkspaceGitFileDiff(diff) => {
                    let root = self.workspace_root(&deployment, &diff.workspace_id).await?;
                    let side = super::gitroutes::DiffSide::parse(&diff.side)?;
                    super::gitroutes::file_diff(
                        &root,
                        &diff.issue_code,
                        diff.repo.as_deref(),
                        diff.branch.as_deref(),
                        &diff.path,
                        side,
                        diff.commit.as_deref(),
                    )
                    .await
                }
                InnerCommand::WorkspaceGitCommitFiles(files) => {
                    let root = self.workspace_root(&deployment, &files.workspace_id).await?;
                    super::gitroutes::commit_files(&root, files.repo.as_deref(), &files.sha).await
                }
                InnerCommand::WorkspaceGitLog(log) => {
                    let root = self.workspace_root(&deployment, &log.workspace_id).await?;
                    super::gitroutes::log(&root, log.repo.as_deref(), log.limit, log.skip).await
                }
                // RLY-3-5. The five attachment commands. Every one of them is keyed by the
                // envelope's conversation and by this deployment (D8), and not one of them carries
                // a path in either direction — design §5.
                InnerCommand::AttachmentPut(put) => {
                    let outcome = super::attachments::put(
                        self.ctx.as_ref(),
                        &deployment,
                        &conversation,
                        super::attachments::PutChunk {
                            attachment_id: &put.attachment_id,
                            filename: &put.filename,
                            mime_type: &put.mime_type,
                            byte_length: put.byte_length,
                            sha256: &put.sha256,
                            chunk_index: put.chunk_index,
                            chunk_count: put.chunk_count,
                            data: &put.data,
                        },
                    )
                    .await
                    .map_err(attachment_rejection)?;
                    Ok(outcome.to_json())
                }
                // RLY-4-6. The relayed upload: the bytes are already in the object store, sealed
                // with this conversation's record key. Nothing in the command is believed — the app
                // downloads the object itself and re-runs every RLY-3-5 check against the plaintext
                // before it is stored (design §7.1), deleting the object if any of them refuses.
                InnerCommand::AttachmentPutRemote(put) => {
                    let Some((presign, objects)) = self
                        .remote_attachments
                        .lock()
                        .expect("remote attachment lock")
                        .clone()
                    else {
                        return Err(coded_rejection(
                            reject::NOT_ROUTED_YET,
                            "이 앱은 아직 원격 첨부를 받을 준비가 되지 않았습니다.",
                        ));
                    };
                    let stored = super::remote_attachments::accept_remote_upload(
                        self.ctx.as_ref(),
                        presign.as_ref(),
                        objects.as_ref(),
                        &deployment,
                        &conversation,
                        &put,
                    )
                    .await
                    .map_err(|e| coded_rejection(e.code(), &e.message()))?;
                    Ok(stored.to_json())
                }
                InnerCommand::AttachmentList(_) => {
                    let list =
                        super::attachments::list(self.ctx.as_ref(), &deployment, &conversation)
                            .map_err(attachment_rejection)?;
                    Ok(serde_json::json!({
                        "attachments": list.iter().map(|a| a.to_json()).collect::<Vec<_>>(),
                    }))
                }
                InnerCommand::AttachmentPreview(get) => super::attachments::preview(
                    self.ctx.as_ref(),
                    &deployment,
                    &get.attachment_id,
                    get.max_bytes,
                )
                .await
                .map_err(attachment_rejection),
                InnerCommand::AttachmentRemove(remove) => {
                    super::attachments::remove(self.ctx.as_ref(), &deployment, &remove.attachment_id)
                        .await
                        .map_err(attachment_rejection)?;
                    Ok(serde_json::json!({ "removed": true }))
                }
                // The file dialog runs on **this** machine and nowhere else (design §8). A
                // cancelled or impossible dialog comes back as `native_confirm_required`, which
                // the browser shows as 대상 컴퓨터에서 파일 선택 필요.
                InnerCommand::AttachmentPick(_) => {
                    let picked =
                        super::attachments::pick(self.ctx.as_ref(), &deployment, &conversation)
                            .await
                            .map_err(attachment_rejection)?;
                    Ok(serde_json::json!({
                        "attachments": picked.iter().map(|a| a.to_json()).collect::<Vec<_>>(),
                    }))
                }
                // RLY-3-7 / IST-23 — what is running now, and which queued jobs this computer
                // skipped and why. A read, and only a read. The shape carries no prompt, issue
                // title or path.
                InnerCommand::TriggerList(_) => {
                    let worker = self
                        .triggers
                        .lock()
                        .expect("trigger worker lock")
                        .as_ref()
                        .map(Arc::clone);
                    // RLY-3-11 / D-9. No worker is not a routing failure — `lib.rs` builds one only
                    // once this app holds a permission lease for a server, so "not logged in yet" was
                    // being reported as `not_routed_yet` and the browser turned that refusal into an
                    // empty list. The read answers either way and `workerActive` is what separates
                    // "nothing is held up" from "nobody could be asked".
                    let state = match worker {
                        Some(worker) => worker.state(&deployment),
                        None => super::triggers::TriggerState::inactive(),
                    };
                    serde_json::to_value(state).map_err(|e| e.to_string())
                }
                // IST-28 — a hint, not an order: the next list is still the server's to answer.
                // `accepted: false` when no worker or no loop for this server is running here.
                InnerCommand::TriggerPollNow(_) => {
                    let worker = self
                        .triggers
                        .lock()
                        .expect("trigger worker lock")
                        .as_ref()
                        .map(Arc::clone);
                    let accepted = worker.is_some_and(|w| w.poll_now(&deployment));
                    Ok(serde_json::json!({ "accepted": accepted }))
                }
                // RLY-3-9. The draft a `sitk://draft` link left behind, handed over once and
                // only to a browser approved for the deployment that link named. `sourceOrigin` is
                // what the page claimed it was; it travels so the composer can say so, and decides
                // nothing here.
                InnerCommand::DraftTake(take) => {
                    let draft = crate::auth::deeplink::drafts()
                        .take(&deployment, &take.draft_id)
                        .ok_or_else(|| {
                            coded_rejection(
                                reject::DRAFT_NOT_FOUND,
                                "초안이 없습니다. 이미 가져갔거나 10분이 지났습니다.",
                            )
                        })?;
                    Ok(serde_json::json!({
                        "issueCode": draft.issue_code,
                        "text": draft.text,
                        "sourceOrigin": draft.source_origin,
                        "createdAtMs": draft.created_at_ms,
                    }))
                }
                // RLY-3-6. The decision is the browser's; the credential is this app's. The
                // coordinator checks that the proposal is this conversation's and undecided before
                // anything reaches the server.
                InnerCommand::QuickApprove(approve) => {
                    let quick = self.quickchat_required(&deployment, &conversation)?;
                    quick
                        .approve(
                            &deployment,
                            &conversation,
                            &approve.proposal_id,
                            approve.decision,
                            // RLY-5-2 — echoed on `quick.decided` so the other tabs can tell this
                            // decision from their own.
                            approve.browser_tab_id.as_deref(),
                        )
                        .await
                }
                InnerCommand::QuickStartIssueWork(start) => {
                    let quick = self.quickchat_required(&deployment, &conversation)?;
                    quick
                        .start_issue_work(
                            &deployment,
                            &conversation,
                            &start.proposal_id,
                            &command_id,
                            start.browser_tab_id.as_deref(),
                        )
                        .await
                }
            }
        })
    }

    fn conversation_state<'a>(
        &'a self,
        deployment_id: &'a str,
        conversation_id: &'a str,
    ) -> BackendFuture<'a, Option<String>> {
        Box::pin(async move {
            let session_id = self.session_id(deployment_id, conversation_id).ok()?;
            let session = self.sessions.get(deployment_id, &session_id).await?;
            // `SessionStatus` serialises lowercase, which is the spelling `conversation.snapshot`
            // uses for `state`. Taken through serde rather than matched by hand so the two cannot
            // drift apart.
            serde_json::to_value(session.status)
                .ok()?
                .as_str()
                .map(|s| s.to_string())
        })
    }
}

/// A [`WorkspaceError`](super::workspaces::WorkspaceError) as the backend error string that carries
/// its own `command.rejected.code` (RLY-3-2).
///
/// The two codes a browser has to be able to tell apart are `workspace_not_found` — which is also
/// the answer for another server's id, D8 — and `native_confirm_required`, which means the folder
/// dialog on this computer is what the request is waiting on.
fn workspace_rejection(e: super::workspaces::WorkspaceError) -> String {
    coded_rejection(e.code(), e.message())
}

/// An [`AttachmentError`](super::attachments::AttachmentError) as the backend error string that
/// carries its own `command.rejected.code` (RLY-3-5).
///
/// The three a browser has to be able to tell apart are `attachment_limit` (stop and say which
/// ceiling), `attachment_checksum_mismatch` (re-upload, the partial is already gone) and
/// `attachment_not_found` — which is also the answer for another server's or another
/// conversation's id, and for one whose upload never finished (D8).
/// Security review S-12. Every model, mode, effort and resume id a page sends ends up as the
/// value of a CLI option, and a value that starts with `-` is read as an option of its own by a
/// parser that is not greedy about values (`-m --yolo` is gemini's yolo flag). No real value starts
/// with one or carries a control character, so such a value is refused here, before it is stored
/// or spawned.
fn option_values_ok(command: &InnerCommand) -> Result<(), String> {
    let some = |field: &'static str, v: &Option<String>| v.clone().map(|v| (field, v));
    let values: Vec<(&str, String)> = match command {
        InnerCommand::ConversationStart(c) => vec![("model", c.model.clone()), ("mode", c.mode.clone())],
        InnerCommand::ConversationSetModel(c) => vec![("model", c.model.clone())],
        InnerCommand::ConversationSetMode(c) => vec![("mode", c.mode.clone())],
        InnerCommand::ConversationSetEffort(c) => vec![("effort", c.effort.clone())],
        InnerCommand::JobDispatch(c) => {
            [some("model", &c.model), some("previousSessionId", &c.previous_session_id)].into_iter().flatten().collect()
        }
        InnerCommand::WorkspaceSetDefaults(c) => {
            [some("defaultModel", &c.default_model), some("defaultEffort", &c.default_effort)].into_iter().flatten().collect()
        }
        InnerCommand::RunnersAsk(c) => [some("model", &c.model), some("effort", &c.effort)].into_iter().flatten().collect(),
        InnerCommand::RunnersAdd(super::protocol::RunnersAdd { runner, .. })
        | InnerCommand::RunnersUpdate(super::protocol::RunnersUpdate { runner, .. }) => {
            [some("model", &runner.model), some("defaultEffort", &runner.default_effort), some("defaultMode", &runner.default_mode)]
                .into_iter()
                .flatten()
                .chain(runner.models.iter().flatten().map(|m| ("models", m.clone())))
                .collect()
        }
        _ => Vec::new(),
    };
    match values.iter().find(|(_, v)| v.starts_with('-') || v.chars().any(char::is_control)) {
        Some((field, _)) => Err(format!("{field} 값이 올바르지 않습니다.")),
        None => Ok(()),
    }
}

fn attachment_rejection(e: super::attachments::AttachmentError) -> String {
    coded_rejection(e.code(), e.message())
}

/// The prompt a runner is sent when the turn carries attachments.
///
/// Deliberately the desktop app's wording (`agentAskStore.submit`), not a new one: the CLI on the
/// other end has been prompted this way since the desktop build, so changing the phrasing here
/// would change how every runner behaves for no reason the ticket asks for. The paths are the
/// store's own files — the only place in this app where an absolute path is put in front of a
/// model, and it never leaves this machine.
fn with_attachments(text: &str, paths: &[std::path::PathBuf]) -> String {
    let list = paths
        .iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join("\n");
    // IST-53: the runner creates issues through MCP, which cannot read these paths; the ids are
    // what makes this app upload the files to the issue it created.
    format!(
        "[첨부 파일 — 아래 경로를 직접 읽어서 답하세요]\n{list}\n\
         (이슈·티켓을 만들거나 기존 이슈에 첨부할 때는 사용자가 원하지 않는다고 하지 않는 한 \
         도구의 attachments 에 위 경로(또는 끝의 att_ id)를 넣으세요 — 파일이 이슈 첨부로 등록됩니다.)\n\n{text}"
    )
}

/// `SessionSettings` as §3.2 puts it on the wire.
///
/// `defaultCwd` becomes `hasDefaultCwd`, for the same reason `workspace.list` answers `hasRoot`:
/// the browser needs to know a directory is configured, and design §5 keeps the directory itself
/// on the machine that holds it. The one exception is the same as `workspace.list`'s `root`: a
/// browser on this computer (`local`) is told the path, so the screen can show what was chosen.
///
/// `mcp.configured` is per server while the `session` block is app-wide (D8), which is why it is a
/// sibling rather than another session field: the setting is this machine's, the credential is one
/// server's. It answers only "yes/no" — never the token, and never which account it belongs to.
fn session_settings_json(
    settings: &super::sessions::SessionSettings,
    mcp_configured: bool,
    local: bool,
) -> serde_json::Value {
    let default_cwd = settings
        .default_cwd
        .as_deref()
        .filter(|cwd| !cwd.trim().is_empty());
    let mut answer = serde_json::json!({
        "session": {
            "idleTimeoutMin": settings.idle_timeout_min,
            "connectMcp": settings.connect_mcp,
            "defaultRunnerId": settings.default_runner_id,
        },
        "hasDefaultCwd": default_cwd.is_some(),
        "mcp": { "configured": mcp_configured },
    });
    if let (true, Some(cwd)) = (local, default_cwd) {
        answer["defaultCwd"] = serde_json::json!(cwd);
    }
    answer
}

/// The `job_not_found` rejection, as the backend error string that carries its own code.
fn job_not_found(job_id: &str) -> String {
    coded_rejection(
        reject::JOB_NOT_FOUND,
        format!("작업을 찾을 수 없습니다: {job_id}"),
    )
}

/// One `Job` as the browser is allowed to see it (RLY-3-4, design §5).
///
/// Built field by field rather than by serialising the record, because the record holds two
/// absolute paths (`stdoutLog`, `stderrLog`) and a `#[derive(Serialize)]` would put them one
/// refactor away from the wire. What stands in for the directory is `workspaceId` — an id the
/// browser already holds.
///
/// `pid` is left out for the same reason the log paths are: it describes this machine rather than
/// the work, and `job.cancel` takes a job id, so nothing the browser does needs it.
fn masked_job(job: &super::jobs::Job) -> serde_json::Value {
    let mut value = serde_json::json!({
        "id": job.id,
        "issueCode": job.issue_code,
        "mode": job.mode,
        "runnerId": job.runner_id,
        "model": job.model,
        "status": job.status,
        "createdAt": job.created_at,
        // The same spelling the event payloads use, so one job is not `server` on the stream and
        // `deploymentId` in the list — see `jobs::Job::deployment_id`.
        "server": job.deployment_id,
        "detached": job.detached,
    });
    let object = value.as_object_mut().expect("a json object");
    if let Some(workspace_id) = &job.workspace_id {
        object.insert("workspaceId".into(), serde_json::json!(workspace_id));
    }
    if let Some(started) = job.started_at {
        object.insert("startedAt".into(), serde_json::json!(started));
    }
    if let Some(finished) = job.finished_at {
        object.insert("finishedAt".into(), serde_json::json!(finished));
    }
    if let Some(output) = &job.output {
        object.insert("output".into(), serde_json::json!(output));
    }
    if let Some(error) = &job.error {
        object.insert("error".into(), serde_json::json!(error));
    }
    if let Some(session_id) = &job.session_id {
        object.insert("sessionId".into(), serde_json::json!(session_id));
    }
    if !job.messages.is_empty() {
        object.insert("messages".into(), serde_json::json!(job.messages));
    }
    value
}

/// The most `job.log` will answer with, whatever `tailBytes` asks for.
///
/// A cap rather than a preference: the answer is sealed into one envelope and held in memory on
/// both sides, and a job that printed a gigabyte would otherwise decide how much of this machine's
/// memory a browser gets to claim.
const MAX_JOB_LOG_BYTES: u64 = 256 * 1024;

/// `{ text, truncated }` — the tail of one log file. `truncated` means there is more above it.
async fn read_job_log(
    path: &std::path::Path,
    tail_bytes: Option<u64>,
) -> Result<serde_json::Value, String> {
    let want = tail_bytes.unwrap_or(MAX_JOB_LOG_BYTES).min(MAX_JOB_LOG_BYTES);
    let total = tokio::fs::metadata(path).await.map(|m| m.len()).unwrap_or(0);
    // `head = 0`: only the tail is wanted, and `read_ends` reads exactly that window.
    let (_head, tail) = super::transports::tail::read_ends(path, 0, want as usize).await?;
    let truncated = total > tail.len() as u64;
    Ok(serde_json::json!({
        "text": String::from_utf8_lossy(&tail),
        "truncated": truncated,
    }))
}

/// The template *kind* a protocol `templateId` names — the id with its `tpl_` prefix taken off.
fn template_kind(template_id: &str) -> String {
    template_id
        .strip_prefix("tpl_")
        .unwrap_or(template_id)
        .to_string()
}

/// A [`RunnerError`](super::runners::RunnerError) as the backend error string that carries its own
/// `command.rejected.code` (RLY-3-1).
///
/// The three a browser has to be able to tell apart are `native_confirm_required` (nobody at that
/// computer could be asked), `native_denied` (asked, and refused) and `secret_store_unavailable`
/// (the keychain would not take the secret, so nothing at all was written).
///
/// **The sealed reply gets `message()`, the log gets `Display`.** They are not the same string:
/// `Display` names the credential-store account, which ends in the name of an environment variable
/// (`app/runner/<id>/ACME_REGION`), and README §3.2 keeps a machine's environment keys off the
/// wire. Sending the operator's version was a leak — an env key reached the browser through a
/// rejection message — and it is the reason this function exists rather than a bare `to_string`.
fn runner_rejection(e: super::runners::RunnerError) -> String {
    let code = e.code();
    let shown = e.message();
    // The detail an operator needs stays here, where the person at this computer can read it.
    if shown != e.to_string() {
        eprintln!("[relay] runner command refused ({code}): {e}");
    }
    coded_rejection(code, shown)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::protocol::{ConversationPrompt, ConversationResume, ConversationStop};
    use crate::runtime::test_ctx::InMemoryRuntimeContext;

    const A: &str = "https://issue.example-a.test";
    const BROWSER: &str = "brw_19CAqY3_VUp3r-nz-R9mxA";

    /// RLY-5-122 — the default working folder's path goes to a browser on this computer and to
    /// nobody else. A relayed answer says only that one is set (design §5).
    #[test]
    fn the_default_working_folder_is_spelled_only_for_this_computer() {
        let settings = crate::runtime::sessions::SessionSettings {
            idle_timeout_min: 0,
            connect_mcp: true,
            default_cwd: Some("/Users/canary/work".into()),
            default_runner_id: None,
        };

        let local = session_settings_json(&settings, false, true);
        assert_eq!(local["defaultCwd"], "/Users/canary/work");
        assert_eq!(local["hasDefaultCwd"], true);

        let relayed = session_settings_json(&settings, false, false);
        assert!(relayed.get("defaultCwd").is_none(), "{relayed}");
        assert!(!relayed.to_string().contains("/Users/"), "{relayed}");
        assert_eq!(relayed["hasDefaultCwd"], true, "still told that one is set");

        let blank = crate::runtime::sessions::SessionSettings {
            default_cwd: Some("   ".into()),
            ..settings
        };
        let answer = session_settings_json(&blank, false, true);
        assert!(answer.get("defaultCwd").is_none(), "blank means the app decides: {answer}");
        assert_eq!(answer["hasDefaultCwd"], false);
    }

    /// A backend that records what it was asked and answers from a script.
    #[derive(Default)]
    struct FakeBackend {
        seen: Mutex<Vec<String>>,
    }

    impl CommandBackend for FakeBackend {
        fn run<'a>(
            &'a self,
            request: BackendRequest,
        ) -> BackendFuture<'a, Result<serde_json::Value, String>> {
            Box::pin(async move {
                self.seen
                    .lock()
                    .unwrap()
                    .push(request.command.type_name().to_string());
                Ok(serde_json::json!({ "ran": request.command.type_name() }))
            })
        }
    }

    /// RLY-5-63. A prompt to a conversation whose child is gone starts a new one.
    ///
    /// A CLI child does not outlive much — the app restarting, an idle timeout, its own crash — and
    /// `send_prompt` refused a session whose status is `Exited`. So an ordinary "carry on" came back
    /// as `세션이 종료되었습니다`, while the conversation still showed 대기: its state is read off the
    /// last event, and no event says the child died.
    #[tokio::test]
    async fn a_prompt_revives_a_conversation_whose_session_died() {
        let ctx = Arc::new(InMemoryRuntimeContext::new());
        ctx.register_deployment(A);
        let backend = RuntimeBackend::new(ctx.clone() as Arc<dyn super::super::RuntimeContext>);
        super::super::turns::create(
            ctx.as_ref(),
            &super::super::turns::ConversationRow {
                deployment_id: A.into(),
                conversation_id: "conv_1".into(),
                kind: "issue".into(),
                project_id: None,
                issue_id: None,
                revision: 0,
                generation: 1,
            },
        )
        .expect("conversation");

        // Started with a runner that no longer exists: there is nothing to restart *with*, so the
        // old sentence is still the honest answer.
        super::super::conversations::save_start(
            ctx.as_ref(),
            A,
            "conv_1",
            &super::super::conversations::StartMeta {
                org_id: "org_1".into(),
                workspace_id: String::new(),
                runner_id: String::new(),
                model: String::new(),
                mode: String::new(),
                effort: None,
                title: None,
            },
        )
        .expect("start meta");

        let refused = backend.session_for_prompt(A, "conv_1").await;
        assert_eq!(refused, Err("세션이 종료되었습니다".to_string()));
    }

    /// IST-35. An ended conversation takes a model and a mode for the restart its next prompt makes.
    ///
    /// Both commands looked up the running child and refused without one, so the dialog drew the
    /// two as plain text after the session ended — while the prompt box, which revives the
    /// conversation, stayed open. The restart reads the start record, so that is what they write.
    #[tokio::test]
    async fn an_ended_conversation_keeps_the_model_and_mode_for_its_restart() {
        let ctx = Arc::new(InMemoryRuntimeContext::new());
        ctx.register_deployment(A);
        let backend = RuntimeBackend::new(ctx.clone() as Arc<dyn super::super::RuntimeContext>);
        for (conversation, runner) in [("conv_1", "rnr_1"), ("conv_2", "")] {
            super::super::turns::create(
                ctx.as_ref(),
                &super::super::turns::ConversationRow {
                    deployment_id: A.into(),
                    conversation_id: conversation.into(),
                    kind: "issue".into(),
                    project_id: None,
                    issue_id: None,
                    revision: 0,
                    generation: 1,
                },
            )
            .expect("conversation");
            super::super::conversations::save_start(
                ctx.as_ref(),
                A,
                conversation,
                &super::super::conversations::StartMeta {
                    org_id: "org_1".into(),
                    workspace_id: String::new(),
                    runner_id: runner.into(),
                    model: "opus".into(),
                    mode: "bypassPermissions".into(),
                    effort: None,
                    title: None,
                },
            )
            .expect("start meta");
        }
        let run = |conversation: &str, field: (&str, &str)| {
            let mut command = serde_json::json!({
                "type": format!("conversation.set-{}", field.0),
                "commandId": "cmd_a", "clientRequestId": "req_a",
                "conversationId": conversation, "generation": 1,
                "issuedAtMs": 1, "expectedRevision": 0,
            });
            command[field.0] = serde_json::json!(field.1);
            backend.run(BackendRequest {
                deployment_id: A.into(),
                command: serde_json::from_value(command).expect("command"),
                browser_key_id: "bk_1".into(),
                account_user_id: "u_alice".into(),
                local: true,
            })
        };

        run("conv_1", ("model", "sonnet")).await.expect("model kept");
        run("conv_1", ("mode", "acceptEdits")).await.expect("mode kept");
        let start = super::super::conversations::load_start(ctx.as_ref(), A, "conv_1").expect("start");
        assert_eq!((start.model.as_str(), start.mode.as_str()), ("sonnet", "acceptEdits"));

        // Pushed as a snapshot, which is what moves the pickers in every tab.
        let shared: Arc<dyn super::super::RuntimeContext> = ctx.clone();
        let (pushed, _) = super::super::conversations::snapshot(&shared, A, "conv_1")
            .expect("snapshot")
            .expect("conversation");
        let InnerEvent::ConversationSnapshot(pushed) = pushed else {
            panic!("not a snapshot: {pushed:?}")
        };
        assert_eq!((pushed.model.as_str(), pushed.mode.as_str()), ("sonnet", "acceptEdits"));

        // Nothing to restart from: the prompt is refused, and so is a setting for that restart.
        assert_eq!(
            run("conv_2", ("model", "sonnet")).await,
            Err("세션이 종료되었습니다".to_string())
        );
    }

    /// RLY-5-62. A conversation opens in the folder its project is mapped to.
    ///
    /// `conversation.start` passed `cwd: None` with a note saying the workspace id would be
    /// resolved "until then". RLY-3-2 built the registry and the note outlived it, so every
    /// conversation ran in the app's default folder — a project whose source had been registered
    /// still opened somewhere else, and the agent reported a directory nobody had chosen.
    #[tokio::test]
    async fn a_mapped_workspace_decides_where_a_conversation_opens() {
        let ctx = Arc::new(InMemoryRuntimeContext::new());
        ctx.register_deployment(A);
        let backend = RuntimeBackend::new(ctx.clone() as Arc<dyn super::super::RuntimeContext>);

        let guard = tempfile::tempdir().expect("temp dir");
        let root = guard.path().join("checkout");
        std::fs::create_dir_all(root.join("src")).expect("checkout");
        let workspace = super::super::workspaces::ensure(ctx.as_ref(), A, Some("org_1"), "DEV")
            .await
            .expect("ensure");
        ctx.ui_script().push_folder(Some(root.clone()));
        super::super::workspaces::register_root(ctx.as_ref(), A, &workspace.workspace_id)
            .await
            .expect("register");

        let canonical = std::fs::canonicalize(&root).expect("canonical").display().to_string();
        assert_eq!(
            backend.start_cwd(A, &workspace.workspace_id).await,
            Some(canonical)
        );
    }

    /// The three ways there is no folder to name, all of which mean "the app decides".
    #[tokio::test]
    async fn a_conversation_with_nothing_mapped_lets_the_app_decide() {
        let ctx = Arc::new(InMemoryRuntimeContext::new());
        ctx.register_deployment(A);
        let backend = RuntimeBackend::new(ctx.clone() as Arc<dyn super::super::RuntimeContext>);

        // No workspace at all — a quick chat.
        assert_eq!(backend.start_cwd(A, "").await, None);
        // An id that names nothing.
        assert_eq!(backend.start_cwd(A, "wks_nothing").await, None);
        // Registered, but no folder chosen on this computer yet.
        let workspace = super::super::workspaces::ensure(ctx.as_ref(), A, Some("org_1"), "OPS")
            .await
            .expect("ensure");
        assert_eq!(backend.start_cwd(A, &workspace.workspace_id).await, None);
    }

    fn core(ctx: &Arc<InMemoryRuntimeContext>) -> (CommandCore, Arc<InMemoryScope>) {
        let scope = Arc::new(InMemoryScope::new());
        scope.approve_browser(A, BROWSER);
        let core = CommandCore::new(
            ctx.clone() as Arc<dyn RuntimeContext>,
            scope.clone() as Arc<dyn ScopeCheck>,
            Arc::new(FakeBackend::default()),
        );
        (core, scope)
    }

    fn meta() -> CommandMeta {
        CommandMeta {
            browser_key_id: BROWSER.into(),
            device_id: "dev_5BsJZSPshSbKBs11uZRzuQ".into(),
            account_user_id: "u_alice".into(),
        local: false,
    }
    }

    fn prompt(command_id: &str, expected_revision: Option<u32>) -> InnerCommand {
        InnerCommand::ConversationPrompt(ConversationPrompt {
            command_id: command_id.into(),
            client_request_id: "req_1".into(),
            conversation_id: "conv_1".into(),
            generation: 1,
            issued_at_ms: 1,
            expected_revision,
            text: "hello".into(),
            attachment_ids: None,
            browser_tab_id: None,
        })
    }

    fn conversation(ctx: &InMemoryRuntimeContext, scope: &InMemoryScope) {
        turns::create(
            ctx,
            &ConversationRow {
                deployment_id: A.into(),
                conversation_id: "conv_1".into(),
                kind: "issue".into(),
                project_id: None,
                issue_id: None,
                revision: 3,
                generation: 1,
            },
        )
        .unwrap();
        scope.remember_conversation(A, "conv_1");
    }

    #[tokio::test]
    async fn a_command_is_accepted_then_completed_and_both_are_recorded() {
        let ctx = Arc::new(InMemoryRuntimeContext::new());
        ctx.register_deployment(A);
        let (core, scope) = core(&ctx);
        conversation(&ctx, &scope);

        let outcome = core.handle(A, prompt("cmd_1", Some(3)), meta()).await;
        assert!(matches!(outcome.response, InnerEvent::CommandCompleted(_)));

        let (snapshot, _) = core.events().snapshot(A, "conv_1", 10).unwrap();
        let kinds: Vec<&str> = snapshot.recent.iter().map(|e| e.kind.as_str()).collect();
        assert_eq!(kinds, vec!["command.accepted", "command.completed"]);
        // §3.3 — accepting a prompt moved the revision.
        assert_eq!(snapshot.recent[0].payload["revision"], 4);
        assert_eq!(snapshot.revision, 4);
    }

    #[tokio::test]
    async fn a_stale_expected_revision_is_refused_with_the_current_value() {
        let ctx = Arc::new(InMemoryRuntimeContext::new());
        ctx.register_deployment(A);
        let (core, scope) = core(&ctx);
        conversation(&ctx, &scope);

        let outcome = core.handle(A, prompt("cmd_1", Some(2)), meta()).await;
        assert_eq!(outcome.rejected_code(), Some(reject::REVISION_CONFLICT));
        let InnerEvent::CommandRejected(e) = &outcome.response else {
            panic!("rejected");
        };
        assert_eq!(e.current_revision, Some(3));
        assert!(e.retryable);
    }

    #[tokio::test]
    async fn a_stop_does_not_queue_behind_a_prompt() {
        let ctx = Arc::new(InMemoryRuntimeContext::new());
        ctx.register_deployment(A);
        let (core, scope) = core(&ctx);
        conversation(&ctx, &scope);

        let stop = InnerCommand::ConversationStop(ConversationStop {
            command_id: "cmd_stop".into(),
            client_request_id: "req_stop".into(),
            conversation_id: "conv_1".into(),
            generation: 1,
            issued_at_ms: 1,
            expected_revision: None,
            reason: "user_requested".into(),
        });
        let outcome = core.handle(A, stop, meta()).await;
        assert!(matches!(outcome.response, InnerEvent::CommandCompleted(_)));
    }

    #[tokio::test]
    async fn an_unapproved_browser_key_gets_the_same_refusal_as_a_foreign_conversation() {
        let ctx = Arc::new(InMemoryRuntimeContext::new());
        ctx.register_deployment(A);
        let (core, scope) = core(&ctx);
        conversation(&ctx, &scope);

        let other = CommandMeta {
            browser_key_id: "brw_someoneelse______".into(),
            device_id: "dev_x".into(),
            account_user_id: "u_alice".into(),
        local: false,
    };
        let outcome = core.handle(A, prompt("cmd_1", Some(3)), other).await;
        assert_eq!(outcome.rejected_code(), Some(reject::SCOPE));

        let outcome = core.handle(A, prompt("cmd_2", Some(3)), meta()).await;
        assert!(outcome.rejected_code().is_none(), "the approved key still works");
    }

    /// RLY-2-11. The gate is the whole mechanism by which 기기 회수·탈퇴·조직 접근 상실 reach a
    /// running app, so what it does and does not stop is worth writing down: new turns and
    /// auto-resume, and nothing else. A stop still has to get through — the way out of a dead
    /// lease is to look and to stop.
    #[tokio::test]
    async fn an_inactive_lease_refuses_new_turns_and_auto_resume_but_not_a_stop() {
        struct Dead;
        impl LeaseGate for Dead {
            fn is_active(&self, _deployment_id: &str) -> bool {
                false
            }
        }

        let ctx = Arc::new(InMemoryRuntimeContext::new());
        ctx.register_deployment(A);
        let scope = Arc::new(InMemoryScope::new());
        scope.approve_browser(A, BROWSER);
        let core = CommandCore::new(
            ctx.clone() as Arc<dyn RuntimeContext>,
            scope.clone() as Arc<dyn ScopeCheck>,
            Arc::new(FakeBackend::default()),
        )
        .with_lease_gate(Arc::new(Dead));
        conversation(&ctx, &scope);

        let outcome = core.handle(A, prompt("cmd_1", Some(3)), meta()).await;
        assert_eq!(outcome.rejected_code(), Some(reject::LEASE_INACTIVE));
        let InnerEvent::CommandRejected(e) = &outcome.response else {
            panic!("rejected");
        };
        assert!(e.retryable, "a renewal seconds later may well restore it");

        let resume = InnerCommand::ConversationResume(ConversationResume {
            command_id: "cmd_resume".into(),
            client_request_id: "req_resume".into(),
            conversation_id: "conv_1".into(),
            generation: 1,
            issued_at_ms: 1,
            expected_revision: None,
            runner_id: "claude".into(),
            resume_from_event_seq: 0,
        });
        assert_eq!(
            core.handle(A, resume, meta()).await.rejected_code(),
            Some(reject::LEASE_INACTIVE),
            "auto-resume is new work too"
        );

        let stop = InnerCommand::ConversationStop(ConversationStop {
            command_id: "cmd_stop".into(),
            client_request_id: "req_stop".into(),
            conversation_id: "conv_1".into(),
            generation: 1,
            issued_at_ms: 1,
            expected_revision: None,
            reason: "user_requested".into(),
        });
        assert!(core.handle(A, stop, meta()).await.rejected_code().is_none());
    }
}
