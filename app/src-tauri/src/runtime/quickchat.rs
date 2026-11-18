//! The quick-chat coordinator (RLY-3-6) — the model↔tool loop, moved into the app.
//!
//! `web/src/utils/agentLocalLoop.ts` ran this loop in the browser tab: ask the model, read one
//! JSON tool call out of its reply, call the tracker's `/agent/intents`, feed the result back,
//! stop on an answer. Everything about it was correct except *where* it ran — a closed tab took
//! the loop with it, and the run it had opened on the server stayed open with nothing driving it.
//!
//! So the control flow below is the same one, line for line where it can be, and the three things
//! that change are all consequences of the move:
//!
//! 1. **The tab is not the loop.** [`QuickChat::prompt`] spawns the turn and answers immediately;
//!    what the browser then sees are protocol events (§4). Closing the tab cancels nothing —
//!    only `conversation.interrupt` does.
//! 2. **The app holds the credential.** Every tracker call carries `ctx.account_token`, the
//!    credential of the account this conversation runs as, rather than a token forwarded from a
//!    page. The endpoints and bodies are the browser's (`/agent/run/open`, `/agent/intents`,
//!    `/agent/run/:id/close`, `/agent/runs/:id/approve|reject`).
//!
//!    **The account is the conversation's** (IST-75). Several accounts can be connected to one
//!    server, so the credential is resolved from `conversations::account_of` — the account of the
//!    browser that started it — and never from "whichever signed in last". Nothing here derives an
//!    account from the token's claims, so a claimless `itk_` grant is not a special case.
//! 3. **One screen, not every screen.** A `navigate_to` belongs to the tab that asked
//!    (design §5), so `conversation.prompt` carries a `browserTabId` and the app puts it back on
//!    [`InnerEvent::QuickNavigate`] as `targetTabId`. Every other tab ignores it.
//!
//! ## What is *not* here
//!
//! The safety ceiling. `agentLocalLoop` says it plainly — a client-side step cap is a courtesy
//! stop, and the server's per-run tool count is the one that holds. That is still true with the
//! loop in the app: the app is now the thing that might loop, so [`QuickConfig::max_steps`] is
//! the same courtesy, and `RUN_TOOL_LIMIT` from the server is what actually ends a runaway.
//!
//! ## Approvals
//!
//! A write the model asks for is executed by the server as a preview and held. The proposals come
//! back when the run closes, each becomes a `quick.proposal` event, and `quick.approve` applies
//! them — **with this app's own login**, not with anything the browser holds, because the browser
//! never had it. The first decision wins; the second is `permission_already_decided`, the same
//! code and the same rule as a permission prompt (§3.3). A claim is not an outcome, though: an
//! apply the tracker refused is released again, because a change that did not happen must not hold
//! the decision that would have made it.
//!
//! `start_issue_work` is the one approved change that does not finish on the server: it launches
//! work on this computer. It has its own command so that two tabs watching the same approval
//! cannot launch it twice — the dedupe is on the `commandId`, so two tabs that somehow send the
//! same command run one job, and two tabs that send different ones are two deliberate requests.
//!
//! What RLY-5-2 adds is the other half of "첫 응답만 적용하고 다른 탭에는 결정 상태를 전달한다"
//! (design §8): a decision was only ever answered to the tab that sent it, so the second tab kept
//! an approval box open for a change already applied and found out by pressing it. Every settled
//! proposal now records a [`InnerEvent::QuickDecided`] on the conversation — once when the decision
//! is applied, once more with a `jobId` when an approved launch actually runs — and the refusal path
//! records nothing, because the decision happened once.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use rand_core::{OsRng, RngCore};

use super::commands::coded_rejection;
use super::context::RuntimeContext;
use super::outbox::EventLog;
use super::protocol::{
    reject, ConversationDelta, Decision, InnerEvent, QuickDecided, QuickNavigate, QuickProposal,
    QuickToolResult, RuntimeErrorEvent, TurnEnded, TurnStarted,
};
use super::turns;

/// A future one of this module's traits returns. Same shape as `commands::BackendFuture` — one
/// boxed future does not justify pulling in `async-trait`.
pub type QuickFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// `runtime.error.code` for the courtesy stop. Named because the browser matches on it.
pub const CODE_STEP_CAP: &str = "quick_step_cap";
/// `runtime.error.code` — this app is not signed in to that server, so no tracker call can be made.
pub const CODE_NOT_SIGNED_IN: &str = "quick_not_signed_in";
/// `runtime.error.code` — the model could not be reached or refused.
pub const CODE_MODEL: &str = "quick_model_error";
/// `runtime.error.code` — the tracker refused the run itself (not one tool call).
pub const CODE_TRACKER: &str = "quick_tracker_error";
/// `command.rejected.code` — a `quick.*` command for a conversation that is not a quick chat.
pub const CODE_NOT_QUICK: &str = "quick_not_a_quick_conversation";
/// `command.rejected.code` — no such proposal under this `(deployment, conversation)`. One code
/// for "never existed" and "another conversation's", for the reason `workspace_not_found` is (D8).
pub const CODE_PROPOSAL_NOT_FOUND: &str = "quick_proposal_not_found";
/// `command.rejected.code` — `quick.start-issue-work` for a proposal nobody approved.
pub const CODE_NOT_APPROVED: &str = "quick_proposal_not_approved";

/// The ceilings one turn runs under.
#[derive(Debug, Clone, Copy)]
pub struct QuickConfig {
    /// Matches `agentLocalLoop`'s `MAX_STEPS`. A courtesy stop — see the module note.
    pub max_steps: usize,
    /// Stop once the model has produced this many characters of reply across the turn. `None`
    /// leaves it to the runner's own limits. Characters rather than tokens: the app does not
    /// tokenise, and a cap it cannot measure would be a number that never fires.
    pub max_reply_chars: Option<usize>,
    /// How long one model call may take before the turn is abandoned.
    pub model_timeout: Duration,
}

impl Default for QuickConfig {
    fn default() -> QuickConfig {
        QuickConfig {
            max_steps: 12,
            max_reply_chars: None,
            model_timeout: Duration::from_secs(300),
        }
    }
}

// ---------------------------------------------------------------------------
// The tracker server
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrackerApiError {
    /// Could not be asked. Says nothing about whether the call would have been allowed.
    Unreachable(String),
    /// Answered, and the answer was no. `code` is the server's `error.code` when it sent one.
    Refused { status: u16, code: Option<String>, message: String },
}

impl TrackerApiError {
    /// The one refusal the loop acts on rather than reports: the server's per-run tool ceiling.
    pub fn is_tool_limit(&self) -> bool {
        matches!(self, TrackerApiError::Refused { code: Some(code), .. } if code == "RUN_TOOL_LIMIT")
    }

    pub fn message(&self) -> String {
        match self {
            TrackerApiError::Unreachable(e) => e.clone(),
            TrackerApiError::Refused { message, .. } => message.clone(),
        }
    }
}

impl std::fmt::Display for TrackerApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message())
    }
}

/// One tool the run offers, as `/agent/run/open` describes it.
#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolSpec {
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// The server writes this one field in snake_case (`intentRunner.getToolDefinitions`), so the
    /// struct's camelCase renaming looked for `inputSchema`, found nothing and left it `null` —
    /// every tool reached the model as `입력 스키마: null` and it had to guess the arguments.
    /// The alias keeps a camelCase spelling working if the server ever changes its mind.
    #[serde(default, rename = "input_schema", alias = "inputSchema")]
    pub input_schema: serde_json::Value,
}

/// What `/agent/run/open` answers.
#[derive(Debug, Clone, Default, PartialEq, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenedRun {
    #[serde(default)]
    pub run_id: Option<String>,
    #[serde(default)]
    pub system_prompt: String,
    #[serde(default)]
    pub tools: Vec<ToolSpec>,
}

/// One held write, as `/agent/run/:id/close` hands it back.
#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProposalRecord {
    pub tool: String,
    #[serde(default)]
    pub input: serde_json::Value,
    #[serde(default)]
    pub preview: serde_json::Value,
}

/// One change the server applied on approval.
#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppliedChange {
    pub tool: String,
    #[serde(default)]
    pub result: serde_json::Value,
}

/// What every tracker call carries: which server, and the login this app made to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackerAuth {
    pub deployment_id: String,
    /// The credential from `ctx.account_token`, for the conversation's account. Never an event
    /// field, never a log line.
    pub token: String,
    pub org_id: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct OpenRunRequest {
    pub auth: TrackerAuth,
    pub question: String,
    pub context: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq)]
pub struct IntentRequest {
    pub auth: TrackerAuth,
    pub intent: String,
    pub params: serde_json::Value,
    pub run_id: Option<String>,
    /// Derived from the command and the step number, so a retry of the same step is the same
    /// call rather than a second one (`api/src/middleware/idempotencyMiddleware.js`).
    pub idempotency_key: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct IntentOutcome {
    pub result: serde_json::Value,
    /// The server ran the write as a preview and is holding it. Its decision, not the caller's.
    pub awaiting_approval: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CloseRunRequest {
    pub auth: TrackerAuth,
    pub run_id: String,
    pub answer: String,
    pub steps: Vec<StepRecord>,
    /// `answer` | `max_steps` | `server_limit` | `interrupted`.
    pub stopped_by: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StepRecord {
    pub tool: String,
    pub input: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ApplyRequest {
    pub auth: TrackerAuth,
    pub run_id: String,
    pub decision: Decision,
    pub reason: Option<String>,
    pub idempotency_key: String,
}

/// The tracker calls a quick chat makes. A trait so the loop can be tested without a server, and
/// so the one HTTP implementation stays the only place a token meets a URL.
pub trait TrackerApi: Send + Sync {
    fn open_run<'a>(&'a self, request: OpenRunRequest) -> QuickFuture<'a, Result<OpenedRun, TrackerApiError>>;
    fn call_intent<'a>(&'a self, request: IntentRequest) -> QuickFuture<'a, Result<IntentOutcome, TrackerApiError>>;
    fn close_run<'a>(&'a self, request: CloseRunRequest) -> QuickFuture<'a, Result<Vec<ProposalRecord>, TrackerApiError>>;
    /// `approve` or `reject`, decided by [`ApplyRequest::decision`].
    fn apply_run<'a>(&'a self, request: ApplyRequest) -> QuickFuture<'a, Result<Vec<AppliedChange>, TrackerApiError>>;
}

// ---------------------------------------------------------------------------
// The model
// ---------------------------------------------------------------------------

/// What the loop hands the model for one step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelTurn {
    pub deployment_id: String,
    pub conversation_id: String,
    pub runner_id: String,
    pub model: String,
    pub mode: String,
    /// Step 0 carries the system preamble and the tool catalogue; every later step carries a tool
    /// result. Same arrangement as `agentLocalLoop`: the CLI session holds the preamble, so it is
    /// paid once per conversation rather than once per turn.
    pub prompt: String,
    pub step: usize,
    /// The directory the runner works in (IST-6): the checkout of the workspace or the folder the
    /// conversation was started with, already resolved on this side. `None` is the app's default.
    pub cwd: Option<String>,
    /// IST-111 — the conversation's thinking effort, from its start record. `None` is the runner's
    /// own default. Read when the resident session is started; a pick made while it lives reaches it
    /// through `conversation.set-effort`.
    pub effort: Option<String>,
}

/// One prompt in, one assistant reply out.
///
/// The loop does not care which transport answered — a resident CLI session or an HTTP endpoint —
/// which is the same split `agentLocalLoop`'s `send` had, for the same reason.
pub trait ModelRunner: Send + Sync {
    fn send<'a>(&'a self, turn: ModelTurn) -> QuickFuture<'a, Result<String, String>>;
    /// Stops whatever the runner has in flight for this conversation. Best effort: the loop's own
    /// cancellation flag is what guarantees the turn ends.
    fn interrupt<'a>(&'a self, deployment_id: String, conversation_id: String) -> QuickFuture<'a, ()>;
}

// ---------------------------------------------------------------------------
// Launching approved issue work
// ---------------------------------------------------------------------------

/// What an approved `start_issue_work` asks this computer to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueWorkSpec {
    pub deployment_id: String,
    pub issue_code: String,
    pub project_prefix: String,
    pub runner_id: String,
    pub model: String,
    /// The opening brief. Built from the directive the server applied — never from a path.
    pub brief: String,
}

/// What one `quick.start-issue-work` launched. One job for `start_issue_work`, one per issue for
/// `start_issues_work` (never empty — a batch that started nothing is an error).
struct Launched {
    job_ids: Vec<String>,
    /// `{ issueCode, error }` per issue that did not start, the server's refusals included.
    failed: Vec<serde_json::Value>,
}

/// Where `quick.start-issue-work` ends up. A trait for the same reason [`TrackerApi`] is one: a
/// test about "one job, not two" must not spawn a CLI to prove it.
pub trait JobDispatcher: Send + Sync {
    fn dispatch<'a>(&'a self, spec: IssueWorkSpec) -> QuickFuture<'a, Result<String, String>>;
}

// ---------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------

/// One proposal this app is holding for a decision.
#[derive(Debug, Clone)]
struct HeldProposal {
    run_id: String,
    /// Position within the run, as `/close` listed it. The server applies a run's proposals in
    /// this order, so it is what pairs an applied result with its proposal.
    index: usize,
    tool: String,
    input: serde_json::Value,
    /// `None` until a decision lands. First one wins (§3.3).
    decision: Option<Decision>,
    /// What the server said it did, once approved. `start_issue_work` reads its directive from
    /// here rather than from the preview: the preview predicted an issue code, this one has it.
    applied: Option<serde_json::Value>,
}

#[derive(Default)]
struct ConversationState {
    /// Set by `conversation.interrupt`. The loop reads it between every step and on both sides of
    /// the model call, exactly as the browser store's `cancelRequested` did.
    cancel: Arc<AtomicBool>,
    running: bool,
    proposals: HashMap<String, HeldProposal>,
}

/// The coordinator. One per app; every conversation of every server runs through it (D8: the key
/// is the `(deployment, conversation)` pair).
pub struct QuickChat {
    ctx: Arc<dyn RuntimeContext>,
    log: EventLog,
    api: Arc<dyn TrackerApi>,
    model: Arc<dyn ModelRunner>,
    jobs: Arc<dyn JobDispatcher>,
    config: QuickConfig,
    state: Mutex<HashMap<(String, String), ConversationState>>,
    /// `(deployment, commandId)` of every `quick.start-issue-work` already carried out, with the
    /// job it produced. This is what makes "동일한 명령 ID로 한 번만" true even when two tabs are
    /// watching the same approval.
    dispatched: Mutex<HashMap<(String, String), String>>,
    /// Commands seen but not finished, so two tabs racing the same id cannot both dispatch.
    in_flight: Mutex<HashSet<(String, String)>>,
}

/// What `conversation.prompt` carries into a quick conversation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptInput {
    pub command_id: String,
    pub text: String,
    /// The tab that asked (design §5). `None` from a caller that did not say, and then a
    /// `navigate_to` reaches nobody — which is the safe direction: moving every open tab because
    /// one of them asked a question is worse than moving none.
    pub browser_tab_id: Option<String>,
}

impl QuickChat {
    pub fn new(
        ctx: Arc<dyn RuntimeContext>,
        api: Arc<dyn TrackerApi>,
        model: Arc<dyn ModelRunner>,
        jobs: Arc<dyn JobDispatcher>,
    ) -> QuickChat {
        QuickChat::with_config(ctx, api, model, jobs, QuickConfig::default())
    }

    pub fn with_config(
        ctx: Arc<dyn RuntimeContext>,
        api: Arc<dyn TrackerApi>,
        model: Arc<dyn ModelRunner>,
        jobs: Arc<dyn JobDispatcher>,
        config: QuickConfig,
    ) -> QuickChat {
        QuickChat {
            log: EventLog::new(Arc::clone(&ctx)),
            ctx,
            api,
            model,
            jobs,
            config,
            state: Mutex::new(HashMap::new()),
            dispatched: Mutex::new(HashMap::new()),
            in_flight: Mutex::new(HashSet::new()),
        }
    }

    /// Whether a turn of this conversation is in flight. For `wait_for_idle` and for the tests.
    pub fn is_running(&self, deployment_id: &str, conversation_id: &str) -> bool {
        self.state
            .lock()
            .expect("quickchat lock")
            .get(&key(deployment_id, conversation_id))
            .is_some_and(|s| s.running)
    }

    /// Blocks until the conversation has no turn in flight, or the deadline passes.
    ///
    /// The loop runs as its own task — that is the whole point of the ticket — so a caller that
    /// needs the turn's events (a test, a shutdown) has to be able to wait for it.
    pub async fn wait_for_idle(&self, deployment_id: &str, conversation_id: &str, timeout: Duration) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        while std::time::Instant::now() < deadline {
            if !self.is_running(deployment_id, conversation_id) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        !self.is_running(deployment_id, conversation_id)
    }

    /// Starts a turn and answers at once (§4.2: accepted is not completed).
    ///
    /// Deliberately not awaited: a turn is minutes of model calls and tool round trips, and the
    /// command that started it is answered over one loopback request. Holding that request open
    /// would make the browser's timeout the loop's lifetime, which is the arrangement this ticket
    /// exists to end.
    pub fn prompt(
        self: &Arc<Self>,
        deployment_id: &str,
        conversation_id: &str,
        input: PromptInput,
    ) -> Result<serde_json::Value, String> {
        let turn_id = self.start_turn(deployment_id, conversation_id, input, false)?;
        Ok(serde_json::json!({ "accepted": true, "turnId": turn_id }))
    }

    /// Claims the conversation and spawns one turn of the loop. `synthetic` marks a turn this app
    /// started itself (the report after an approval) rather than one the user typed: its text goes
    /// to the model as-is instead of as a `[user]` line.
    fn start_turn(
        self: &Arc<Self>,
        deployment_id: &str,
        conversation_id: &str,
        input: PromptInput,
        synthetic: bool,
    ) -> Result<String, String> {
        let turn_id = new_id("turn_");
        let cancel = {
            let mut state = self.state.lock().expect("quickchat lock");
            let entry = state.entry(key(deployment_id, conversation_id)).or_default();
            if entry.running {
                return Err(coded_rejection(
                    reject::PREEMPTED,
                    "이 대화의 이전 질문이 아직 끝나지 않았습니다.",
                ));
            }
            entry.running = true;
            // A fresh flag per turn: an interrupt of the previous turn must not cancel this one.
            entry.cancel = Arc::new(AtomicBool::new(false));
            Arc::clone(&entry.cancel)
        };

        let me = Arc::clone(self);
        let deployment = deployment_id.to_string();
        let conversation = conversation_id.to_string();
        let started = turn_id.clone();
        tokio::spawn(async move {
            me.clone()
                .run_turn(&deployment, &conversation, input, &started, cancel, synthetic)
                .await;
            if let Some(entry) = me
                .state
                .lock()
                .expect("quickchat lock")
                .get_mut(&key(&deployment, &conversation))
            {
                entry.running = false;
            }
        });

        Ok(turn_id)
    }

    /// Awaits one model call under [`QuickConfig::model_timeout`], not counting the time a
    /// permission prompt of this conversation waits on the user (IST-22).
    ///
    /// A CLI that asked a question is blocked until it is answered, and a prompt no longer expires.
    /// Timing out here would end the turn while the question is still on screen — the late answer
    /// would then resume a CLI whose reply nobody reads, and the next message would queue behind it.
    /// So when the limit passes with a prompt open, the clock starts again. `None` is the timeout.
    async fn within_model_timeout<T>(
        &self,
        deployment_id: &str,
        conversation_id: &str,
        reply: impl Future<Output = T>,
    ) -> Option<T> {
        let permissions = super::permissions::PermissionTable::new(Arc::clone(&self.ctx));
        let mut reply = std::pin::pin!(reply);
        loop {
            match tokio::time::timeout(self.config.model_timeout, &mut reply).await {
                Ok(value) => return Some(value),
                Err(_) => {
                    let waiting = permissions
                        .pending(deployment_id, conversation_id)
                        .is_ok_and(|open| !open.is_empty());
                    if !waiting {
                        return None;
                    }
                }
            }
        }
    }

    /// Ends the turn in flight. The runner is interrupted and the loop stops at its next check —
    /// the same two halves the browser store had, now on this side of the wire.
    pub async fn interrupt(&self, deployment_id: &str, conversation_id: &str) -> Result<serde_json::Value, String> {
        let cancel = self
            .state
            .lock()
            .expect("quickchat lock")
            .get(&key(deployment_id, conversation_id))
            .map(|s| Arc::clone(&s.cancel));
        let Some(cancel) = cancel else {
            return Ok(serde_json::json!({ "interrupted": false }));
        };
        cancel.store(true, Ordering::SeqCst);
        self.model
            .interrupt(deployment_id.to_string(), conversation_id.to_string())
            .await;
        Ok(serde_json::json!({ "interrupted": true }))
    }

    /// Applies a held proposal with **this app's** login, or refuses it.
    ///
    /// The claim is taken before the server is called, so two tabs answering at once cannot both
    /// reach `/approve`: the second reads a decision already recorded and is refused with the same
    /// code a second permission answer gets (§3.3).
    ///
    /// The claim is on **this proposal**, not on its run. The server still applies the whole run —
    /// that is what `/agent/runs/:id/approve` does — so on success every proposal it reports as
    /// applied is settled too, paired by position (the server applies them in `/close` order). A
    /// sibling the server did not report stays answerable.
    ///
    /// An approval that applied something is followed by one more turn of the loop whose prompt is
    /// the applied results, so the model can report what was done rather than stopping at the
    /// preview it last saw ("아직 적용되지 않았다"). That turn is an ordinary turn — `turn.started`,
    /// deltas, `turn.ended`, its own server run, tools allowed. The protocol has no way to mark a
    /// turn as app-started rather than user-typed, and no user-message event exists to suppress: a
    /// browser draws the question row from its own `ask()`, so this turn arrives in every tab as a
    /// turn no tab asked (the foreign-turn row), never as text the user wrote.
    ///
    /// `tab_id` is the tab that pressed the button, echoed on `quick.decided` (RLY-5-2) so the
    /// other tabs can tell somebody else's decision from their own answer landing. `None` from a
    /// caller that did not say — the event still goes out, because the tabs that have to hear it
    /// are exactly the ones that did not send this command.
    ///
    /// **Only a successful apply settles the proposal.** The claim is taken first because that is
    /// what makes two tabs one decision, but a claim is not an outcome: when the tracker refuses or
    /// the login is gone, the run was *not* applied, and leaving the claim standing would leave
    /// every tab holding a box whose only possible answer is `permission_already_decided` — a
    /// change that never happened, unretryable, with the refusal visible only to whoever pressed
    /// the button. So the claim is released and the failure is recorded as a
    /// `quick.tool-result { ok: false }` for every tab to read, and the next press is a real
    /// attempt again.
    pub async fn approve(
        self: &Arc<Self>,
        deployment_id: &str,
        conversation_id: &str,
        proposal_id: &str,
        decision: Decision,
        tab_id: Option<&str>,
    ) -> Result<serde_json::Value, String> {
        let (run_id, tool) = {
            let mut state = self.state.lock().expect("quickchat lock");
            let entry = state
                .get_mut(&key(deployment_id, conversation_id))
                .ok_or_else(not_found)?;
            let held = entry.proposals.get_mut(proposal_id).ok_or_else(not_found)?;
            if held.decision.is_some() {
                return Err(coded_rejection(
                    reject::PERMISSION_ALREADY_DECIDED,
                    "이 제안은 이미 다른 화면에서 처리되었습니다.",
                ));
            }
            held.decision = Some(decision);
            (held.run_id.clone(), held.tool.clone())
        };

        // Both failures below are "the run was not applied", so both undo the claim. The login is
        // read after the claim rather than before it for the same reason the apply is: a second tab
        // must be refused from the moment the first one is acting, and a refusal that changes
        // nothing has to leave nothing changed.
        let applied = match self
            .apply(deployment_id, conversation_id, proposal_id, &run_id, decision)
            .await
        {
            Ok(applied) => applied,
            Err(message) => {
                self.release(deployment_id, conversation_id, &run_id, Some(proposal_id));
                self.tool_error(deployment_id, conversation_id, proposal_id, &tool, &message);
                return Err(coded_rejection(CODE_TRACKER, message));
            }
        };

        // Settle what the server reports it did. `applied_ids[i]` is the proposal `applied[i]`
        // belongs to — by position, and only when the tool agrees, so two held writes of the same
        // tool each get their own result instead of both getting the last one.
        let applied_ids: Vec<Option<String>> = {
            let mut state = self.state.lock().expect("quickchat lock");
            match state.get_mut(&key(deployment_id, conversation_id)) {
                None => vec![None; applied.len()],
                Some(entry) => {
                    let mut run: Vec<(&String, &mut HeldProposal)> = entry
                        .proposals
                        .iter_mut()
                        .filter(|(_, p)| p.run_id == run_id)
                        .collect();
                    run.sort_by_key(|(_, p)| p.index);
                    if decision == Decision::Deny {
                        // `/reject` ends the whole run; nothing of it can be applied any more.
                        for (_, held) in run.iter_mut() {
                            held.decision = Some(Decision::Deny);
                        }
                    }
                    applied
                        .iter()
                        .enumerate()
                        .map(|(i, change)| match run.get_mut(i) {
                            Some((id, held)) if held.tool == change.tool => {
                                held.decision = Some(decision);
                                held.applied = Some(change.result.clone());
                                Some((*id).clone())
                            }
                            _ => None,
                        })
                        .collect()
                }
            }
        };

        // RLY-5-2. The decision itself, once, on the conversation every tab is subscribed to.
        //
        // Recorded here rather than next to the claim so that it says what *happened*: a claim the
        // server then refuses would otherwise have told the other tabs a change had been applied
        // that was not. The refused second answer returns above and records nothing — one decision,
        // one event.
        self.record(
            deployment_id,
            conversation_id,
            InnerEvent::QuickDecided(QuickDecided {
                conversation_id: conversation_id.to_string(),
                generation: 0,
                seq: 0,
                emitted_at_ms: 0,
                proposal_id: proposal_id.to_string(),
                decision,
                decided_by_tab_id: non_empty(tab_id.unwrap_or_default().to_string()),
                job_id: None,
            }),
        );

        // Both tabs learn what happened from the stream rather than from their own request — the
        // one that did not press the button has to see the outcome too.
        for (change, id) in applied.iter().zip(&applied_ids) {
            self.record(
                deployment_id,
                conversation_id,
                InnerEvent::QuickToolResult(QuickToolResult {
                    conversation_id: conversation_id.to_string(),
                    generation: 0,
                    seq: 0,
                    emitted_at_ms: 0,
                    tool_call_id: id.as_deref().unwrap_or(proposal_id).to_string(),
                    ok: true,
                    summary: applied_summary(&change.tool),
                }),
            );
        }

        if decision == Decision::Allow && !applied.is_empty() {
            let followup = PromptInput {
                command_id: new_id("cmd_"),
                text: applied_prompt(&applied),
                // The tab that approved is the one a `navigate_to` in the report may move.
                browser_tab_id: tab_id.map(str::to_string),
            };
            if let Err(e) = self.start_turn(deployment_id, conversation_id, followup, true) {
                // Another turn already holds the conversation; the change is applied either way.
                eprintln!("[relay] quick chat completion report not started: {e}");
            }
        }

        Ok(serde_json::json!({
            "decision": decision,
            "applied": applied.iter().map(|c| c.tool.clone()).collect::<Vec<_>>(),
        }))
    }

    /// The apply itself: the login, then `/agent/runs/:id/approve`. Its error is the tracker's own
    /// message, not a coded rejection — the caller needs the bare text for the event summary.
    async fn apply(
        &self,
        deployment_id: &str,
        conversation_id: &str,
        proposal_id: &str,
        run_id: &str,
        decision: Decision,
    ) -> Result<Vec<AppliedChange>, String> {
        let auth = self.auth(deployment_id, conversation_id)?;
        self.api
            .apply_run(ApplyRequest {
                auth,
                run_id: run_id.to_string(),
                decision,
                reason: None,
                // The decision is taken once; a resend of the same command must not apply twice.
                idempotency_key: format!("quick-apply-{proposal_id}"),
            })
            .await
            .map_err(|e| e.message())
    }

    /// Puts proposals of a run back to undecided, after an apply or a launch that did not happen —
    /// just `only` when given, else every proposal of the run.
    fn release(&self, deployment_id: &str, conversation_id: &str, run_id: &str, only: Option<&str>) {
        let mut state = self.state.lock().expect("quickchat lock");
        let Some(entry) = state.get_mut(&key(deployment_id, conversation_id)) else {
            return;
        };
        for (id, held) in entry.proposals.iter_mut() {
            if held.run_id == run_id && only.is_none_or(|only| only == id) {
                held.decision = None;
            }
        }
    }

    /// Launches the work an approved `start_issue_work` describes — once per `commandId`.
    ///
    /// A launch that really happened is recorded as a second `quick.decided`, this one carrying the
    /// `jobId` (RLY-5-2): the other tab has to stop offering a button that would do nothing but
    /// read back "duplicate". A duplicate records nothing, so the count of events equals the count
    /// of jobs.
    pub async fn start_issue_work(
        &self,
        deployment_id: &str,
        conversation_id: &str,
        proposal_id: &str,
        command_id: &str,
        tab_id: Option<&str>,
    ) -> Result<serde_json::Value, String> {
        let dedupe_key = key(deployment_id, command_id);
        if let Some(job_id) = self.dispatched.lock().expect("quickchat lock").get(&dedupe_key) {
            return Ok(serde_json::json!({ "jobId": job_id, "duplicate": true }));
        }
        if !self
            .in_flight
            .lock()
            .expect("quickchat lock")
            .insert(dedupe_key.clone())
        {
            // Another tab's copy of the same command is mid-dispatch. Answering "duplicate" is the
            // §3.4 answer for a command already being executed.
            return Ok(serde_json::json!({ "jobId": serde_json::Value::Null, "duplicate": true }));
        }

        let outcome = self
            .dispatch_issue_work(deployment_id, conversation_id, proposal_id)
            .await;
        self.in_flight.lock().expect("quickchat lock").remove(&dedupe_key);
        let launched = outcome?;
        // A batch records its first job: the event only has to tell the other tabs the launch
        // happened, and the command result below carries every job.
        let job_id = launched.job_ids[0].clone();
        self.dispatched
            .lock()
            .expect("quickchat lock")
            .insert(dedupe_key, job_id.clone());
        self.record(
            deployment_id,
            conversation_id,
            InnerEvent::QuickDecided(QuickDecided {
                conversation_id: conversation_id.to_string(),
                generation: 0,
                seq: 0,
                emitted_at_ms: 0,
                proposal_id: proposal_id.to_string(),
                // The launch is the approval being carried out, so it says `allow` rather than
                // inventing a third decision word for it.
                decision: Decision::Allow,
                decided_by_tab_id: non_empty(tab_id.unwrap_or_default().to_string()),
                job_id: Some(job_id.clone()),
            }),
        );
        Ok(serde_json::json!({
            "jobId": job_id,
            "jobIds": launched.job_ids,
            "failed": launched.failed,
            "duplicate": false,
        }))
    }

    async fn dispatch_issue_work(
        &self,
        deployment_id: &str,
        conversation_id: &str,
        proposal_id: &str,
    ) -> Result<Launched, String> {
        let (directive, tool, run_id) = {
            let state = self.state.lock().expect("quickchat lock");
            let entry = state.get(&key(deployment_id, conversation_id)).ok_or_else(not_found)?;
            let held = entry.proposals.get(proposal_id).ok_or_else(not_found)?;
            if held.decision != Some(Decision::Allow) {
                return Err(coded_rejection(
                    CODE_NOT_APPROVED,
                    "승인되지 않은 제안은 실행할 수 없습니다.",
                ));
            }
            (
                held.applied.clone().unwrap_or_else(|| held.input.clone()),
                held.tool.clone(),
                held.run_id.clone(),
            )
        };
        let launched = self
            .launch(deployment_id, conversation_id, &tool, &directive)
            .await;
        if launched.is_err() {
            // Same rule as a refused apply: a launch that did not happen must not hold the decision.
            // The browser retries by approving again (the first proposal of the run) and then
            // launching, so the whole run is released; the repeated `/approve` carries the same
            // idempotency key and is answered from the server's record rather than applied twice.
            self.release(deployment_id, conversation_id, &run_id, None);
        }
        launched
    }

    /// The launch half of [`Self::dispatch_issue_work`], once the approval has been checked.
    async fn launch(
        &self,
        deployment_id: &str,
        conversation_id: &str,
        tool: &str,
        directive: &serde_json::Value,
    ) -> Result<Launched, String> {
        match tool {
            "start_issue_work" => {
                let job_id = self.dispatch_one(deployment_id, conversation_id, directive).await?;
                Ok(Launched { job_ids: vec![job_id], failed: Vec::new() })
            }
            // IST-19. One job per issue the server resolved; an issue that fails here does not stop
            // the rest, and the ones the server already refused travel back with ours.
            "start_issues_work" => {
                let mut failed = directive
                    .get("failed")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();
                let started = directive
                    .get("started")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();
                let mut job_ids = Vec::new();
                for one in &started {
                    match self.dispatch_one(deployment_id, conversation_id, one).await {
                        Ok(job_id) => job_ids.push(job_id),
                        Err(error) => failed.push(serde_json::json!({
                            "issueCode": string_at(one, "issueCode"),
                            "error": error,
                        })),
                    }
                }
                if job_ids.is_empty() {
                    return Err(coded_rejection(
                        CODE_PROPOSAL_NOT_FOUND,
                        "시작할 수 있는 이슈가 없습니다.",
                    ));
                }
                Ok(Launched { job_ids, failed })
            }
            _ => Err(coded_rejection(
                CODE_PROPOSAL_NOT_FOUND,
                "이 제안은 작업 시작 제안이 아닙니다.",
            )),
        }
    }

    /// One issue's directive as one job.
    async fn dispatch_one(
        &self,
        deployment_id: &str,
        conversation_id: &str,
        directive: &serde_json::Value,
    ) -> Result<String, String> {
        let start = self.start_meta(deployment_id, conversation_id);
        let issue_code = string_at(directive, "issueCode");
        if issue_code.is_empty() {
            return Err(coded_rejection(CODE_PROPOSAL_NOT_FOUND, "이슈 코드가 없습니다."));
        }
        let prefix = {
            let named = string_at(directive, "projectPrefix");
            if named.is_empty() {
                issue_code.split('-').next().unwrap_or_default().to_string()
            } else {
                named
            }
        };
        let model = {
            let named = string_at(directive, "model");
            if named.is_empty() { start.model.clone() } else { named }
        };

        self.jobs
            .dispatch(IssueWorkSpec {
                deployment_id: deployment_id.to_string(),
                issue_code: issue_code.clone(),
                project_prefix: prefix,
                runner_id: start.runner_id.clone(),
                model,
                brief: issue_brief(directive, &issue_code),
            })
            .await
    }

    // ---- the loop ----

    async fn run_turn(
        self: Arc<Self>,
        deployment_id: &str,
        conversation_id: &str,
        input: PromptInput,
        turn_id: &str,
        cancel: Arc<AtomicBool>,
        synthetic: bool,
    ) {
        let revision = self.revision(deployment_id, conversation_id);
        self.record(
            deployment_id,
            conversation_id,
            InnerEvent::TurnStarted(TurnStarted {
                conversation_id: conversation_id.to_string(),
                generation: 0,
                seq: 0,
                emitted_at_ms: 0,
                turn_id: turn_id.to_string(),
                command_id: input.command_id.clone(),
                role: "assistant".into(),
                revision,
            }),
        );

        let outcome = self
            .drive(deployment_id, conversation_id, &input, turn_id, &cancel, synthetic)
            .await;

        self.record(
            deployment_id,
            conversation_id,
            InnerEvent::TurnEnded(TurnEnded {
                conversation_id: conversation_id.to_string(),
                generation: 0,
                seq: 0,
                emitted_at_ms: 0,
                turn_id: turn_id.to_string(),
                command_id: input.command_id,
                outcome: outcome.into(),
                revision: self.revision(deployment_id, conversation_id),
                usage: None,
            }),
        );
    }

    /// The loop itself. Returns §4.2's `turn.ended.outcome`.
    async fn drive(
        &self,
        deployment_id: &str,
        conversation_id: &str,
        input: &PromptInput,
        turn_id: &str,
        cancel: &AtomicBool,
        synthetic: bool,
    ) -> &'static str {
        let Some(auth) = self.auth(deployment_id, conversation_id).ok() else {
            self.fail(
                deployment_id,
                conversation_id,
                &input.command_id,
                CODE_NOT_SIGNED_IN,
                "이 서버에 로그인되어 있지 않아 빠른대화를 실행할 수 없습니다.",
            );
            return "failed";
        };
        let start = self.start_meta(deployment_id, conversation_id);
        let cwd = match self.working_dir(deployment_id, &start.workspace_id).await {
            Ok(cwd) => cwd,
            Err((code, message)) => {
                self.fail(deployment_id, conversation_id, &input.command_id, code, &message);
                return "failed";
            }
        };
        // The project the conversation works in, by prefix — the server reads `projectId` as an id
        // or a prefix, and a `wks_`/`fld_` id means nothing to it.
        let project = super::workspaces::resolve(self.ctx.as_ref(), deployment_id, &start.workspace_id)
            .ok()
            .map(|w| w.project_prefix);

        let opened = match self
            .api
            .open_run(OpenRunRequest {
                auth: auth.clone(),
                question: input.text.clone(),
                context: serde_json::json!({ "projectId": project }),
            })
            .await
        {
            Ok(opened) => opened,
            Err(e) => {
                self.fail(deployment_id, conversation_id, &input.command_id, CODE_TRACKER, &e.message());
                return "failed";
            }
        };

        let mut prompt = if synthetic {
            opening_prompt(&opened, &input.text)
        } else {
            opening_prompt(&opened, &format!("[user] {}", input.text))
        };
        let mut steps: Vec<StepRecord> = Vec::new();
        let mut notes: Vec<String> = Vec::new();
        let mut produced = 0usize;

        for step in 0..self.config.max_steps {
            if cancel.load(Ordering::SeqCst) {
                self.close(&auth, &opened, String::new(), &steps, "interrupted").await;
                return "interrupted";
            }

            let reply = match self
                .within_model_timeout(
                    deployment_id,
                    conversation_id,
                    self.model.send(ModelTurn {
                    deployment_id: deployment_id.to_string(),
                    conversation_id: conversation_id.to_string(),
                    runner_id: start.runner_id.clone(),
                    model: start.model.clone(),
                    mode: start.mode.clone(),
                    prompt: prompt.clone(),
                    step,
                    cwd: cwd.clone(),
                    effort: start.effort.clone(),
                    }),
                )
                .await
            {
                Some(Ok(reply)) => reply,
                Some(Err(e)) => {
                    self.fail(deployment_id, conversation_id, &input.command_id, CODE_MODEL, &e);
                    self.close(&auth, &opened, String::new(), &steps, "failed").await;
                    return "failed";
                }
                None => {
                    self.fail(
                        deployment_id,
                        conversation_id,
                        &input.command_id,
                        CODE_MODEL,
                        "모델이 제한 시간 안에 응답하지 않았습니다.",
                    );
                    self.close(&auth, &opened, String::new(), &steps, "failed").await;
                    return "failed";
                }
            };
            // Checked on both sides of the wait: a cancel that lands mid-reply is honoured before
            // the reply is parsed into another tool call.
            if cancel.load(Ordering::SeqCst) {
                self.close(&auth, &opened, String::new(), &steps, "interrupted").await;
                return "interrupted";
            }
            produced += reply.chars().count();

            let call = parse_tool_call(&reply);
            let Some(call) = call else {
                // Notes are what the model said on the way here; prepended rather than dropped.
                let mut answer = notes.clone();
                let text = strip_tool_json(&reply);
                if !text.is_empty() {
                    answer.push(text);
                }
                let answer = answer.join("\n\n");
                self.delta(deployment_id, conversation_id, turn_id, &answer);
                let proposals = self.close(&auth, &opened, answer, &steps, "answer").await;
                self.publish_proposals(deployment_id, conversation_id, &opened, proposals);
                return "completed";
            };

            if !call.prose.is_empty() {
                let prose = strip_tool_json(&call.prose);
                if !prose.is_empty() {
                    self.delta(deployment_id, conversation_id, turn_id, &prose);
                    notes.push(prose);
                }
            }

            steps.push(StepRecord {
                tool: call.tool.clone(),
                input: call.input.clone(),
            });
            let tool_call_id = new_id("tcl_");
            let outcome = self
                .api
                .call_intent(IntentRequest {
                    auth: auth.clone(),
                    intent: call.tool.clone(),
                    params: call.input.clone(),
                    run_id: opened.run_id.clone(),
                    idempotency_key: format!("quick-{}-{step}", input.command_id),
                })
                .await;

            match outcome {
                Ok(outcome) => {
                    self.tool_result(deployment_id, conversation_id, &tool_call_id, true, &call.tool, &outcome);
                    if call.tool == "navigate_to" {
                        self.navigate(deployment_id, conversation_id, input.browser_tab_id.as_deref(), &outcome.result);
                    }
                    prompt = if outcome.awaiting_approval {
                        // Said in as many words, as the browser loop said it: a preview changed
                        // nothing, so the model reports what it proposed rather than what it did.
                        format!(
                            "[tool_result · 미리보기] 아직 적용되지 않았다. 사용자가 승인해야 반영된다. {}",
                            outcome.result
                        )
                    } else {
                        format!("[tool_result] {}", outcome.result)
                    };
                }
                Err(e) if e.is_tool_limit() => {
                    self.tool_error(deployment_id, conversation_id, &tool_call_id, &call.tool, &e.message());
                    self.close(&auth, &opened, String::new(), &steps, "server_limit").await;
                    return "failed";
                }
                Err(e) => {
                    // Handed back to the model rather than aborting: it usually recovers by trying
                    // a different tool, and aborting throws away the work already done.
                    self.tool_error(deployment_id, conversation_id, &tool_call_id, &call.tool, &e.message());
                    prompt = format!("[tool_result error] {}", e.message());
                }
            }

            if self.config.max_reply_chars.is_some_and(|cap| produced >= cap) {
                self.fail(
                    deployment_id,
                    conversation_id,
                    &input.command_id,
                    CODE_STEP_CAP,
                    "이 대화가 한 턴에서 만들 수 있는 분량을 넘었습니다.",
                );
                self.close(&auth, &opened, String::new(), &steps, "max_steps").await;
                return "failed";
            }
        }

        self.fail(
            deployment_id,
            conversation_id,
            &input.command_id,
            CODE_STEP_CAP,
            "도구 호출 한도에 도달해 중단했습니다.",
        );
        self.close(&auth, &opened, String::new(), &steps, "max_steps").await;
        "failed"
    }

    async fn close(
        &self,
        auth: &TrackerAuth,
        opened: &OpenedRun,
        answer: String,
        steps: &[StepRecord],
        stopped_by: &str,
    ) -> Vec<ProposalRecord> {
        let Some(run_id) = opened.run_id.clone() else {
            return Vec::new();
        };
        match self
            .api
            .close_run(CloseRunRequest {
                auth: auth.clone(),
                run_id,
                answer,
                steps: steps.to_vec(),
                stopped_by: stopped_by.to_string(),
            })
            .await
        {
            Ok(proposals) => proposals,
            Err(e) => {
                // The turn is over either way; what is lost is the server's list of held writes.
                eprintln!("[relay] quick chat run not closed: {}", e.message());
                Vec::new()
            }
        }
    }

    fn publish_proposals(
        &self,
        deployment_id: &str,
        conversation_id: &str,
        opened: &OpenedRun,
        proposals: Vec<ProposalRecord>,
    ) {
        let Some(run_id) = opened.run_id.clone() else {
            return;
        };
        for (index, proposal) in proposals.into_iter().enumerate() {
            let proposal_id = new_id("prp_");
            {
                let mut state = self.state.lock().expect("quickchat lock");
                let entry = state.entry(key(deployment_id, conversation_id)).or_default();
                entry.proposals.insert(
                    proposal_id.clone(),
                    HeldProposal {
                        run_id: run_id.clone(),
                        index,
                        tool: proposal.tool.clone(),
                        input: proposal.input.clone(),
                        decision: None,
                        applied: None,
                    },
                );
            }
            self.record(
                deployment_id,
                conversation_id,
                InnerEvent::QuickProposal(QuickProposal {
                    conversation_id: conversation_id.to_string(),
                    generation: 0,
                    seq: 0,
                    emitted_at_ms: 0,
                    proposal_id,
                    kind: proposal.tool.clone(),
                    summary: summarise_proposal(&proposal),
                    payload: proposal.preview.clone(),
                }),
            );
        }
    }

    fn tool_result(
        &self,
        deployment_id: &str,
        conversation_id: &str,
        tool_call_id: &str,
        ok: bool,
        tool: &str,
        outcome: &IntentOutcome,
    ) {
        let summary = if outcome.awaiting_approval {
            format!("{tool} · 승인 대기")
        } else {
            format!("{tool} · {}", describe_result(&outcome.result))
        };
        self.record(
            deployment_id,
            conversation_id,
            InnerEvent::QuickToolResult(QuickToolResult {
                conversation_id: conversation_id.to_string(),
                generation: 0,
                seq: 0,
                emitted_at_ms: 0,
                tool_call_id: tool_call_id.to_string(),
                ok,
                summary,
            }),
        );
    }

    fn tool_error(
        &self,
        deployment_id: &str,
        conversation_id: &str,
        tool_call_id: &str,
        tool: &str,
        message: &str,
    ) {
        self.record(
            deployment_id,
            conversation_id,
            InnerEvent::QuickToolResult(QuickToolResult {
                conversation_id: conversation_id.to_string(),
                generation: 0,
                seq: 0,
                emitted_at_ms: 0,
                tool_call_id: tool_call_id.to_string(),
                ok: false,
                summary: format!("{tool} · {}", first_line(message)),
            }),
        );
    }

    fn navigate(
        &self,
        deployment_id: &str,
        conversation_id: &str,
        browser_tab_id: Option<&str>,
        result: &serde_json::Value,
    ) {
        let route = string_at(result, "route");
        if route.is_empty() {
            return;
        }
        self.record(
            deployment_id,
            conversation_id,
            InnerEvent::QuickNavigate(QuickNavigate {
                conversation_id: conversation_id.to_string(),
                generation: 0,
                seq: 0,
                emitted_at_ms: 0,
                // The tab that asked, and only that one. An event with no target is delivered to
                // nobody rather than to everybody (design §5).
                target_tab_id: browser_tab_id.unwrap_or_default().to_string(),
                route,
                label: non_empty(string_at(result, "label")),
                params: result.get("params").filter(|v| !v.is_null()).cloned(),
                filters: result.get("filters").filter(|v| !v.is_null()).cloned(),
            }),
        );
    }

    fn delta(&self, deployment_id: &str, conversation_id: &str, turn_id: &str, text: &str) {
        if text.is_empty() {
            return;
        }
        self.record(
            deployment_id,
            conversation_id,
            InnerEvent::ConversationDelta(ConversationDelta {
                conversation_id: conversation_id.to_string(),
                generation: 0,
                seq: 0,
                emitted_at_ms: 0,
                turn_id: turn_id.to_string(),
                channel: "assistant".into(),
                text_delta: text.to_string(),
            }),
        );
    }

    fn fail(&self, deployment_id: &str, conversation_id: &str, command_id: &str, code: &str, message: &str) {
        self.record(
            deployment_id,
            conversation_id,
            InnerEvent::RuntimeErrorEvent(RuntimeErrorEvent {
                conversation_id: conversation_id.to_string(),
                generation: 0,
                seq: 0,
                emitted_at_ms: 0,
                code: code.to_string(),
                message: message.to_string(),
                fatal: false,
                command_id: Some(command_id.to_string()),
            }),
        );
    }

    fn record(&self, deployment_id: &str, conversation_id: &str, event: InnerEvent) {
        if let Err(e) = self.log.record(deployment_id, conversation_id, event) {
            eprintln!("[relay] quick chat event not recorded: {e}");
        }
    }

    fn revision(&self, deployment_id: &str, conversation_id: &str) -> u32 {
        turns::read(self.ctx.as_ref(), deployment_id, conversation_id)
            .ok()
            .flatten()
            .map(|row| row.revision)
            .unwrap_or(0)
    }

    /// The directory a quick chat's `workspaceId` names (IST-6).
    ///
    /// Empty is the app's default folder, as before. A `fld_` id is a folder chosen through
    /// `workspace.pick-folder` during this run of the app; anything else is a registered workspace,
    /// checked by `sandbox::root_for` like every other checkout.
    async fn working_dir(
        &self,
        deployment_id: &str,
        workspace_id: &str,
    ) -> Result<Option<String>, (&'static str, String)> {
        if workspace_id.trim().is_empty() {
            return Ok(None);
        }
        if super::quick_folders::is_folder_id(workspace_id) {
            return super::quick_folders::root(deployment_id, workspace_id)
                .map(|p| Some(p.display().to_string()))
                .ok_or_else(|| {
                    (
                        "workspace_not_found",
                        "선택한 작업 폴더를 찾을 수 없습니다. 릴레이 앱이 다시 시작되었다면 폴더를 다시 선택하세요."
                            .to_string(),
                    )
                });
        }
        super::sandbox::root_for(self.ctx.as_ref(), deployment_id, workspace_id)
            .await
            .map(|p| Some(p.display().to_string()))
            .map_err(|e| (e.code(), e.message()))
    }

    fn start_meta(&self, deployment_id: &str, conversation_id: &str) -> super::conversations::StartMeta {
        super::conversations::load_start(self.ctx.as_ref(), deployment_id, conversation_id)
            .unwrap_or_default()
    }

    fn auth(&self, deployment_id: &str, conversation_id: &str) -> Result<TrackerAuth, String> {
        let account =
            super::conversations::account_of(self.ctx.as_ref(), deployment_id, conversation_id);
        let token = self
            .ctx
            .account_token(deployment_id, &account)
            .ok_or_else(|| coded_rejection(CODE_NOT_SIGNED_IN, "이 서버에 로그인되어 있지 않습니다."))?;
        Ok(TrackerAuth {
            deployment_id: deployment_id.to_string(),
            token,
            org_id: self.start_meta(deployment_id, conversation_id).org_id,
        })
    }
}

fn key(a: &str, b: &str) -> (String, String) {
    (a.to_string(), b.to_string())
}

fn not_found() -> String {
    coded_rejection(CODE_PROPOSAL_NOT_FOUND, "이 대화의 제안을 찾을 수 없습니다.")
}

/// 128 bits of randomness behind a typed prefix, as every other id in the contract (§1).
fn new_id(prefix: &str) -> String {
    let mut bytes = [0u8; 16];
    OsRng.fill_bytes(&mut bytes);
    format!("{prefix}{}", URL_SAFE_NO_PAD.encode(bytes))
}

fn non_empty(value: String) -> Option<String> {
    (!value.is_empty()).then_some(value)
}

fn string_at(value: &serde_json::Value, field: &str) -> String {
    value
        .get(field)
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string()
}

fn first_line(text: &str) -> String {
    let line = text.lines().next().unwrap_or_default().trim();
    if line.chars().count() <= 120 {
        return line.to_string();
    }
    line.chars().take(120).collect()
}

/// A one-line description of what a tool answered.
///
/// Deliberately a shape rather than the content: an event is read by every tab of every browser
/// approved for this server, and the answer's body belongs in the conversation, not in a summary.
fn describe_result(result: &serde_json::Value) -> String {
    match result {
        serde_json::Value::Null => "결과 없음".into(),
        serde_json::Value::Array(items) => format!("{}건", items.len()),
        serde_json::Value::Object(map) => {
            for field in ["items", "issues", "results", "docs"] {
                if let Some(items) = map.get(field).and_then(|v| v.as_array()) {
                    return format!("{}건", items.len());
                }
            }
            "완료".into()
        }
        serde_json::Value::Bool(v) => if *v { "완료".into() } else { "실패".into() },
        other => first_line(&other.to_string()),
    }
}

fn summarise_proposal(proposal: &ProposalRecord) -> String {
    let title = ["title", "summary", "issueCode", "code"]
        .into_iter()
        .map(|field| string_at(&proposal.preview, field))
        .find(|value| !value.is_empty())
        .unwrap_or_else(|| string_at(&proposal.input, "title"));
    if title.is_empty() {
        proposal.tool.clone()
    } else {
        format!("{} · {}", proposal.tool, first_line(&title))
    }
}

/// `quick.tool-result.summary` for an applied change. `tool · detail`, the shape the browser splits
/// on `" · "` like every other summary.
fn applied_summary(tool: &str) -> String {
    format!("{tool} · 적용됨")
}

/// The prompt of the turn that follows an approval: what the server says it applied, so the model
/// reports the outcome rather than the preview it last saw.
fn applied_prompt(applied: &[AppliedChange]) -> String {
    let results: Vec<serde_json::Value> = applied
        .iter()
        .map(|c| serde_json::json!({ "tool": c.tool, "result": c.result }))
        .collect();
    format!(
        "[tool_result · 적용됨] 사용자가 승인해 변경이 반영되었다. 무엇을 했는지 사용자에게 보고한다. {}",
        serde_json::Value::Array(results)
    )
}

/// The opening brief for approved issue work, from the directive the server applied.
///
/// Text the tracker already holds — code, title, description, the instruction the user typed. No
/// path: the checkout is resolved from the project prefix on this side (design §5).
fn issue_brief(directive: &serde_json::Value, issue_code: &str) -> String {
    let issue = directive.get("issue").cloned().unwrap_or(serde_json::Value::Null);
    let title = string_at(&issue, "title");
    let description = string_at(&issue, "description");
    let instruction = string_at(directive, "instruction");

    let mut out = format!("# {issue_code}");
    if !title.is_empty() {
        out.push_str(&format!(" {title}"));
    }
    if !description.is_empty() {
        out.push_str(&format!("\n\n{description}"));
    }
    if !instruction.is_empty() {
        out.push_str(&format!("\n\n## 추가 지시\n{instruction}"));
    }
    out
}

/// The first prompt of a turn: preamble, tool catalogue, then `last_line` — the `[user]` question,
/// or the applied result of a follow-up turn. `agentLocalLoop`'s shape, because the server's own
/// parser and the CLI prompts were both written against it.
fn opening_prompt(opened: &OpenedRun, last_line: &str) -> String {
    let tools = opened
        .tools
        .iter()
        .map(|t| {
            format!(
                "### {}\n{}\n입력 스키마: {}",
                t.name, t.description, t.input_schema
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n");

    [
        opened.system_prompt.as_str(),
        "",
        "## 사용 가능한 도구",
        "도구를 호출하려면 **JSON 객체 하나만** 출력한다. 설명·코드펜스·앞뒤 문장 금지.",
        "  {\"tool\": \"<도구이름>\", \"input\": { ... }}",
        "도구가 필요 없으면 JSON 대신 사용자에게 보일 답변을 그대로 쓴다.",
        "",
        tools.as_str(),
        "",
        last_line,
    ]
    .join("\n")
}

// ---------------------------------------------------------------------------
// Parsing a tool call out of a reply
// ---------------------------------------------------------------------------

/// A tool call and whatever the model wrote around it.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedToolCall {
    pub tool: String,
    pub input: serde_json::Value,
    /// Prose, not protocol. Kept because "릴리스에 묶여 있지 않네요" belongs to the answer even
    /// when it arrived attached to a tool call.
    pub prose: String,
}

/// Finds the first balanced `{…}` that parses as JSON and names a tool.
///
/// Scanning for a balanced object rather than matching `\{[\s\S]*\}`: that pattern is greedy from
/// the first brace to the last, so a reply with a sentence, a call and another sentence containing
/// a brace parsed as neither — and it could not say *where* the object was, which is what lets the
/// surrounding prose be separated from it.
fn find_tool_json(text: &str) -> Option<(ParsedToolCall, usize, usize)> {
    let bytes = text.as_bytes();
    for start in 0..bytes.len() {
        if bytes[start] != b'{' {
            continue;
        }
        let mut depth = 0i32;
        let mut in_string = false;
        let mut escaped = false;
        for end in start..bytes.len() {
            let ch = bytes[end];
            if escaped {
                escaped = false;
                continue;
            }
            match ch {
                b'\\' => escaped = true,
                b'"' => in_string = !in_string,
                _ if in_string => {}
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth > 0 {
                        continue;
                    }
                    if !text.is_char_boundary(start) || !text.is_char_boundary(end + 1) {
                        break;
                    }
                    let slice = &text[start..=end];
                    if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(slice) {
                        if let Some(tool) = parsed.get("tool").and_then(|v| v.as_str()) {
                            let input = parsed
                                .get("input")
                                .filter(|v| v.is_object())
                                .cloned()
                                .unwrap_or_else(|| serde_json::json!({}));
                            return Some((
                                ParsedToolCall {
                                    tool: tool.to_string(),
                                    input,
                                    prose: String::new(),
                                },
                                start,
                                end + 1,
                            ));
                        }
                    }
                    break;
                }
                _ => {}
            }
        }
    }
    None
}

/// Same tolerance as the server's parser: bare JSON, fenced, or with a sentence in front.
pub fn parse_tool_call(text: &str) -> Option<ParsedToolCall> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    // A fenced block is the model following the "JSON only" instruction and then decorating it.
    let fenced = fenced_block(trimmed);
    let body = fenced.as_deref().unwrap_or(trimmed);
    let (call, start, end) = find_tool_json(body)?;
    let prose = if fenced.is_some() {
        strip_fence(trimmed)
    } else {
        format!("{} {}", &body[..start], &body[end..]).trim().to_string()
    };
    Some(ParsedToolCall { prose, ..call })
}

/// Removes a tool call the model left inside prose it meant as an answer.
///
/// Models narrate what they did and paste the call back in while doing so. Displayed verbatim that
/// is protocol leaking into the conversation.
pub fn strip_tool_json(text: &str) -> String {
    let mut out = text.to_string();
    for _ in 0..8 {
        let Some((_, start, end)) = find_tool_json(&out) else {
            break;
        };
        out = format!("{}{}", &out[..start], &out[end..]);
    }
    out.replace("```json", "").replace("```", "").trim().to_string()
}

/// The body of the first ```…``` block, if there is one.
fn fenced_block(text: &str) -> Option<String> {
    let open = text.find("```")?;
    let after = &text[open + 3..];
    let body_start = after.find('\n').map(|i| i + 1).unwrap_or(0);
    let rest = &after[body_start..];
    let close = rest.find("```")?;
    Some(rest[..close].to_string())
}

fn strip_fence(text: &str) -> String {
    let Some(open) = text.find("```") else {
        return text.trim().to_string();
    };
    let after = &text[open + 3..];
    let Some(close) = after.find("```") else {
        return text[..open].trim().to_string();
    };
    format!("{}{}", &text[..open], &after[close + 3..])
        .trim()
        .to_string()
}

// ---------------------------------------------------------------------------
// The implementations the app runs
// ---------------------------------------------------------------------------

/// [`TrackerApi`] over HTTP against the deployment server.
///
/// The same four endpoints the browser called, with the same bodies — `agentAskStore.askLocal`
/// opened the run, `agentLocalLoop` called the intents, the store closed the run and approved it.
/// What changed is the credential: `Authorization` is this app's own login for that server, so a
/// quick chat keeps working with no tab open.
pub struct HttpTrackerApi;

/// How long one tracker call may take. Longer than a heartbeat: an intent can be a search across a
/// large project, and giving up early would leave a run with a step the server did and this app
/// did not record.
const TRACKER_TIMEOUT: Duration = Duration::from_secs(60);

impl HttpTrackerApi {
    fn client() -> Result<reqwest::Client, TrackerApiError> {
        crate::http::builder()
            .timeout(TRACKER_TIMEOUT)
            .build()
            .map_err(|e| TrackerApiError::Unreachable(e.to_string()))
    }

    /// `http` only to loopback — the rule every other call in this app follows, reused rather than
    /// restated so there is one spelling of "where may this app talk".
    fn url(auth: &TrackerAuth, path: &str) -> Result<String, TrackerApiError> {
        let base = crate::auth::pairing::HttpPairingApi::base(&auth.deployment_id)
            .map_err(|e| TrackerApiError::Unreachable(e.to_string()))?;
        Ok(format!("{base}/api{path}"))
    }

    async fn post(
        auth: &TrackerAuth,
        path: &str,
        body: serde_json::Value,
        idempotency_key: Option<&str>,
    ) -> Result<serde_json::Value, TrackerApiError> {
        let url = HttpTrackerApi::url(auth, path)?;
        let mut request = HttpTrackerApi::client()?
            .post(url)
            .bearer_auth(&auth.token)
            .json(&body);
        if !auth.org_id.is_empty() {
            request = request.header("X-Org-Id", &auth.org_id);
        }
        if let Some(key) = idempotency_key {
            // `api/src/middleware/idempotencyMiddleware.js` caches the answer for 24 hours, so a
            // retried step is the same call rather than a second one. The browser had no reason
            // for this; a loop that outlives the page and can be resumed does.
            request = request.header("Idempotency-Key", key);
        }
        let response = request
            .send()
            .await
            .map_err(|e| TrackerApiError::Unreachable(e.to_string()))?;
        let status = response.status().as_u16();
        let body: serde_json::Value = response
            .json()
            .await
            .map_err(|e| TrackerApiError::Unreachable(format!("응답을 해석할 수 없습니다: {e}")))?;
        if (200..300).contains(&status) {
            return Ok(body.get("data").cloned().unwrap_or(serde_json::Value::Null));
        }
        let error = body.get("error").cloned().unwrap_or(serde_json::Value::Null);
        Err(TrackerApiError::Refused {
            status,
            code: error.get("code").and_then(|v| v.as_str()).map(str::to_string),
            message: body
                .get("message")
                .or_else(|| error.get("message"))
                .and_then(|v| v.as_str())
                .unwrap_or("요청이 거부되었습니다")
                .to_string(),
        })
    }
}

impl TrackerApi for HttpTrackerApi {
    fn open_run<'a>(&'a self, request: OpenRunRequest) -> QuickFuture<'a, Result<OpenedRun, TrackerApiError>> {
        Box::pin(async move {
            let data = HttpTrackerApi::post(
                &request.auth,
                "/agent/run/open",
                serde_json::json!({ "question": request.question, "context": request.context }),
                None,
            )
            .await?;
            serde_json::from_value(data)
                .map_err(|e| TrackerApiError::Unreachable(format!("응답을 해석할 수 없습니다: {e}")))
        })
    }

    fn call_intent<'a>(&'a self, request: IntentRequest) -> QuickFuture<'a, Result<IntentOutcome, TrackerApiError>> {
        Box::pin(async move {
            let mut body = serde_json::json!({ "intent": request.intent, "params": request.params });
            if let Some(run_id) = &request.run_id {
                body["runId"] = serde_json::Value::String(run_id.clone());
            }
            let data = HttpTrackerApi::post(
                &request.auth,
                "/agent/intents",
                body,
                Some(&request.idempotency_key),
            )
            .await?;
            Ok(IntentOutcome {
                result: data.get("result").cloned().unwrap_or(serde_json::Value::Null),
                awaiting_approval: data
                    .get("awaitingApproval")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
            })
        })
    }

    fn close_run<'a>(&'a self, request: CloseRunRequest) -> QuickFuture<'a, Result<Vec<ProposalRecord>, TrackerApiError>> {
        Box::pin(async move {
            let steps: Vec<serde_json::Value> = request
                .steps
                .iter()
                .map(|s| serde_json::json!({ "tool": s.tool, "input": s.input }))
                .collect();
            let data = HttpTrackerApi::post(
                &request.auth,
                &format!("/agent/run/{}/close", request.run_id),
                serde_json::json!({
                    "answer": request.answer,
                    "steps": steps,
                    "stoppedBy": request.stopped_by,
                }),
                None,
            )
            .await?;
            Ok(serde_json::from_value(
                data.get("proposals").cloned().unwrap_or(serde_json::Value::Null),
            )
            .unwrap_or_default())
        })
    }

    fn apply_run<'a>(&'a self, request: ApplyRequest) -> QuickFuture<'a, Result<Vec<AppliedChange>, TrackerApiError>> {
        Box::pin(async move {
            let path = match request.decision {
                Decision::Allow => format!("/agent/runs/{}/approve", request.run_id),
                Decision::Deny => format!("/agent/runs/{}/reject", request.run_id),
            };
            let body = match request.decision {
                Decision::Allow => serde_json::json!({}),
                Decision::Deny => serde_json::json!({ "reason": request.reason }),
            };
            let data =
                HttpTrackerApi::post(&request.auth, &path, body, Some(&request.idempotency_key)).await?;
            Ok(serde_json::from_value(
                data.get("applied").cloned().unwrap_or(serde_json::Value::Null),
            )
            .unwrap_or_default())
        })
    }
}

/// [`ModelRunner`] over the ported runtime: a resident CLI session, or a one-shot HTTP call.
///
/// Which one is decided by the runner, exactly as `agentAskStore` decided it — a CLI that can hold
/// a session holds one, so its own prefix is paid once per conversation rather than once per turn;
/// an HTTP endpoint carries the thread in `messages` because there is no process to hold it.
pub struct RuntimeModelRunner {
    ctx: super::SharedRuntime,
    sessions: super::sessions::SessionStore,
    /// `(deployment, conversation) -> session id`, for the CLI path.
    session_ids: Mutex<HashMap<(String, String), String>>,
    /// `(deployment, conversation) -> transcript`, for the HTTP path and for a one-shot CLI with
    /// no native session of its own (RLY-5-102).
    history: Mutex<HashMap<(String, String), Vec<super::jobs::ChatMessage>>>,
    /// `(deployment, conversation) -> the CLI's own conversation id`, for a one-shot CLI that can
    /// continue a thread by id (`agy --conversation <id>`) rather than by replaying it.
    oneshot_ids: Mutex<HashMap<(String, String), String>>,
}

/// How long a runner may go completely quiet before the turn is treated as stuck. The browser
/// loop's `IDLE_LIMIT_MS`, unchanged: inactivity rather than wall clock, because a run of tool
/// calls on a large repo passes three minutes without being stuck.
const IDLE_LIMIT: Duration = Duration::from_secs(180);

impl RuntimeModelRunner {
    pub fn new(ctx: super::SharedRuntime, sessions: super::sessions::SessionStore) -> RuntimeModelRunner {
        RuntimeModelRunner {
            ctx,
            sessions,
            session_ids: Mutex::new(HashMap::new()),
            history: Mutex::new(HashMap::new()),
            oneshot_ids: Mutex::new(HashMap::new()),
        }
    }

    fn session_of(&self, deployment_id: &str, conversation_id: &str) -> Option<String> {
        if let Some(id) = self
            .session_ids
            .lock()
            .expect("quickchat lock")
            .get(&key(deployment_id, conversation_id))
        {
            return Some(id.clone());
        }
        super::conversations::session_id(self.ctx.as_ref(), deployment_id, conversation_id)
            .ok()
            .flatten()
    }

    async fn ensure_session(&self, turn: &ModelTurn) -> Result<String, String> {
        // The dead child's own thread id, so its replacement continues the conversation instead of
        // opening a blank one.
        //
        // Nothing in a quick-chat prompt carries the thread: `opening_prompt` sends the preamble,
        // the tool catalogue and the one current question, because the whole transcript lives
        // inside the resident CLI. So when the child goes (the app restarted, the session exited)
        // and this started a fresh one, the next turn reached the model with no history at all —
        // while the browser went on showing the conversation, since the row here survives. That is
        // what "이전 이력을 전혀 못 찾는다" was: not a lookup that failed, a thread that was
        // dropped without saying so.
        //
        // `commands.rs` already does this for issue work, and `AgentSession::native_session_id`
        // exists for it ("pass to `resume_session_id` to reattach after a restart").
        let mut resume = None;
        if let Some(id) = self.session_of(&turn.deployment_id, &turn.conversation_id) {
            let live = self.sessions.get(&turn.deployment_id, &id).await;
            let dead = live
                .as_ref()
                .is_none_or(|s| matches!(s.status, super::sessions::SessionStatus::Exited | super::sessions::SessionStatus::Failed));
            if !dead {
                return Ok(id);
            }
            resume = live.and_then(|s| s.native_session_id);
        }
        let session = super::sessions::start(
            &self.ctx,
            &self.sessions,
            super::sessions::StartInput {
                issue_code: QUICK_SESSION_CODE.to_string(),
                issue_title: None,
                deployment_id: turn.deployment_id.clone(),
                // Without this the session is labelled with the first line of what is actually
                // sent — the system preamble — so every quick conversation appeared under the
                // same name (`agentAskStore`).
                title: Some(first_line(&turn.prompt)),
                runner_id: turn.runner_id.clone(),
                model: turn.model.clone(),
                // No absolute path crosses the protocol (design §5): this is the workspace or picked
                // folder resolved on this side, or `None` for the configured default (IST-6).
                cwd: turn.cwd.clone(),
                resume_session_id: resume,
                permission_mode: (!turn.mode.is_empty()).then(|| turn.mode.clone()),
                effort: turn.effort.clone(),
                isolated: true,
                // The tools of this loop arrive in the prompt and execute through the server's
                // intent endpoint, where the run record, the dry-run rule, the tool-call ceiling
                // and the approval gate all live. A second route past all four is not offered.
                connect_mcp: Some(false),
                job_token: None,
                job_lease: None,
                account_user_id: super::conversations::account_of(
                    self.ctx.as_ref(),
                    &turn.deployment_id,
                    &turn.conversation_id,
                ),
            },
        )
        .await?;
        self.session_ids.lock().expect("quickchat lock").insert(
            key(&turn.deployment_id, &turn.conversation_id),
            session.id.clone(),
        );
        if let Err(e) = super::conversations::set_session_id(
            self.ctx.as_ref(),
            &turn.deployment_id,
            &turn.conversation_id,
            &session.id,
        ) {
            eprintln!("[relay] quick chat session join not stored: {e}");
        }
        Ok(session.id)
    }

    /// Sends one prompt into a resident session and reads back the assistant's reply.
    ///
    /// The two conditions the browser's `sendAndAwait` had, for the same reasons: the turn has to
    /// be seen **starting** before its end means anything (otherwise the first poll finds the
    /// session already idle and resolves with a previous turn's text), and only output that
    /// arrives after the prompt counts.
    async fn ask_session(&self, turn: &ModelTurn, session_id: &str) -> Result<String, String> {
        let mut rx = self.ctx.events().subscribe(super::events::EventFilter::Conversation {
            deployment_id: turn.deployment_id.clone(),
            conversation_id: session_id.to_string(),
        });
        super::sessions::send_prompt(
            self.ctx.as_ref(),
            &self.sessions,
            &turn.deployment_id,
            session_id,
            &turn.prompt,
        )
        .await?;

        let mut text = String::new();
        let mut started = false;
        let mut streamed = false;
        // The CLI's own account of a turn that went wrong (RLY-5-103). Codex's app-server says
        // "Your workspace is out of credits" on a `method: "error"` line and closes the turn as
        // `failed`; this loop used to read only the text, see none, and hand back "" — which
        // `drive` closed as a completed, empty answer. The screen showed nothing at all.
        let mut failure: Option<String> = None;
        // Prompts the CLI raised that nobody has answered yet. The CLI is silent while it waits, and
        // that silence is the user's, not a stuck runner's — so it does not count against
        // `IDLE_LIMIT` (IST-22).
        let mut asking = 0usize;
        loop {
            let event = match tokio::time::timeout(IDLE_LIMIT, rx.recv()).await {
                Ok(Some(event)) => event,
                Ok(None) => break,
                Err(_) if asking > 0 => continue,
                Err(_) => {
                    return Err(
                        "로컬 러너가 3분 넘게 아무 응답이 없습니다. 에이전트 관리에서 세션을 확인하세요."
                            .to_string(),
                    )
                }
            };
            match event.name.as_str() {
                super::sessions::EVENT_SESSION_UPDATE => {
                    match event.payload.get("status").and_then(|v| v.as_str()) {
                        Some("running") => started = true,
                        Some("idle") if started => break,
                        Some("exited" | "failed") => break,
                        _ => {}
                    }
                }
                super::sessions::EVENT_SESSION_PERMISSION => asking += 1,
                super::sessions::EVENT_SESSION_PERMISSION_DONE => asking = asking.saturating_sub(1),
                super::sessions::EVENT_SESSION_EVENT => {
                    if let Some(inner) = event.payload.get("event") {
                        if let Some(reason) = error_of(inner) {
                            failure = Some(reason);
                        }
                        read_reply(inner, &mut streamed, &mut text);
                    }
                }
                _ => {}
            }
        }
        if let Some(reason) = failure {
            return Err(reason);
        }
        if text.trim().is_empty() {
            return Err("러너가 답 없이 끝났습니다.".to_string());
        }
        Ok(text)
    }

    /// One process per turn, for a CLI that has no resident session (RLY-5-102).
    ///
    /// Continuity comes from whichever of the two the runner has: its native session — the id its
    /// first answer carried, handed back as `previous_session_id` so the preset's `resume_args`
    /// apply — or, without one, the transcript this app keeps, the way `ask_http` does. The
    /// directory is the one a resident session would start in: the conversation's workspace or
    /// picked folder, else the default (IST-6).
    async fn ask_once(&self, turn: &ModelTurn, runner: &super::runners::Runner) -> Result<String, String> {
        let k = key(&turn.deployment_id, &turn.conversation_id);
        let previous = self.oneshot_ids.lock().expect("quickchat lock").get(&k).cloned();
        let native = matches!(runner, super::runners::Runner::Cli(cli) if cli.native_session.is_some());
        let messages = if native {
            Vec::new()
        } else {
            self.history.lock().expect("quickchat lock").get(&k).cloned().unwrap_or_default()
        };
        let cwd = match &turn.cwd {
            Some(cwd) => cwd.clone(),
            None => super::sessions::default_cwd(self.ctx.as_ref(), &turn.deployment_id)?,
        };
        // The child's stdout and stderr go to files (`transports::cli`); one directory per
        // conversation, under the app's own data, and overwritten turn by turn. Named by a digest
        // of the conversation id, never the id itself: the id is the page's, and an absolute one
        // or `..` pointed these files anywhere (security review S-02).
        let log_dir = self
            .ctx
            .deployment_file(&turn.deployment_id, super::context::DeploymentFile::QuickLogs)
            .join(
                <sha2::Sha256 as sha2::Digest>::digest(turn.conversation_id.as_bytes())
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<String>(),
            );
        std::fs::create_dir_all(&log_dir).map_err(|e| format!("로그 폴더를 만들 수 없습니다: {e}"))?;
        let (progress, _rx) = tokio::sync::mpsc::unbounded_channel();
        let result = super::transports::run(
            runner,
            &turn.model,
            &turn.prompt,
            Some(&cwd),
            Arc::new(AtomicBool::new(false)),
            &messages,
            previous.as_deref(),
            super::transports::LogPaths {
                stdout: log_dir.join("stdout.log"),
                stderr: log_dir.join("stderr.log"),
            },
            progress,
        )
        .await?;

        if let Some(id) = result.session_id.as_deref().filter(|id| !id.is_empty()) {
            self.oneshot_ids.lock().expect("quickchat lock").insert(k.clone(), id.to_string());
        }
        // An empty answer is a failed turn, and the CLI's own last words are the reason. `agy`
        // exits 0 with `response: ""` when headless mode denied a tool it wanted, and says so on
        // stderr ("a tool required the "command" permission … re-run with …") — swallowed, that
        // turn ended as 생각하는 중 followed by nothing, which is what the user saw.
        if result.text.trim().is_empty() {
            return Err(super::transports::no_answer_reason(&log_dir.join("stderr.log")));
        }
        if !native {
            let mut history = self.history.lock().expect("quickchat lock");
            let thread = history.entry(k).or_default();
            thread.push(super::jobs::ChatMessage { role: "user".into(), content: turn.prompt.clone() });
            thread.push(super::jobs::ChatMessage { role: "assistant".into(), content: result.text.clone() });
        }
        Ok(result.text)
    }

    async fn ask_http(&self, turn: &ModelTurn, runner: &super::runners::Runner) -> Result<String, String> {
        let messages = self
            .history
            .lock()
            .expect("quickchat lock")
            .get(&key(&turn.deployment_id, &turn.conversation_id))
            .cloned()
            .unwrap_or_default();
        let (progress, _rx) = tokio::sync::mpsc::unbounded_channel();
        let result = super::transports::run(
            runner,
            &turn.model,
            &turn.prompt,
            None,
            Arc::new(AtomicBool::new(false)),
            &messages,
            None,
            super::transports::LogPaths {
                // An HTTP transport has no child process and writes neither file; the paths exist
                // because `transports::run` is one entry point for both kinds.
                stdout: std::path::PathBuf::new(),
                stderr: std::path::PathBuf::new(),
            },
            progress,
        )
        .await?;

        let mut history = self.history.lock().expect("quickchat lock");
        let thread = history
            .entry(key(&turn.deployment_id, &turn.conversation_id))
            .or_default();
        thread.push(super::jobs::ChatMessage {
            role: "user".into(),
            content: turn.prompt.clone(),
        });
        thread.push(super::jobs::ChatMessage {
            role: "assistant".into(),
            content: result.text.clone(),
        });
        Ok(result.text)
    }
}

/// A resident session's own report that the turn failed, in the CLI's words (RLY-5-103).
///
/// Codex (`app-server`): a `method: "error"` notification carries `params.error.message`, and the
/// `turn/completed` that follows repeats it under `turn.error` with `turn.status: "failed"`. Claude
/// (`stream-json`): a `result` with `is_error` carries the message in `result`. Anything else is
/// not a failure this reader can name, and answers `None` — an unknown shape is not an error.
fn error_of(inner: &serde_json::Value) -> Option<String> {
    let kind = inner.get("type").and_then(|v| v.as_str()).unwrap_or("");
    let text = |v: Option<&serde_json::Value>| v.and_then(|m| m.as_str()).map(|m| m.trim().to_string()).filter(|m| !m.is_empty());
    match kind {
        "codex" => {
            let method = inner.get("method").and_then(|v| v.as_str()).unwrap_or("");
            let params = inner.get("params")?;
            match method {
                "error" => text(params.get("error").and_then(|e| e.get("message"))),
                "turn/completed" => {
                    let turn = params.get("turn")?;
                    if turn.get("status").and_then(|v| v.as_str()) != Some("failed") {
                        return None;
                    }
                    text(turn.get("error").and_then(|e| e.get("message")))
                        .or_else(|| Some("러너가 이 턴을 실패로 끝냈습니다.".to_string()))
                }
                _ => None,
            }
        }
        "result" if inner.get("is_error").and_then(|v| v.as_bool()) == Some(true) => {
            text(inner.get("result")).or_else(|| Some("러너가 이 턴을 실패로 끝냈습니다.".to_string()))
        }
        _ => None,
    }
}

/// Folds one raw session event into the reply being read back from a resident session.
///
/// The same rule `Bridge::on_output` applies to the browser-bound stream (RLY-5-25): a CLI that
/// streams sends its answer as `stream_event` deltas and then again whole, and this reader used to
/// take both — so every quick-chat answer from Claude Code came out twice, joined end to end, while
/// the session screen (which reads the bridge) showed it once (RLY-5-41).
fn read_reply(inner: &serde_json::Value, streamed: &mut bool, text: &mut String) {
    if super::bridge::repeats_streamed(inner, streamed) {
        return;
    }
    if let Some((channel, chunk)) = super::bridge::text_of(inner) {
        if channel == "assistant" {
            text.push_str(&chunk);
        }
    }
}

/// The issue code a quick conversation's session is recorded under.
///
/// Deliberately not the issue the user happens to be looking at: that made the conversation
/// indistinguishable from an agent working on that issue's code (`agentAskStore`).
pub const QUICK_SESSION_CODE: &str = "AGENT";

impl ModelRunner for RuntimeModelRunner {
    fn send<'a>(&'a self, turn: ModelTurn) -> QuickFuture<'a, Result<String, String>> {
        Box::pin(async move {
            let runner = super::runners::find(self.ctx.as_ref(), &turn.runner_id)
                .await
                .map_err(|e| e.message())?;
            match runner {
                super::runners::Runner::Http(_) => self.ask_http(&turn, &runner).await,
                // A CLI with no resident-session protocol runs one process per turn (RLY-5-102).
                // That is the contract the palette states for such runners, and the desktop shell
                // keeps it; over the relay every CLI went through `sessions::start`, so picking
                // Antigravity (or aider, or any preset outside the allowlist) failed every turn in
                // fifty milliseconds with "이 러너는 대화형 세션을 지원하지 않습니다".
                super::runners::Runner::Cli(_)
                    if super::sessions::session_protocol(&runner).is_none() =>
                {
                    self.ask_once(&turn, &runner).await
                }
                super::runners::Runner::Cli(_) => {
                    let session_id = self.ensure_session(&turn).await?;
                    self.ask_session(&turn, &session_id).await
                }
            }
        })
    }

    fn interrupt<'a>(&'a self, deployment_id: String, conversation_id: String) -> QuickFuture<'a, ()> {
        Box::pin(async move {
            let Some(session_id) = self.session_of(&deployment_id, &conversation_id) else {
                return;
            };
            // Best effort: an HTTP turn has no process to interrupt, and the loop's own flag is
            // what ends the turn either way.
            let _ = super::sessions::interrupt(&self.sessions, &deployment_id, &session_id).await;
        })
    }
}

/// [`JobDispatcher`] over the ported runtime — the same `dispatch` path `job.dispatch` takes.
///
/// The checkout comes from the project prefix through the workspace registry and
/// `sandbox::root_for`, never from the directive: an approved proposal is a tracker record, and a
/// path inside one would be a way to name a directory from the server side (design §5).
pub struct RuntimeJobDispatcher {
    ctx: super::SharedRuntime,
    jobs: super::jobs::JobStore,
}

impl RuntimeJobDispatcher {
    pub fn new(ctx: super::SharedRuntime, jobs: super::jobs::JobStore) -> RuntimeJobDispatcher {
        RuntimeJobDispatcher { ctx, jobs }
    }
}

impl JobDispatcher for RuntimeJobDispatcher {
    fn dispatch<'a>(&'a self, spec: IssueWorkSpec) -> QuickFuture<'a, Result<String, String>> {
        Box::pin(async move {
            let workspaces = super::workspaces::load_all(self.ctx.as_ref(), &spec.deployment_id)
                .await
                .map_err(|e| e.message())?;
            let workspace = workspaces
                .iter()
                .find(|w| w.project_prefix.eq_ignore_ascii_case(&spec.project_prefix) && w.has_root())
                .ok_or_else(|| {
                    coded_rejection(
                        reject::WORKSPACE_NOT_FOUND,
                        "이 프로젝트의 폴더가 이 컴퓨터에 등록되어 있지 않습니다.",
                    )
                })?;
            let root = super::sandbox::root_for(self.ctx.as_ref(), &spec.deployment_id, &workspace.workspace_id)
                .await
                .map_err(|e| coded_rejection(e.code(), e.message()))?;

            let dispatched = super::dispatch::dispatch(
                &self.ctx,
                &self.jobs,
                super::dispatch::DispatchInput {
                    issue_code: spec.issue_code.clone(),
                    mode: super::jobs::JobMode::Execute,
                    runner_id: spec.runner_id.clone(),
                    model: spec.model.clone(),
                    prompt: spec.brief.clone(),
                    cwd: Some(root.display().to_string()),
                    messages: Vec::new(),
                    previous_session_id: None,
                    deployment_id: spec.deployment_id.clone(),
                    workspace_id: Some(workspace.workspace_id.clone()),
                },
            )
            .await?;
            Ok(dispatched.id)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RLY-5-102. A CLI outside the resident-session allowlist (Antigravity here) answers a quick
    /// chat one process per turn, and continues its own thread by the id its first answer carried.
    /// The script stands in for `agy`: `-p <prompt> --output-format json` answers
    /// `{ conversation_id, response }`, and the second turn has to arrive as
    /// `--conversation <that id> -p <prompt>`, which is the preset's `resume_args`.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_cli_without_a_session_protocol_answers_per_turn_and_continues_by_id() {
        use std::os::unix::fs::PermissionsExt;
        const SERVER: &str = "https://issue.example-a.test";

        let mem = crate::runtime::test_ctx::InMemoryRuntimeContext::new();
        for _ in 0..2 {
            mem.ui_script().push_decision(crate::runtime::NativeDecision::Approved);
        }
        let dir = mem.dir().to_path_buf();
        let argv_log = dir.join("argv.log");
        let script = dir.join("fake-agy.sh");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nprintf '{{\"event\":\"result\",\"result\":{{\"conversation_id\":\"c-fake\",\"response\":\"reply %s\"}}}}\\n' \"$#\"\n",
                argv_log.display()
            ),
        )
        .expect("write the fake CLI");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let ctx: super::super::SharedRuntime = Arc::new(mem);

        // Where a quick chat runs when it names no workspace: the configured default.
        let mut settings = super::super::sessions::load_settings(ctx.as_ref()).await.unwrap();
        settings.default_cwd = Some(dir.display().to_string());
        super::super::sessions::save_settings(ctx.as_ref(), settings).await.unwrap();

        let preset = super::super::runners::cli_preset("antigravity").expect("preset");
        let runner = super::super::runners::add_runner(
            &ctx,
            SERVER,
            super::super::runners::Runner::Cli(super::super::runners::CliRunner {
                id: String::new(),
                r#type: "antigravity".into(),
                name: "fake agy".into(),
                binary: script.display().to_string(),
                args_template: preset.args_template.iter().map(|s| s.to_string()).collect(),
                stdin_mode: "arg".into(),
                models: vec![],
                cwd_required: true,
                env: Default::default(),
                native_session: preset
                    .native_session
                    .as_ref()
                    .map(super::super::runners::NativeSessionSpec::from),
                default_mode: None,
                default_effort: None,
            }),
        )
        .await
        .expect("register the fake CLI");
        assert!(
            super::super::sessions::session_protocol(&runner).is_none(),
            "the test is about a runner with no resident session"
        );

        let model = RuntimeModelRunner::new(ctx.clone(), super::super::sessions::SessionStore::new());
        let turn = |prompt: &str, step: usize| ModelTurn {
            deployment_id: SERVER.into(),
            conversation_id: "conv_q".into(),
            runner_id: runner.id().to_string(),
            model: String::new(),
            mode: String::new(),
            prompt: prompt.into(),
            step,
            cwd: None,
            effort: None,
        };

        let first = model.send(turn("첫 질문", 0)).await.expect("first turn answers");
        let second = model.send(turn("둘째 질문", 1)).await.expect("second turn answers");
        assert!(first.starts_with("reply "), "{first}");
        assert!(second.starts_with("reply "), "{second}");

        let argv = std::fs::read_to_string(&argv_log).expect("the CLI ran");
        let lines: Vec<&str> = argv.lines().collect();
        assert_eq!(lines.len(), 2, "one process per turn: {argv}");
        assert!(lines[0].contains("-p 첫 질문"), "{}", lines[0]);
        assert!(!lines[0].contains("--conversation"), "a first turn opens a thread: {}", lines[0]);
        assert!(lines[1].contains("--conversation c-fake"), "the second continues it: {}", lines[1]);
        assert!(lines[1].contains("-p 둘째 질문"), "{}", lines[1]);
        // RLY-5-116 — agy is asked for its event stream, which is what carries progress.
        assert!(lines.iter().all(|l| l.contains("--output-format stream-json")), "{argv}");
    }

    /// RLY-5-102. `agy` answered `response: ""` with exit 0 after headless mode denied the tool it
    /// reached for, and said why on stderr. An empty answer is a failed turn, and that line is the
    /// reason the user gets.
    #[cfg(unix)]
    #[tokio::test]
    async fn an_empty_answer_fails_the_turn_with_the_cli_s_last_words() {
        use std::os::unix::fs::PermissionsExt;
        const SERVER: &str = "https://issue.example-a.test";

        let mem = crate::runtime::test_ctx::InMemoryRuntimeContext::new();
        mem.ui_script().push_decision(crate::runtime::NativeDecision::Approved);
        let dir = mem.dir().to_path_buf();
        let script = dir.join("fake-agy-denied.sh");
        std::fs::write(
            &script,
            "#!/bin/sh\necho 'jetski: no output produced — a tool required the \"command\" permission' >&2\nprintf '{\"event\":\"result\",\"result\":{\"conversation_id\":\"c-fake\",\"response\":\"\"}}\\n'\n",
        )
        .expect("write the fake CLI");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let ctx: super::super::SharedRuntime = Arc::new(mem);
        let mut settings = super::super::sessions::load_settings(ctx.as_ref()).await.unwrap();
        settings.default_cwd = Some(dir.display().to_string());
        super::super::sessions::save_settings(ctx.as_ref(), settings).await.unwrap();

        let preset = super::super::runners::cli_preset("antigravity").expect("preset");
        let runner = super::super::runners::add_runner(
            &ctx,
            SERVER,
            super::super::runners::Runner::Cli(super::super::runners::CliRunner {
                id: String::new(),
                r#type: "antigravity".into(),
                name: "fake agy".into(),
                binary: script.display().to_string(),
                args_template: preset.args_template.iter().map(|s| s.to_string()).collect(),
                stdin_mode: "arg".into(),
                models: vec![],
                cwd_required: true,
                env: Default::default(),
                native_session: preset
                    .native_session
                    .as_ref()
                    .map(super::super::runners::NativeSessionSpec::from),
                default_mode: None,
                default_effort: None,
            }),
        )
        .await
        .expect("register the fake CLI");

        let model = RuntimeModelRunner::new(ctx.clone(), super::super::sessions::SessionStore::new());
        let err = model
            .send(ModelTurn {
                deployment_id: SERVER.into(),
                conversation_id: "conv_q".into(),
                runner_id: runner.id().to_string(),
                model: String::new(),
                mode: String::new(),
                prompt: "질문".into(),
                step: 0,
                cwd: None,
                effort: None,
            })
            .await
            .expect_err("an empty answer is not an answer");

        assert!(err.contains("답 없이"), "{err}");
        assert!(err.contains("\"command\" permission"), "the CLI's own reason travels: {err}");
    }

    /// Security review S-02. A one-shot CLI's logs go in a folder per conversation, and the
    /// conversation id is the page's: as a path component, an absolute one put `stdout.log` and
    /// `stderr.log` in any folder this user can write. The folder's name is the app's own now.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_one_shot_turn_never_writes_its_logs_where_the_conversation_id_points() {
        use std::os::unix::fs::PermissionsExt;
        const SERVER: &str = "https://issue.example-a.test";

        let mem = crate::runtime::test_ctx::InMemoryRuntimeContext::new();
        let dir = mem.dir().to_path_buf();
        let script = dir.join("fake-cli.sh");
        std::fs::write(&script, "#!/bin/sh\necho answer\n").expect("write the fake CLI");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let ctx: super::super::SharedRuntime = Arc::new(mem);
        let mut settings = super::super::sessions::load_settings(ctx.as_ref()).await.unwrap();
        settings.default_cwd = Some(dir.display().to_string());
        super::super::sessions::save_settings(ctx.as_ref(), settings).await.unwrap();
        super::super::runners::save(
            ctx.as_ref(),
            &[super::super::runners::Runner::Cli(super::super::runners::CliRunner {
                id: "rnr_fake".into(),
                r#type: "custom".into(),
                name: "fake".into(),
                binary: script.display().to_string(),
                args_template: vec!["{{prompt}}".into()],
                stdin_mode: "arg".into(),
                cwd_required: true,
                ..Default::default()
            })],
        )
        .await
        .expect("seed the runner");

        let victim = tempfile::tempdir().unwrap();
        let model = RuntimeModelRunner::new(ctx.clone(), super::super::sessions::SessionStore::new());
        let answer = model
            .send(ModelTurn {
                deployment_id: SERVER.into(),
                conversation_id: victim.path().display().to_string(),
                runner_id: "rnr_fake".into(),
                model: String::new(),
                mode: String::new(),
                prompt: "질문".into(),
                step: 0,
                cwd: None,
                effort: None,
            })
            .await
            .expect("the turn answers");

        assert_eq!(answer.trim(), "answer");
        let written: Vec<_> = std::fs::read_dir(victim.path()).unwrap().flatten().map(|e| e.path()).collect();
        assert!(written.is_empty(), "the logs landed where the page pointed: {written:?}");
    }

    /// RLY-5-103. The exact lines a codex `app-server` wrote into a quick chat's `stream.jsonl`
    /// when the workspace had no credits: the app read no text, saw no error, and closed an empty
    /// answer. These are that session's own words.
    #[test]
    fn a_codex_error_line_names_the_failure_and_a_failed_turn_repeats_it() {
        let error_line = serde_json::json!({
            "type": "codex", "method": "error",
            "params": { "error": { "message": "Your workspace is out of credits. Add credits to continue.", "codexErrorInfo": "usageLimitExceeded" }, "willRetry": false }
        });
        assert_eq!(
            error_of(&error_line).as_deref(),
            Some("Your workspace is out of credits. Add credits to continue.")
        );

        let failed_turn = serde_json::json!({
            "type": "codex", "method": "turn/completed",
            "params": { "turn": { "id": "t1", "status": "failed", "error": { "message": "Your workspace is out of credits. Add credits to continue." } } }
        });
        assert!(error_of(&failed_turn).is_some());

        // A turn that completed is not a failure, whatever else it carries.
        let done = serde_json::json!({
            "type": "codex", "method": "turn/completed",
            "params": { "turn": { "id": "t1", "status": "completed", "items": [] } }
        });
        assert_eq!(error_of(&done), None);
    }

    /// Claude's `result` line says `is_error`; an ordinary result and an assistant message do not.
    #[test]
    fn a_claude_error_result_is_a_failure_and_ordinary_lines_are_not() {
        let failed = serde_json::json!({ "type": "result", "is_error": true, "result": "Credit balance is too low" });
        assert_eq!(error_of(&failed).as_deref(), Some("Credit balance is too low"));
        let fine = serde_json::json!({ "type": "result", "is_error": false, "result": "done" });
        assert_eq!(error_of(&fine), None);
        // The negative control: the reply reader's own input is never an error.
        let reply = serde_json::json!({ "type": "assistant", "message": { "content": [{ "type": "text", "text": "찾았습니다." }] } });
        assert_eq!(error_of(&reply), None);
    }

    /// RLY-5-41. The reply reader sees the raw CLI lines, not the bridge's output, so the
    /// streamed-then-whole shape of Claude Code has to be folded here too.
    #[test]
    fn a_streamed_reply_is_read_once_when_the_whole_message_follows() {
        let mut streamed = false;
        let mut text = String::new();
        for line in [
            serde_json::json!({ "type": "stream_event", "event": { "delta": { "text": "여기" } } }),
            serde_json::json!({ "type": "stream_event", "event": { "delta": { "text": "입니다." } } }),
            serde_json::json!({
                "type": "assistant",
                "message": { "content": [{ "type": "text", "text": "여기입니다." }] }
            }),
        ] {
            read_reply(&line, &mut streamed, &mut text);
        }
        assert_eq!(text, "여기입니다.");
    }

    /// A CLI that does not stream sends the whole message only, and that is the reply.
    #[test]
    fn an_unstreamed_reply_is_still_read() {
        let mut streamed = false;
        let mut text = String::new();
        read_reply(
            &serde_json::json!({
                "type": "assistant",
                "message": { "content": [{ "type": "text", "text": "찾았습니다." }] }
            }),
            &mut streamed,
            &mut text,
        );
        assert_eq!(text, "찾았습니다.");
    }

    #[test]
    fn a_bare_json_object_is_a_tool_call_and_its_prose_is_empty() {
        let call = parse_tool_call(r#"{"tool":"search_issues","input":{"keyword":"토큰"}}"#).expect("a call");
        assert_eq!(call.tool, "search_issues");
        assert_eq!(call.input["keyword"], "토큰");
        assert_eq!(call.prose, "");
    }

    #[test]
    fn a_sentence_either_side_of_the_call_is_kept_as_prose() {
        let call = parse_tool_call("먼저 찾아볼게요.\n{\"tool\":\"search_issues\",\"input\":{}}\n곧 알려드릴게요.")
            .expect("a call");
        assert_eq!(call.tool, "search_issues");
        assert!(call.prose.contains("먼저 찾아볼게요"));
        assert!(call.prose.contains("곧 알려드릴게요"));
    }

    #[test]
    fn a_fenced_call_is_read_and_a_plain_answer_is_not_a_call() {
        let call = parse_tool_call("설명입니다\n```json\n{\"tool\":\"get_issue\",\"input\":{\"code\":\"FON-1\"}}\n```")
            .expect("a call");
        assert_eq!(call.tool, "get_issue");
        assert_eq!(call.prose, "설명입니다");

        assert!(parse_tool_call("릴리스에 묶여 있지 않습니다. {아무것도 아님}").is_none());
        assert!(parse_tool_call("   ").is_none());
    }

    #[test]
    fn a_call_left_inside_an_answer_is_removed_before_it_is_shown() {
        let shown = strip_tool_json("문서관리 화면을 열었습니다. {\"tool\":\"navigate_to\",\"input\":{}} 확인해 주세요.");
        assert!(!shown.contains("navigate_to"), "protocol must not leak into the conversation: {shown}");
        assert!(shown.starts_with("문서관리 화면을 열었습니다."));
    }

    #[test]
    fn a_result_is_summarised_by_shape_rather_than_by_content() {
        assert_eq!(describe_result(&serde_json::json!([1, 2, 3])), "3건");
        assert_eq!(describe_result(&serde_json::json!({ "items": [1] })), "1건");
        assert_eq!(describe_result(&serde_json::json!({ "ok": true })), "완료");
        assert_eq!(describe_result(&serde_json::Value::Null), "결과 없음");
    }

    /// The browser splits every summary on `" · "` into tool and detail; "create_issue 적용됨" read
    /// as a tool named that, with no detail.
    #[test]
    fn an_applied_summary_splits_into_tool_and_detail() {
        let summary = applied_summary("create_issue");
        let (tool, detail) = summary.split_once(" · ").expect("tool · detail");
        assert_eq!(tool, "create_issue");
        assert_eq!(detail, "적용됨");
    }

    /// The follow-up prompt carries the server's result, not only the tool name.
    #[test]
    fn the_applied_prompt_carries_each_tool_and_its_result() {
        let prompt = applied_prompt(&[
            AppliedChange { tool: "create_issue".into(), result: serde_json::json!({ "code": "FON-12" }) },
            AppliedChange { tool: "create_issue".into(), result: serde_json::json!({ "code": "FON-13" }) },
        ]);
        assert!(prompt.starts_with("[tool_result · 적용됨]"), "{prompt}");
        assert!(prompt.contains("FON-12") && prompt.contains("FON-13"), "{prompt}");
        assert!(!prompt.contains("[user]"), "an app-started turn is not the user speaking: {prompt}");
    }

    #[test]
    fn the_brief_carries_the_issue_and_the_instruction_and_nothing_else() {
        let brief = issue_brief(
            &serde_json::json!({
                "issueCode": "FON-12",
                "issue": { "title": "로그인 실패", "description": "토큰 만료" },
                "instruction": "테스트부터",
            }),
            "FON-12",
        );
        assert!(brief.contains("FON-12"));
        assert!(brief.contains("로그인 실패"));
        assert!(brief.contains("테스트부터"));
        assert!(!brief.contains('/'), "no path belongs in a brief: {brief}");
    }
}
