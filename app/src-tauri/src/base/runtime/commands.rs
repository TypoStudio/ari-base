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
//! ## What is refused
//!
//! The commands of the features this app does not carry (design §4.3: jobs, triggers, git and
//! task tools, templates, drafts, sharing, remote attachments, browser record keys) still parse,
//! de-duplicate, gate and record exactly like the rest, and then answer
//! `command.rejected { code: "not_routed_yet" }`. Their wire types stay until protocol v2. See
//! [`RuntimeBackend::run`].

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use crate::auth::{AlwaysActive, LeaseGate};
use crate::transport::PausedDeployments;

use super::context::RuntimeContext;
use super::ids::ConversationId;
use super::feature_protocol::{FeatureCommand, FeatureProtocol, FeatureRequest, IncomingCommand};
use super::dedupe::{Begin, CommandResult, CommandToken, Dedupe, DedupeError, Duplicate, RecordedResult};
use super::outbox::{EventLog, Recorded};
use super::native::{NativeConfirm, NativeConfirmKind, NativeDecision};
use super::permissions::{mode_needs, Elevation, Elevations, PermissionError, PermissionTable};
use super::toolhost::gate::BYPASS_MODE;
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
/// A trait so a unit test can state both halves by hand ([`InMemoryScope`]); the app runs
/// [`RegistryScope`].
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

    /// The app window whose approval `browser_key_id` is on `deployment_id`
    /// (`transport::ApprovedBrowsers::window_of`). `None` — the default — for a key that is no app
    /// window's, or a scope that does not know.
    fn window(&self, _deployment_id: &str, _browser_key_id: &str) -> Option<String> {
        None
    }

    /// The account an approved browser key acts as (`transport::ApprovedBrowser::principal`), which
    /// a conversation it starts is recorded under. `None` — the default — for a scope that does not
    /// know, which records none.
    fn principal(&self, _deployment_id: &str, _browser_key_id: &str) -> Option<String> {
        None
    }

    /// Whether `browser_key_id` may see and drive `conversation_id`: the conversation is this
    /// origin's **and** it runs as the account that key acts as. Several accounts on one origin
    /// share the conversation partition while each conversation's tools act as its own account, so
    /// a page of one account reading or prompting another's would act with the other's access. A
    /// conversation that is not visible answers exactly as one that does not exist.
    ///
    /// The default — for a scope that records no accounts — is ownership alone.
    fn visible_to(&self, deployment_id: &str, conversation_id: &str, _browser_key_id: &str) -> bool {
        self.owns_conversation(deployment_id, conversation_id)
    }

    /// Whether the app's own code (`Sender::App` — [`CommandCore::app_prompt`]) may drive
    /// `conversation_id`. It has no browser key, so [`visible_to`](ScopeCheck::visible_to) would
    /// answer "no one": it acts as the app's own account (`origins::LOCAL_ACCOUNT`), the one its
    /// own screens and [`CommandCore::app_start`] record. The default — for a scope that records no
    /// accounts — is ownership alone.
    fn app_may_drive(&self, deployment_id: &str, conversation_id: &str) -> bool {
        self.owns_conversation(deployment_id, conversation_id)
    }
}

/// The in-memory implementation, for a test that wants to state both halves by hand.
///
/// **Not what the app runs** — that is [`RegistryScope`], whose two answers come from the one
/// approved-browser registry and the `conversations` table. This one is kept because a unit test
/// about the core should be able to say "this key is approved, this conversation exists" without
/// a window approval and a database.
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

/// The scope check the app runs: the window approvals and the `conversations` table (RLY-2-7).
///
/// There is **one** place a browser key is approved and removed —
/// [`ApprovedBrowsers`](crate::transport::ApprovedBrowsers), which an app window's attach fills and
/// the end of its document empties (`shell::agent_window`) — so a key removed while the app runs stops passing the core's §5 step 9 on the next command,
/// for the same reason and at the same moment that it stops opening sessions (`transport::guard`).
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

    fn window(&self, deployment_id: &str, browser_key_id: &str) -> Option<String> {
        self.browsers.window_of(deployment_id, browser_key_id)
    }

    fn principal(&self, deployment_id: &str, browser_key_id: &str) -> Option<String> {
        self.browsers.find(deployment_id, browser_key_id).map(|entry| entry.principal)
    }

    fn visible_to(&self, deployment_id: &str, conversation_id: &str, browser_key_id: &str) -> bool {
        // A key with no approval acts as no one, and an unreadable store answers "not yours", for
        // the reason `owns_conversation` gives.
        self.principal(deployment_id, browser_key_id).is_some_and(|principal| {
            super::conversations::visible_to(self.ctx.as_ref(), deployment_id, conversation_id, &principal)
                .unwrap_or(false)
        })
    }

    fn app_may_drive(&self, deployment_id: &str, conversation_id: &str) -> bool {
        // An unreadable store answers "not yours", as everywhere here.
        super::conversations::visible_to(self.ctx.as_ref(), deployment_id, conversation_id, super::origins::LOCAL_ACCOUNT)
            .unwrap_or(false)
    }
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
    /// the payload. For an arm whose *subject* is the sender rather than a conversation: a claim
    /// that named its own subject would let one approved browser act for another.
    pub browser_key_id: String,
    /// Whether a browser on **this** computer asked (RLY-5-55). Only the arms whose answer is a
    /// local path read it — design §5 withholds a *remote* absolute path, which is a question about
    /// the road, not about the command.
    pub local: bool,
    /// What the sending page holds in this conversation (S-01) when the command runs: its
    /// baseline or what this computer granted. Every launch takes its mode and the CLI's skip flag
    /// from this, so a stored mode above it is launched as the default.
    pub elevation: Elevation,
    /// The core's feature protocol (README §3.8), for the arms that answer about the whole table
    /// (`capabilities.get`).
    pub feature: Option<&'static dyn FeatureProtocol>,
    /// The account the sending browser key acts as (`ScopeCheck::principal`), for the start arm to
    /// record on the conversation (`StartMeta::principal`).
    pub principal: Option<String>,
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

    /// Whether a turn of this conversation is under way now, as the runtime itself holds it — the
    /// same fact that decides whether a prompt sent now starts one. `None` (the default) when the
    /// backend cannot say; the core then reads the transcript.
    fn turn_running<'a>(&'a self, _deployment_id: &'a str, _conversation_id: &'a str) -> BackendFuture<'a, Option<bool>> {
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

/// Who sent a command into [`CommandCore::run_gated`]. Private on purpose: only this module can
/// say [`Sender::App`], and only [`CommandCore::app_prompt`], [`CommandCore::app_start`] and
/// [`CommandCore::app_interrupt`] do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sender {
    /// A page, through the transport: its browser key is checked (§5 step 9).
    Browser,
    /// The app's own code ([`CommandCore::app_prompt`], [`CommandCore::app_start`]).
    App,
}

/// The longest text [`CommandCore::app_prompt`] sends, in bytes: a page's prompt is held to the
/// transport's body limit, of which the sealed frame takes a share; this is no more.
pub const APP_PROMPT_MAX_BYTES: usize = crate::transport::DEFAULT_MAX_BODY_BYTES;

/// The longest line [`CommandCore::app_prompt_shown`] shows for a turn, in bytes.
pub const APP_PROMPT_SHOWN_MAX_BYTES: usize = 2 * 1024;

/// `line` as a shown question: control characters but `\n` dropped, cut at a character boundary
/// to [`APP_PROMPT_SHOWN_MAX_BYTES`].
fn shown_line(line: &str) -> String {
    let mut out = String::new();
    for c in line.chars().filter(|c| *c == '\n' || !c.is_control()) {
        if out.len() + c.len_utf8() > APP_PROMPT_SHOWN_MAX_BYTES {
            break;
        }
        out.push(c);
    }
    out
}

/// A turn [`CommandCore::app_prompt`] sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPromptAccepted {
    /// The prompt's `commandId`: what `command.accepted`, `command.completed` and the turn's
    /// `turn.started.commandId` carry, and the `turnId` of the question in the history.
    pub command_id: String,
    /// The conversation's revision once it was accepted.
    pub revision: u32,
}

/// Why [`CommandCore::app_prompt`] sent nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppPromptError {
    /// No such conversation of the app's own screens.
    NoSuchConversation,
    /// The conversation is working (a turn in flight, a prompt open). Nothing was recorded; the
    /// caller may send the text again once the turn ends.
    TurnRunning,
    /// Refused as a page's prompt would have been (`command.rejected`'s code and message), or not
    /// a prompt (empty or over [`APP_PROMPT_MAX_BYTES`]).
    Refused { code: String, message: String },
}

/// What [`CommandCore::app_start`] starts: a conversation of the app's own screens, as a page's
/// `conversation.start` would — on `runner_id`, `model` (empty: the runner's default) and the
/// runner's default mode, in the app's default folder, with `title`, `context` and `instructions`.
#[derive(Debug, Clone)]
pub struct AppStart {
    pub conversation_id: ConversationId,
    pub runner_id: String,
    pub model: String,
    pub title: Option<String>,
    pub context: Option<super::protocol::ConversationContext>,
    pub instructions: Option<super::protocol::Instructions>,
}

/// [`CommandCore::app_start`] on the app's running core, as [`app_prompt`] is for a prompt.
pub async fn app_start(app: &tauri::AppHandle, start: AppStart) -> Result<(), AppPromptError> {
    use tauri::Manager as _;
    let core = app
        .try_state::<crate::transport::LocalTransportHandle>()
        .and_then(|handle| handle.transport().core().cloned());
    match core {
        Some(core) => core.app_start(start).await,
        None => Err(AppPromptError::Refused { code: reject::RUNTIME.to_string(), message: "the app's runtime is not up".to_string() }),
    }
}

/// [`CommandCore::app_interrupt`] on the app's running core. Refused while the core is not up yet.
pub async fn app_interrupt(app: &tauri::AppHandle, conversation_id: &ConversationId) -> Result<(), AppPromptError> {
    use tauri::Manager as _;
    let core = app
        .try_state::<crate::transport::LocalTransportHandle>()
        .and_then(|handle| handle.transport().core().cloned());
    match core {
        Some(core) => core.app_interrupt(conversation_id).await,
        None => Err(AppPromptError::Refused { code: reject::RUNTIME.to_string(), message: "the app's runtime is not up".to_string() }),
    }
}

/// [`CommandCore::app_prompt_shown`] on the app's running core — for the app's feature, which holds an
/// [`AppHandle`](tauri::AppHandle). Refused while the core is not up yet.
pub async fn app_prompt(app: &tauri::AppHandle, conversation_id: &ConversationId, text: String, shown: Option<String>) -> Result<AppPromptAccepted, AppPromptError> {
    use tauri::Manager as _;
    let core = app
        .try_state::<crate::transport::LocalTransportHandle>()
        .and_then(|handle| handle.transport().core().cloned());
    match core {
        Some(core) => core.app_prompt_shown(conversation_id, text, shown).await,
        None => Err(AppPromptError::Refused { code: reject::RUNTIME.to_string(), message: "the app's runtime is not up".to_string() }),
    }
}

/// The shared handler.
pub struct CommandCore {
    ctx: Arc<dyn RuntimeContext>,
    dedupe: Dedupe,
    events: EventLog,
    lanes: ConversationLanes,
    scope: Arc<dyn ScopeCheck>,
    backend: Arc<dyn CommandBackend>,
    /// RLY-2-11, kept as the T3 seam. Defaults to [`AlwaysActive`], which is what the app runs at
    /// T1/T2: no gate is attached.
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
    /// S-01. What this computer granted per runner of an origin. One table per core, which is one per
    /// process; the tray's 전체 작업 중단 reaches it through `Lifecycle::set_elevations`.
    elevations: Arc<Elevations>,
    /// Plan P4 §1.5. The one gate between conversations and their tool host, built over this
    /// core's own `elevations`. The `permission.respond` arm wakes its waiting calls; the session
    /// store carries the same instance to the MCP proxy and the one-shot runner
    /// (`SessionStore::set_tool_gate`, wired in `lib.rs`).
    tool_gate: Arc<super::toolhost::gate::ToolGate>,
    /// The app feature's label and protocol (`AppFeature.label`, `.protocol`): the commands decode
    /// reads beside the base's, what runs them, and the label a reader names to be handed the
    /// feature's events (README §4.5). The app's own by default.
    feature: Option<(&'static str, &'static dyn FeatureProtocol)>,
}

/// A feature's label and protocol as a core takes them. A table `validate` refuses is a build that
/// must not run: a debug build stops here, and a release build serves no feature protocol at all
/// rather than one whose names could be read under two labels or shadow a base type (security
/// review L4) — its commands are then unknown types.
fn checked_feature(
    feature: Option<(&'static str, &'static dyn FeatureProtocol)>,
) -> Option<(&'static str, &'static dyn FeatureProtocol)> {
    let (label, protocol) = feature?;
    match super::feature_protocol::validate(label, protocol) {
        Ok(()) => Some((label, protocol)),
        Err(e) => {
            debug_assert!(false, "{e}");
            eprintln!("[relay] 앱 기능의 프로토콜 표가 올바르지 않아 쓰지 않습니다: {e}");
            None
        }
    }
}

impl CommandCore {
    pub fn new(
        ctx: Arc<dyn RuntimeContext>,
        scope: Arc<dyn ScopeCheck>,
        backend: Arc<dyn CommandBackend>,
    ) -> CommandCore {
        let elevations = Arc::new(Elevations::new());
        CommandCore {
            dedupe: Dedupe::new(Arc::clone(&ctx)),
            events: EventLog::new(Arc::clone(&ctx)),
            lanes: ConversationLanes::new(),
            permissions: PermissionTable::new(Arc::clone(&ctx)),
            tool_gate: Arc::new(super::toolhost::gate::ToolGate::new(Arc::clone(&ctx), Arc::clone(&elevations))),
            elevations,
            ctx,
            scope,
            backend,
            lease_gate: Arc::new(AlwaysActive),
            pauses: Arc::new(PausedDeployments::new()),
            feature: checked_feature({
                let app = crate::feature::app();
                app.protocol.map(|protocol| (app.label, protocol))
            }),
        }
    }

    /// Puts another feature's label and protocol in place of the app's — for a test of the seam
    /// with a feature of its own.
    pub fn with_feature_protocol(
        mut self,
        feature: Option<(&'static str, &'static dyn FeatureProtocol)>,
    ) -> CommandCore {
        self.feature = checked_feature(feature);
        self
    }

    /// Whether the app's feature runs a conversation started with `start`'s context itself.
    fn feature_claims(&self, start: &super::protocol::ConversationStart) -> bool {
        self.feature_protocol()
            .is_some_and(|f| start.context.as_ref().is_some_and(|c| f.claims_context_kind(&c.kind)))
    }

    /// The feature protocol commands are decoded and run with (`transport::envelope::run_command`).
    pub fn feature_protocol(&self) -> Option<&'static dyn FeatureProtocol> {
        self.feature.map(|(_, protocol)| protocol)
    }

    /// The feature's label, when it has a protocol: what a reader names (`?feature=`) to be handed
    /// the feature's events (README §4.5).
    pub fn feature_label(&self) -> Option<&'static str> {
        self.feature.map(|(label, _)| label)
    }

    /// Attaches a gate on new work (RLY-2-11). The T3 seam: nothing in the app calls it at T1/T2,
    /// so the gate stays [`AlwaysActive`]. A builder rather than a `new` parameter because the gate
    /// is optional by construction.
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

    pub fn elevations(&self) -> &Arc<Elevations> {
        &self.elevations
    }

    /// The tool gate (plan P4 §1.5). Hand it to the session store so the proxy and the one-shot
    /// runner use this instance.
    pub fn tool_gate(&self) -> &Arc<super::toolhost::gate::ToolGate> {
        &self.tool_gate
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
        inner: impl Into<IncomingCommand>,
        meta: CommandMeta,
    ) -> CommandOutcome {
        let inner = inner.into();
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
            Ok(Begin::Duplicate(_)) if self.resend_hidden(deployment_id, &command_id, &conversation_id, &meta.browser_key_id) => {
                return self.reject_unrecorded(
                    &command_id,
                    &client_request_id,
                    &conversation_id,
                    reject::SCOPE,
                    "이 대화에 대한 권한이 없습니다.".into(),
                )
            }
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
        inner: impl Into<IncomingCommand>,
        meta: CommandMeta,
        token: CommandToken,
    ) -> CommandOutcome {
        self.run_gated(deployment_id, inner.into(), meta, token, Sender::Browser).await
    }

    /// The app's own code sends a user turn into a conversation of its own screens, as a page's
    /// `conversation.prompt` would — the app as a client of its own runtime. The same pipeline: the
    /// command is de-duplicated, the conversation must exist and be the bundled origin's, the pause
    /// and lease gates and the generation apply, the question is recorded in the history,
    /// `command.accepted` precedes the turn (whose `turn.started.commandId` is this command's id),
    /// and the backend refuses what it refuses for a page. Only one thing differs: there is no
    /// browser key to check, because no browser sent it.
    ///
    /// That is not a principal a page can claim: [`Sender::App`] is private to this module, and
    /// the transport reaches the core only through [`handle`](Self::handle) and
    /// [`handle_prepared`](Self::handle_prepared), which always pass [`Sender::Browser`]. No command,
    /// route or window reaches this method; it names no origin — always the app's own.
    ///
    /// Refused with [`AppPromptError::TurnRunning`] while the conversation is working (a turn in
    /// flight or a prompt open); the caller may queue the text and send it once the turn ends.
    pub async fn app_prompt(&self, conversation_id: &ConversationId, text: String) -> Result<AppPromptAccepted, AppPromptError> {
        self.app_prompt_shown(conversation_id, text, None).await
    }

    /// [`app_prompt`](Self::app_prompt), with what the conversation shows and records as the
    /// question in place of `text` (`shown`, which the runner never gets): a plain line for the
    /// person where `text` is framed for the model. Its control characters but the line break go,
    /// and it is cut to [`APP_PROMPT_SHOWN_MAX_BYTES`]; an empty one shows `text`.
    pub async fn app_prompt_shown(&self, conversation_id: &ConversationId, text: String, shown: Option<String>) -> Result<AppPromptAccepted, AppPromptError> {
        let shown = shown.map(|line| shown_line(&line)).filter(|line| !line.trim().is_empty());
        let origin = super::origins::BUNDLED_ORIGIN;
        let conversation = conversation_id.to_string();
        let refused = |code: &str, message: String| AppPromptError::Refused { code: code.to_string(), message };
        if text.trim().is_empty() || text.len() > APP_PROMPT_MAX_BYTES {
            return Err(refused(reject::RUNTIME, format!("a prompt is 1 to {APP_PROMPT_MAX_BYTES} bytes of text")));
        }
        let row = match turns::read(self.ctx.as_ref(), origin, &conversation) {
            Ok(Some(row)) => row,
            Ok(None) => return Err(AppPromptError::NoSuchConversation),
            Err(e) => return Err(refused(reject::STORAGE_UNAVAILABLE, e.to_string())),
        };
        let minted = |prefix: &str| {
            use base64::Engine as _;
            use rand_core::RngCore as _;
            let mut raw = [0u8; 16];
            rand_core::OsRng.fill_bytes(&mut raw);
            format!("{prefix}_{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw))
        };
        let (Ok(command_id), Ok(client_request_id)) =
            (super::ids::CommandId::parse(&minted("cmd")), super::ids::RequestId::parse(&minted("req")))
        else {
            return Err(refused(reject::RUNTIME, "no command id".into()));
        };
        let inner = InnerCommand::ConversationPrompt(super::protocol::ConversationPrompt {
            command_id: command_id.clone(),
            client_request_id: client_request_id.clone(),
            conversation_id: conversation_id.clone(),
            generation: row.generation,
            issued_at_ms: self.ctx.now_ms(),
            expected_revision: None,
            text,
            attachment_ids: None,
            shown,
        });
        let meta = CommandMeta { browser_key_id: String::new(), device_id: String::new(), local: true };
        // Decided in the conversation's lane, which every prompt runs in: no other prompt can start a
        // turn between this look and the backend's, so a turn that cannot start now is
        // `TurnRunning` with nothing recorded — never a question recorded and then refused. The
        // look is the runtime's own (`CommandBackend::turn_running`), not the transcript, which
        // says a turn ended a moment before the runtime lets go of it.
        let lane = self.lanes.lane(&LaneKey::new(origin, &conversation));
        let decided = lane
            .run(command_id.as_str(), || async {
                if self.turn_running(origin, &conversation).await {
                    return Err(AppPromptError::TurnRunning);
                }
                let token = match self.dedupe.begin(origin, command_id.as_str(), &conversation, client_request_id.as_str()) {
                    Ok(Begin::Fresh(token)) => token,
                    Ok(Begin::Duplicate(_)) => return Err(refused(reject::RUNTIME, "the minted command id was taken".into())),
                    Err(e) => return Err(refused(reject::STORAGE_UNAVAILABLE, e.to_string())),
                };
                Ok(self.run_gated(origin, inner.into(), meta, token, Sender::App).await)
            })
            .await;
        let outcome = match decided {
            Turn::Ran(outcome) => outcome?,
            // An interrupt or a stop came while this waited for the lane: nothing was recorded.
            Turn::Preempted => return Err(refused(reject::PREEMPTED, "an interrupt or a stop came first; nothing was sent".into())),
        };
        match outcome.response {
            InnerEvent::CommandCompleted(done) => Ok(AppPromptAccepted { command_id: command_id.to_string(), revision: done.revision }),
            InnerEvent::CommandRejected(no) if no.code == reject::NO_CONVERSATION || no.code == reject::SCOPE => {
                Err(AppPromptError::NoSuchConversation)
            }
            InnerEvent::CommandRejected(no) => Err(AppPromptError::Refused { code: no.code, message: no.message }),
            other => Err(refused(reject::RUNTIME, format!("unexpected answer {}", other.type_name()))),
        }
    }

    /// The app's own code starts a conversation of its own screens, as a page's `conversation.start`
    /// would ([`AppStart`]) — so that it can then send the first turn itself ([`app_prompt`]).
    /// The same pipeline as a page's start: de-duplicated, the bundled origin's only, a conversation
    /// id this server has already refused (`scope`, as [`AppPromptError::Refused`]), the feature's
    /// rule for its `context` applied (a held conversation on a runner that cannot be held is
    /// refused), the runner's refusals. As with [`app_prompt`], no browser key is checked because
    /// no browser sent it, and no command, route or window reaches this method.
    pub async fn app_start(&self, start: AppStart) -> Result<(), AppPromptError> {
        let origin = super::origins::BUNDLED_ORIGIN;
        let conversation = start.conversation_id.to_string();
        let refused = |code: &str, message: String| AppPromptError::Refused { code: code.to_string(), message };
        let minted = |prefix: &str| {
            use base64::Engine as _;
            use rand_core::RngCore as _;
            let mut raw = [0u8; 16];
            rand_core::OsRng.fill_bytes(&mut raw);
            format!("{prefix}_{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw))
        };
        let mut command = serde_json::json!({
            "type": "conversation.start",
            "commandId": minted("cmd"),
            "clientRequestId": minted("req"),
            "conversationId": conversation,
            "generation": 1,
            "issuedAtMs": self.ctx.now_ms(),
            "expectedRevision": null,
            "runnerId": start.runner_id,
            "model": start.model,
            "mode": "",
        });
        if let Some(title) = &start.title {
            command["title"] = serde_json::json!(title);
        }
        if let Some(context) = &start.context {
            command["context"] = serde_json::json!(context);
        }
        if let Some(instructions) = &start.instructions {
            command["instructions"] = serde_json::json!(instructions.as_str());
        }
        let inner: InnerCommand = serde_json::from_value(command).map_err(|e| refused(reject::RUNTIME, format!("not a start: {e}")))?;
        let (command_id, client_request_id) = {
            let c = inner.common();
            (c.command_id.to_string(), c.client_request_id.to_string())
        };
        let meta = CommandMeta { browser_key_id: String::new(), device_id: String::new(), local: true };
        let lane = self.lanes.lane(&LaneKey::new(origin, &conversation));
        let decided = lane
            .run(&command_id, || async {
                let token = match self.dedupe.begin(origin, &command_id, &conversation, &client_request_id) {
                    Ok(Begin::Fresh(token)) => token,
                    Ok(Begin::Duplicate(_)) => return Err(refused(reject::RUNTIME, "the minted command id was taken".into())),
                    Err(e) => return Err(refused(reject::STORAGE_UNAVAILABLE, e.to_string())),
                };
                Ok(self.run_gated(origin, inner.into(), meta, token, Sender::App).await)
            })
            .await;
        let outcome = match decided {
            Turn::Ran(outcome) => outcome?,
            Turn::Preempted => return Err(refused(reject::PREEMPTED, "an interrupt or a stop came first; nothing was started".into())),
        };
        match outcome.response {
            InnerEvent::CommandCompleted(_) | InnerEvent::CommandAccepted(_) => Ok(()),
            InnerEvent::CommandRejected(no) => Err(AppPromptError::Refused { code: no.code, message: no.message }),
            other => Err(refused(reject::RUNTIME, format!("unexpected answer {}", other.type_name()))),
        }
    }

    /// The app's own code stops the turn running in a conversation of its own screens, as a page's
    /// `conversation.interrupt` would — for a feature whose subject is gone (removed, its data
    /// deleted) while its agent works on it. The bundled origin's only, through the same gate (step 9:
    /// a conversation the origin owns); it pre-empts what is queued and takes no lane. `Ok` also when
    /// no turn was running.
    pub async fn app_interrupt(&self, conversation_id: &ConversationId) -> Result<(), AppPromptError> {
        let origin = super::origins::BUNDLED_ORIGIN;
        let conversation = conversation_id.to_string();
        let refused = |code: &str, message: String| AppPromptError::Refused { code: code.to_string(), message };
        let row = match turns::read(self.ctx.as_ref(), origin, &conversation) {
            Ok(Some(row)) => row,
            Ok(None) => return Err(AppPromptError::NoSuchConversation),
            Err(e) => return Err(refused(reject::STORAGE_UNAVAILABLE, e.to_string())),
        };
        let minted = |prefix: &str| {
            use base64::Engine as _;
            use rand_core::RngCore as _;
            let mut raw = [0u8; 16];
            rand_core::OsRng.fill_bytes(&mut raw);
            format!("{prefix}_{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw))
        };
        let command = serde_json::json!({
            "type": "conversation.interrupt",
            "commandId": minted("cmd"),
            "clientRequestId": minted("req"),
            "conversationId": conversation,
            "generation": row.generation,
            "issuedAtMs": self.ctx.now_ms(),
            "expectedRevision": null,
            "turnId": minted("turn"),
            "reason": "app",
        });
        let inner: InnerCommand = serde_json::from_value(command).map_err(|e| refused(reject::RUNTIME, format!("not an interrupt: {e}")))?;
        let (command_id, client_request_id) = {
            let c = inner.common();
            (c.command_id.to_string(), c.client_request_id.to_string())
        };
        let token = match self.dedupe.begin(origin, &command_id, &conversation, &client_request_id) {
            Ok(Begin::Fresh(token)) => token,
            Ok(Begin::Duplicate(_)) => return Err(refused(reject::RUNTIME, "the minted command id was taken".into())),
            Err(e) => return Err(refused(reject::STORAGE_UNAVAILABLE, e.to_string())),
        };
        let meta = CommandMeta { browser_key_id: String::new(), device_id: String::new(), local: true };
        let outcome = self.run_gated(origin, inner.into(), meta, token, Sender::App).await;
        match outcome.response {
            InnerEvent::CommandCompleted(_) | InnerEvent::CommandAccepted(_) => Ok(()),
            InnerEvent::CommandRejected(no) if no.code == reject::NO_CONVERSATION || no.code == reject::SCOPE => Err(AppPromptError::NoSuchConversation),
            InnerEvent::CommandRejected(no) => Err(AppPromptError::Refused { code: no.code, message: no.message }),
            other => Err(refused(reject::RUNTIME, format!("unexpected answer {}", other.type_name()))),
        }
    }

    /// Whether the conversation is working now: what the runtime holds when it can say (a one-shot
    /// turn's slot, a live child's state — a dead child's transcript can end mid-turn), else what
    /// its transcript says — a turn under way or a prompt waiting for an answer.
    async fn turn_running(&self, deployment_id: &str, conversation_id: &str) -> bool {
        if let Some(running) = self.backend.turn_running(deployment_id, conversation_id).await {
            return running;
        }
        matches!(
            super::conversations::snapshot(&self.ctx, deployment_id, conversation_id),
            Ok(Some((InnerEvent::ConversationSnapshot(snapshot), _))) if matches!(snapshot.state.as_str(), "running" | "awaiting_permission")
        )
    }

    /// Everything after the pair is reserved. Split out so that every exit finishes the token.
    ///
    /// A feature command (`IncomingCommand::Feature`) passes every gate a base command passes, in the
    /// same order; where the gate asks about the command, its declared `CommandClass` answers.
    async fn run_gated(
        &self,
        deployment_id: &str,
        inner: IncomingCommand,
        meta: CommandMeta,
        token: CommandToken,
        sender: Sender,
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

        // ---- step 9: ownership and scope. Ahead of step 8 — see the module documentation.
        //
        // `conversation.start` names a conversation that does not exist yet (§3.2; a resend reuses
        // its command id and is answered by de-duplication). A start for an id this server already
        // has is refused the same way: it would bypass the visibility check, and re-run the
        // conversation in another folder under an elevation granted for the first (P2 verify P-1).
        let is_start = matches!(inner.base(), Some(InnerCommand::ConversationStart(_)));
        // The app's own prompt and start have no browser key; they are held to their own origin's
        // conversations by `app_prompt` / `app_start`, and by the ownership half below like any
        // command (a start, to an id the origin does not have yet).
        let approved = match sender {
            Sender::App => deployment_id == super::origins::BUNDLED_ORIGIN && !control,
            Sender::Browser => self.scope.browser_approved(deployment_id, &meta.browser_key_id),
        };
        if !approved
            || (is_start && self.scope.owns_conversation(deployment_id, &conversation_id))
            || (!control
                && !is_start
                && !match sender {
                    // The app's own sends carry no key: they act as the app's own account.
                    Sender::App => self.scope.app_may_drive(deployment_id, &conversation_id),
                    Sender::Browser => self.scope.visible_to(deployment_id, &conversation_id, &meta.browser_key_id),
                })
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
        // 끊지 않으며, 전체 작업 중단은 별도 메뉴다". Ahead of the gate check because a pause is the
        // user's own decision and should be the reason they are told about; gated on the same
        // `starts_a_turn` predicate, so a stop or an interrupt still reaches a paused server — that
        // is the separate menu item's business and the way out of a pause.
        if starts_work(&inner) && self.pauses.is_paused(deployment_id) {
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

        // ---- RLY-2-11: the gate on new work, kept as the T3 seam (`AlwaysActive` at T1/T2).
        // Design §8 — "서버에 연결할 수 없으면 새 작업·자동 재개를 거부한다". Gated on the same
        // predicate as the pause check above, so `conversation.resume` — auto-resume — is covered
        // without naming it twice. Reads, stops and interrupts stay open: the way out of a refusal
        // is to look and to stop.
        if starts_work(&inner)
            && !self
                .lease_gate
                .is_active(deployment_id, self.scope.principal(deployment_id, &meta.browser_key_id).as_deref())
        {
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

        // ---- S-01: a mode the page may not set by itself asks this computer first. The start is
        // measured by the mode it would really run in — the runner's default when none is named —
        // and refused before its row exists, so a refused start starts nothing.
        //
        // Plan P4 §3.3 (S-11): a one-shot CLI that cannot ask before acting is asked about as a
        // bypass-type mode — at its start, and again before every prompt, because a one-shot
        // conversation outlives its grant (stop, 전체 작업 중단, a restart) and its runner can be
        // edited into such a type under the same run path.
        // Plan §3.2 and §4.4: what a one-shot conversation refuses is refused before this computer
        // is asked anything — a question about something that will not run is not put up.
        let refused = match inner.base() {
            Some(base) => self.refused_before_asking(deployment_id, &conversation_id, base, row.as_ref()).await,
            None => None,
        };
        if let Some((code, message)) = refused {
            return self
                .finish(
                    token,
                    deployment_id,
                    &conversation_id,
                    CommandResult::rejected(code, message).with_revision(current_revision),
                    &command_id,
                    &client_request_id,
                    current_revision,
                    true,
                )
                .await;
        }

        let mode_asked = match inner.base() {
            Some(InnerCommand::ConversationStart(start)) => Some((
                super::sessions::initial_mode(self.ctx.as_ref(), &start.runner_id, &start.mode).await,
                Some(self.started_as(deployment_id, &meta.browser_key_id, start)),
                self.unrestricted_runner(&start.runner_id).await,
                self.prompt_in_argv(&start.runner_id).await,
            )),
            Some(InnerCommand::ConversationSetMode(set)) => Some((set.mode.clone(), None, false, false)),
            Some(InnerCommand::ConversationPrompt(_))
                if row.as_ref().is_some_and(|r| r.run_path == super::oneshot::RUN_PATH_ONESHOT) =>
            {
                let start = super::conversations::load_start(self.ctx.as_ref(), deployment_id, &conversation_id)
                    .unwrap_or_default();
                let argv = self.prompt_in_argv(&start.runner_id).await;
                self.unrestricted_runner(&start.runner_id).await.then(|| (start.mode.clone(), None, true, argv))
            }
            _ => None,
        };
        // S-12: a mode the execution refuses anyway raises no question and leaves no grant.
        let mode_asked = mode_asked.filter(|_| inner.base().is_some_and(|base| option_values_ok(base).is_ok()));
        if let Some((mode, start, unrestricted, argv)) = mode_asked {
            // The grant an unrestricted runner needs is its own, never a mode's (S-11).
            let key = if unrestricted { super::permissions::UNRESTRICTED_RUNNER_GRANT.to_string() } else { mode.clone() };
            let needs = if unrestricted { Elevation::Bypass } else { mode_needs(&mode) };
            let trigger = unrestricted.then(|| {
                (
                    "단발 실행 에이전트".to_string(),
                    // S-36: a prompt that can only be an argument is readable by every user of this
                    // computer (`ps`) — said where the start and every prompt are confirmed.
                    if argv {
                        "이 에이전트는 묻지 않고 파일을 바꾸고 명령을 실행합니다. 질문은 실행 인자로 전해져 이 컴퓨터의 다른 사용자도 볼 수 있습니다."
                    } else {
                        "이 에이전트는 묻지 않고 파일을 바꾸고 명령을 실행합니다."
                    }
                    .to_string(),
                )
            });
            let stored = super::conversations::load_start(self.ctx.as_ref(), deployment_id, &conversation_id).unwrap_or_default();
            let described = start.as_ref().unwrap_or(&stored);
            let folder = self.folder_shown(deployment_id, &described.workspace_id).await;
            let baseline =
                super::permissions::baseline(self.ctx.as_ref(), deployment_id, described.principal.as_deref());
            let held = super::permissions::held(
                self.ctx.as_ref(),
                &self.elevations,
                &super::permissions::GrantKey::new(
                    deployment_id,
                    described.principal.as_deref(),
                    &described.runner_id,
                    &folder,
                    &key,
                ),
            );
            // A mode change to one nothing is granted for ends what the conversation has in
            // flight, even when the new mode needs no question. The runner's grants stay.
            if matches!(inner.base(), Some(InnerCommand::ConversationSetMode(_))) && held == Elevation::None {
                self.elevations.end(deployment_id, &conversation_id);
            }
            if needs > baseline.max(held) {
                if let Err((code, message)) =
                    self.ask_elevation(deployment_id, &conversation_id, needs, start, Some(mode), Some(key), trigger).await
                {
                    return self
                        .finish(
                            token,
                            deployment_id,
                            &conversation_id,
                            CommandResult::rejected(code, message).with_revision(current_revision),
                            &command_id,
                            &client_request_id,
                            current_revision,
                            true,
                        )
                        .await;
                }
            }
        }

        // ---- S-01 for a feature command that declared it needs the conversation's approval: the
        // same question an approval of a write tool asks, from a page that does not hold it yet.
        if let IncomingCommand::Feature(feature) = &inner {
            if feature.class.needs_elevation
                && self.elevation_of(deployment_id, &conversation_id, None, None).await < Elevation::Approve
            {
                let asked_about = (feature.type_name.to_string(), "이 화면이 보낸 기능 명령".to_string());
                if let Err((code, message)) = self
                    .ask_elevation(deployment_id, &conversation_id, Elevation::Approve, None, None, None, Some(asked_about))
                    .await
                {
                    return self
                        .finish(
                            token,
                            deployment_id,
                            &conversation_id,
                            CommandResult::rejected(code, message).with_revision(current_revision),
                            &command_id,
                            &client_request_id,
                            current_revision,
                            true,
                        )
                        .await;
                }
            }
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
        let row = if let Some(InnerCommand::ConversationStart(start)) = inner.base() {
            // The account is recorded with the row, in one write (security review M3): from here
            // on the conversation is its account's whatever happens to the run.
            let created = turns::create_started(
                self.ctx.as_ref(),
                &ConversationRow {
                    deployment_id: deployment_id.to_string(),
                    conversation_id: conversation_id.clone(),
                    // Plan P3 §1.7 — the run path, chosen once from the runner. A conversation the app's
                    // feature runs itself is answered turn by turn whatever its runner, so it takes
                    // the one-shot rules at the gate and a session behind it is joined for its process
                    // only (`bridge`); what keeps the base from running it is the start record's mark
                    // (`StartMeta::run_by_feature`, written in this same INSERT), not this column, whose
                    // CHECK (schema v1) allows `resident` and `oneshot` only.
                    run_path: if self.feature_claims(start) {
                        super::oneshot::RUN_PATH_ONESHOT.into()
                    } else {
                        super::oneshot::run_path(self.ctx.as_ref(), &start.runner_id).await.into()
                    },
                    revision: 0,
                    generation: start.generation.max(1),
                },
                &self.started_as(deployment_id, &meta.browser_key_id, start),
            );
            match created {
                Ok(true) => {}
                // Another start of this id made the row first (two at once both passed the check
                // above): only that one runs. Refused like a start of an existing conversation,
                // and nothing of this one is stored or launched.
                Ok(false) => {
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
                            current_revision,
                            false,
                        )
                        .await;
                }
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
        let claimed = match inner.base() {
            Some(InnerCommand::PermissionRespond(respond)) => {
                let decide = |elevation| {
                    self.permissions.decide(
                        deployment_id,
                        &conversation_id,
                        &respond.permission_id,
                        &respond.request_hash,
                        &respond.turn_id,
                        &respond.option_id,
                        respond.decision,
                        elevation,
                    )
                };
                // S-01: an approval of a write or exec tool from a page that holds no elevation
                // asks this computer once for the conversation, then is decided again from the top
                // — the prompt may have been answered by another tab meanwhile.
                let decided = match decide(self.elevation_of(deployment_id, &conversation_id, None, None).await) {
                    Err(PermissionError::NeedsElevation) => {
                        // The question names the prompt that set it off.
                        let trigger = self
                            .permissions
                            .pending_records(deployment_id, &conversation_id)
                            .ok()
                            .and_then(|records| {
                                records
                                    .into_iter()
                                    .find(|r| respond.permission_id == r.permission_id)
                            })
                            .map(|r| (r.tool_name, r.summary));
                        match self
                            .ask_elevation(
                                deployment_id,
                                &conversation_id,
                                Elevation::Approve,
                                None,
                                None,
                                None,
                                trigger,
                            )
                            .await
                        {
                            Ok(()) => decide(self.elevation_of(deployment_id, &conversation_id, None, None).await)
                                .map_err(|e| (e.code(), e.message())),
                            Err(refused) => Err(refused),
                        }
                    }
                    other => other.map_err(|e| (e.code(), e.message())),
                };
                match decided {
                    Ok(claimed) => Some(claimed),
                    Err((code, message)) => {
                        return self
                            .finish(
                                token,
                                deployment_id,
                                &conversation_id,
                                CommandResult::rejected(code, message)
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
        let moves_revision = match &inner {
            IncomingCommand::Base(base) => changes_state(base),
            IncomingCommand::Feature(feature) => feature.class.changes_state,
        };
        let revision = if moves_revision && !control && row.is_some() {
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
        // command (§4.2, and the module documentation above: accepted is "received and stored"), so this is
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

        // S-01: a question a stopped or removed conversation has on screen grants nothing. A grant
        // names a runner as it was when asked: an edit or removal of the runner ends its grants.
        match inner.base() {
            Some(InnerCommand::ConversationStop(_) | InnerCommand::ConversationRemove(_)) => {
                self.elevations.end(deployment_id, &conversation_id);
            }
            Some(InnerCommand::RunnersUpdate(update)) => self.elevations.end_runner(update.runner_id.as_str()),
            Some(InnerCommand::RunnersRemove(remove)) => self.elevations.end_runner(remove.runner_id.as_str()),
            _ => {}
        }

        // ---- execution.
        let outcome = self
            .execute(
                deployment_id,
                &inner,
                &meta.browser_key_id,
                meta.local,
                sender,
            )
            .await;

        // And again once the runner is written (second security review L2): a question that went
        // up between the end above and the write read a generation the end had already moved
        // past, so its yes would grant the runner as edited — what the window never showed.
        match inner.base() {
            Some(InnerCommand::RunnersUpdate(update)) => self.elevations.end_runner(update.runner_id.as_str()),
            Some(InnerCommand::RunnersRemove(remove)) => self.elevations.end_runner(remove.runner_id.as_str()),
            _ => {}
        }

        let result = match outcome {
            Executed::Ok(value) => CommandResult::Completed {
                outcome: "ok".into(),
                revision,
                result: value,
            },
            Executed::Failed(message) => {
                CommandResult::rejected(reject::RUNTIME, message).with_revision(revision)
            }
            Executed::Rejected { code, message, retryable } => {
                CommandResult::rejected(&code, message)
                    .with_revision(revision)
                    .retryable(retryable)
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

    /// Whether `runner_id` names a one-shot CLI in its unrestricted form (plan §3.3). Read now, at
    /// every ask: a runner can be edited between two prompts.
    /// Plan §4.4: `instructions` on a runner that can take them only as an argument. Plan §3.2: a
    /// one-shot conversation's `set-mode` — on an HTTP runner a safe mode, an edit-tier mode
    /// (`acceptEdits`) or `bypassPermissions` (each only moves the gate's approval rule,
    /// `ToolGate::unasked`; the latter two are still asked about where the page does not hold
    /// them), on a one-shot CLI nothing (its launch form is fixed at the start). `auto` and
    /// `dontAsk` mean nothing to the gate, so they are refused rather than taken as the default.
    async fn refused_before_asking(
        &self,
        deployment_id: &str,
        conversation_id: &str,
        inner: &InnerCommand,
        row: Option<&ConversationRow>,
    ) -> Option<(&'static str, String)> {
        match inner {
            InnerCommand::ConversationStart(start) => {
                let runner = super::runners::find(self.ctx.as_ref(), &start.runner_id).await.ok()?;
                // A conversation the feature holds to the app's tools, on a runner that cannot be.
                if self.ctx.session_rule(deployment_id, start.context.as_ref()).app_tools_only
                    && !super::sessions::confinable(super::sessions::run_path_of(&runner))
                {
                    return Some((reject::APP_TOOLS_ONLY_UNSUPPORTED, "이 대화는 앱의 도구만 쓸 수 있는데, 이 에이전트는 자기 도구를 끌 수 없습니다.".to_string()));
                }
                let meta = super::conversations::StartMeta::of(start);
                let instructions = super::instructions::parts_of(self.ctx.as_ref(), deployment_id, &meta).text();
                (instructions.is_some() && super::sessions::refuses_instructions(&runner)).then(|| {
                    (
                        reject::INSTRUCTIONS_UNSUPPORTED,
                        "이 에이전트는 질문을 실행 인자로만 받아 대화 지시를 안전하게 전할 수 없습니다.".to_string(),
                    )
                })
            }
            // A conversation held to the app's tools has no mode that asks nothing (its CLI refuses it
            // under `--restricted`, and the gate keeps asking): refused before this computer is asked.
            InnerCommand::ConversationSetMode(set)
                if set.mode == BYPASS_MODE
                    && super::sessions::stored_rule(self.ctx.as_ref(), deployment_id, conversation_id)
                        .map_or(true, |rule| rule.app_tools_only) =>
            {
                Some((reject::APP_TOOLS_ONLY_UNSUPPORTED, "앱의 도구만 쓰는 대화는 묻지 않는 모드로 바꿀 수 없습니다.".to_string()))
            }
            InnerCommand::ConversationSetMode(set)
                if row.is_some_and(|r| r.run_path == super::oneshot::RUN_PATH_ONESHOT) =>
            {
                let start = super::conversations::load_start(self.ctx.as_ref(), deployment_id, conversation_id).unwrap_or_default();
                match super::runners::find(self.ctx.as_ref(), &start.runner_id).await {
                    Ok(super::runners::Runner::Http(_))
                        if mode_needs(&set.mode) <= Elevation::Approve || set.mode == BYPASS_MODE =>
                    {
                        None
                    }
                    Ok(super::runners::Runner::Http(_)) => Some((
                        reject::RUNTIME,
                        "HTTP 에이전트 대화는 기본·계획·파일 편집 허용·전체 허용 모드만 쓸 수 있습니다.".to_string(),
                    )),
                    _ => Some((
                        reject::RUNTIME,
                        "단발 실행 CLI 에이전트의 대화는 모드를 바꿀 수 없습니다. 시작할 때 정한 형태로만 실행됩니다.".to_string(),
                    )),
                }
            }
            _ => None,
        }
    }

    async fn unrestricted_runner(&self, runner_id: &str) -> bool {
        super::runners::find(self.ctx.as_ref(), runner_id)
            .await
            .is_ok_and(|runner| super::sessions::unrestricted_oneshot(&runner))
    }

    /// Whether the runner's one-shot CLI takes the prompt only as an argument (S-36).
    async fn prompt_in_argv(&self, runner_id: &str) -> bool {
        super::runners::find(self.ctx.as_ref(), runner_id)
            .await
            .is_ok_and(|runner| super::sessions::refuses_instructions(&runner))
    }

    /// What a page of `deployment_id` holds in `conversation_id` (S-01) —
    /// [`permissions::elevation_of`](super::permissions::elevation_of).
    async fn elevation_of(
        &self,
        deployment_id: &str,
        conversation_id: &str,
        start: Option<&super::conversations::StartMeta>,
        mode: Option<&str>,
    ) -> Elevation {
        super::permissions::elevation_of(self.ctx.as_ref(), &self.elevations, deployment_id, conversation_id, start, mode)
            .await
    }

    /// What a `conversation.start` will record (`StartMeta::of`), with the account the sending key
    /// acts as — the one the start arm records (`BackendRequest::principal`), and so the one its
    /// grants are asked and looked up for (S-01) before the record exists.
    fn started_as(
        &self,
        deployment_id: &str,
        browser_key_id: &str,
        start: &super::protocol::ConversationStart,
    ) -> super::conversations::StartMeta {
        super::conversations::StartMeta {
            principal: self.scope.principal(deployment_id, browser_key_id),
            run_by_feature: self.feature_claims(start),
            ..super::conversations::StartMeta::of(start)
        }
    }

    /// The working folder of `workspace_id` as the elevation question shows it, and as a grant is
    /// bound to — [`permissions::folder_shown`](super::permissions::folder_shown).
    async fn folder_shown(&self, deployment_id: &str, workspace_id: &str) -> String {
        super::permissions::folder_shown(self.ctx.as_ref(), deployment_id, workspace_id).await
    }

    /// Asks this computer to raise `conversation_id`'s runner to `level` (S-01), and records the
    /// answer as that runner's grant on this origin ([`GrantKey`](super::permissions::GrantKey)).
    /// Only an origin whose baseline is below `level` gets here: the app's own screens are never
    /// asked ([`baseline`](super::permissions::baseline)).
    ///
    /// The question goes to the native confirm window on a blocking worker; nothing here holds a
    /// lane lock, so a stop or an interrupt of the same conversation still passes while it is up.
    /// A refusal is remembered for [`REFUSAL_COOLDOWN`](super::permissions::REFUSAL_COOLDOWN) and
    /// the same ask inside it, from any conversation of the deployment, is refused without a
    /// window; so is an ask while another question of the deployment is on screen. `start`
    /// describes the conversation when it has no start record yet (`conversation.start`);
    /// `trigger` is the tool name and summary of the prompt that set the ask off.
    async fn ask_elevation(
        &self,
        deployment_id: &str,
        conversation_id: &str,
        level: Elevation,
        start: Option<super::conversations::StartMeta>,
        mode: Option<String>,
        grant_key: Option<String>,
        trigger: Option<(String, String)>,
    ) -> Result<(), (&'static str, String)> {
        let denied = || {
            (
                reject::NATIVE_DENIED,
                "이 컴퓨터에서 허용하지 않았습니다.".to_string(),
            )
        };
        let start = match start {
            Some(start) => start,
            None => super::conversations::load_start(self.ctx.as_ref(), deployment_id, conversation_id)
                .unwrap_or_default(),
        };
        let account = super::permissions::account_of(start.principal.as_deref()).to_string();
        // Read before the question goes up, with nothing awaited before it: a stop or remove of
        // this conversation, the end of its account or its runner's edit (or 전체 작업 중단) while it
        // is on screen, and a yes after that must not grant it again (P2 verify P-2).
        let generation = self.elevations.grant_generation(deployment_id, &account, &start.runner_id, conversation_id);
        if self
            .elevations
            .recently_refused(deployment_id, &account, level, self.ctx.monotonic())
        {
            return Err(denied());
        }
        let asking = self.elevations.begin_ask(deployment_id, &account).ok_or_else(denied)?;
        let folder = self.folder_shown(deployment_id, &start.workspace_id).await;
        let mode = match mode {
            Some(mode) => mode,
            None => super::sessions::initial_mode(self.ctx.as_ref(), &start.runner_id, &start.mode).await,
        };
        let grant = super::permissions::GrantKey::new(
            deployment_id,
            Some(&account),
            &start.runner_id,
            &folder,
            &grant_key.unwrap_or_else(|| mode.clone()),
        );
        let runner = super::permissions::runner_shown(self.ctx.as_ref(), &start.runner_id).await;
        // The in-flight marker travels with the question, so it is held as long as the window is
        // up even if this command is dropped, and comes back to be released after the answer is
        // recorded below.
        let request = elevation_question(deployment_id, level, &start, &account, &runner, &folder, &mode, trigger.as_ref());
        let ctx = Arc::clone(&self.ctx);
        let (decision, _asking) = match tokio::task::spawn_blocking(move || (ctx.ui().confirm(request), asking)).await {
            Ok((decision, asking)) => (decision, Some(asking)),
            Err(_) => (NativeDecision::Unavailable, None),
        };
        super::permissions::end_account_unless_live(self.ctx.as_ref(), &self.elevations, deployment_id, &account);
        match decision {
            NativeDecision::Approved => {
                if self.elevations.grant(&grant, conversation_id, level, generation) {
                    Ok(())
                } else {
                    Err((
                        reject::NATIVE_CONFIRM_REQUIRED,
                        "허용하기 전에 이 대화가 중지되었거나 허용이 끝나 적용하지 않았습니다.".to_string(),
                    ))
                }
            }
            NativeDecision::Denied => {
                self.elevations
                    .refuse(deployment_id, &account, level, self.ctx.monotonic());
                Err(denied())
            }
            NativeDecision::Unavailable => Err((
                reject::NATIVE_CONFIRM_REQUIRED,
                "이 컴퓨터에서 확인해야 합니다. 확인할 수 있는 사람이 없습니다.".to_string(),
            )),
        }
    }

    /// Runs the command, on its lane when it has one.
    async fn execute(
        &self,
        deployment_id: &str,
        inner: &IncomingCommand,
        browser_key_id: &str,
        // Whether the asker is a browser on this computer — see `CommandMeta::local`.
        local: bool,
        sender: Sender,
    ) -> Executed {
        let inner = match inner {
            IncomingCommand::Base(base) => base,
            // A feature command waits on its conversation's lane only when it starts work there:
            // a read or a control command must not queue behind a running turn.
            IncomingCommand::Feature(feature) => {
                if !(feature.class.conversation_bound && feature.class.starts_work) {
                    return self.call_feature(deployment_id, feature, browser_key_id, local).await;
                }
                let lane = self.lanes.lane(&LaneKey::new(deployment_id, &feature.conversation_id));
                return match lane
                    .run(feature.command_id.as_str(), || self.call_feature(deployment_id, feature, browser_key_id, local))
                    .await
                {
                    Turn::Ran(executed) => executed,
                    Turn::Preempted => Executed::Preempted,
                };
            }
        };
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
            return self.call_backend(deployment_id, inner, browser_key_id, local).await;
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
            // The control envelope carries no turn: capabilities, runners, workspaces and
            // attachments are not a conversation's business and must not queue behind one.
            //
            // An `attachment.*` command names a conversation — that is what its quota is counted
            // against and what its ownership check is — but it is still not a turn, so it takes
            // the same lane-free path. Otherwise uploading a screenshot while the agent is
            // answering would block until the answer finished (RLY-3-5).
            return self.call_backend(deployment_id, inner, browser_key_id, local).await;
        }

        // The app's prompt and start already hold their lane (`app_prompt`, `app_start`).
        if sender == Sender::App {
            return self.call_backend(deployment_id, inner, browser_key_id, local).await;
        }
        let lane = self.lanes.lane(&LaneKey::new(deployment_id, &conversation_id));
        match lane
            .run(&command_id, || {
                self.call_backend(deployment_id, inner, browser_key_id, local)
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
        local: bool,
    ) -> Executed {
        // A start launches its runner in the folder it names; every other command the start
        // record's.
        let started = match inner {
            InnerCommand::ConversationStart(start) => Some(self.started_as(deployment_id, browser_key_id, start)),
            _ => None,
        };
        let mode = match inner {
            InnerCommand::ConversationStart(start) if self.unrestricted_runner(&start.runner_id).await => {
                Some(super::permissions::UNRESTRICTED_RUNNER_GRANT.to_string())
            }
            InnerCommand::ConversationStart(start) => Some(super::sessions::initial_mode(self.ctx.as_ref(), &start.runner_id, &start.mode).await),
            InnerCommand::ConversationSetMode(set) => Some(set.mode.clone()),
            // What a one-shot turn of an unrestricted runner may spawn with is that runner's grant.
            InnerCommand::ConversationPrompt(_) => {
                let conversation = inner.common().conversation_id;
                let oneshot = turns::read(self.ctx.as_ref(), deployment_id, conversation)
                    .ok()
                    .flatten()
                    .is_some_and(|r| r.run_path == super::oneshot::RUN_PATH_ONESHOT);
                let start = super::conversations::load_start(self.ctx.as_ref(), deployment_id, conversation).unwrap_or_default();
                (oneshot && self.unrestricted_runner(&start.runner_id).await)
                    .then(|| super::permissions::UNRESTRICTED_RUNNER_GRANT.to_string())
            }
            _ => None,
        };
        let elevation = self
            .elevation_of(deployment_id, inner.common().conversation_id, started.as_ref(), mode.as_deref())
            .await;
        let result = self
            .backend
            .run(BackendRequest {
                deployment_id: deployment_id.to_string(),
                command: inner.clone(),
                browser_key_id: browser_key_id.to_string(),
                local,
                elevation,
                feature: self.feature_protocol(),
                principal: self.scope.principal(deployment_id, browser_key_id),
            })
            .await;
        executed(result)
    }

    /// Runs a feature command with the app feature's protocol. The elevation is the conversation's
    /// as it stands, read as `call_backend` reads it for a base command.
    async fn call_feature(
        &self,
        deployment_id: &str,
        command: &FeatureCommand,
        browser_key_id: &str,
        local: bool,
    ) -> Executed {
        let Some(feature) = self.feature_protocol() else {
            // Unreachable: decode reads the same protocol, so without one no feature command exists.
            return Executed::Failed(format!("{} has no feature to run it", command.type_name));
        };
        let elevation = self.elevation_of(deployment_id, &command.conversation_id, None, None).await;
        // S-01 again at run time: the grant the gate saw may have ended (a stop, a mode change)
        // while the command waited in its lane.
        if command.class.needs_elevation && elevation < Elevation::Approve {
            return Executed::Rejected {
                code: reject::NATIVE_CONFIRM_REQUIRED.to_string(),
                message: format!("{}: the conversation's approval ended before it ran", command.type_name),
                retryable: false,
            };
        }
        let request = FeatureRequest {
            deployment_id: deployment_id.to_string(),
            command: command.clone(),
            browser_key_id: browser_key_id.to_string(),
            local,
            principal: self.scope.principal(deployment_id, browser_key_id),
            elevation,
            trust: super::origins::trust_kind_of(self.ctx.as_ref(), deployment_id),
            new_work_allowed: !self.pauses.is_paused(deployment_id)
                && self
                    .lease_gate
                    .is_active(deployment_id, self.scope.principal(deployment_id, browser_key_id).as_deref()),
            window: self.scope.window(deployment_id, browser_key_id),
            native: super::permissions::NativeAsk::new(Arc::clone(&self.ctx), Arc::clone(&self.elevations)),
        };
        executed(feature.run(Arc::clone(&self.ctx), request).await)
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

    /// Whether `conversation_id` is a conversation of this origin that `browser_key_id` may **not**
    /// see — for the answers given from a command's record rather than through step 9: a resend and
    /// `GET /v1/commands/:id`. Either would otherwise hand one account the recorded outcome of
    /// another's command. The control conversation belongs to no account, and a conversation that
    /// does not exist holds nothing to hide (a refused start's record).
    pub fn hidden_from(&self, deployment_id: &str, conversation_id: &str, browser_key_id: &str) -> bool {
        conversation_id != CONTROL_CONVERSATION_ID
            && self.scope.owns_conversation(deployment_id, conversation_id)
            && !self.scope.visible_to(deployment_id, conversation_id, browser_key_id)
    }

    /// Whether a resend of `command_id` must be answered with the step-9 refusal instead of its
    /// record: judged by the conversation the **recorded** command was sent on
    /// (`Dedupe::stored_conversation`), not by the resend's envelope (security review L1). A resend
    /// that names another conversation than the record's is not the same command — refused, so a
    /// page cannot read the record of a command sent on another account's conversation by naming a
    /// conversation of its own; one that names the record's is refused when that conversation is
    /// hidden from the sender.
    pub fn resend_hidden(&self, deployment_id: &str, command_id: &str, conversation_id: &str, browser_key_id: &str) -> bool {
        match self.dedupe.stored_conversation(deployment_id, command_id) {
            Some(stored) if stored != conversation_id => true,
            _ => self.hidden_from(deployment_id, conversation_id, browser_key_id),
        }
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

    /// A refusal with no row behind it — the store is closed, or the origin has no row.
    pub fn reject_unrecorded(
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

/// A backend's or a feature's answer as the core records it: a value completes the command, an
/// error is `runtime_error` unless it names its own code ([`coded_rejection`]).
fn executed(result: Result<serde_json::Value, String>) -> Executed {
    match result {
        Ok(value) => Executed::Ok(value),
        Err(message) => {
            let (retryable, message) = match message.strip_prefix(RETRYABLE_REJECTION) {
                Some(rest) => (true, rest.to_string()),
                None => (false, message),
            };
            match split_coded(&message) {
                Some((code, text)) => Executed::Rejected {
                    code: code.to_string(),
                    message: text.to_string(),
                    retryable,
                },
                None => Executed::Failed(message),
            }
        }
    }
}

/// The result of running one command.
enum Executed {
    Ok(serde_json::Value),
    Failed(String),
    /// The backend refused and named the `command.rejected.code` itself — see [`coded_rejection`].
    Rejected { code: String, message: String, retryable: bool },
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
/// `mode` when `elevation` covers it, else the default mode (S-01).
fn mode_within(mode: &str, elevation: Elevation) -> String {
    if mode_needs(mode) <= elevation {
        mode.to_string()
    } else {
        String::new()
    }
}

/// The S-01 question. Rows are `label\tvalue` so the confirm window lays them out; the last line is
/// the plain sentence about what a yes means, shown by the window and by the OS fallback alike.
fn elevation_question(
    deployment_id: &str,
    level: Elevation,
    start: &super::conversations::StartMeta,
    account: &str,
    runner: &str,
    folder: &str,
    mode: &str,
    trigger: Option<&(String, String)>,
) -> NativeConfirm {
    let bypass = level >= Elevation::Bypass;
    let title = one_line(start.title.as_deref().unwrap_or(""), 120);
    let runner = one_line(runner, 120);
    // The grant is keyed by origin, account and runner, not by document or conversation: every
    // screen of the origin that acts as this account holds it, for every conversation of this agent
    // in this folder, so the sentence names the origin — and the account, when the origin has
    // accounts of its own — and says so.
    let origin = one_line(deployment_id, 120);
    let account = (account != super::origins::LOCAL_ACCOUNT).then(|| one_line(account, 120));
    let screens = match &account {
        Some(account) => format!("{origin} 에서 계정 {account} 로 연 모든 화면"),
        None => format!("{origin} 의 모든 화면"),
    };
    let (summary, meaning) = if bypass {
        (
            "이 에이전트를 확인 없이 실행하도록 할까요?",
            format!(
                "허용하면 앱을 끝낼 때까지 {screens}이 이 작업 폴더에서 이 에이전트의 대화(새 대화 포함)를 아래에 표시된 모드로 실행하고, 그 대화의 도구 사용(파일 쓰기·명령 실행)도 승인할 수 있습니다."
            ),
        )
    } else {
        (
            "이 에이전트의 도구 승인을 이 출처의 화면에 맡길까요?",
            format!(
                "허용하면 앱을 끝낼 때까지 {screens}이 이 작업 폴더에서 이 에이전트의 대화(새 대화 포함)의 \
                 도구 사용(파일 쓰기·명령 실행)을 승인할 수 있습니다."
            ),
        )
    };
    NativeConfirm {
        kind: NativeConfirmKind::Elevation { bypass },
        deployment_id: deployment_id.to_string(),
        summary: summary.to_string(),
        detail: format!(
            "요청한 곳\t{}\n{}대화\t{}\n에이전트\t{}\n작업 폴더\t{}\n모드\t{}\n{}{meaning}",
            origin,
            account.as_ref().map(|a| format!("계정\t{a}\n")).unwrap_or_default(),
            if title.is_empty() { "(제목 없음)".to_string() } else { title },
            if runner.is_empty() { "(기본)".to_string() } else { runner },
            one_line(folder, 240),
            if mode.is_empty() { "(기본)".to_string() } else { super::confirm_window::visible(mode) },
            match trigger {
                Some((tool, summary)) => format!(
                    "도구\t{}\n요청 내용\t{}\n",
                    one_line(tool, 120),
                    one_line(summary, 120)
                ),
                None => String::new(),
            },
        ),
    }
}

/// `text` on one line for the question: control characters dropped, runs of whitespace made one
/// space (the window splits rows on a tab or two spaces), invisible format characters (bidi
/// controls, zero-width, BOM, tags) removed outright, and at most `max` characters.
pub fn one_line(text: &str, max: usize) -> String {
    let cleaned: String = text
        .chars()
        .filter(|c| !is_format_char(*c))
        .map(|c| if c.is_control() || c.is_whitespace() { ' ' } else { c })
        .collect();
    cleaned
        .split(' ')
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(max)
        .collect()
}

/// Unicode general category Cf (format): characters that change how text around them is shown
/// without being shown themselves — so in a question a person approves, they could make the text
/// read as something it is not (P3 verification F7(b)). The list is the Cf set of Unicode 16.
fn is_format_char(c: char) -> bool {
    matches!(c as u32,
        0x00AD | 0x0600..=0x0605 | 0x061C | 0x06DD | 0x070F | 0x0890..=0x0891 | 0x08E2 | 0x180E
        | 0x200B..=0x200F | 0x202A..=0x202E | 0x2060..=0x2064 | 0x2066..=0x206F | 0xFEFF
        | 0xFFF9..=0xFFFB | 0x110BD | 0x110CD | 0x13430..=0x1343F | 0x1BCA0..=0x1BCA3
        | 0x1D173..=0x1D17A | 0xE0001 | 0xE0020..=0xE007F)
}

pub fn coded_rejection(code: &str, message: impl Into<String>) -> String {
    format!("{CODED_REJECTION}{code}{CODED_REJECTION}{}", message.into())
}

/// Marks a [`coded_rejection`] as one the page may retry (`command.rejected.retryable`). U+0002 for
/// the same reason as [`CODED_REJECTION`].
const RETRYABLE_REJECTION: char = '\u{2}';

/// A [`coded_rejection`] the page may send again once the moment has passed.
pub fn retryable_rejection(code: &str, message: impl Into<String>) -> String {
    format!("{RETRYABLE_REJECTION}{}", coded_rejection(code, message))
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
    )
}

/// How many characters of a question name its conversation.
const QUESTION_TITLE_CHARS: usize = 20;

/// The title a question gives its conversation: its first line that says something, on one line
/// with single spaces, cut to [`QUESTION_TITLE_CHARS`] characters with `…` when there was more.
/// None for a question with nothing printable in it.
fn question_title(text: &str) -> Option<String> {
    let line = text.lines().map(str::trim).find(|l| l.chars().any(|c| !c.is_control() && !c.is_whitespace()))?;
    let words: Vec<&str> = line.split_whitespace().collect();
    let plain: String = words.join(" ").chars().filter(|c| !c.is_control()).collect();
    let mut title: String = plain.chars().take(QUESTION_TITLE_CHARS).collect();
    if plain.chars().count() > QUESTION_TITLE_CHARS {
        title = format!("{}…", title.trim_end());
    }
    Some(title).filter(|t| !t.is_empty())
}

/// Which commands start new work — the ones a pause or an inactive lease refuses. A
/// feature command says so itself (`CommandClass::starts_work`).
fn starts_work(inner: &IncomingCommand) -> bool {
    match inner {
        IncomingCommand::Base(base) => starts_a_turn(base),
        IncomingCommand::Feature(feature) => feature.class.starts_work,
    }
}

fn starts_a_turn(inner: &InnerCommand) -> bool {
    matches!(
        inner,
        InnerCommand::ConversationStart(_)
            | InnerCommand::ConversationPrompt(_)
            | InnerCommand::ConversationResume(_)
    )
}

fn generation_rule(inner: &IncomingCommand, control: bool) -> GenerationRule {
    if control || matches!(inner.base(), Some(InnerCommand::ConversationStart(_))) {
        GenerationRule::Ignore
    } else if matches!(inner.base(), Some(InnerCommand::ConversationResume(_))) {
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
    /// `(deploymentId, conversationId) -> session id`. D8: keyed on the pair.
    session_ids: Mutex<HashMap<(String, String), String>>,
    /// The one-shot coordinator (plan P3 §1.7), attached after construction because it is built
    /// from this backend's session store. `None` in a build that never attached one, and then a
    /// one-shot conversation's prompt is refused rather than silently doing nothing.
    oneshot: Mutex<Option<Arc<super::oneshot::Oneshot>>>,
    /// `runners.ask`'s per-origin spend limit (plan P4 §4.1, owner decision Q6).
    asks: super::runner_ask::AskLimits,
}

/// `workspace.cli-sessions` with no `limit`. The desktop caller's own default.
const DEFAULT_CLI_SESSIONS: u32 = 30;

/// The most `workspace.cli-sessions` will answer with, whatever is asked for.
///
/// A ceiling rather than a preference: every entry costs a file open to read its first user message,
/// and the number is chosen by a remote page.
const MAX_CLI_SESSIONS: usize = 100;

impl RuntimeBackend {
    pub fn new(ctx: super::SharedRuntime) -> RuntimeBackend {
        RuntimeBackend {
            ctx,
            sessions: super::sessions::SessionStore::new(),
            session_ids: Mutex::new(HashMap::new()),
            oneshot: Mutex::new(None),
            asks: super::runner_ask::AskLimits::default(),
        }
    }

    /// Hands the backend the one-shot coordinator. Replaces any previous one.
    pub fn set_oneshot(&self, oneshot: Arc<super::oneshot::Oneshot>) {
        *self.oneshot.lock().expect("oneshot lock") = Some(oneshot);
    }

    /// Whether this conversation runs one model call per prompt.
    ///
    /// Read off the stored run path rather than off the command, because `conversation.start`
    /// fixed it from the runner and the row is what remembers it.
    fn is_oneshot(&self, deployment_id: &str, conversation_id: &str) -> bool {
        turns::read(self.ctx.as_ref(), deployment_id, conversation_id)
            .ok()
            .flatten()
            .is_some_and(|row| row.run_path == super::oneshot::RUN_PATH_ONESHOT)
    }

    /// Whether the conversation was started as one the app's feature runs (`StartMeta::run_by_feature`).
    /// An unreadable start record answers yes — refused rather than run by the base (fail closed).
    fn is_feature_run(&self, deployment_id: &str, conversation_id: &str) -> bool {
        super::conversations::load_start(self.ctx.as_ref(), deployment_id, conversation_id)
            .map_or(true, |start| start.run_by_feature)
    }

    /// Whether `feature` runs this conversation: the kind its start recorded is one the feature
    /// claims. An unreadable start record is not claimed.
    fn claimed_by(&self, feature: &dyn FeatureProtocol, deployment_id: &str, conversation_id: &str) -> bool {
        super::conversations::load_start(self.ctx.as_ref(), deployment_id, conversation_id)
            .ok()
            .and_then(|start| start.context)
            .is_some_and(|context| feature.claims_context_kind(&context.kind))
    }

    /// The coordinator for a one-shot conversation, or `None` when this one holds a session.
    fn oneshot_for(
        &self,
        deployment_id: &str,
        conversation_id: &str,
    ) -> Result<Option<Arc<super::oneshot::Oneshot>>, String> {
        if !self.is_oneshot(deployment_id, conversation_id) {
            return Ok(None);
        }
        self.oneshot
            .lock()
            .expect("oneshot lock")
            .as_ref()
            .map(|o| Some(Arc::clone(o)))
            .ok_or_else(|| "이 빌드에는 단발 대화를 실행할 수단이 없습니다.".to_string())
    }

    pub fn sessions(&self) -> &super::sessions::SessionStore {
        &self.sessions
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
    /// query on the hot path. Public for a feature that opens a session for a conversation of its
    /// own making (work it took from a queue) and binds the two the same way.
    pub fn join(&self, deployment_id: &str, conversation_id: &str, session_id: &str) {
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
        elevation: Elevation,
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
        // The replacement child gets the conversation's instructions as the first one did (§4.4).
        let instructions = super::instructions::parts_of(self.ctx.as_ref(), deployment_id, &start).text();
        // …and runs under the rule its stored context gives (`sessions` reads it).
        let session = super::sessions::start_with(
            &self.ctx,
            &self.sessions,
            super::sessions::StartInput {
                deployment_id: deployment_id.to_string(),
                runner_id: start.runner_id.clone(),
                model: start.model.clone(),
                // The folder is derived again at launch (S-29); a workspace removed or moved since
                // the start refuses the replacement rather than starting it somewhere else.
                workspace_id: start.workspace(),
                resume_session_id: native,
                // S-01: no dialog at prompt time. A stored mode the page no longer holds (after a
                // restart, a stop, 전체 작업 중단) is launched as the default, and the record says so.
                permission_mode: Some(self.clamp_stored_mode(deployment_id, conversation_id, &start.mode, elevation)),
                effort: start.effort.clone(),
                isolated: false,
                connect_mcp: None,
                allow_skip_permissions: elevation >= Elevation::Bypass,
                conversation_id: Some(conversation_id.to_string()),
            },
            instructions,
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
        // The command changing the record starts no turn: see `snapshot_between_turns`.
        match super::conversations::snapshot_between_turns(&self.ctx, deployment_id, conversation_id) {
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

    /// A conversation with no title of its own — none given at the start, none in its `context` —
    /// is named by its first question: the opening of it ([`question_title`]). Written into the
    /// start record, where the list and the snapshot read the title, and told to the page by a
    /// snapshot. A failure leaves the conversation untitled; the question goes on.
    fn title_from_question(&self, deployment_id: &str, conversation_id: &str, text: &str) {
        let Ok(mut start) = super::conversations::load_start(self.ctx.as_ref(), deployment_id, conversation_id) else {
            return;
        };
        if start.runner_id.trim().is_empty() || start.shown_title().is_some() {
            return;
        }
        let Some(title) = question_title(text) else { return };
        start.title = Some(title);
        if let Err(e) = super::conversations::save_start(self.ctx.as_ref(), deployment_id, conversation_id, &start) {
            eprintln!("[relay] conversation title not stored: {e}");
            return;
        }
        // The ordinary snapshot: a turn is on its way, and that is what its state should say.
        if let Ok(Some((event, _))) = super::conversations::snapshot(&self.ctx, deployment_id, conversation_id) {
            if let Err(e) = super::outbox::EventLog::new(self.ctx.clone()).record(deployment_id, conversation_id, event) {
                eprintln!("[relay] conversation snapshot not recorded: {e}");
            }
        }
    }

    /// `mode` when `elevation` covers it, else the default — written into the start record so every
    /// tab shows the mode the conversation really runs in (S-01).
    fn clamp_stored_mode(
        &self,
        deployment_id: &str,
        conversation_id: &str,
        mode: &str,
        elevation: Elevation,
    ) -> String {
        let within = mode_within(mode, elevation);
        if within != mode {
            if let Err(e) =
                self.update_start(deployment_id, conversation_id, |s| s.mode = within.clone())
            {
                eprintln!("[relay] conversation mode not stored: {e}");
            }
        }
        within
    }

    /// `Ok` when `workspace_id` is this origin's and a page acting as `principal` manages it
    /// (`Workspace::managed_by`); another account's workspace is refused exactly like a missing one.
    fn managed_workspace(&self, deployment_id: &str, workspace_id: &str, principal: Option<&str>) -> Result<(), String> {
        let workspace = super::workspaces::resolve(self.ctx.as_ref(), deployment_id, workspace_id).map_err(workspace_rejection)?;
        if workspace.managed_by(principal) {
            Ok(())
        } else {
            Err(workspace_rejection(super::workspaces::WorkspaceError::NotFound))
        }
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

    /// Removes one conversation and what belongs to it — what `conversation.remove` does, and what
    /// [`clear_conversations`](RuntimeBackend::clear_conversations) does for each. `Ok(false)` when the
    /// origin has no such conversation.
    ///
    /// Two halves that have to happen together: the session (its child, its supervision and its
    /// transcript directory) and the conversation record (its row, its events, its open prompts,
    /// its attachments). A conversation with no session is the ordinary case — a one-shot
    /// conversation never had one, and one restored from disk may have lost it — so a missing
    /// session is not an error here.
    pub async fn remove_conversation(&self, deployment_id: &str, conversation_id: &str) -> Result<bool, String> {
        // A one-shot turn in flight ends with its conversation (plan P4 §2.7). Waited for, briefly,
        // so that the turn's last history write is not made after the rows below are gone.
        if let Some(oneshot) = self.oneshot_for(deployment_id, conversation_id)? {
            oneshot.interrupt(deployment_id, conversation_id).await?;
            oneshot.wait_for_idle(deployment_id, conversation_id, std::time::Duration::from_secs(2)).await;
        }
        if let Ok(id) = self.session_id(deployment_id, conversation_id) {
            // Best effort on purpose: the record goes either way, and leaving a row a browser was
            // told is gone is worse than leaving a stopped child.
            let _ = super::sessions::remove(self.ctx.as_ref(), &self.sessions, deployment_id, &id).await;
            self.session_ids
                .lock()
                .expect("session map lock")
                .remove(&(deployment_id.to_string(), conversation_id.to_string()));
        }
        super::conversations::remove(self.ctx.as_ref(), deployment_id, conversation_id).map_err(|e| e.to_string())
    }

    /// The settings window's 대화 기록 지우기 (design §10 Q19): every conversation of one origin goes
    /// the way `conversation.remove` takes one, and nothing else of the origin does — not its row,
    /// its work folders or any table a feature keeps under it. Answers how many were removed.
    pub async fn clear_conversations(&self, deployment_id: &str) -> Result<usize, String> {
        let ids: Vec<String> = super::conversations::list(self.ctx.as_ref(), deployment_id)
            .map_err(|e| e.to_string())?
            .into_iter()
            .map(|c| c.conversation_id)
            .collect();
        let mut removed = 0;
        for id in ids {
            if self.remove_conversation(deployment_id, &id).await? {
                removed += 1;
            }
        }
        Ok(removed)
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
            // The one §3.0 field the prompt arm needs: a prompt's user turn is named by its
            // `commandId`, and the one-shot coordinator records it on the turn's events.
            let command_id = request.command.common().command_id.to_string();
            let elevation = request.elevation;
            let principal = request.principal;
            // A start runs as the account its row was filed under, in the same write that created
            // it (`turns::create_started`) — not as whatever the sending key's approval says now
            // (second security review L5): an approval revoked while the start was on its way
            // would otherwise record no account, and the conversation would be the app's own. A
            // different account now is a failed start.
            let principal = match &request.command {
                InnerCommand::ConversationStart(_) => {
                    let filed = super::conversations::load_start(self.ctx.as_ref(), &deployment, &conversation)
                        .map_err(|e| e.to_string())?
                        .principal;
                    if super::permissions::account_of(filed.as_deref())
                        != super::permissions::account_of(principal.as_deref())
                    {
                        return Err(coded_rejection(
                            reject::RUNTIME,
                            "대화를 시작하는 사이에 이 화면의 계정 승인이 바뀌었습니다. 다시 시작하세요.",
                        ));
                    }
                    filed
                }
                _ => principal,
            };
            // Uploads sent on the control conversation are kept per account (security review M1).
            let bucket = super::attachments::bucket_of(&conversation, principal.as_deref());
            let feature = request.feature;
            option_values_ok(&request.command)?;
            // A conversation the app's feature runs itself: none of its commands reaches a runner
            // here. `conversation.start` decides it from its own `context`, every later command
            // from the mark the start recorded (`StartMeta::run_by_feature`) and its context.
            let claimed = match &request.command {
                InnerCommand::ConversationStart(start) => {
                    feature.filter(|f| start.context.as_ref().is_some_and(|c| f.claims_context_kind(&c.kind)))
                }
                InnerCommand::ConversationPrompt(_)
                | InnerCommand::ConversationInterrupt(_)
                | InnerCommand::ConversationStop(_)
                | InnerCommand::ConversationResume(_)
                    if self.is_feature_run(&deployment, &conversation) =>
                {
                    // Filed as the feature's, so never the base's to run: a build whose feature no
                    // longer claims it refuses rather than launch a runner nobody asked for.
                    Some(feature.filter(|f| self.claimed_by(*f, &deployment, &conversation)).ok_or_else(|| {
                        coded_rejection(reject::RUNTIME, "이 대화는 이 앱의 기능이 실행하는 대화인데 그 기능이 없습니다.")
                    })?)
                }
                _ => None,
            };
            let claimed_call = |call: super::feature_protocol::ConversationCall,
                                attachments: Option<super::attachments::TurnCopies>| {
                super::feature_protocol::FeatureConversationRequest {
                    deployment_id: deployment.clone(),
                    conversation_id: conversation.clone(),
                    command_id: command_id.clone(),
                    call,
                    principal: principal.clone(),
                    elevation,
                    attachments: attachments.map(Arc::new),
                }
            };

            match request.command {
                InnerCommand::ConversationStart(start) if claimed.is_some() => {
                    // What `conversation.start` records for any conversation — the start record with
                    // its account, the context — and no launch.
                    let mut recorded = super::conversations::StartMeta::of(&start);
                    recorded.principal = principal.clone();
                    recorded.run_by_feature = true;
                    recorded.model = super::sessions::initial_model(self.ctx.as_ref(), &start.runner_id, &start.model).await;
                    let project_effort = super::workspaces::resolve(self.ctx.as_ref(), &deployment, &recorded.workspace_id)
                        .ok()
                        .and_then(|w| w.default_effort);
                    let effort =
                        super::sessions::initial_effort(self.ctx.as_ref(), &start.runner_id, project_effort.as_deref()).await;
                    let mode = mode_within(
                        &super::sessions::initial_mode(self.ctx.as_ref(), &start.runner_id, &start.mode).await,
                        elevation,
                    );
                    super::conversations::save_start(
                        self.ctx.as_ref(),
                        &deployment,
                        &conversation,
                        &super::conversations::StartMeta { mode, effort, ..recorded.clone() },
                    )
                    .map_err(|e| e.to_string())?;
                    super::conversations::save_context(self.ctx.as_ref(), &deployment, &conversation, &recorded)
                        .map_err(|e| e.to_string())?;
                    claimed
                        .expect("claimed")
                        .run_conversation(Arc::clone(&self.ctx), claimed_call(super::feature_protocol::ConversationCall::Start, None))
                        .await
                }
                InnerCommand::ConversationInterrupt(_) | InnerCommand::ConversationStop(_) | InnerCommand::ConversationResume(_)
                    if claimed.is_some() =>
                {
                    let call = match request.command {
                        InnerCommand::ConversationInterrupt(_) => super::feature_protocol::ConversationCall::Interrupt,
                        InnerCommand::ConversationStop(_) => super::feature_protocol::ConversationCall::Stop,
                        _ => super::feature_protocol::ConversationCall::Resume,
                    };
                    claimed.expect("claimed").run_conversation(Arc::clone(&self.ctx), claimed_call(call, None)).await
                }
                InnerCommand::ConversationStart(start) => {
                    // Plan P3 §1.7. A one-shot conversation starts no child here: each prompt is one
                    // model call, made by the coordinator when the prompt arrives. A conversation on
                    // an HTTP runner has no session at all, and spawning one for it at `start`
                    // would fail the whole command for a process it never needed.
                    let stored_oneshot = self.is_oneshot(&deployment, &conversation);
                    let mut recorded = super::conversations::StartMeta::of(&start);
                    recorded.principal = principal.clone();
                    recorded.model = super::sessions::initial_model(self.ctx.as_ref(), &start.runner_id, &start.model).await;
                    // S-29 / plan §3.4: an unknown, foreign or rootless `workspaceId` — or no
                    // workspace for an origin the default folder is not for — is refused here with
                    // its own code, instead of starting quietly in the default folder. The folder is
                    // derived again at every spawn; this is the answer the page gets.
                    super::sandbox::cwd_for(self.ctx.as_ref(), &deployment, recorded.workspace().as_deref())
                        .await
                        .map_err(workspace_rejection)?;
                    // IST-111 — the project's default effort, else the runner's.
                    let project_effort = super::workspaces::resolve(
                        self.ctx.as_ref(),
                        &deployment,
                        &recorded.workspace_id,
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
                    // S-01: the core has asked for what this mode needs; a mode the page still does
                    // not hold (the runner's default changed in between) is launched as the default.
                    let mode = mode_within(
                        &super::sessions::initial_mode(self.ctx.as_ref(), &start.runner_id, &start.mode)
                            .await,
                        elevation,
                    );
                    // Plan P4 §3.1: `sessions` chooses the path — a resident session is launched,
                    // a one-shot conversation launches nothing.
                    // Plan §4.4: the workspace's `extraPrompt` and the page's `instructions`, applied
                    // by the path itself; refused where the only way in is an argument.
                    let instructions = super::instructions::parts_of(self.ctx.as_ref(), &deployment, &recorded).text();
                    // The page's `context` and `instructions`, sealed in a column of their own and
                    // written once (plan P3 §2.2) — before the launch, which asks the app's rule
                    // about the stored context. A context that is not stored starts nothing.
                    super::conversations::save_context(self.ctx.as_ref(), &deployment, &conversation, &recorded)
                        .map_err(|e| format!("대화의 맥락을 저장하지 못했습니다: {e}"))?;
                    let started = super::sessions::start_conversation(
                            &self.ctx,
                            &self.sessions,
                            super::sessions::StartInput {
                                deployment_id: deployment.clone(),
                                runner_id: start.runner_id.to_string(),
                                model: recorded.model.clone(),
                                // No absolute path crosses the protocol (design §5): the page names
                                // a `workspaceId` and `launch` turns it into a directory, at this
                                // spawn and every later one (S-29).
                                workspace_id: recorded.workspace(),
                                resume_session_id: None,
                                permission_mode: Some(mode.clone()),
                                effort: effort.clone(),
                                isolated: false,
                                connect_mcp: None,
                                allow_skip_permissions: elevation >= Elevation::Bypass,
                                // Its stored context is what the app's rule is asked about.
                                conversation_id: Some(conversation.clone()),
                            },
                            instructions,
                        )
                        .await?;
                    let oneshot = match started {
                        super::sessions::Started::Resident(session) => {
                            self.join(&deployment, &conversation, &session.id);
                            false
                        }
                        super::sessions::Started::OneShot(_) => true,
                    };
                    // The row's path was read from the runner a moment ago; a runner edited in
                    // between is not switched silently (plan §3.1).
                    if oneshot != stored_oneshot {
                        return Err(coded_rejection(
                            reject::RUNNER_CHANGED,
                            "대화를 시작하는 사이에 에이전트가 바뀌었습니다. 다시 시작하세요.",
                        ));
                    }
                    // §4.2 makes these required fields of `conversation.snapshot` and no recorded
                    // event carries them, so the start is the one moment they can be written down.
                    if let Err(e) = super::conversations::save_start(
                        self.ctx.as_ref(),
                        &deployment,
                        &conversation,
                        &super::conversations::StartMeta {
                            mode: mode.clone(),
                            effort: effort.clone(),
                            ..recorded.clone()
                        },
                    ) {
                        eprintln!("[relay] conversation start arguments not stored: {e}");
                    }
                    Ok(serde_json::json!({ "state": if oneshot { "idle" } else { "running" } }))
                }
                InnerCommand::ConversationPrompt(prompt) => {
                    // RLY-3-5. The browser names attachment **ids**; the runner opens **paths**.
                    // This is the one place the two meet, and it is the same shape the desktop app
                    // sent: the staged files are listed above the question so the CLI reads them
                    // itself (`agentAskStore`'s "[첨부 파일 …]" block). No new `sessions` entry
                    // point — `send_prompt` is the path a prompt takes, attachments or not.
                    // Resolved before the one-shot branch so a one-shot conversation gets them too,
                    // and before the question is written down, so a refused attachment leaves none.
                    //
                    // S-18: the stored files are sealed, so the paths are of plaintext copies made
                    // for this turn alone (`attachments::materialize`), which go when it ends.
                    let mut copies = None;
                    // The attached pictures of a conversation that gets its attachments in the
                    // message — image input, never a path (`runtime::pictures`).
                    let mut pictures = Vec::new();
                    let text = match prompt.attachment_ids.as_deref() {
                        None | Some([]) => prompt.text.clone(),
                        // Plan §3.2: an HTTP model cannot open a path — text goes into the message.
                        // Nor can a conversation held to the app's tools: it has no file tool, and
                        // is never told a path of this disk. A rule that cannot be read counts as
                        // held. Read in memory either way (S-18).
                        Some(ids) => {
                            let http = http_oneshot(self.ctx.as_ref(), &deployment, &conversation).await;
                            let held = !http
                                && super::sessions::stored_rule(self.ctx.as_ref(), &deployment, &conversation)
                                    .map_or(true, |rule| rule.app_tools_only);
                            if http || held {
                                let rows = super::attachments::rows_for(self.ctx.as_ref(), &deployment, &conversation, ids)
                                    .map_err(attachment_rejection)?;
                                let limit = if http { HTTP_ATTACHMENT_BYTES } else { HELD_ATTACHMENT_BYTES };
                                // A held conversation is Claude Code over stream-json
                                // (`sessions::confinable`), which takes image blocks; an HTTP model
                                // only when its runner says it sees them — asked only once a
                                // picture, or a refusal's sentence, needs the answer.
                                let ctx = self.ctx.as_ref();
                                let takes_pictures = async { !http || http_takes_pictures(ctx, &deployment, &conversation).await };
                                let inlined = inline_attachments(ctx, &deployment, &prompt.text, &rows, limit, takes_pictures).await?;
                                pictures = inlined.pictures;
                                inlined.text
                            } else {
                                let made = super::attachments::materialize(
                                    self.ctx.as_ref(),
                                    &deployment,
                                    &conversation,
                                    ids,
                                )
                                .map_err(attachment_rejection)?;
                                let text = with_attachments(&prompt.text, made.paths());
                                copies = Some(made);
                                text
                            }
                        }
                    };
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
                                // The app's own turn shows its plain line (`app_prompt_shown`), marked
                                // as the app's; the runner gets `text` below all the same.
                                text_delta: prompt.shown.clone().unwrap_or_else(|| prompt.text.clone()),
                                from_app: prompt.shown.is_some(),
                                parent_tool_use_id: None,
                            }),
                        )
                        .map_err(|e| e.to_string())?;
                    self.title_from_question(&deployment, &conversation, prompt.shown.as_deref().unwrap_or(&prompt.text));

                    // The feature's own turn, with the question as a runner should read it.
                    if let Some(feature) = claimed {
                        return feature
                            .run_conversation(
                                Arc::clone(&self.ctx),
                                claimed_call(super::feature_protocol::ConversationCall::Prompt { text }, copies),
                            )
                            .await;
                    }
                    // A one-shot conversation's turn is one model call, not a prompt handed to a
                    // resident CLI — so it is routed before the session lookup, which a one-shot
                    // conversation does not have an answer for.
                    if let Some(oneshot) = self.oneshot_for(&deployment, &conversation)? {
                        // S-01: a runner the coordinator launches reads the start record's mode.
                        let start = super::conversations::load_start(self.ctx.as_ref(), &deployment, &conversation)
                            .unwrap_or_default();
                        if !start.runner_id.is_empty() {
                            self.clamp_stored_mode(&deployment, &conversation, &start.mode, elevation);
                        }
                        // Plan §3.3: the core asked this computer before this arm ran; what the page
                        // holds now is what the turn may spawn with, and the runner checks it again
                        // at the spawn.
                        let unrestricted_allowed = elevation >= Elevation::Bypass;
                        // The copies live as long as the turn's task.
                        return oneshot.prompt_keeping(
                            &deployment,
                            &conversation,
                            super::oneshot::PromptInput {
                                command_id: command_id.clone(),
                                text,
                                unrestricted_allowed,
                                stop_epoch: self.sessions.stop_epoch(&deployment),
                                pictures,
                            },
                            copies,
                        );
                    }
                    // Held until the prompt is in, so the trigger worker cannot swap the child
                    // in between (IST-48).
                    let _held = self.sessions.lock_conversation(&deployment, &conversation).await;
                    let id = self.session_for_prompt(&deployment, &conversation, elevation).await?;
                    // A resident session's copies are kept until its turn ends (or the session
                    // does) — `attachments::session_turn`, from the session's status.
                    let token = copies.map(|copies| {
                        super::attachments::hold(self.ctx.as_ref(), &deployment, &conversation, &id, copies)
                    });
                    let sent = super::sessions::send_prompt_with(
                        self.ctx.as_ref(),
                        &self.sessions,
                        &deployment,
                        &id,
                        &text,
                        &pictures,
                    )
                    .await;
                    if let (Err(_), Some(token)) = (&sent, token) {
                        super::attachments::unhold(self.ctx.as_ref(), &deployment, token);
                    }
                    sent?;
                    Ok(serde_json::json!({ "delivered": true }))
                }
                InnerCommand::ConversationInterrupt(_) => {
                    // Interrupting a one-shot conversation is stopping its turn: the lane pre-emption
                    // ahead of this arm cancels what is queued, and the coordinator's flag is what
                    // ends the turn already running.
                    if let Some(oneshot) = self.oneshot_for(&deployment, &conversation)? {
                        return oneshot.interrupt(&deployment, &conversation).await;
                    }
                    let id = self.session_id(&deployment, &conversation)?;
                    super::sessions::interrupt(&self.sessions, &deployment, &id).await?;
                    Ok(serde_json::json!({ "interrupted": true }))
                }
                InnerCommand::ConversationStop(_) => {
                    // A one-shot conversation usually has no child to stop. Ending it is ending its
                    // turn — the alternative here is a session lookup that answers "이 대화의 실행
                    // 세션을 찾을 수 없습니다" for a conversation that is working.
                    // A one-shot conversation holds no child between turns (plan P4 §3.1, P2
                    // verify P-3): stopping it is cancelling the turn in flight.
                    if let Some(oneshot) = self.oneshot_for(&deployment, &conversation)? {
                        oneshot.interrupt(&deployment, &conversation).await?;
                        return Ok(serde_json::json!({ "stopped": true }));
                    }
                    let id = self.session_id(&deployment, &conversation)?;
                    super::sessions::stop(&self.sessions, &deployment, &id).await?;
                    Ok(serde_json::json!({ "stopped": true }))
                }
                InnerCommand::ConversationResume(resume) => {
                    let id = self.session_id(&deployment, &conversation)?;
                    // S-01: the session relaunches in the mode it ran in, unless the page no longer
                    // holds it — then in the default, and the start record follows.
                    let ran_in = self
                        .sessions
                        .get(&deployment, &id)
                        .await
                        .and_then(|session| session.permission_mode)
                        .unwrap_or_default();
                    let mode = mode_within(&ran_in, elevation);
                    if mode != ran_in {
                        if let Ok(start) =
                            super::conversations::load_start(self.ctx.as_ref(), &deployment, &conversation)
                        {
                            self.clamp_stored_mode(&deployment, &conversation, &start.mode, elevation);
                        }
                    }
                    let session = super::sessions::resume(
                        &self.ctx,
                        &self.sessions,
                        &deployment,
                        &id,
                        (mode != ran_in).then_some(mode),
                        elevation >= Elevation::Bypass,
                    )
                    .await?;
                    let _ = resume;
                    // The word `conversation_state` gives the list for a live session:
                    // `SessionStatus` serialises lowercase.
                    Ok(serde_json::json!({ "state": session.status }))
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
                            let session = self.sessions.get(&deployment, &id).await;
                            match session {
                                // S-01, owner decision Q3: a child launched without the skip flag
                                // cannot take a bypass-type mode in place. Idle, it is stopped and
                                // the start record names the mode, so the next prompt relaunches
                                // it (with `--resume`) under that mode and the flag; while a turn
                                // runs the change is refused and the page retries.
                                Some(session)
                                    if super::sessions::needs_relaunch_for_mode(&session, &set.mode) =>
                                {
                                    if session.status != super::sessions::SessionStatus::Idle {
                                        return Err(retryable_rejection(
                                            reject::RUNTIME,
                                            "작업이 진행 중이라 지금은 이 모드로 바꿀 수 없습니다. 작업이 끝난 뒤 다시 시도해 주세요.",
                                        ));
                                    }
                                    let mode = set.mode.clone();
                                    if !self.update_start(&deployment, &conversation, |s| s.mode = mode)? {
                                        return Err("이 대화는 다시 시작할 수 없어 이 모드로 바꿀 수 없습니다".to_string());
                                    }
                                    super::sessions::stop(&self.sessions, &deployment, &id).await?;
                                }
                                _ => {
                                    super::sessions::set_mode(
                                        self.ctx.as_ref(),
                                        &self.sessions,
                                        &deployment,
                                        &id,
                                        &set.mode,
                                    )
                                    .await?;
                                }
                            }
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
                // RLY-3-11 — the delete the 에이전트 관리 screen had greyed out. What would be an
                // error is the row surviving, and `remove_conversation` reports whether it was there.
                InnerCommand::ConversationRemove(_) => {
                    // A conversation the app's feature runs is stopped by the feature first (second
                    // security review L4): the base launched nothing for it, so ending its sessions
                    // below would leave whatever the feature launched running until stop-all-work.
                    if self.is_feature_run(&deployment, &conversation) {
                        if let Some(feature) = feature.filter(|f| self.claimed_by(*f, &deployment, &conversation)) {
                            if let Err(e) = feature
                                .run_conversation(
                                    Arc::clone(&self.ctx),
                                    claimed_call(super::feature_protocol::ConversationCall::Stop, None),
                                )
                                .await
                            {
                                eprintln!("[relay] the feature did not stop the conversation it runs before removal: {e}");
                            }
                        }
                    }
                    let removed = self.remove_conversation(&deployment, &conversation).await?;
                    if !removed {
                        return Err(coded_rejection(
                            reject::NO_CONVERSATION,
                            "이 대화가 없습니다.",
                        ));
                    }
                    Ok(serde_json::json!({ "removed": true }))
                }
                InnerCommand::PermissionRespond(respond) => {
                    // The opaque `permissionId` is what the browser holds; the CLI's own request
                    // id stays inside the runtime (§4.2). This is the one place the table maps the
                    // two, and it is reached only after `CommandCore` has verified the prompt and
                    // claimed it — so an answer that gets here is the first one and is known to
                    // match the question that was asked.
                    let internal_ref = super::permissions::PermissionTable::new(self.ctx.clone())
                        .internal_ref(&deployment, &conversation, &respond.permission_id)
                        .map_err(|e| e.to_string())?
                        .ok_or_else(|| "이 권한 요청의 원본을 찾을 수 없습니다".to_string())?;
                    // A prompt of the tool gate (plan P4 §1.5) wakes the call waiting on it —
                    // before any session is looked for: a one-shot conversation has none.
                    if super::toolhost::gate::ToolGate::owns(&internal_ref) {
                        let woke = self
                            .sessions
                            .tool_gate()
                            .is_some_and(|gate| gate.answered(&deployment, &conversation, &internal_ref, respond.decision));
                        if !woke {
                            return Err(coded_rejection(
                                reject::PERMISSION_NOT_FOUND,
                                "이 요청을 기다리던 도구 호출이 이미 끝나 아무것도 실행하지 않았습니다.",
                            ));
                        }
                        return Ok(serde_json::json!({ "decision": respond.decision }));
                    }
                    let id = self.session_id(&deployment, &conversation)?;
                    super::sessions::respond_permission(
                        self.ctx.as_ref(),
                        &self.sessions,
                        &deployment,
                        &id,
                        internal_ref,
                        &respond.option_id,
                        // The claimed decision, so a refusal reaches the agent as one (S-01).
                        respond.decision,
                        respond.answers.clone(),
                    )
                    .await?;
                    Ok(serde_json::json!({ "decision": respond.decision }))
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
                        update.runner_id.to_string(),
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
                    // Plan §4.1, review §4.4 rule 6 — every limit before anything is read or
                    // spawned: size, the app's choice of runner, eligibility, the model, the
                    // attachments, then the per-origin rate (a refused ask is not counted).
                    use super::runner_ask;
                    runner_ask::prompt_fits(&ask.prompt)?;
                    let (runner_id, role_model) =
                        runner_ask::runner_for(self.ctx.as_ref(), ask.runner_id.as_ref()).await?;
                    let runner = super::runners::find(self.ctx.as_ref(), &runner_id)
                        .await
                        .map_err(runner_rejection)?;
                    let target = runner_ask::eligible(&runner).ok_or_else(|| {
                        coded_rejection(
                            reject::ASK_RUNNER_UNSUPPORTED,
                            "이 에이전트는 도구 없이 실행할 수 없어 질문에 쓸 수 없습니다.",
                        )
                    })?;
                    let model = runner_ask::model_for(target, ask.model.as_deref().or(role_model.as_deref()))?;
                    runner_ask::attachments_fit(target, ask.attachment_ids.as_ref().map_or(0, Vec::len))?;
                    // S-18: plaintext copies for this ask alone, gone when it is answered.
                    let copies = match ask.attachment_ids.as_deref() {
                        None | Some([]) => None,
                        Some(ids) => Some(
                            super::attachments::materialize(self.ctx.as_ref(), &deployment, &bucket, ids)
                                .map_err(attachment_rejection)?,
                        ),
                    };
                    let _permit = self.asks.admit(&deployment)?;
                    let answer = runner_ask::ask(
                        self.ctx.as_ref(),
                        &deployment,
                        target,
                        &model,
                        ask.effort.as_deref(),
                        &ask.prompt,
                        copies.as_ref().map_or(&[][..], |c| c.paths()),
                    )
                    .await;
                    drop(copies);
                    let answer = answer?;
                    Ok(serde_json::to_value(answer).expect("an answer serialises"))
                }
                // Direct, with no dialog: the desktop original has none either, and a delete
                // cannot turn into "run this program". The secrets go with the record.
                InnerCommand::RunnersRemove(remove) => {
                    super::runners::remove_runner(self.ctx.as_ref(), remove.runner_id.to_string())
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
                            "에이전트가 응답했습니다."
                        } else {
                            "에이전트가 응답하지 않았습니다. 대상 컴퓨터의 앱에서 자세한 내용을 확인하세요."
                        },
                    }))
                }
                // App-wide, not per server (D8): these are preferences about this machine's
                // agents, and every server's page reads and writes the same file.
                InnerCommand::SettingsGet(_) => {
                    let settings = super::sessions::get_session_settings(self.ctx.as_ref()).await?;
                    // RLY-3-8: `connectMcp` is what the user asked for; this is whether the target
                    // computer can actually deliver it — a tool host for this origin right now
                    // (plan P4 §1.6). A page cannot change it.
                    Ok(session_settings_json(
                        &settings,
                        super::toolhost::resolve(self.ctx.as_ref(), &deployment).is_some(),
                        request.local,
                    ))
                }
                // Read-modify-write, so that the one field the protocol does not carry —
                // `defaultCwd`, an absolute path (design §5) — survives a browser saving the two
                // it does. `sessions::save_settings` does the same for the keys other modules own
                // in that file, `device.name` among them.
                InnerCommand::SettingsPut(put) => {
                    // The roles name runners: checked and saved while no runner can be removed
                    // (which rewrites this file too).
                    let _runners = super::runners::write_lock().await;
                    let mut settings =
                        super::sessions::get_session_settings(self.ctx.as_ref()).await?;
                    settings.idle_timeout_min = put.session.idle_timeout_min;
                    settings.connect_mcp = put.session.connect_mcp;
                    settings.default_runner_id = put.session.default_runner_id.clone();
                    // Plan P4 §5.1: absent keeps what is stored; each role names a runner that
                    // exists and, if any, a model that could be an argument.
                    if let Some(roles) = &put.session.roles {
                        check_roles(self.ctx.as_ref(), roles).await?;
                        settings.roles = Some(roles.clone()).filter(|r| *r != Default::default());
                    }
                    super::sessions::set_session_settings(self.ctx.as_ref(), settings.clone())
                        .await?;
                    Ok(session_settings_json(
                        &settings,
                        super::toolhost::resolve(self.ctx.as_ref(), &deployment).is_some(),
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
                        let busy = || {
                            workspace_rejection(super::workspaces::WorkspaceError::NeedsTargetComputer)
                        };
                        let chosen = {
                            // One dialog at a time (S-14).
                            let _slot = super::picked::open_dialog(self.ctx.as_ref()).ok_or_else(busy)?;
                            self.ctx.ui().pick_folder("기본 작업 폴더 선택").ok_or_else(busy)?
                        };
                        let chosen = chosen.to_string_lossy().into_owned();
                        super::picked::remember(&deployment, &chosen);
                        let root = super::picked::accept_root(
                            &deployment,
                            &chosen,
                            None,
                            super::picked::app_data_dir(self.ctx.as_ref()).as_deref(),
                        )
                        .map_err(|e| workspace_rejection(super::workspaces::WorkspaceError::Rejected(e)))?;
                        Some(root.display().to_string())
                    };
                    super::sessions::set_session_settings(self.ctx.as_ref(), settings.clone())
                        .await?;
                    Ok(session_settings_json(
                        &settings,
                        super::toolhost::resolve(self.ctx.as_ref(), &deployment).is_some(),
                        request.local,
                    ))
                }
                // RLY-1-6's answer, which is `capabilities::capabilities()` — the feature table the
                // browser gates its UI on, plus the protocol versions §7 has both sides advertise.
                // The same body `GET /v1/capabilities` seals, minus the two fields only a session
                // knows (`deploymentId`, `deviceId`).
                // `commands` and the feature's rows come from `capabilities::answer`, which the
                // route reads too, over the core's own feature protocol.
                InnerCommand::CapabilitiesGet(_) => Ok(crate::capabilities::answer(request.feature)),
                // RLY-5-6. The numbers for **this** server only. `deployment` is the id the frame
                // was opened under, not a claim from the payload — the command has no arguments
                // precisely so there is nothing to claim — so one browser cannot read another
                // deployment's diagnostics through a command it is allowed to send.
                InnerCommand::MetricsGet(_) => {
                    serde_json::to_value(crate::metrics::of(&deployment).snapshot())
                        .map_err(|e| e.to_string())
                }
                // RLY-3-2 — the registry. `workspace.list` carries no path (design §5): the
                // browser is told `hasRoot`, and the directory stays here.
                InnerCommand::WorkspaceList(_) => {
                    let list = super::workspaces::load_all(self.ctx.as_ref(), &deployment)
                        .map_err(workspace_rejection)?;
                    Ok(serde_json::json!({
                        "workspaces": list
                            .iter()
                            .map(|w| w.to_json_for(request.local))
                            .collect::<Vec<_>>(),
                    }))
                }
                InnerCommand::WorkspaceSetDefaults(set) => {
                    self.managed_workspace(&deployment, &set.workspace_id, principal.as_deref())?;
                    let updated = super::workspaces::set_defaults(
                        self.ctx.as_ref(),
                        &deployment,
                        &set.workspace_id,
                        &super::workspaces::Defaults {
                            default_runner_id: set.default_runner_id.clone(),
                            default_model: set.default_model.clone(),
                            extra_prompt: set.extra_prompt.clone(),
                            default_effort: set.default_effort.clone(),
                            owner: None,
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
                    // v2: by the page's own key (README §3.2). `ensure` only creates the registry
                    // row; the folder still comes from the dialog below, so nothing here grants a
                    // path. (The key rides in the old `project_prefix` column until the schema
                    // restart.)
                    let workspace = super::workspaces::ensure_as(
                        self.ctx.as_ref(),
                        &deployment,
                        register.key.as_str(),
                        principal.as_deref(),
                    )
                    .await
                    .map_err(workspace_rejection)?;
                    // Another account's key answers like a missing one (security review M1).
                    if !workspace.managed_by(principal.as_deref()) {
                        return Err(workspace_rejection(super::workspaces::WorkspaceError::NotFound));
                    }
                    let workspace_id = workspace.workspace_id;
                    let updated = super::workspaces::register_root(
                        self.ctx.as_ref(),
                        &deployment,
                        &workspace_id,
                    )
                    .await
                    .map_err(workspace_rejection)?;
                    // The same road rule as `workspace.list`: this computer's own page is told
                    // where the folder is, so the screen can show what was just chosen without a
                    // second round trip (RLY-5-55).
                    Ok(updated.to_json_for(request.local))
                }
                InnerCommand::WorkspaceRemove(remove) => {
                    self.managed_workspace(&deployment, &remove.workspace_id, principal.as_deref())?;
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
                    // The folder's CLI history holds what every conversation run there said: only
                    // the account that manages the folder reads it (security review M1).
                    self.managed_workspace(&deployment, &list.workspace_id, principal.as_deref())?;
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
                // RLY-3-5. The five attachment commands. Every one of them is keyed by the
                // envelope's conversation and by this deployment (D8), and not one of them carries
                // a path in either direction — design §5.
                InnerCommand::AttachmentPut(put) => {
                    let outcome = super::attachments::put(
                        self.ctx.as_ref(),
                        &deployment,
                        &bucket,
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
                InnerCommand::AttachmentList(_) => {
                    let list =
                        super::attachments::list(self.ctx.as_ref(), &deployment, &bucket)
                            .map_err(attachment_rejection)?;
                    Ok(serde_json::json!({
                        "attachments": list.iter().map(|a| a.to_json()).collect::<Vec<_>>(),
                    }))
                }
                InnerCommand::AttachmentPreview(get) => {
                    super::attachments::reachable_by(self.ctx.as_ref(), &deployment, &get.attachment_id, principal.as_deref())
                        .map_err(attachment_rejection)?;
                    super::attachments::preview(self.ctx.as_ref(), &deployment, &get.attachment_id, get.max_bytes)
                        .await
                        .map_err(attachment_rejection)
                }
                InnerCommand::AttachmentRemove(remove) => {
                    super::attachments::reachable_by(self.ctx.as_ref(), &deployment, &remove.attachment_id, principal.as_deref())
                        .map_err(attachment_rejection)?;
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
                        super::attachments::pick(self.ctx.as_ref(), &deployment, &bucket)
                            .await
                            .map_err(attachment_rejection)?;
                    Ok(serde_json::json!({
                        "attachments": picked.iter().map(|a| a.to_json()).collect::<Vec<_>>(),
                    }))
                }
            }
        })
    }

    /// A one-shot conversation's slot in its coordinator (what refuses a second prompt), else its
    /// live session's status.
    fn turn_running<'a>(&'a self, deployment_id: &'a str, conversation_id: &'a str) -> BackendFuture<'a, Option<bool>> {
        Box::pin(async move {
            if let Ok(Some(oneshot)) = self.oneshot_for(deployment_id, conversation_id) {
                return Some(oneshot.is_running(deployment_id, conversation_id));
            }
            let session_id = self.session_id(deployment_id, conversation_id).ok()?;
            let session = self.sessions.get(deployment_id, &session_id).await?;
            Some(matches!(session.status, super::sessions::SessionStatus::Running | super::sessions::SessionStatus::Starting))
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

/// Whether the conversation is one-shot on an HTTP runner (its turns are the tool loop).
async fn http_oneshot(ctx: &dyn RuntimeContext, deployment_id: &str, conversation_id: &str) -> bool {
    let oneshot = turns::read(ctx, deployment_id, conversation_id)
        .ok()
        .flatten()
        .is_some_and(|r| r.run_path == super::oneshot::RUN_PATH_ONESHOT);
    if !oneshot {
        return false;
    }
    let start = super::conversations::load_start(ctx, deployment_id, conversation_id).unwrap_or_default();
    matches!(super::runners::find(ctx, &start.runner_id).await, Ok(super::runners::Runner::Http(_)))
}

/// Whether the model of this HTTP conversation takes pictures (`capability::model_takes_pictures`):
/// its start's model, or the runner's first as the turn would pick.
async fn http_takes_pictures(ctx: &dyn RuntimeContext, deployment_id: &str, conversation_id: &str) -> bool {
    let start = super::conversations::load_start(ctx, deployment_id, conversation_id).unwrap_or_default();
    let Ok(super::runners::Runner::Http(runner)) = super::runners::find(ctx, &start.runner_id).await else {
        return false;
    };
    let model = match start.model.as_str() {
        "" => runner.models.first().cloned().unwrap_or_default(),
        named => named.to_string(),
    };
    super::providers::capability::model_takes_pictures(&runner, &model).await
}

/// What an HTTP conversation's attachments may add to one message, in all (plan P4 §3.2).
pub const HTTP_ATTACHMENT_BYTES: u64 = 256 * 1024;

/// What a conversation held to the app's tools (`SessionRule::app_tools_only`) may get written into
/// one message from its attachments, in all: it has no file tool, so the text is all it gets. More
/// than an HTTP model's, whose window is usually smaller.
pub const HELD_ATTACHMENT_BYTES: u64 = 512 * 1024;

/// The types taken as text. The bytes must also be UTF-8 without a NUL — the type is the page's
/// word, the content is checked.
const TEXT_TYPES: &[&str] = &[
    "application/json",
    "application/xml",
    "application/yaml",
    "application/x-yaml",
    "application/toml",
    "application/javascript",
    "application/x-sh",
];

/// What a conversation that cannot open a path gets of its attachments: the text of the message
/// and the pictures that go with it.
#[derive(Debug)]
pub(crate) struct Inlined {
    pub text: String,
    pub pictures: Vec<super::pictures::Picture>,
}

/// The prompt a conversation that cannot open a path receives with attachments — an HTTP model's
/// (plan P4 §3.2) and one held to the app's tools: each file's text written into the user message
/// under its name, `limit` bytes of text in all; a picture (PNG, JPEG, GIF, WebP — known by its
/// bytes) as image input when `takes_pictures`, with a line naming it above the question; anything
/// else that is neither text nor a document the feature reads (`feature::AttachmentText`) is
/// `attachment_unsupported`, and nothing of where a file lies on this disk is sent. Every file is
/// opened in memory (S-18).
///
/// `takes_pictures` is awaited only when a picture or a refusal's sentence needs the answer — for an
/// HTTP model it asks the server (`capability::model_takes_pictures`).
async fn inline_attachments(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    text: &str,
    rows: &[super::attachments::Attachment],
    limit: u64,
    takes_pictures: impl std::future::Future<Output = bool>,
) -> Result<Inlined, String> {
    use super::pictures;
    let unsupported = |why: String| coded_rejection(reject::ATTACHMENT_UNSUPPORTED, &why);
    let too_much = || {
        unsupported(format!(
            "첨부 파일의 글은 한 번에 모두 합쳐 {} KiB 까지 넣을 수 있습니다. 파일을 줄이거나 나눠서 보내세요.",
            limit / 1024
        ))
    };
    let reader = ctx.attachment_text(deployment_id);
    // Plain text goes in as it is, so files larger than all that fits are refused before any is
    // opened. A document's text can be far smaller than its file: it is measured once read. A
    // picture is not text — what the page calls an image is left to its own limits.
    let picture_typed = |r: &super::attachments::Attachment| r.mime.trim().to_ascii_lowercase().starts_with("image/");
    if reader.is_none() && rows.iter().filter(|r| !picture_typed(r)).map(|r| r.size).sum::<u64>() > limit {
        return Err(too_much());
    }
    let mut takes_pictures = AskedOnce::new(takes_pictures);
    let mut out = String::new();
    let mut lines = String::new();
    let mut taken = Vec::new();
    let mut used = 0u64;
    let mut picture_bytes = 0u64;
    for row in rows {
        let name = one_line(&row.name, 120);
        if picture_typed(row) && row.size > pictures::PICTURE_BYTES && takes_pictures.answer().await {
            return Err(unsupported(pictures::too_big(&name)));
        }
        let bytes = super::attachments::read_whole(ctx, deployment_id, row)
            .map_err(|_| coded_rejection(reject::ATTACHMENT_NOT_FOUND, "첨부 파일을 읽을 수 없습니다."))?;
        // What the bytes are decides, not the page's type.
        if let Some(media_type) = pictures::sniff(&bytes) {
            if !takes_pictures.answer().await {
                return Err(unsupported(format!(
                    "{name}: 이 대화의 에이전트는 그림을 볼 수 없습니다. 그림을 볼 수 있는 모델을 고르거나 그림 없이 보내세요."
                )));
            }
            picture_bytes = picture_bytes.saturating_add(bytes.len() as u64);
            if taken.len() >= pictures::PICTURES_PER_TURN || picture_bytes > pictures::PICTURES_BYTES {
                return Err(unsupported(pictures::too_many()));
            }
            let picture = pictures::read(&name, media_type, &bytes).map_err(&unsupported)?;
            lines.push_str(&picture.line(taken.len() + 1));
            lines.push('\n');
            taken.push(picture);
            continue;
        }
        let content = match attachment_as_text(reader.as_ref(), &row.name, &row.mime, bytes) {
            Ok(content) => content,
            Err(Unread::Kind) => {
                let kinds = attachable_kinds(reader.as_ref(), takes_pictures.answer().await);
                return Err(unsupported(format!("첨부할 수 없는 파일입니다: {name}. {kinds}")));
            }
            Err(Unread::Said(why)) => return Err(unsupported(format!("{name}: {why}"))),
        };
        used = used.saturating_add(content.len() as u64);
        if used > limit {
            return Err(too_much());
        }
        out.push_str(&format!("[첨부 파일: {name}]\n{content}\n[첨부 파일 끝: {name}]\n\n"));
    }
    if !lines.is_empty() {
        out.push_str(&lines);
        out.push('\n');
    }
    out.push_str(text);
    Ok(Inlined { text: out, pictures: taken })
}

/// A yes-or-no question awaited at most once, and only when its answer is first wanted.
struct AskedOnce<F> {
    ask: Option<F>,
    known: Option<bool>,
}

impl<F: std::future::Future<Output = bool>> AskedOnce<F> {
    fn new(ask: F) -> Self {
        AskedOnce { ask: Some(ask), known: None }
    }

    async fn answer(&mut self) -> bool {
        if let Some(answer) = self.known {
            return answer;
        }
        let answer = match self.ask.take() {
            Some(ask) => ask.await,
            None => false,
        };
        self.known = Some(answer);
        answer
    }
}

/// Why an attachment was not taken as text.
#[derive(Debug, PartialEq, Eq)]
enum Unread {
    /// Not a kind taken.
    Kind,
    /// The feature's reader takes the kind and could not read this file; its sentence.
    Said(String),
}

/// One attachment's text: the feature's reader first (a document it reads), then the base's own
/// rule — a text type (or none known) whose bytes are UTF-8 without a NUL.
fn attachment_as_text(
    reader: Option<&crate::feature::AttachmentText>,
    name: &str,
    mime: &str,
    bytes: Vec<u8>,
) -> Result<String, Unread> {
    let mime = mime.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    if let Some(reader) = reader {
        match (reader.read)(name, &mime, &bytes) {
            Ok(Some(text)) => return Ok(text),
            Err(why) => return Err(Unread::Said(why)),
            Ok(None) => {}
        }
    }
    // No type, or the store's word for one it would not repeat (`application/octet-stream`): the
    // content alone decides.
    let typed_as_text = mime.is_empty()
        || mime == "application/octet-stream"
        || mime.starts_with("text/")
        || TEXT_TYPES.contains(&mime.as_str());
    match String::from_utf8(bytes) {
        Ok(content) if typed_as_text && !content.contains('\0') => Ok(content),
        _ => Err(Unread::Kind),
    }
}

/// The kinds of file a conversation that gets its attachments in the message takes, as a sentence:
/// the base's own, then the feature's reader's, then pictures when its model sees them.
fn attachable_kinds(reader: Option<&crate::feature::AttachmentText>, takes_pictures: bool) -> String {
    let mut kinds = vec!["텍스트", "마크다운"];
    kinds.extend(reader.map_or(&[][..], |r| r.kinds).iter().copied());
    let kinds = kinds.join("·");
    if takes_pictures {
        format!(
            "이 대화에는 {kinds} 파일과 그림({}) 파일을 첨부할 수 있고, 소리 파일은 아직 넣을 수 없습니다.",
            super::pictures::KINDS
        )
    } else {
        format!("이 대화에는 {kinds} 파일만 첨부할 수 있습니다. 이 에이전트는 그림을 볼 수 없고, 소리 파일은 아직 넣을 수 없습니다.")
    }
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
    // Plan P4 §5.1: present once any role was chosen.
    if let Some(roles) = &settings.roles {
        answer["session"]["roles"] = serde_json::json!(roles);
    }
    answer
}

/// `settings.put`'s role defaults (plan P4 §5.1): each names a stored runner, and its model — when
/// it names one — is neither dash-led nor carries a control character, the rule every other model
/// field of the protocol keeps.
async fn check_roles(
    ctx: &dyn super::RuntimeContext,
    roles: &super::protocol::RoleDefaults,
) -> Result<(), String> {
    let runners = super::runners::load(ctx).await?;
    for choice in [&roles.chat, &roles.work, &roles.screen].into_iter().flatten() {
        if !runners.iter().any(|r| r.id() == choice.runner_id.as_str()) {
            return Err(coded_rejection(reject::RUNNER_NOT_FOUND, "역할에 선택한 에이전트를 찾을 수 없습니다."));
        }
        if choice.model.as_deref().is_some_and(|m| {
            m.trim().is_empty() || m.starts_with('-') || m.chars().any(char::is_control) || m.chars().count() > 128
        }) {
            return Err(coded_rejection(reject::MODEL_NOT_ALLOWED, "역할의 model 값이 올바르지 않습니다."));
        }
    }
    Ok(())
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

    /// P3 verification F7(b): nothing invisible reaches the confirm window's text — bidi overrides,
    /// zero-width characters, the BOM and tag characters are dropped, not turned into spaces.
    #[test]
    fn one_line_drops_invisible_format_characters() {
        assert_eq!(one_line("a\u{202E}b\u{200B}c\u{FEFF}d\u{2066}e\u{E0041}f\u{00AD}g", 120), "abcdefg");
        assert_eq!(one_line("safe\u{202E}txt.exe", 120), "safetxt.exe");
        assert_eq!(one_line("두  칸\t탭\n줄", 120), "두 칸 탭 줄", "whitespace and controls as before");
    }

    /// RLY-5-122 — the default working folder's path goes to a browser on this computer and to
    /// nobody else. A relayed answer says only that one is set (design §5).
    #[test]
    fn the_default_working_folder_is_spelled_only_for_this_computer() {
        let settings = crate::runtime::sessions::SessionSettings {
            idle_timeout_min: 0,
            connect_mcp: true,
            default_cwd: Some("/Users/canary/work".into()),
            default_runner_id: None,
            roles: None,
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

    /// The fixture `variants/command.completed.settings-get.json` is what `session_settings_json`
    /// answers a relayed `settings.get` with once roles are set: `session.roles` present, the
    /// folder's path not.
    #[test]
    fn the_settings_answer_fixture_is_what_settings_get_writes() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../protocol/fixtures/variants/command.completed.settings-get.json");
        let fixture: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(path).expect("read fixture")).expect("json");
        let settings = crate::runtime::sessions::SessionSettings {
            idle_timeout_min: 30,
            connect_mcp: true,
            default_cwd: Some("/srv/work".into()),
            default_runner_id: Some("rnr_8_YKxGubwT9Py97i4qTakQ".into()),
            roles: Some(
                serde_json::from_value(serde_json::json!({
                    "chat": { "runnerId": "rnr_8_YKxGubwT9Py97i4qTakQ", "model": "claude-opus-5" },
                    "work": { "runnerId": "rnr_Ln7kP2mQ5sV8xZ1cB4nM6q" },
                }))
                .expect("roles"),
            ),
        };

        let answer = session_settings_json(&settings, true, false);
        assert_eq!(answer, fixture["inner"]["result"], "{answer:#}");
        // Unset, the key is left out rather than sent empty.
        let unset = session_settings_json(&crate::runtime::sessions::SessionSettings { roles: None, ..settings }, true, false);
        assert!(unset["session"].get("roles").is_none(), "{unset}");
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
                run_path: "resident".into(),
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
                workspace_id: String::new(),
                runner_id: String::new(),
                model: String::new(),
                mode: String::new(),
                effort: None,
                title: None,
                context: None,
                instructions: None,
                principal: None,
                run_by_feature: false,
            },
        )
        .expect("start meta");

        let refused = backend.session_for_prompt(A, "conv_1", Elevation::None).await;
        assert_eq!(refused, Err("세션이 종료되었습니다".to_string()));
    }

    /// Design §10 Q19 — 대화 기록 지우기: every conversation of the origin goes, with its events, and
    /// nothing else does — not the origin's row, its work folders, a table a feature keeps under the
    /// origin, or another origin's conversations.
    #[tokio::test]
    async fn clearing_an_origins_conversations_leaves_everything_else() {
        const B: &str = "https://issue.example-b.test";
        let ctx = Arc::new(InMemoryRuntimeContext::new());
        ctx.register_deployment(A);
        ctx.register_deployment(B);
        let backend = RuntimeBackend::new(ctx.clone() as Arc<dyn super::super::RuntimeContext>);
        for (origin, conversation) in [(A, "conv_1"), (A, "conv_2"), (B, "conv_3")] {
            super::super::turns::create(
                ctx.as_ref(),
                &super::super::turns::ConversationRow {
                    deployment_id: origin.into(),
                    conversation_id: conversation.into(),
                    run_path: "resident".into(),
                    revision: 0,
                    generation: 1,
                },
            )
            .expect("conversation");
            ctx.emit(
                super::super::EventScope::Conversation {
                    deployment_id: origin.into(),
                    conversation_id: conversation.into(),
                },
                "message",
                serde_json::json!({ "text": "hi" }),
            );
        }
        let workspace = super::super::workspaces::ensure(ctx.as_ref(), A, "DEV").await.expect("workspace");
        // A feature's table, hung off the origin the way every table is.
        {
            let storage = ctx.storage().expect("storage");
            storage
                .conn()
                .execute_batch(&format!(
                    "CREATE TABLE feature_rows (origin TEXT NOT NULL REFERENCES origins(origin) ON DELETE CASCADE, id TEXT NOT NULL);
                     INSERT INTO feature_rows VALUES ('{A}', 'row_1');"
                ))
                .expect("feature table");
        }

        assert_eq!(backend.clear_conversations(A).await, Ok(2));

        let count = |sql: &str, origin: &str| -> i64 {
            ctx.storage().expect("storage").conn().query_row(sql, [origin], |row| row.get(0)).expect("count")
        };
        assert_eq!(count("SELECT COUNT(*) FROM conversations WHERE origin = ?1", A), 0);
        assert_eq!(count("SELECT COUNT(*) FROM events WHERE origin = ?1", A), 0);
        assert_eq!(count("SELECT COUNT(*) FROM origins WHERE origin = ?1", A), 1, "the origin stays");
        assert_eq!(count("SELECT COUNT(*) FROM feature_rows WHERE origin = ?1", A), 1, "a feature's rows stay");
        assert!(super::super::workspaces::resolve(ctx.as_ref(), A, &workspace.workspace_id).is_ok(), "the work folder stays");
        assert_eq!(count("SELECT COUNT(*) FROM conversations WHERE origin = ?1", B), 1, "another origin's stays");
        assert_eq!(count("SELECT COUNT(*) FROM events WHERE origin = ?1", B), 1);

        // Nothing left is nothing to do, not an error.
        assert_eq!(backend.clear_conversations(A).await, Ok(0));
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
                    run_path: "resident".into(),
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
                    workspace_id: String::new(),
                    runner_id: runner.into(),
                    model: "opus".into(),
                    mode: "bypassPermissions".into(),
                    effort: None,
                    title: None,
                    context: None,
                    instructions: None,
                    principal: Some("account-a".into()),
                    run_by_feature: false,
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
                local: true,
                // `acceptEdits` below is an edit-tier mode (S-01).
                elevation: Elevation::Approve,
                feature: None,
                principal: None,
            })
        };

        run("conv_1", ("model", "sonnet")).await.expect("model kept");
        run("conv_1", ("mode", "acceptEdits")).await.expect("mode kept");
        let start = super::super::conversations::load_start(ctx.as_ref(), A, "conv_1").expect("start");
        assert_eq!((start.model.as_str(), start.mode.as_str()), ("sonnet", "acceptEdits"));
        assert_eq!(start.principal.as_deref(), Some("account-a"), "a later write keeps whose conversation it is");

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

    /// Security review M1: what a page reaches by id or on the control conversation is its own
    /// account's. Account B does not list A's composer uploads, cannot preview or remove A's
    /// attachment, and cannot remove, re-target, change or read the CLI history of A's work folder —
    /// each refused like a missing one — while A can. A conversation's own attachments stay its
    /// account's through the conversation (`ScopeCheck::visible_to`).
    #[tokio::test]
    async fn another_accounts_attachments_and_work_folders_answer_like_missing_ones() {
        use base64::Engine as _;
        use sha2::Digest as _;
        let ctx = Arc::new(InMemoryRuntimeContext::new());
        ctx.register_deployment(A);
        let backend = RuntimeBackend::new(ctx.clone() as Arc<dyn super::super::RuntimeContext>);
        let run = |who: &str, conversation: &str, fields: serde_json::Value| {
            let mut command = serde_json::json!({
                "commandId": "cmd_a", "clientRequestId": "req_a", "conversationId": conversation,
                "generation": 1, "issuedAtMs": 1, "expectedRevision": null,
            });
            command.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
            backend.run(BackendRequest {
                deployment_id: A.into(),
                command: serde_json::from_value(command).expect("command"),
                browser_key_id: "bk_1".into(),
                local: false,
                elevation: Elevation::None,
                feature: None,
                principal: Some(who.to_string()),
            })
        };
        let bytes = b"hello";
        let put = serde_json::json!({
            "type": "attachment.put", "attachmentId": "att_aliceAliceAliceAlice0", "filename": "a.txt",
            "mimeType": "text/plain", "byteLength": bytes.len(),
            "sha256": base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(sha2::Sha256::digest(bytes)),
            "chunkIndex": 0, "chunkCount": 1,
            "data": base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes),
        });
        run("alice", "-", put).await.expect("alice uploads to her composer");
        let listed = |value: serde_json::Value| value["attachments"].as_array().map_or(0, Vec::len);
        assert_eq!(listed(run("alice", "-", serde_json::json!({ "type": "attachment.list" })).await.unwrap()), 1);
        assert_eq!(listed(run("bob", "-", serde_json::json!({ "type": "attachment.list" })).await.unwrap()), 0);
        let preview = serde_json::json!({ "type": "attachment.preview", "attachmentId": "att_aliceAliceAliceAlice0" });
        let missing = serde_json::json!({ "type": "attachment.preview", "attachmentId": "att_missingMissingMissin" });
        let theirs = run("bob", "-", preview.clone()).await.unwrap_err();
        assert_eq!(theirs, run("bob", "-", missing).await.unwrap_err(), "like a missing one");
        let remove = serde_json::json!({ "type": "attachment.remove", "attachmentId": "att_aliceAliceAliceAlice0" });
        assert_eq!(run("bob", "-", remove.clone()).await.unwrap_err(), theirs);
        assert!(run("alice", "-", preview).await.is_ok(), "alice reads her own");

        // A work folder alice named first.
        ctx.ui_script().push_folder(Some(std::env::temp_dir()));
        let registered = run("alice", "-", serde_json::json!({ "type": "workspace.register-root", "key": "board/1" })).await;
        let workspace = super::super::workspaces::load_all(ctx.as_ref(), A).expect("list").pop().expect("named");
        assert_eq!(workspace.owner.as_deref(), Some("alice"), "{registered:?}");
        let id = workspace.workspace_id.clone();
        let not_found = run("bob", "-", serde_json::json!({ "type": "workspace.remove", "workspaceId": "wks_missingMissingMissin" }))
            .await
            .unwrap_err();
        for fields in [
            serde_json::json!({ "type": "workspace.remove", "workspaceId": id }),
            serde_json::json!({ "type": "workspace.cli-sessions", "workspaceId": id }),
            serde_json::json!({ "type": "workspace.set-defaults", "workspaceId": id, "defaultModel": "x" }),
            serde_json::json!({ "type": "workspace.register-root", "key": "board/1" }),
        ] {
            assert_eq!(run("bob", "-", fields.clone()).await.unwrap_err(), not_found, "{fields}");
        }
        assert!(super::super::workspaces::resolve(ctx.as_ref(), A, &id).is_ok(), "still there");
        assert!(run("alice", "-", serde_json::json!({ "type": "workspace.remove", "workspaceId": id })).await.is_ok());
    }

    /// RLY-5-62. A conversation opens in the folder its project is mapped to.
    ///
    /// `conversation.start` passed `cwd: None` with a comment saying the workspace id would be
    /// resolved "until then". RLY-3-2 built the registry and the comment outlived it, so every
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
        let workspace = super::super::workspaces::ensure(ctx.as_ref(), A, "DEV")
            .await
            .expect("ensure");
        ctx.ui_script().push_folder(Some(root.clone()));
        super::super::workspaces::register_root(ctx.as_ref(), A, &workspace.workspace_id)
            .await
            .expect("register");

        let _ = backend;
        assert_eq!(
            super::super::sandbox::cwd_for(ctx.as_ref(), A, Some(&workspace.workspace_id))
                .await
                .expect("the workspace's folder"),
            std::fs::canonicalize(&root).expect("canonical")
        );
    }

    /// Plan P3 §3.4: the three ways a named workspace has no folder are refused with their own
    /// code — v1 quietly started such a conversation in the default folder instead. With no
    /// workspace named, an origin the default folder is not for (`server`) is refused too.
    #[tokio::test]
    async fn a_conversation_with_no_usable_folder_is_refused_not_defaulted() {
        use super::super::sandbox::cwd_for;
        use super::super::workspaces::WorkspaceError;
        let ctx = Arc::new(InMemoryRuntimeContext::new());
        ctx.register_deployment(A);

        // An id that names nothing — or another origin's — is "not found".
        assert!(matches!(cwd_for(ctx.as_ref(), A, Some("wks_nothing")).await, Err(WorkspaceError::NotFound)));
        // Registered, but no folder chosen on this computer yet: go to the computer.
        let workspace = super::super::workspaces::ensure(ctx.as_ref(), A, "OPS")
            .await
            .expect("ensure");
        assert!(matches!(
            cwd_for(ctx.as_ref(), A, Some(&workspace.workspace_id)).await,
            Err(WorkspaceError::NeedsTargetComputer)
        ));
        // No workspace at all, from a `server` origin (Q2).
        super::super::origins::ensure_origin(ctx.as_ref(), A, super::super::origins::TrustKind::Server, "A")
            .expect("a server origin");
        assert!(matches!(cwd_for(ctx.as_ref(), A, None).await, Err(WorkspaceError::Rejected(_))));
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
        local: false,
    }
    }

    fn prompt(command_id: &str, expected_revision: Option<u32>) -> InnerCommand {
        InnerCommand::ConversationPrompt(ConversationPrompt {
            command_id: command_id.parse().unwrap(),
            client_request_id: "req_1".parse().unwrap(),
            conversation_id: "conv_1".parse().unwrap(),
            generation: 1,
            issued_at_ms: 1,
            expected_revision,
            text: "hello".into(),
            attachment_ids: None,
            shown: None,
        })
    }

    fn conversation(ctx: &InMemoryRuntimeContext, scope: &InMemoryScope) {
        turns::create(
            ctx,
            &ConversationRow {
                deployment_id: A.into(),
                conversation_id: "conv_1".into(),
                run_path: "resident".into(),
                revision: 3,
                generation: 1,
            },
        )
        .unwrap();
        scope.remember_conversation(A, "conv_1");
    }

    #[test]
    fn a_question_names_its_conversation_by_its_first_twenty_characters() {
        assert_eq!(question_title("안녕").as_deref(), Some("안녕"));
        assert_eq!(question_title("  테스트가   왜\t느린지 \n찾아 주세요").as_deref(), Some("테스트가 왜 느린지"));
        // Twenty characters and a mark that there was more; Korean counts by character, not byte.
        let long = "이 저장소의 테스트가 왜 이렇게 느린지 찾아서 고쳐 주세요";
        let title = question_title(long).unwrap();
        assert_eq!(title, "이 저장소의 테스트가 왜 이렇게 느린…");
        assert_eq!(title.chars().count(), 21);
        assert_eq!(question_title(&"a".repeat(20)).as_deref(), Some("a".repeat(20).as_str()));
        assert_eq!(question_title(&"a".repeat(21)).unwrap(), format!("{}…", "a".repeat(20)));
        // The first line that says something; nothing unprintable; nothing at all is no title.
        assert_eq!(question_title("\n\n  \n둘째 줄부터").as_deref(), Some("둘째 줄부터"));
        assert_eq!(question_title("a\u{0}b\u{7}c").as_deref(), Some("abc"));
        for empty in ["", "   ", "\n\t\n", "\u{0}\u{1}"] {
            assert_eq!(question_title(empty), None, "{empty:?}");
        }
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
            command_id: "cmd_stop".parse().unwrap(),
            client_request_id: "req_stop".parse().unwrap(),
            conversation_id: "conv_1".parse().unwrap(),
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
            fn is_active(&self, _deployment_id: &str, _principal: Option<&str>) -> bool {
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
            command_id: "cmd_resume".parse().unwrap(),
            client_request_id: "req_resume".parse().unwrap(),
            conversation_id: "conv_1".parse().unwrap(),
            generation: 1,
            issued_at_ms: 1,
            expected_revision: None,
            runner_id: "claude".parse().unwrap(),
            resume_from_event_seq: 0,
        });
        assert_eq!(
            core.handle(A, resume, meta()).await.rejected_code(),
            Some(reject::LEASE_INACTIVE),
            "auto-resume is new work too"
        );

        let stop = InnerCommand::ConversationStop(ConversationStop {
            command_id: "cmd_stop".parse().unwrap(),
            client_request_id: "req_stop".parse().unwrap(),
            conversation_id: "conv_1".parse().unwrap(),
            generation: 1,
            issued_at_ms: 1,
            expected_revision: None,
            reason: "user_requested".into(),
        });
        assert!(core.handle(A, stop, meta()).await.rejected_code().is_none());
    }

    fn resume(command_id: &str, generation: u32) -> InnerCommand {
        InnerCommand::ConversationResume(ConversationResume {
            command_id: command_id.parse().unwrap(),
            client_request_id: "req_resume".parse().unwrap(),
            conversation_id: "conv_1".parse().unwrap(),
            generation,
            issued_at_ms: 1,
            expected_revision: None,
            runner_id: "claude".parse().unwrap(),
            resume_from_event_seq: 0,
        })
    }

    /// Protocol §4.4: a resume opens the generation it names, and from then on a command that
    /// still names the one before it is for a process that is gone.
    #[tokio::test]
    async fn a_resume_that_ran_makes_commands_of_the_generation_before_it_stale() {
        let ctx = Arc::new(InMemoryRuntimeContext::new());
        ctx.register_deployment(A);
        let (core, scope) = core(&ctx);
        conversation(&ctx, &scope);

        let outcome = core.handle(A, resume("cmd_resume", 2), meta()).await;
        let InnerEvent::CommandCompleted(done) = &outcome.response else {
            panic!("completed: {:?}", outcome.response);
        };
        assert_eq!(done.generation, 2, "its completion is the new generation's");
        assert_eq!(turns::read(ctx.as_ref(), A, "conv_1").unwrap().unwrap().generation, 2);

        // `prompt` names generation 1.
        let outcome = core.handle(A, prompt("cmd_1", None), meta()).await;
        assert_eq!(outcome.rejected_code(), Some(reject::STALE_GENERATION));
    }

    /// Protocol §4.4: the generation moves before a resume runs and never goes back (§1 — a page's
    /// cursor is `(generation, seq)` and a poller ignores a page from a lower generation), so one
    /// that is then refused has still opened it. The page is told by the refusal itself: its
    /// `command.rejected` is recorded in, and carries, the generation the conversation is in now.
    #[tokio::test]
    async fn a_refused_resume_has_still_opened_its_generation_and_its_rejection_carries_it() {
        struct Refusing;
        impl CommandBackend for Refusing {
            fn run<'a>(
                &'a self,
                _request: BackendRequest,
            ) -> BackendFuture<'a, Result<serde_json::Value, String>> {
                Box::pin(async { Err("이미 실행 중인 세션입니다".to_string()) })
            }
        }

        let ctx = Arc::new(InMemoryRuntimeContext::new());
        ctx.register_deployment(A);
        let scope = Arc::new(InMemoryScope::new());
        scope.approve_browser(A, BROWSER);
        let core = CommandCore::new(
            ctx.clone() as Arc<dyn RuntimeContext>,
            scope.clone() as Arc<dyn ScopeCheck>,
            Arc::new(Refusing),
        );
        conversation(&ctx, &scope);

        let outcome = core.handle(A, resume("cmd_resume", 2), meta()).await;
        assert_eq!(outcome.rejected_code(), Some(reject::RUNTIME));
        assert_eq!(outcome.response.common().generation, 2, "the refusal names the generation");
        assert_eq!(turns::read(ctx.as_ref(), A, "conv_1").unwrap().unwrap().generation, 2);

        // `prompt` names generation 1: stale until the page takes the value above.
        let outcome = core.handle(A, prompt("cmd_1", None), meta()).await;
        assert_eq!(outcome.rejected_code(), Some(reject::STALE_GENERATION));
    }

    /// Uploads `bytes` as one finished attachment of conversation `CONV` and gives back its row.
    async fn stored(ctx: &InMemoryRuntimeContext, id: &str, name: &str, mime: &str, bytes: &[u8]) -> crate::runtime::attachments::Attachment {
        stored_in(ctx, CONV, id, name, mime, bytes).await
    }

    /// [`stored`] in another conversation — one holds at most `attachments::MAX_FILES`.
    async fn stored_in(
        ctx: &InMemoryRuntimeContext,
        conversation: &str,
        id: &str,
        name: &str,
        mime: &str,
        bytes: &[u8],
    ) -> crate::runtime::attachments::Attachment {
        use base64::engine::general_purpose::URL_SAFE_NO_PAD;
        use base64::Engine;
        use sha2::Digest;
        let digest = URL_SAFE_NO_PAD.encode(sha2::Sha256::digest(bytes));
        let chunks: Vec<&[u8]> = bytes.chunks(200 * 1024).collect();
        for (i, part) in chunks.iter().enumerate() {
            let chunk = crate::runtime::attachments::PutChunk {
                attachment_id: id,
                filename: name,
                mime_type: mime,
                byte_length: bytes.len() as u64,
                sha256: &digest,
                chunk_index: i as u32,
                chunk_count: chunks.len() as u32,
                data: &URL_SAFE_NO_PAD.encode(part),
            };
            crate::runtime::attachments::put(ctx, A, conversation, chunk).await.expect("put");
        }
        crate::runtime::attachments::get(ctx, A, id).expect("row")
    }

    const CONV: &str = "conv_eBDSuDrJ2V6vMAmsykyHJg";

    /// A feature's reader as a test writes one: `.doc` files are its kind, `broken.doc` it cannot read.
    const READER: crate::feature::AttachmentText = crate::feature::AttachmentText {
        kinds: &["PDF", "Word(docx)"],
        read: |name, mime, bytes| match (name, mime) {
            ("broken.doc", _) => Err("파일을 읽지 못했습니다.".to_string()),
            (_, "application/x-doc") => Ok(Some(format!("문서의 글 {}", bytes.len()))),
            _ => Ok(None),
        },
    };

    use std::future::ready;

    /// The text a conversation gets, of what [`inline_attachments`] answered.
    fn text_of(inlined: Result<Inlined, String>) -> Result<String, String> {
        inlined.map(|i| i.text)
    }

    fn refusal(result: Result<String, String>) -> String {
        let refused = result.expect_err("refused");
        assert!(refused.contains(reject::ATTACHMENT_UNSUPPORTED), "{refused}");
        refused
    }

    /// Text is written in under its name, a document through the feature's reader; nothing of where
    /// the file lies on this disk is in it.
    #[tokio::test]
    async fn attachments_are_inlined_as_text_and_documents_through_the_features_reader() {
        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment(A);
        let text = stored(&ctx, "att_eBDSuDrJ2V6vMAmsykyHJA", "회의.md", "text/markdown", "회의 기록".as_bytes()).await;
        let doc = stored(&ctx, "att_eBDSuDrJ2V6vMAmsykyHJB", "기획.doc", "application/x-doc", b"0123").await;
        // Whether the model sees pictures is not asked when nothing needs the answer.
        let not_asked = async { unreachable!("asked whether the model sees pictures") };
        let prompt = text_of(inline_attachments(&ctx, A, "요약해 줘", &[text.clone()], HELD_ATTACHMENT_BYTES, not_asked).await).unwrap();
        assert_eq!(prompt, "[첨부 파일: 회의.md]\n회의 기록\n[첨부 파일 끝: 회의.md]\n\n요약해 줘");
        // No reader: the document is not a kind taken.
        let refused = refusal(text_of(inline_attachments(&ctx, A, "봐 줘", &[doc.clone()], HELD_ATTACHMENT_BYTES, ready(true)).await));
        assert!(refused.contains("기획.doc") && refused.contains("텍스트·마크다운 파일과 그림"), "{refused}");
        ctx.set_attachment_text(A, Some(READER));
        let prompt = text_of(inline_attachments(&ctx, A, "요약해 줘", &[text, doc.clone()], HELD_ATTACHMENT_BYTES, ready(true)).await).unwrap();
        assert!(prompt.contains("[첨부 파일: 기획.doc]\n문서의 글 4\n"), "{prompt}");
        assert!(!prompt.contains(&ctx.dir().display().to_string()), "{prompt}");
    }

    /// What is not a picture by its bytes, nor text, nor the reader's, is refused with the kinds that
    /// work; a
    /// file of the reader's kind it could not read, with its sentence.
    #[tokio::test]
    async fn other_kinds_are_refused_with_the_kinds_that_work() {
        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment(A);
        ctx.set_attachment_text(A, Some(READER));
        let picture = stored(&ctx, "att_eBDSuDrJ2V6vMAmsykyHJA", "photo.png", "image/png", &[0x89, b'P', b'N', b'G', 0]).await;
        let refused = refusal(text_of(inline_attachments(&ctx, A, "", &[picture.clone()], HELD_ATTACHMENT_BYTES, ready(true)).await));
        assert!(
            refused.contains("photo.png")
                && refused.contains("텍스트·마크다운·PDF·Word(docx) 파일과 그림(PNG·JPEG·GIF·WebP) 파일을 첨부할 수 있고")
                && refused.contains("소리 파일은 아직"),
            "{refused}"
        );
        // A model that does not see pictures: the sentence says so.
        let refused = refusal(text_of(inline_attachments(&ctx, A, "", &[picture], HTTP_ATTACHMENT_BYTES, ready(false)).await));
        assert!(
            refused.contains("Word(docx) 파일만 첨부할 수 있습니다. 이 에이전트는 그림을 볼 수 없고"),
            "{refused}"
        );
        let nul = stored(&ctx, "att_eBDSuDrJ2V6vMAmsykyHJB", "fake.txt", "text/plain", b"a\0b").await;
        refusal(text_of(inline_attachments(&ctx, A, "", &[nul], HELD_ATTACHMENT_BYTES, ready(true)).await));
        // A type the page did not know: the content decides.
        let untyped = stored(&ctx, "att_eBDSuDrJ2V6vMAmsykyHJD", "data.csv", "", "a,b\n1,2".as_bytes()).await;
        assert_eq!(untyped.mime, "application/octet-stream");
        assert!(text_of(inline_attachments(&ctx, A, "", &[untyped], HELD_ATTACHMENT_BYTES, ready(true)).await).unwrap().contains("a,b\n1,2"));
        let binary = stored(&ctx, "att_eBDSuDrJ2V6vMAmsykyHJE", "blob.bin", "", &[0x00, 0xD8, 0xFF, 0xE0]).await;
        refusal(text_of(inline_attachments(&ctx, A, "", &[binary], HELD_ATTACHMENT_BYTES, ready(true)).await));
        let broken = stored(&ctx, "att_eBDSuDrJ2V6vMAmsykyHJC", "broken.doc", "application/x-doc", b"x").await;
        let refused = refusal(text_of(inline_attachments(&ctx, A, "", &[broken], HELD_ATTACHMENT_BYTES, ready(true)).await));
        assert!(refused.contains("broken.doc: 파일을 읽지 못했습니다."), "{refused}");
    }

    /// A picture — known by its bytes, whatever type the page gave — goes as image input with a
    /// line naming it above the question; never a path, never its bytes in the text.
    #[tokio::test]
    async fn pictures_go_as_image_input_known_by_their_bytes() {
        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment(A);
        let png = crate::runtime::pictures::png(1440, 900);
        let shot = stored(&ctx, "att_eBDSuDrJ2V6vMAmsykyHJA", "스크린샷.png", "image/png", &png).await;
        let untyped = stored(&ctx, "att_eBDSuDrJ2V6vMAmsykyHJB", "붙인 것", "", &png).await;
        let text = stored(&ctx, "att_eBDSuDrJ2V6vMAmsykyHJC", "참고.txt", "text/plain", "참고".as_bytes()).await;
        let inlined = inline_attachments(&ctx, A, "이렇게 바꿔 줘", &[shot, text, untyped], HELD_ATTACHMENT_BYTES, ready(true)).await.unwrap();
        assert_eq!(
            inlined.text,
            "[첨부 파일: 참고.txt]\n참고\n[첨부 파일 끝: 참고.txt]\n\n[첨부 그림 1: 스크린샷.png]\n[첨부 그림 2: 붙인 것]\n\n이렇게 바꿔 줘"
        );
        assert_eq!(inlined.pictures.len(), 2);
        assert_eq!(inlined.pictures[0].media_type, "image/png");
        assert_eq!(inlined.pictures[1].media_type, "image/png", "the bytes, not the missing type");
        assert_eq!(inlined.pictures[0].data, base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &png));
        let dir = ctx.dir().display().to_string();
        assert!(!inlined.text.contains(&dir) && !inlined.pictures.iter().any(|p| p.name.contains(&dir)));

        // Negative control: a file the page calls a picture that is not one is not sent as one.
        let liar = stored(&ctx, "att_eBDSuDrJ2V6vMAmsykyHJD", "가짜.png", "image/png", b"<svg/>").await;
        let refused = refusal(text_of(inline_attachments(&ctx, A, "", &[liar], HELD_ATTACHMENT_BYTES, ready(true)).await));
        assert!(refused.contains("첨부할 수 없는 파일입니다: 가짜.png"), "{refused}");
        // A picture whose header does not parse, and a model that does not see pictures.
        let mut cut = png.clone();
        cut.truncate(20);
        let cut = stored(&ctx, "att_eBDSuDrJ2V6vMAmsykyHJE", "잘린.png", "image/png", &cut).await;
        let refused = refusal(text_of(inline_attachments(&ctx, A, "", &[cut], HELD_ATTACHMENT_BYTES, ready(true)).await));
        assert!(refused.contains("잘린.png: 그림 파일이 손상"), "{refused}");
        let shot = stored(&ctx, "att_eBDSuDrJ2V6vMAmsykyHJF", "화면.png", "image/png", &png).await;
        let refused = refusal(text_of(inline_attachments(&ctx, A, "", &[shot], HTTP_ATTACHMENT_BYTES, ready(false)).await));
        assert!(refused.contains("화면.png: 이 대화의 에이전트는 그림을 볼 수 없습니다"), "{refused}");
    }

    /// Pictures have their own limits, apart from the text's: ten a turn, 7 MB each, 20 MB in all.
    #[tokio::test]
    async fn pictures_are_capped_by_count_and_size() {
        use crate::runtime::pictures::{PICTURES_PER_TURN, PICTURE_BYTES};
        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment(A);
        let png = crate::runtime::pictures::png(10, 10);
        let mut rows = Vec::new();
        for n in 0..=PICTURES_PER_TURN {
            let id = format!("att_eBDSuDrJ2V6vMAmsykyH{n:02}");
            // The store holds ten a conversation: the eleventh comes from another.
            let conversation = if n < PICTURES_PER_TURN { CONV } else { "conv_eBDSuDrJ2V6vMAmsykyHJw" };
            rows.push(stored_in(&ctx, conversation, &id, "p.png", "image/png", &png).await);
        }
        let ten = inline_attachments(&ctx, A, "", &rows[..PICTURES_PER_TURN], HELD_ATTACHMENT_BYTES, ready(true)).await.unwrap();
        assert_eq!(ten.pictures.len(), PICTURES_PER_TURN, "the limit itself fits");
        let refused = refusal(text_of(inline_attachments(&ctx, A, "", &rows, HELD_ATTACHMENT_BYTES, ready(true)).await));
        assert!(refused.contains("10장"), "{refused}");

        // Big pictures are not text: past the text limit, within their own.
        const BIG: &str = "conv_eBDSuDrJ2V6vMAmsykyHKg";
        let mut big = png.clone();
        big.resize(PICTURE_BYTES as usize - 1024, 0);
        let a = stored_in(&ctx, BIG, "att_eBDSuDrJ2V6vMAmsykyHJA", "a.png", "image/png", &big).await;
        let b = stored_in(&ctx, BIG, "att_eBDSuDrJ2V6vMAmsykyHJB", "b.png", "image/png", &big).await;
        let c = stored_in(&ctx, BIG, "att_eBDSuDrJ2V6vMAmsykyHJC", "c.png", "image/png", &big).await;
        assert_eq!(inline_attachments(&ctx, A, "", &[a.clone(), b.clone()], HTTP_ATTACHMENT_BYTES, ready(true)).await.unwrap().pictures.len(), 2);
        let refused = refusal(text_of(inline_attachments(&ctx, A, "", &[a, b, c], HELD_ATTACHMENT_BYTES, ready(true)).await));
        assert!(refused.contains("20 MB"), "{refused}");
        big.resize(PICTURE_BYTES as usize + 1, 0);
        let huge = stored_in(&ctx, BIG, "att_eBDSuDrJ2V6vMAmsykyHJD", "huge.png", "image/png", &big).await;
        let refused = refusal(text_of(inline_attachments(&ctx, A, "", &[huge], HELD_ATTACHMENT_BYTES, ready(true)).await));
        assert!(refused.contains("huge.png: 그림 파일이 너무 큽니다") && refused.contains("7 MB"), "{refused}");
    }

    /// All the text written in counts against the limit: 512 KiB for a held conversation, 256 KiB for
    /// an HTTP one; beyond it the sentence says what fits.
    #[tokio::test]
    async fn the_text_written_in_is_capped() {
        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment(A);
        let one = stored(&ctx, "att_eBDSuDrJ2V6vMAmsykyHJA", "a.txt", "text/plain", &vec![b'x'; 300 * 1024]).await;
        let two = stored(&ctx, "att_eBDSuDrJ2V6vMAmsykyHJB", "b.txt", "text/plain", &vec![b'y'; 300 * 1024]).await;
        assert!(text_of(inline_attachments(&ctx, A, "", &[one.clone()], HELD_ATTACHMENT_BYTES, ready(true)).await).is_ok());
        let refused = refusal(text_of(inline_attachments(&ctx, A, "", &[one.clone()], HTTP_ATTACHMENT_BYTES, ready(true)).await));
        assert!(refused.contains("256 KiB"), "{refused}");
        let refused = refusal(text_of(inline_attachments(&ctx, A, "", &[one.clone(), two.clone()], HELD_ATTACHMENT_BYTES, ready(true)).await));
        assert!(refused.contains("512 KiB 까지"), "{refused}");
        // With a reader the text is measured once read, so the same files are refused there too.
        ctx.set_attachment_text(A, Some(READER));
        let refused = refusal(text_of(inline_attachments(&ctx, A, "", &[one, two], HELD_ATTACHMENT_BYTES, ready(true)).await));
        assert!(refused.contains("512 KiB 까지"), "{refused}");
    }

    // ---- the feature seam (protocol/README.md §3.8, §4.5) ----

    use crate::runtime::feature_protocol::test_feature::{BOARD, LIST, MOVE, MOVED};
    use crate::runtime::native::NativeDecision;

    /// A core that decodes and runs the base's test feature (`board`), with the base's fake backend.
    fn board_core(ctx: &Arc<InMemoryRuntimeContext>) -> (CommandCore, Arc<InMemoryScope>) {
        let (core, scope) = core(ctx);
        (core.with_feature_protocol(Some((crate::feature::TEST_FEATURE.label, &BOARD))), scope)
    }

    /// `board.card.move` on `conv_1`, as the page sends it.
    fn card_move(command_id: &str, expected_revision: Option<u32>) -> IncomingCommand {
        IncomingCommand::decode(
            serde_json::json!({
                "type": MOVE, "commandId": command_id, "clientRequestId": "req_1", "conversationId": "conv_1",
                "generation": 1, "issuedAtMs": 1, "expectedRevision": expected_revision,
                "cardId": "card-7", "column": "done",
            }),
            Some(&BOARD),
        )
        .expect("a board move")
    }

    /// `board.card.list` on the control envelope.
    fn card_list(command_id: &str) -> IncomingCommand {
        IncomingCommand::decode(
            serde_json::json!({
                "type": LIST, "commandId": command_id, "clientRequestId": "req_1", "conversationId": "-",
                "generation": 0, "issuedAtMs": 1, "expectedRevision": null,
            }),
            Some(&BOARD),
        )
        .expect("a board list")
    }

    /// Every event of `conv_1`, a feature's included (the snapshot's tail is the base's only).
    fn kinds(core: &CommandCore) -> Vec<String> {
        let events = core.events().events_after(A, "conv_1", 1, crate::runtime::outbox::CURSOR_START).unwrap();
        events.iter().map(|e| e.kind.clone()).collect()
    }

    /// A feature command is accepted, moves the revision its class says it moves, runs in the
    /// feature (which records its own event), and completes — the same three facts a base command
    /// leaves. A resend is answered from the record and runs nothing.
    #[tokio::test]
    async fn a_feature_command_is_accepted_run_by_the_feature_and_completed_like_a_base_one() {
        let ctx = Arc::new(InMemoryRuntimeContext::new());
        ctx.register_deployment(A);
        let (core, scope) = board_core(&ctx);
        conversation(&ctx, &scope);
        ctx.ui_script().push_decision(NativeDecision::Approved);

        let outcome = core.handle(A, card_move("cmd_1", Some(3)), meta()).await;
        let InnerEvent::CommandCompleted(done) = &outcome.response else { panic!("{:?}", outcome.response) };
        assert_eq!(done.revision, 4, "§3.3 — the class says it changes state");
        assert_eq!(done.result["type"], MOVE);
        assert_eq!(done.result["elevation"], "Approve", "it ran with the grant it was asked for");
        assert_eq!(done.result["trust"], "Some(Standalone)", "the feature is told the origin's stored trust");
        assert_eq!(kinds(&core), vec!["command.accepted", MOVED, "command.completed"]);

        let again = core.handle(A, card_move("cmd_1", Some(3)), meta()).await;
        assert!(matches!(again.response, InnerEvent::CommandCompleted(_)) && again.seq.is_none(), "replayed, not rerun");
        assert_eq!(kinds(&core).len(), 3);
        assert_eq!(ctx.ui_script().requests().len(), 1, "one question for the grant, none for the resend");
    }

    /// S-01 by class: from a page with no grant, a command that needs the conversation's approval asks
    /// this computer first; a refusal records no acceptance and runs nothing.
    #[tokio::test]
    async fn a_feature_command_that_needs_elevation_asks_first_and_a_refusal_runs_nothing() {
        let ctx = Arc::new(InMemoryRuntimeContext::new());
        ctx.register_deployment(A);
        let (core, scope) = board_core(&ctx);
        conversation(&ctx, &scope);
        ctx.ui_script().push_decision(NativeDecision::Denied);

        let outcome = core.handle(A, card_move("cmd_1", Some(3)), meta()).await;
        assert_eq!(outcome.rejected_code(), Some(reject::NATIVE_DENIED));
        assert_eq!(ctx.ui_script().requests().len(), 1);
        assert!(ctx.ui_script().requests()[0].detail.contains(MOVE), "the question names the command");
        assert_eq!(kinds(&core), vec!["command.rejected"], "not accepted, not run");

        // A command whose class does not ask is not asked about.
        let list = core.handle(A, card_list("cmd_2"), meta()).await;
        assert!(matches!(list.response, InnerEvent::CommandCompleted(_)));
        assert_eq!(ctx.ui_script().requests().len(), 1);
    }

    /// S-01 at run time: a command that needs the approval and finds it ended while it waited in
    /// its lane is refused there, and the feature does not run it.
    #[tokio::test]
    async fn a_feature_command_whose_grant_ended_while_queued_is_refused_at_run_time() {
        let ctx = Arc::new(InMemoryRuntimeContext::new());
        ctx.register_deployment(A);
        let (core, scope) = board_core(&ctx);
        conversation(&ctx, &scope);
        ctx.ui_script().push_decision(NativeDecision::Approved);
        assert!(matches!(core.handle(A, card_move("cmd_1", Some(3)), meta()).await.response, InnerEvent::CommandCompleted(_)));
        let ran = kinds(&core).iter().filter(|k| *k == MOVED).count();

        // The gate passed under the grant; then it ends (전체 작업 중단) before the lane runs it.
        let IncomingCommand::Feature(queued) = card_move("cmd_2", Some(4)) else { unreachable!() };
        core.elevations.end_all();
        let Executed::Rejected { code, retryable, .. } = core.call_feature(A, &queued, "bk_1", false).await else {
            panic!("ran without the grant");
        };
        assert_eq!(code, reject::NATIVE_CONFIRM_REQUIRED);
        assert!(!retryable);
        assert_eq!(kinds(&core).iter().filter(|k| *k == MOVED).count(), ran, "the feature ran nothing");

        // A command whose class needs no grant runs without one.
        let IncomingCommand::Feature(list) = card_list("cmd_3") else { unreachable!() };
        assert!(matches!(core.call_feature(A, &list, "bk_1", false).await, Executed::Ok(_)));
    }

    /// S-01: a grant names a runner as it was when asked, so `runners.remove` ends its grants on
    /// every origin and leaves another runner's alone.
    #[tokio::test]
    async fn removing_a_runner_ends_its_grants() {
        use super::super::permissions::GrantKey;
        let ctx = Arc::new(InMemoryRuntimeContext::new());
        ctx.register_deployment(A);
        let (core, _scope) = core(&ctx);
        let (gone, kept) = (
            GrantKey::new(A, None, "rnr_gone", "/w", "bypassPermissions"),
            GrantKey::new(A, None, "rnr_kept", "/w", "bypassPermissions"),
        );
        for grant in [&gone, &kept] {
            let generation = core.elevations.grant_generation(A, &grant.account, &grant.runner_id, "conv_1");
            assert!(core.elevations.grant(grant, "conv_1", Elevation::Bypass, generation));
        }
        let remove: InnerCommand = serde_json::from_value(serde_json::json!({
            "type": "runners.remove", "runnerId": "rnr_gone", "commandId": "cmd_1", "clientRequestId": "req_1",
            "conversationId": "-", "generation": 0, "issuedAtMs": 1, "expectedRevision": null,
        }))
        .expect("runners.remove");
        core.handle(A, remove, meta()).await;
        assert_eq!(core.elevations.level(&gone), Elevation::None);
        assert_eq!(core.elevations.level(&kept), Elevation::Bypass);
    }

    /// Second security review L2: a question answered while `runners.update` is writing the runner
    /// read its generation after the first end, so its yes would grant the edited runner; the end
    /// after the write takes it back.
    #[tokio::test]
    async fn a_yes_given_while_the_runner_is_written_grants_nothing() {
        use super::super::permissions::GrantKey;
        struct GrantsMeanwhile(std::sync::OnceLock<Arc<Elevations>>);
        impl CommandBackend for GrantsMeanwhile {
            fn run<'a>(&'a self, _request: BackendRequest) -> BackendFuture<'a, Result<serde_json::Value, String>> {
                Box::pin(async move {
                    let elevations = self.0.get().expect("elevations");
                    let grant = GrantKey::new(A, None, "rnr_edited", "/w", "bypassPermissions");
                    let generation = elevations.grant_generation(A, &grant.account, &grant.runner_id, "conv_1");
                    assert!(elevations.grant(&grant, "conv_1", Elevation::Bypass, generation), "a yes during the write");
                    Ok(serde_json::json!({}))
                })
            }
        }
        let ctx = Arc::new(InMemoryRuntimeContext::new());
        ctx.register_deployment(A);
        let scope = Arc::new(InMemoryScope::new());
        scope.approve_browser(A, BROWSER);
        let backend = Arc::new(GrantsMeanwhile(std::sync::OnceLock::new()));
        let core = CommandCore::new(ctx.clone() as Arc<dyn RuntimeContext>, scope as Arc<dyn ScopeCheck>, backend.clone());
        backend.0.set(Arc::clone(core.elevations())).ok();
        let update: InnerCommand = serde_json::from_value(serde_json::json!({
            "type": "runners.update", "runnerId": "rnr_edited", "commandId": "cmd_1",
            "runner": { "type": "ollama", "name": "x", "models": ["m"], "baseUrl": "http://localhost:11434/v1" },
            "clientRequestId": "req_1", "conversationId": "-", "generation": 0, "issuedAtMs": 1, "expectedRevision": null,
        }))
        .expect("runners.update");
        core.handle(A, update, meta()).await;
        assert_eq!(
            core.elevations.level(&GrantKey::new(A, None, "rnr_edited", "/w", "bypassPermissions")),
            Elevation::None
        );
    }

    /// The revision and the conversation's ownership gate a feature command as they gate a base one.
    #[tokio::test]
    async fn a_feature_command_passes_the_revision_and_scope_gates() {
        let ctx = Arc::new(InMemoryRuntimeContext::new());
        ctx.register_deployment(A);
        let (core, scope) = board_core(&ctx);
        conversation(&ctx, &scope);

        let stale = core.handle(A, card_move("cmd_1", Some(2)), meta()).await;
        assert_eq!(stale.rejected_code(), Some(reject::REVISION_CONFLICT));

        let stranger = CommandMeta { browser_key_id: "brw_someoneelse______".into(), device_id: "dev_x".into(), local: false };
        assert_eq!(core.handle(A, card_list("cmd_2"), stranger.clone()).await.rejected_code(), Some(reject::SCOPE));
        assert_eq!(core.handle(A, card_move("cmd_3", Some(3)), stranger).await.rejected_code(), Some(reject::SCOPE));

        // A conversation this origin does not own is the same refusal, and leaves no row behind.
        let IncomingCommand::Feature(mut foreign) = card_move("cmd_4", Some(3)) else { unreachable!() };
        foreign.conversation_id = "conv_2".parse().unwrap();
        let outcome = core.handle(A, IncomingCommand::Feature(foreign), meta()).await;
        assert_eq!(outcome.rejected_code(), Some(reject::SCOPE));
        assert!(core.events().events_after(A, "conv_2", 0, crate::runtime::outbox::CURSOR_START).unwrap().is_empty());
        assert!(ctx.ui_script().requests().is_empty(), "nothing was asked for a refused command");
    }

    /// A pause and an inactive lease refuse a feature command that starts work, and let a read
    /// through — the same line the base draws between a prompt and a stop.
    #[tokio::test]
    async fn a_pause_and_a_dead_lease_refuse_feature_work_but_not_a_feature_read() {
        struct Dead;
        impl LeaseGate for Dead {
            fn is_active(&self, _deployment_id: &str, _principal: Option<&str>) -> bool {
                false
            }
        }
        let ctx = Arc::new(InMemoryRuntimeContext::new());
        ctx.register_deployment(A);
        let pauses = Arc::new(PausedDeployments::new());
        let (core, scope) = board_core(&ctx);
        let core = core.with_pause_gate(pauses.clone());
        conversation(&ctx, &scope);

        pauses.set(A, true);
        assert_eq!(core.handle(A, card_move("cmd_1", Some(3)), meta()).await.rejected_code(), Some(reject::PAUSED));
        assert!(core.handle(A, card_list("cmd_2"), meta()).await.rejected_code().is_none());
        pauses.set(A, false);

        let (core, scope) = board_core(&ctx);
        scope.remember_conversation(A, "conv_1");
        let core = core.with_lease_gate(Arc::new(Dead));
        assert_eq!(
            core.handle(A, card_move("cmd_3", Some(3)), meta()).await.rejected_code(),
            Some(reject::LEASE_INACTIVE)
        );
        assert!(core.handle(A, card_list("cmd_4"), meta()).await.rejected_code().is_none());
        assert!(ctx.ui_script().requests().is_empty(), "refused before anything was asked");
    }

    // ---- a conversation the app's feature runs itself ----

    fn board_start(command_id: &str) -> IncomingCommand {
        IncomingCommand::decode(
            serde_json::json!({
                "type": "conversation.start", "commandId": command_id, "clientRequestId": "req_1",
                "conversationId": "conv_1", "generation": 1, "issuedAtMs": 1, "expectedRevision": null,
                "runnerId": "r_cli", "model": "", "mode": "",
                "context": { "kind": "board", "id": "board-1" },
            }),
            Some(&BOARD),
        )
        .expect("a start")
    }

    fn board_request(command: InnerCommand, feature: Option<&'static dyn FeatureProtocol>) -> BackendRequest {
        BackendRequest {
            deployment_id: A.into(),
            command,
            browser_key_id: BROWSER.into(),
            local: false,
            elevation: Elevation::None,
            feature,
            principal: Some("u_alice".into()),
        }
    }

    fn board_stop(command_id: &str) -> InnerCommand {
        serde_json::from_value(serde_json::json!({
            "type": "conversation.stop", "commandId": command_id, "clientRequestId": "req_1",
            "conversationId": "conv_1", "generation": 1, "issuedAtMs": 1, "expectedRevision": null,
            "reason": "user",
        }))
        .expect("a stop")
    }

    /// The core files a claimed start turn by turn whatever its runner, and marks it as the
    /// feature's in the same write (`StartMeta::run_by_feature`): the run path alone would let a
    /// build without the feature run it as a one-shot conversation.
    #[tokio::test]
    async fn a_claimed_start_is_marked_as_the_features_with_its_row() {
        let ctx = Arc::new(InMemoryRuntimeContext::new());
        ctx.register_deployment(A);
        let (core, _scope) = board_core(&ctx);
        let outcome = core.handle(A, board_start("cmd_1"), meta()).await;
        assert!(outcome.rejected_code().is_none(), "{:?}", outcome.response);
        let row = turns::read(ctx.as_ref(), A, "conv_1").unwrap().expect("the row");
        assert_eq!(row.run_path, super::super::oneshot::RUN_PATH_ONESHOT, "it takes the one-shot rules at the gate");
        let recorded = super::super::conversations::load_start(ctx.as_ref(), A, "conv_1").unwrap();
        assert!(recorded.run_by_feature, "marked as the feature's with the row");
    }

    /// The backend: a claimed start records what any start records — the account, the context — and
    /// launches nothing; a prompt records the user's line and reaches the feature with the text and
    /// the page's elevation; stop reaches it too. A conversation filed as the feature's in a build
    /// whose feature does not claim it is refused, never run by the base.
    #[tokio::test]
    async fn a_claimed_conversations_commands_reach_the_feature_and_launch_nothing() {
        let ctx = Arc::new(InMemoryRuntimeContext::new());
        ctx.register_deployment(A);
        let backend = RuntimeBackend::new(ctx.clone() as Arc<dyn RuntimeContext>);
        turns::create(
            ctx.as_ref(),
            &ConversationRow {
                deployment_id: A.into(),
                conversation_id: "conv_1".into(),
                run_path: super::super::oneshot::RUN_PATH_ONESHOT.into(),
                revision: 0,
                generation: 1,
            },
        )
        .unwrap();
        // The row's start record names its account, as the core files it (`turns::create_started`).
        let filed = super::super::conversations::StartMeta { principal: Some("u_alice".into()), ..Default::default() };
        super::super::conversations::save_start(ctx.as_ref(), A, "conv_1", &filed).unwrap();
        // Second security review L5: a start whose key acts as another account by now fails, and
        // the record keeps the account it was filed under.
        let IncomingCommand::Base(start) = board_start("cmd_0") else { unreachable!() };
        let moved = BackendRequest { principal: Some("u_bob".into()), ..board_request(start, Some(&BOARD)) };
        let refused = backend.run(moved).await.unwrap_err();
        assert!(refused.contains(reject::RUNTIME), "{refused}");
        let IncomingCommand::Base(start) = board_start("cmd_0") else { unreachable!() };
        let revoked = BackendRequest { principal: None, ..board_request(start, Some(&BOARD)) };
        assert!(backend.run(revoked).await.is_err(), "an approval gone by now is not the app's own account");
        assert_eq!(
            super::super::conversations::load_start(ctx.as_ref(), A, "conv_1").unwrap().principal.as_deref(),
            Some("u_alice")
        );
        let IncomingCommand::Base(start) = board_start("cmd_1") else { unreachable!() };
        let started = backend.run(board_request(start, Some(&BOARD))).await.expect("started");
        assert_eq!(started["call"], "Start");
        assert!(backend.session_for(A, "conv_1").is_none(), "no runner was launched");
        let recorded = super::super::conversations::load_start(ctx.as_ref(), A, "conv_1").unwrap();
        assert_eq!(recorded.principal.as_deref(), Some("u_alice"));
        assert_eq!(recorded.context.as_ref().map(|c| c.kind.as_str()), Some("board"));

        let answered = backend.run(board_request(prompt("cmd_2", Some(1)), Some(&BOARD))).await.expect("prompted");
        assert!(answered["call"].as_str().unwrap().starts_with("Prompt"), "{answered}");
        assert_eq!((answered["principal"].as_str(), answered["elevation"].as_str()), (Some("u_alice"), Some("None")));
        let events = EventLog::new(ctx.clone() as Arc<dyn RuntimeContext>)
            .events_after(A, "conv_1", 1, crate::runtime::outbox::CURSOR_START)
            .unwrap();
        assert!(events.iter().any(|e| e.kind == "conversation.delta"), "the question is written down");

        assert_eq!(backend.run(board_request(board_stop("cmd_3"), Some(&BOARD))).await.expect("stopped")["call"], "Stop");


        // Without the feature: refused, not handed to a runner.
        let refused = backend.run(board_request(board_stop("cmd_4"), None)).await.unwrap_err();
        assert!(refused.contains(reject::RUNTIME), "{refused}");
        let refused = backend.run(board_request(prompt("cmd_5", Some(1)), None)).await.unwrap_err();
        assert!(refused.contains(reject::RUNTIME), "{refused}");
        assert!(backend.session_for(A, "conv_1").is_none());

        // A removal: the feature stops what it launched first (second security review L4).
        let remove: InnerCommand = serde_json::from_value(serde_json::json!({
            "type": "conversation.remove", "commandId": "cmd_rmclaimedrmclaimedrmc", "clientRequestId": "req_1",
            "conversationId": "conv_1", "generation": 1, "issuedAtMs": 1, "expectedRevision": null,
        }))
        .expect("a remove");
        // (This backend has no one-shot coordinator, so the removal of the row itself fails here.)
        let _ = backend.run(board_request(remove, Some(&BOARD))).await;
        assert!(
            crate::runtime::feature_protocol::test_feature::CALLS
                .lock()
                .unwrap()
                .contains(&("cmd_rmclaimedrmclaimedrmc".to_string(), "Stop".to_string())),
            "the feature heard the removal as a stop"
        );
    }
}
