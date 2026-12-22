//! One-shot conversations — no resident child; each prompt is one turn (plan P3 §1.7, P4 §2–3).
//!
//! A conversation's run path is chosen once, at `conversation.start`, from its runner
//! (`sessions::run_path_of`): a runner that speaks a resident-session protocol holds a CLI session
//! for the conversation, and every other runner answers each prompt here — an HTTP runner through
//! its dialect and the tool loop (`toolloop`), a CLI with no session protocol as one child process.
//!
//! The coordinator spawns the turn and answers the command at once (§4.2: accepted is not
//! completed); what the page then sees are the turn's events — `turn.started`, the answer as
//! `conversation.delta`s as it streams, `conversation.tool-call` / `tool-result` for each tool the
//! loop ran, `turn.ended` with the turn's usage, or a `runtime.error` when it could not answer.
//! Closing the tab cancels nothing; `conversation.interrupt`, `stop`, `remove` and 전체 작업 중단 do,
//! through the turn's one [`Cancel`].
//!
//! The tracker loop this file grew out of read a tool call out of the model's prose. That parser is
//! not ported (security review S-13): the loop that replaced it reads only the vendor's native
//! tool-call field.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use rand_core::{OsRng, RngCore};

use super::cancel::Cancel;
use super::commands::coded_rejection;
use super::context::RuntimeContext;
use super::outbox::EventLog;
use super::protocol::{
    reject, ConversationDelta, ConversationToolCall, ConversationToolResult, InnerEvent, RuntimeErrorEvent, TurnEnded,
    TurnStarted, TurnUsage, TOOL_SOURCE_HOST,
};
use super::turns;

/// A future one of this module's traits returns. Same shape as `commands::BackendFuture` — one
/// boxed future does not justify pulling in `async-trait`.
pub type OneshotFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The stored run path of a conversation that holds a resident CLI session.
pub const RUN_PATH_RESIDENT: &str = "resident";
/// The stored run path of a conversation answered one turn per prompt, with no resident child.
pub const RUN_PATH_ONESHOT: &str = "oneshot";

/// Which path a conversation on this runner takes. Decided once, at `conversation.start`.
///
/// A runner that cannot be found is `resident`: the start then goes through `sessions::start`, which
/// refuses it with `runner_not_found` exactly as before, rather than starting a conversation whose
/// first prompt fails.
pub async fn run_path(ctx: &dyn RuntimeContext, runner_id: &str) -> &'static str {
    match super::runners::find(ctx, runner_id).await {
        Ok(runner) => run_path_name(&runner),
        _ => RUN_PATH_RESIDENT,
    }
}

/// The stored name of `runner`'s run path.
pub fn run_path_name(runner: &super::runners::Runner) -> &'static str {
    match super::sessions::run_path_of(runner) {
        super::sessions::RunPath::OneShot(_) => RUN_PATH_ONESHOT,
        super::sessions::RunPath::Resident(_) => RUN_PATH_RESIDENT,
    }
}

/// The ceilings one turn runs under.
#[derive(Debug, Clone, Copy)]
pub struct OneshotConfig {
    /// How long a turn may go without producing anything — no text, no tool call, no result — while
    /// no permission prompt of its conversation is open, before it is abandoned.
    pub model_timeout: Duration,
}

impl Default for OneshotConfig {
    fn default() -> OneshotConfig {
        OneshotConfig {
            model_timeout: Duration::from_secs(300),
        }
    }
}

/// What a turn hands the model.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModelTurn {
    pub deployment_id: String,
    pub conversation_id: String,
    /// The turn's own id, as `turn.started` named it.
    pub turn_id: String,
    pub runner_id: String,
    pub model: String,
    pub mode: String,
    pub prompt: String,
    /// The `wks_` workspace the conversation was started in; `None` is the app's default folder.
    /// A runner that spawns derives its directory from this at the spawn (S-29).
    pub workspace_id: Option<String>,
    /// The directory [`Oneshot`] derived for this turn just before the call, for a runner that does
    /// not spawn (an HTTP endpoint, a test double) and for the record.
    pub cwd: Option<String>,
    /// The conversation's thinking effort, from its start record. `None` is the runner's own
    /// default.
    pub effort: Option<String>,
    /// [`PromptInput::unrestricted_allowed`].
    pub unrestricted_allowed: bool,
    /// [`PromptInput::stop_epoch`].
    pub stop_epoch: u64,
    /// [`PromptInput::pictures`].
    pub pictures: Vec<super::pictures::Picture>,
}

/// One tool call as a turn reports it — the app's own id, the host's tool name, the arguments as
/// far as an event carries them.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolCallShown {
    pub tool_use_id: String,
    pub name: String,
    pub input: serde_json::Value,
    pub input_truncated: bool,
    /// The call that started the sub-agent which made this call; `None` for the main agent's own.
    pub parent: Option<String>,
    /// This call starts a sub-agent (the tool loop's `run_subagent`).
    pub subagent: bool,
}

/// Where a turn's output goes while it runs: the conversation's events. Each call is also the
/// turn's sign of life (see [`OneshotConfig::model_timeout`]).
pub trait TurnOutput: Send + Sync {
    /// Text of the answer, as it arrives.
    fn delta(&self, text: &str);
    /// Text a sub-agent wrote, under the call that started it (`parent`). Not the answer: an
    /// output that keeps only the answer takes it as a sign of life.
    fn subagent_delta(&self, parent: &str, text: &str) {
        let _ = (parent, text);
        self.alive();
    }
    /// A tool call the loop is about to put to the gate.
    fn tool_call(&self, call: &ToolCallShown);
    /// What it answered.
    fn tool_result(&self, tool_use_id: &str, ok: bool, text: &str, truncated: bool);
    /// The runner is working though it has nothing to show yet (a CLI writing output that is shown
    /// only whole, at the end; a model streaming its thinking or a tool call's arguments).
    fn alive(&self) {}
}

/// A turn that ended without failing.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TurnDone {
    pub usage: Option<TurnUsage>,
}

/// A turn that failed: the `runtime.error` code and the sentence a person reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnFailure {
    pub code: String,
    pub message: String,
}

impl TurnFailure {
    pub fn new(code: &str, message: impl Into<String>) -> TurnFailure {
        TurnFailure { code: code.to_string(), message: message.into() }
    }
}

impl From<String> for TurnFailure {
    fn from(message: String) -> TurnFailure {
        TurnFailure::new(reject::MODEL_ERROR, message)
    }
}

/// One prompt in, a turn out: text through `out` as it comes, then done or failed. `cancel` is the
/// turn's; a runner races everything it waits on with it.
pub trait ModelRunner: Send + Sync {
    fn send<'a>(
        &'a self,
        turn: ModelTurn,
        out: &'a dyn TurnOutput,
        cancel: &'a Cancel,
    ) -> OneshotFuture<'a, Result<TurnDone, TurnFailure>>;
}

#[derive(Default)]
struct ConversationState {
    /// The turn in flight's, set by `conversation.interrupt` (and stop, remove).
    cancel: Cancel,
    /// A turn is in flight, or one is queued behind it.
    running: bool,
    /// Prompts sent while a turn was in flight, run one after another when it ends — what the chat
    /// promises ("handled after the current turn"). An interrupt cancels them with the turn in
    /// flight: each then ends `interrupted` with nothing sent.
    queued: std::collections::VecDeque<Queued>,
}

/// A prompt waiting for the turn in flight to end.
struct Queued {
    input: PromptInput,
    copies: Option<super::attachments::TurnCopies>,
    turn_id: String,
    cancel: Cancel,
}

/// How many prompts may wait behind the turn in flight; one more is refused.
pub const QUEUED_PROMPTS: usize = 4;

/// The coordinator. One per app; the key is the `(origin, conversation)` pair.
pub struct Oneshot {
    ctx: Arc<dyn RuntimeContext>,
    log: EventLog,
    model: Arc<dyn ModelRunner>,
    config: OneshotConfig,
    state: Mutex<HashMap<(String, String), ConversationState>>,
}

/// What `conversation.prompt` carries into a one-shot conversation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PromptInput {
    pub command_id: String,
    pub text: String,
    /// Whether this computer's bypass grant held for the conversation when the prompt was accepted
    /// — what lets a one-shot CLI in its unrestricted form be spawned (plan §3.3).
    pub unrestricted_allowed: bool,
    /// The origin's stop epoch (`SessionStore::stop_epoch`) when the prompt was accepted. A
    /// 전체 작업 중단 after that and before the turn runs is seen as a changed epoch: nothing is sent.
    pub stop_epoch: u64,
    /// The prompt's attached pictures (`runtime::pictures`), for an HTTP model that sees them.
    /// Empty for every other turn.
    pub pictures: Vec<super::pictures::Picture>,
}

impl Oneshot {
    pub fn new(ctx: Arc<dyn RuntimeContext>, model: Arc<dyn ModelRunner>) -> Oneshot {
        Oneshot::with_config(ctx, model, OneshotConfig::default())
    }

    pub fn with_config(
        ctx: Arc<dyn RuntimeContext>,
        model: Arc<dyn ModelRunner>,
        config: OneshotConfig,
    ) -> Oneshot {
        Oneshot {
            log: EventLog::new(Arc::clone(&ctx)),
            ctx,
            model,
            config,
            state: Mutex::new(HashMap::new()),
        }
    }

    /// Whether a turn of this conversation is in flight. For `wait_for_idle` and for the tests.
    pub fn is_running(&self, deployment_id: &str, conversation_id: &str) -> bool {
        self.state
            .lock()
            .expect("oneshot lock")
            .get(&key(deployment_id, conversation_id))
            .is_some_and(|s| s.running)
    }

    /// Blocks until the conversation has no turn in flight, or the deadline passes.
    pub async fn wait_for_idle(
        &self,
        deployment_id: &str,
        conversation_id: &str,
        timeout: Duration,
    ) -> bool {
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
    /// Not awaited: a model call can take minutes, and the command that started it is answered over
    /// one loopback request. The turn runs off the conversation's lane, so a `permission.respond`
    /// for a tool the turn is waiting on can still be executed (plan §1.5, "Lanes").
    pub fn prompt(
        self: &Arc<Self>,
        deployment_id: &str,
        conversation_id: &str,
        input: PromptInput,
    ) -> Result<serde_json::Value, String> {
        self.prompt_keeping(deployment_id, conversation_id, input, None)
    }

    /// [`prompt`](Self::prompt), keeping `copies` — the plaintext copies of the prompt's attachments
    /// (S-18) — until the turn is over, however it ends; a prompt that is refused drops them now.
    pub fn prompt_keeping(
        self: &Arc<Self>,
        deployment_id: &str,
        conversation_id: &str,
        input: PromptInput,
        copies: Option<super::attachments::TurnCopies>,
    ) -> Result<serde_json::Value, String> {
        let turn_id = new_turn_id();
        let cancel = {
            let mut state = self.state.lock().expect("oneshot lock");
            let entry = state
                .entry(key(deployment_id, conversation_id))
                .or_default();
            if entry.running {
                // Sent while a turn runs: it waits for that turn, as the chat says it will.
                if entry.queued.len() >= QUEUED_PROMPTS {
                    return Err(coded_rejection(
                        reject::PREEMPTED,
                        "앞선 메시지가 아직 처리되지 않았습니다. 지금 작업이 끝난 뒤 다시 보내 주십시오.",
                    ));
                }
                entry.queued.push_back(Queued { input, copies, turn_id: turn_id.clone(), cancel: Cancel::new() });
                return Ok(serde_json::json!({ "accepted": true, "turnId": turn_id, "queued": true }));
            }
            entry.running = true;
            // A fresh one per turn: an interrupt of the previous turn must not cancel this one.
            entry.cancel = Cancel::new();
            entry.cancel.clone()
        };

        let me = Arc::clone(self);
        let deployment = deployment_id.to_string();
        let conversation = conversation_id.to_string();
        let mut next = Queued { input, copies, turn_id: turn_id.clone(), cancel };
        tokio::spawn(async move {
            loop {
                let Queued { input, copies, turn_id, cancel } = next;
                me.run_turn(&deployment, &conversation, input, &turn_id, cancel).await;
                drop(copies);
                let mut state = me.state.lock().expect("oneshot lock");
                let Some(entry) = state.get_mut(&key(&deployment, &conversation)) else { break };
                match entry.queued.pop_front() {
                    Some(queued) => {
                        entry.cancel = queued.cancel.clone();
                        next = queued;
                    }
                    None => {
                        entry.running = false;
                        break;
                    }
                }
            }
        });

        Ok(serde_json::json!({ "accepted": true, "turnId": turn_id }))
    }

    /// Awaits a turn while it shows signs of life (IST-22): the turn is abandoned only when it has
    /// produced nothing for [`OneshotConfig::model_timeout`] **and** no permission prompt of this
    /// conversation is open. A prompt no longer expires and a model waiting on one is not stuck,
    /// so with one open the clock starts again. `None` is the timeout.
    async fn within_model_timeout<T>(
        &self,
        deployment_id: &str,
        conversation_id: &str,
        activity: &Activity,
        reply: impl Future<Output = T>,
    ) -> Option<T> {
        let permissions = super::permissions::PermissionTable::new(Arc::clone(&self.ctx));
        let mut reply = std::pin::pin!(reply);
        loop {
            let deadline = activity.last() + self.config.model_timeout;
            match tokio::time::timeout_at(deadline, &mut reply).await {
                Ok(value) => return Some(value),
                Err(_) => {
                    if activity.last() + self.config.model_timeout > tokio::time::Instant::now() {
                        continue;
                    }
                    let waiting = permissions
                        .pending(deployment_id, conversation_id)
                        .is_ok_and(|open| !open.is_empty());
                    if !waiting {
                        return None;
                    }
                    activity.touch();
                }
            }
        }
    }

    /// Ends the turn in flight: its cancel is set, which every wait of the turn races — the model
    /// request, a stream read, an approval, a tool call, a CLI child.
    pub async fn interrupt(
        &self,
        deployment_id: &str,
        conversation_id: &str,
    ) -> Result<serde_json::Value, String> {
        let cancels: Option<Vec<Cancel>> = self
            .state
            .lock()
            .expect("oneshot lock")
            .get(&key(deployment_id, conversation_id))
            .filter(|s| s.running)
            .map(|s| std::iter::once(s.cancel.clone()).chain(s.queued.iter().map(|q| q.cancel.clone())).collect());
        let Some(cancels) = cancels else {
            return Ok(serde_json::json!({ "interrupted": false }));
        };
        // The prompts queued behind it too: each ends `interrupted` with nothing sent.
        for cancel in cancels {
            cancel.cancel();
        }
        Ok(serde_json::json!({ "interrupted": true }))
    }

    async fn run_turn(
        &self,
        deployment_id: &str,
        conversation_id: &str,
        input: PromptInput,
        turn_id: &str,
        cancel: Cancel,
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

        let (outcome, usage) = self
            .answer(deployment_id, conversation_id, &input, turn_id, &cancel)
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
                usage,
            }),
        );
    }

    /// One turn. Returns §4.2's `turn.ended.outcome` and the turn's usage.
    async fn answer(
        &self,
        deployment_id: &str,
        conversation_id: &str,
        input: &PromptInput,
        turn_id: &str,
        cancel: &Cancel,
    ) -> (&'static str, Option<TurnUsage>) {
        let start =
            super::conversations::load_start(self.ctx.as_ref(), deployment_id, conversation_id)
                .unwrap_or_default();
        let workspace_id = start.workspace();
        // The folder the app's rule names for this conversation, if it names one.
        let rule = match super::sessions::stored_rule(self.ctx.as_ref(), deployment_id, conversation_id) {
            Ok(rule) => rule,
            Err(e) => {
                self.fail(deployment_id, conversation_id, &input.command_id, reject::STORAGE_UNAVAILABLE, &e.to_string());
                return ("failed", None);
            }
        };
        // Derived now (S-29): a workspace that is unknown, rootless, foreign or no longer allowed —
        // or no workspace, for an origin the default folder is not for — fails the turn before the
        // model is asked anything.
        let cwd = match &rule.folder {
            Some(folder) => super::sandbox::rule_folder(self.ctx.as_ref(), folder).map_err(|message| (reject::RUNTIME, message)),
            None => super::sandbox::cwd_for(self.ctx.as_ref(), deployment_id, workspace_id.as_deref())
                .await
                .map_err(|e| (e.code(), e.message())),
        };
        let cwd = match cwd {
            Ok(cwd) => cwd.display().to_string(),
            Err((code, message)) => {
                self.fail(deployment_id, conversation_id, &input.command_id, code, &message);
                return ("failed", None);
            }
        };
        if cancel.is_cancelled() {
            return ("interrupted", None);
        }
        let out = Recorder {
            oneshot: self,
            deployment_id,
            conversation_id,
            turn_id,
            activity: Activity::new(),
            cancel,
        };
        let reply = self
            .within_model_timeout(
                deployment_id,
                conversation_id,
                &out.activity,
                self.model.send(
                    ModelTurn {
                        deployment_id: deployment_id.to_string(),
                        conversation_id: conversation_id.to_string(),
                        turn_id: turn_id.to_string(),
                        runner_id: start.runner_id.clone(),
                        model: start.model.clone(),
                        mode: start.mode.clone(),
                        prompt: input.text.clone(),
                        workspace_id,
                        cwd: Some(cwd),
                        effort: start.effort.clone(),
                        unrestricted_allowed: input.unrestricted_allowed,
                        stop_epoch: input.stop_epoch,
                        pictures: input.pictures.clone(),
                    },
                    &out,
                    cancel,
                ),
            )
            .await;
        // Checked after the wait too: a cancel that lands mid-reply is honoured before the reply is
        // recorded as completed.
        if cancel.is_cancelled() {
            let usage = match reply {
                Some(Ok(done)) => done.usage,
                _ => None,
            };
            return ("interrupted", usage);
        }
        match reply {
            Some(Ok(done)) => {
                // Whatever limit the account reported is over (plan §5.6).
                super::accounts::record_turn_succeeded(&start.runner_id);
                ("completed", done.usage)
            }
            Some(Err(failure)) => {
                self.fail(deployment_id, conversation_id, &input.command_id, &failure.code, &failure.message);
                ("failed", None)
            }
            None => {
                // The runner's future is gone; whatever it started is told to stop as well.
                cancel.cancel();
                self.fail(
                    deployment_id,
                    conversation_id,
                    &input.command_id,
                    reject::MODEL_ERROR,
                    "모델이 제한 시간 안에 응답하지 않았습니다.",
                );
                ("failed", None)
            }
        }
    }

    fn fail(
        &self,
        deployment_id: &str,
        conversation_id: &str,
        command_id: &str,
        code: &str,
        message: &str,
    ) {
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
            eprintln!("[relay] one-shot event not recorded: {e}");
        }
    }

    fn revision(&self, deployment_id: &str, conversation_id: &str) -> u32 {
        turns::read(self.ctx.as_ref(), deployment_id, conversation_id)
            .ok()
            .flatten()
            .map(|row| row.revision)
            .unwrap_or(0)
    }
}

/// When a turn last showed a sign of life.
struct Activity(Mutex<tokio::time::Instant>);

impl Activity {
    fn new() -> Activity {
        Activity(Mutex::new(tokio::time::Instant::now()))
    }

    fn touch(&self) {
        *self.0.lock().expect("activity") = tokio::time::Instant::now();
    }

    fn last(&self) -> tokio::time::Instant {
        *self.0.lock().expect("activity")
    }
}

/// [`TurnOutput`] onto the conversation's events.
struct Recorder<'a> {
    oneshot: &'a Oneshot,
    deployment_id: &'a str,
    conversation_id: &'a str,
    turn_id: &'a str,
    activity: Activity,
    /// Text that arrives after the turn was cancelled is not recorded: the turn ends `interrupted`
    /// with what had been shown.
    cancel: &'a Cancel,
}

impl TurnOutput for Recorder<'_> {
    fn alive(&self) {
        self.activity.touch();
    }

    fn delta(&self, text: &str) {
        self.text(None, text);
    }

    fn subagent_delta(&self, parent: &str, text: &str) {
        self.text(Some(parent), text);
    }

    fn tool_call(&self, call: &ToolCallShown) {
        self.activity.touch();
        self.oneshot.record(
            self.deployment_id,
            self.conversation_id,
            InnerEvent::ConversationToolCall(ConversationToolCall {
                conversation_id: self.conversation_id.to_string(),
                generation: 0,
                seq: 0,
                emitted_at_ms: 0,
                turn_id: self.turn_id.to_string(),
                tool_use_id: call.tool_use_id.clone(),
                name: call.name.clone(),
                input: call.input.clone(),
                input_truncated: call.input_truncated,
                // The loop's own `run_subagent` is not a host's tool; every other call went to the
                // gate.
                source: (!call.subagent).then(|| TOOL_SOURCE_HOST.to_string()),
                subagent: call.subagent,
                parent_tool_use_id: call.parent.clone(),
            }),
        );
    }

    fn tool_result(&self, tool_use_id: &str, ok: bool, text: &str, truncated: bool) {
        self.activity.touch();
        self.oneshot.record(
            self.deployment_id,
            self.conversation_id,
            InnerEvent::ConversationToolResult(ConversationToolResult {
                conversation_id: self.conversation_id.to_string(),
                generation: 0,
                seq: 0,
                emitted_at_ms: 0,
                turn_id: self.turn_id.to_string(),
                tool_use_id: tool_use_id.to_string(),
                ok,
                text: text.to_string(),
                truncated,
            }),
        );
    }
}

impl Recorder<'_> {
    /// One piece of text: the answer's (`parent` `None`) or a sub-agent's.
    fn text(&self, parent: Option<&str>, text: &str) {
        self.activity.touch();
        if text.is_empty() || self.cancel.is_cancelled() {
            return;
        }
        self.oneshot.record(
            self.deployment_id,
            self.conversation_id,
            InnerEvent::ConversationDelta(ConversationDelta {
                conversation_id: self.conversation_id.to_string(),
                generation: 0,
                seq: 0,
                emitted_at_ms: 0,
                turn_id: self.turn_id.to_string(),
                channel: "assistant".into(),
                text_delta: text.to_string(),
                from_app: false,
                parent_tool_use_id: parent.map(str::to_string),
            }),
        );
    }
}

fn key(a: &str, b: &str) -> (String, String) {
    (a.to_string(), b.to_string())
}

fn new_turn_id() -> String {
    let mut bytes = [0u8; 16];
    OsRng.fill_bytes(&mut bytes);
    format!("turn_{}", URL_SAFE_NO_PAD.encode(bytes))
}

/// The turn's [`Cancel`] as the flag `transports::run` takes, for as long as the guard lives.
struct CancelFlag {
    flag: Arc<AtomicBool>,
    watcher: tokio::task::JoinHandle<()>,
}

impl CancelFlag {
    fn of(cancel: &Cancel) -> CancelFlag {
        let flag = Arc::new(AtomicBool::new(cancel.is_cancelled()));
        let watcher = {
            let (cancel, flag) = (cancel.clone(), Arc::clone(&flag));
            tokio::spawn(async move {
                cancel.cancelled().await;
                flag.store(true, std::sync::atomic::Ordering::SeqCst);
            })
        };
        CancelFlag { flag, watcher }
    }
}

impl Drop for CancelFlag {
    fn drop(&mut self) {
        self.watcher.abort();
    }
}

/// [`ModelRunner`] over the runtime: an HTTP runner through its dialect, with the model history
/// sealed in `model_messages`; a CLI with no session protocol as one child per turn.
pub struct RuntimeModelRunner {
    ctx: super::SharedRuntime,
    sessions: super::sessions::SessionStore,
    /// `(deployment, conversation) -> transcript`, for a one-shot CLI with no native session of its
    /// own (RLY-5-102).
    history: Mutex<HashMap<(String, String), Vec<super::transports::ChatMessage>>>,
    /// `(deployment, conversation) -> the CLI's own conversation id`, for a one-shot CLI that can
    /// continue a thread by id (`agy --conversation <id>`) rather than by replaying it.
    oneshot_ids: Mutex<HashMap<(String, String), String>>,
    /// The model silence an HTTP turn allows; `limits::MODEL_SILENCE` but in tests.
    silence: Duration,
    /// A test's gate, in place of the core's.
    tools: Mutex<Option<Arc<dyn super::toolhost::gate::ToolAccess>>>,
}

impl RuntimeModelRunner {
    pub fn new(
        ctx: super::SharedRuntime,
        sessions: super::sessions::SessionStore,
    ) -> RuntimeModelRunner {
        RuntimeModelRunner {
            ctx,
            sessions,
            history: Mutex::new(HashMap::new()),
            oneshot_ids: Mutex::new(HashMap::new()),
            silence: super::toolhost::limits::MODEL_SILENCE,
            tools: Mutex::new(None),
        }
    }

    /// A shorter model silence for an HTTP turn, for tests.
    pub fn with_model_silence(mut self, silence: Duration) -> RuntimeModelRunner {
        self.silence = silence;
        self
    }

    /// One HTTP turn: the stored history, the prompt, and the tool loop (plan §2.3–2.8) — the gate's
    /// tools where this runner and model may have them, none otherwise.
    async fn http_turn(
        &self,
        turn: &ModelTurn,
        runner: &super::runners::HttpRunner,
        out: &dyn TurnOutput,
        cancel: &Cancel,
    ) -> Result<TurnDone, TurnFailure> {
        use super::providers::{http::HttpDialect, system_text, ModelError};
        use super::toolloop::{self, LoopEnd, LoopTurn};
        let (origin, conversation) = (turn.deployment_id.as_str(), turn.conversation_id.as_str());
        let conversation_id = super::ids::ConversationId::parse(conversation)
            .map_err(|_| TurnFailure::new(reject::MODEL_ERROR, "대화 id 가 올바르지 않습니다."))?;
        // A request names its model. A conversation with none picked takes the first the agent
        // lists, as an ask does (`runner_ask::model_for`): sent empty, the server answers something
        // like "unknown provider for model", which says nothing of what to do.
        let model: &str = match turn.model.as_str() {
            "" => runner.models.first().map(String::as_str).ok_or_else(|| {
                TurnFailure::new(
                    reject::MODEL_NOT_ALLOWED,
                    "이 에이전트에 선택한 모델이 없습니다. 설정의 모델 선택에서 모델을 선택하거나, 대화에서 모델을 선택한 뒤 다시 보내십시오.",
                )
            })?,
            named => named,
        };
        // The address and key it answers at now, for a server the app runs (`managed_http`) —
        // which may have to start first, so raced with the cancel too.
        let mut live = tokio::select! {
            live = super::managed_http::live(runner, model) => live.map_err(|e| TurnFailure::new(reject::MODEL_ERROR, e))?,
            () = cancel.cancelled() => return Ok(TurnDone { usage: None }),
        };
        // Raced with the cancel: an interrupt does not wait out a slow probe.
        let support = tokio::select! {
            support = toolloop::tool_support(&live, model) => support,
            () = cancel.cancelled() => toolloop::ToolSupport::None,
        };
        let built_in = super::managed_http::source(&live.r#type).is_some();
        // The built-in model works with tools without thinking first: measured, it finishes the
        // work sooner and more often so (the maker eval, 2026-12-19). Unless its source says.
        if built_in && support.offers() {
            no_thinking(&mut live.to_mut().served_body);
        }
        let runner: &super::runners::HttpRunner = &live;
        // Whether a tool's pictures go to this model: answered from the probe `tool_support` made.
        let takes_pictures = tokio::select! {
            takes = super::providers::capability::model_takes_pictures(runner, model) => takes,
            () = cancel.cancelled() => false,
        };
        let gate = self.tool_access();
        let history = toolloop::history::load(self.ctx.as_ref(), origin, conversation);
        // Plan §4.4: the workspace's `extraPrompt` and the conversation's `instructions`, after the
        // app's own line, in every request.
        // Unreadable fails the turn before any request: the model is not asked without the role.
        let parts = super::instructions::parts_for(self.ctx.as_ref(), origin, conversation).map_err(|e| {
            TurnFailure::new(reject::STORAGE_UNAVAILABLE, format!("대화 지시를 읽지 못해 묻지 않았습니다: {e}"))
        })?;
        let window_key = format!("{}\u{1f}{model}", runner.id);
        // A conversation in a work folder the person chose, on a model that takes tools, works there
        // with the gate's folder tools (`toolhost::folder`): the coding budget, and a short guide
        // after the app's own parts. The folder is the one `answer` derived for this turn; the
        // gate derives it again at every list and call. Never the app's default folder, and never a
        // conversation the app holds to its own tools (`SessionRule::app_tools_only`): the gate
        // gives it no folder tools, so it gets neither the guide nor the coding budget.
        let confined = super::sessions::stored_rule(self.ctx.as_ref(), origin, conversation).map_or(true, |rule| rule.app_tools_only);
        let folder = turn
            .workspace_id
            .as_ref()
            .and(turn.cwd.as_deref())
            .filter(|_| support.offers() && !confined)
            .map(std::path::Path::new);
        let mut system = system_text(parts.extra_prompt.as_deref(), parts.instructions.as_deref());
        if let Some(folder) = folder {
            system.push_str("\n\n");
            // Plan mode as the turn began; the gate still reads the mode at every list and call.
            let read_only = turn.mode == super::toolhost::gate::PLAN_MODE;
            system.push_str(&super::toolhost::folder::coding_guide(folder, read_only));
        }
        let loop_turn = LoopTurn {
            origin,
            conversation_id: &conversation_id,
            turn_id: &turn.turn_id,
            model,
            system,
            max_output_tokens: toolloop::max_output_tokens(runner),
            offer_tools: support.offers(),
            pictures: &turn.pictures,
            takes_pictures,
            window_key: &window_key,
            coding: folder.is_some(),
            // The built-in model only (`written_calls` — an accepted risk): never another server.
            reads_written_calls: support.offers() && built_in,
            // The built-in model's cut, circling or misread step is asked once more: a small local
            // model trips on these often, and a fresh sample usually goes on.
            retries_failed_steps: built_in,
            // A model with tools may start a sub-agent (`run_subagent`) — never in a conversation
            // held to the app's tools: that rule is the app's tools and nothing else.
            subagents: support.offers() && !confined,
        };
        let dialect = HttpDialect::of_runner(runner).with_silence(self.silence);
        let mut events = LoopOut { out, ctx: self.ctx.as_ref(), origin, conversation };
        let outcome = toolloop::run(&dialect, gate.as_ref(), &loop_turn, history, &turn.prompt, &mut events, cancel).await;
        if let Err(e) = toolloop::history::trim(self.ctx.as_ref(), origin, conversation) {
            eprintln!("[relay] model history not trimmed: {e}");
        }
        if let Err(e) = super::usage::record(
            self.ctx.as_ref(),
            &super::usage::UsageRow {
                origin,
                conversation_id: Some(conversation),
                turn_id: Some(&turn.turn_id),
                runner_id: &runner.id,
                model,
                kind: super::usage::UsageKind::Turn,
                input: outcome.usage.input,
                output: outcome.usage.output,
                cache_read: outcome.usage.cache_read,
                cache_write: outcome.usage.cache_write,
                cost_reported_micros: None,
                at_ms: super::sessions::now_ms().max(0) as u64,
            },
        ) {
            eprintln!("[relay] turn usage not recorded: {e}");
        }
        let usage = Some(turn_usage(outcome.usage));
        match outcome.end {
            LoopEnd::Completed | LoopEnd::Interrupted => Ok(TurnDone { usage }),
            LoopEnd::OutOfTime => Err(TurnFailure::new(reject::MODEL_ERROR, "이 턴이 30분을 넘어 멈췄습니다.")),
            // A server that refuses the first request that offered tools, on an account whose tools
            // were only switched on (§2.2), has none.
            // A refusal for size is not that (`fit::overflow`).
            LoopEnd::Failed { error: ModelError::Status { status: 400, message }, step: 1, tools_offered: true }
                if support == toolloop::ToolSupport::OptIn
                    && super::fit::overflow(&ModelError::Status { status: 400, message: message.clone() }).is_none() =>
            {
                Err(TurnFailure::new(
                    reject::TOOLS_UNSUPPORTED,
                    format!("이 서버나 모델은 도구를 받지 않습니다. 계정의 도구 설정을 끄세요. ({message})"),
                ))
            }
            LoopEnd::Failed { error, .. } => Err(TurnFailure::new(reject::MODEL_ERROR, error.message())),
        }
    }

    /// The gate this runner's turns call: a test's, else the core's (through the session store), else
    /// one that offers nothing.
    fn tool_access(&self) -> Arc<dyn super::toolhost::gate::ToolAccess> {
        if let Some(access) = self.tools.lock().expect("tool access").clone() {
            return access;
        }
        match self.sessions.tool_gate() {
            Some(gate) => gate as Arc<dyn super::toolhost::gate::ToolAccess>,
            None => Arc::new(super::toolloop::NoTools),
        }
    }

    /// Calls the gate through `access` instead of the core's — for tests, with
    /// `toolhost::gate::UncheckedGate` and a scripted host.
    pub fn with_tool_access(self, access: Arc<dyn super::toolhost::gate::ToolAccess>) -> RuntimeModelRunner {
        *self.tools.lock().expect("tool access") = Some(access);
        self
    }

    /// One process per turn, for a CLI that has no resident session (RLY-5-102).
    ///
    /// Continuity comes from whichever of the two the runner has: its native session — the id its
    /// first answer carried, handed back as `previous_session_id` so the preset's `resume_args`
    /// apply — or, without one, the transcript this app keeps. The directory is the one a resident
    /// session would start in: the conversation's workspace or picked folder, else the default
    /// (IST-6).
    async fn ask_once(
        &self,
        turn: &ModelTurn,
        runner: &super::runners::Runner,
        out: &dyn TurnOutput,
        cancel: &Cancel,
    ) -> Result<String, String> {
        let k = key(&turn.deployment_id, &turn.conversation_id);
        let previous = self
            .oneshot_ids
            .lock()
            .expect("oneshot lock")
            .get(&k)
            .cloned();
        let native =
            matches!(runner, super::runners::Runner::Cli(cli) if cli.native_session.is_some());
        let messages = if native {
            Vec::new()
        } else {
            self.history
                .lock()
                .expect("oneshot lock")
                .get(&k)
                .cloned()
                .unwrap_or_default()
        };
        // Derived at this spawn (S-29), not taken from the turn: the app's rule's folder, else the
        // workspace's or the default.
        let rule = super::sessions::stored_rule(self.ctx.as_ref(), &turn.deployment_id, &turn.conversation_id)
            .map_err(|e| format!("대화의 실행 규칙을 읽지 못해 실행하지 않았습니다: {e}"))?;
        let cwd = super::sandbox::conversation_cwd(self.ctx.as_ref(), &turn.deployment_id, turn.workspace_id.as_deref(), &rule)
            .await?
            .display()
            .to_string();
        // The child's stdout and stderr go to files (`transports::cli`), in a directory of this
        // turn's own under the app's data, named by a fresh UUID — never by the page's conversation
        // id, which as a path component pointed these files anywhere (security review S-02) — and
        // removed when the turn is over, as `runner_ask` removes its own (security review S-18:
        // no plaintext copy of the turn stays on disk).
        let log_dir = self
            .ctx
            .origin_file(
                &turn.deployment_id,
                super::context::OriginFile::Scratch,
            )
            .join(uuid::Uuid::new_v4().simple().to_string());
        std::fs::create_dir_all(&log_dir)
            .map_err(|e| format!("로그 폴더를 만들 수 없습니다: {e}"))?;
        // Removed when this turn's future ends in any way — finished, failed, or dropped by a timeout
        // or a shutdown (P3 verification F1): the child's output is not left in clear.
        let _log_dir_guard = RemoveOnDrop(log_dir.clone());
        // Plan §4.4: the app's frame of the conversation's instructions, ahead of the first prompt
        // of a CLI that keeps its own session, and of every replay of one that does not. Only a
        // runner whose prompt goes by stdin or file gets here with instructions —
        // `sessions::start_conversation` refuses the others.
        // Unreadable fails the turn before the spawn: the CLI is not asked without the role.
        let instructions = super::instructions::text_for(self.ctx.as_ref(), &turn.deployment_id, &turn.conversation_id)
            .map_err(|e| format!("대화 지시를 읽지 못해 실행하지 않았습니다: {e}"))?
            .filter(|_| !super::sessions::prompt_only_in_argv(runner));
        let prompt = match instructions {
            Some(text) if !native || previous.is_none() => super::instructions::frame(&text, &turn.prompt),
            _ => turn.prompt.clone(),
        };
        let flag = CancelFlag::of(cancel);
        // The last look before the spawn: a cancel already set (interrupt, stop, 전체 작업 중단) spawns
        // nothing.
        if cancel.is_cancelled() {
            return Err("취소됨".to_string());
        }
        let answer: Result<String, String> = async {
            let (progress, mut seen) = tokio::sync::mpsc::unbounded_channel();
            let run = super::transports::run(
                runner,
                &turn.model,
                &prompt,
                Some(&cwd),
                Arc::clone(&flag.flag),
                &messages,
                previous.as_deref(),
                super::transports::LogPaths {
                    stdout: log_dir.join("stdout.log"),
                    stderr: log_dir.join("stderr.log"),
                },
                progress,
            );
            // The CLI's output, as it is written, is the turn's sign of life: a long run that is
            // working is not timed out as silent.
            tokio::pin!(run);
            let result = loop {
                tokio::select! {
                    result = &mut run => break result?,
                    Some(_) = seen.recv() => out.alive(),
                }
            };

            if let Some(id) = result.session_id.as_deref().filter(|id| !id.is_empty()) {
                self.oneshot_ids
                    .lock()
                    .expect("oneshot lock")
                    .insert(k.clone(), id.to_string());
            }
            // An empty answer is a failed turn, and the CLI's own last words are the reason. `agy`
            // exits 0 with `response: ""` when headless mode denied a tool it wanted, and says so on
            // stderr ("a tool required the "command" permission … re-run with …") — swallowed, that
            // turn ended as 생각하는 중 followed by nothing, which is what the user saw.
            if result.text.trim().is_empty() {
                return Err(super::transports::no_answer_reason(
                    &log_dir.join("stderr.log"),
                ));
            }
            if !native {
                let mut history = self.history.lock().expect("oneshot lock");
                let thread = history.entry(k).or_default();
                thread.push(super::transports::ChatMessage {
                    role: "user".into(),
                    content: turn.prompt.clone(),
                });
                thread.push(super::transports::ChatMessage {
                    role: "assistant".into(),
                    content: result.text.clone(),
                });
            }
            Ok(result.text)
        }
        .await;
        drop(flag);
        answer
    }
}

/// Removes a turn's own scratch folder when dropped.
struct RemoveOnDrop(std::path::PathBuf);

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Removes what one-shot turns and asks left under each origin's `scratch/` — a crash or a power
/// loss runs no drop guard (P3 verification F1). For the app's start-up, before any turn runs;
/// answers how many folders went.
pub fn sweep_scratch(ctx: &dyn RuntimeContext) -> usize {
    let Ok(origins) = super::origins::list(ctx) else { return 0 };
    let mut removed = 0;
    for origin in origins {
        let scratch = ctx.origin_file(&origin.origin, super::context::OriginFile::Scratch);
        for entry in std::fs::read_dir(&scratch).into_iter().flatten().flatten() {
            let path = entry.path();
            // Only what is inside the folder, and not through a link out of it.
            let gone = match entry.file_type() {
                Ok(t) if t.is_dir() => std::fs::remove_dir_all(&path).is_ok(),
                Ok(_) => std::fs::remove_file(&path).is_ok(),
                Err(_) => false,
            };
            removed += usize::from(gone);
        }
    }
    removed
}

/// The loop's events onto the turn's output, and its history into `model_messages`.
struct LoopOut<'a> {
    out: &'a dyn TurnOutput,
    ctx: &'a dyn RuntimeContext,
    origin: &'a str,
    conversation: &'a str,
}

impl super::toolloop::LoopEvents for LoopOut<'_> {
    fn delta(&mut self, text: &str) {
        self.out.delta(text);
    }

    fn subagent_delta(&mut self, parent: &str, text: &str) {
        self.out.subagent_delta(parent, text);
    }

    fn tool_call(&mut self, call: &ToolCallShown) {
        self.out.tool_call(call);
    }

    fn tool_result(&mut self, tool_use_id: &str, outcome: &super::toolhost::ToolOutcome) {
        self.out.tool_result(tool_use_id, outcome.ok, &outcome.text, outcome.truncated);
    }

    fn alive(&mut self) {
        self.out.alive();
    }

    fn keep(&mut self, messages: &[super::providers::Message]) {
        if let Err(e) = super::toolloop::history::append(self.ctx, self.origin, self.conversation, messages) {
            eprintln!("[relay] model history not stored: {e}");
        }
    }
}

/// llama.cpp's switch for a model's thinking, off — unless the request's fields already set it.
fn no_thinking(body: &mut Option<serde_json::Map<String, serde_json::Value>>) {
    let fields = body.get_or_insert_with(serde_json::Map::new);
    let kwargs = fields.entry("chat_template_kwargs").or_insert_with(|| serde_json::json!({}));
    if let Some(kwargs) = kwargs.as_object_mut() {
        kwargs.entry("enable_thinking").or_insert(serde_json::Value::Bool(false));
    }
}

/// The runner a one-shot CLI turn spawns (plan §3.3), decided again at this spawn from the runner
/// as it is now: the restricted form's fixed argv in place of the preset's, or the preset's own
/// argv only while this computer's bypass grant holds. Without it nothing is spawned.
pub fn launch_form(runner: &super::runners::Runner, unrestricted_allowed: bool) -> Result<super::runners::Runner, TurnFailure> {
    let super::runners::Runner::Cli(cli) = runner else {
        return Ok(runner.clone());
    };
    form_for(runner, super::runners::oneshot_policy(&cli.r#type), unrestricted_allowed)
}

fn form_for(
    runner: &super::runners::Runner,
    policy: super::runners::OneshotPolicy,
    unrestricted_allowed: bool,
) -> Result<super::runners::Runner, TurnFailure> {
    let super::runners::Runner::Cli(cli) = runner else {
        return Ok(runner.clone());
    };
    match policy {
        super::runners::OneshotPolicy::Restricted { args } => {
            let mut restricted = cli.clone();
            restricted.args_template = args.iter().map(|a| a.to_string()).collect();
            // The fixed form is all of it: no resume flags the preset would add.
            restricted.native_session = None;
            Ok(super::runners::Runner::Cli(restricted))
        }
        super::runners::OneshotPolicy::Unrestricted if unrestricted_allowed => Ok(runner.clone()),
        super::runners::OneshotPolicy::Unrestricted => Err(TurnFailure::new(
            reject::NATIVE_CONFIRM_REQUIRED,
            "이 에이전트는 묻지 않고 파일을 바꾸고 명령을 실행합니다. 이 컴퓨터에서 허용해야 실행합니다.",
        )),
    }
}

/// A turn's token counts as `turn.ended.usage` carries them.
fn turn_usage(usage: super::providers::Usage) -> TurnUsage {
    TurnUsage {
        input_tokens: Some(usage.input),
        output_tokens: Some(usage.output),
        cache_read_tokens: Some(usage.cache_read),
        cache_write_tokens: Some(usage.cache_write),
        ..TurnUsage::default()
    }
}

impl ModelRunner for RuntimeModelRunner {
    fn send<'a>(
        &'a self,
        turn: ModelTurn,
        out: &'a dyn TurnOutput,
        cancel: &'a Cancel,
    ) -> OneshotFuture<'a, Result<TurnDone, TurnFailure>> {
        Box::pin(async move {
            // 전체 작업 중단 reaches a turn through the session store, which is what it stops —
            // registered first, and a stop between the prompt's acceptance and here is seen by its
            // epoch (the grant it ended may be the one this turn was accepted under).
            let _registered = self.sessions.register_turn(&turn.deployment_id, &turn.conversation_id, cancel);
            if self.sessions.stop_epoch(&turn.deployment_id) != turn.stop_epoch {
                cancel.cancel();
                return Err(TurnFailure::new(reject::PREEMPTED, "이 서버의 작업이 중단되어 실행하지 않았습니다."));
            }
            let runner = super::runners::find(self.ctx.as_ref(), &turn.runner_id)
                .await
                .map_err(|e| e.message())?;
            match super::sessions::run_path_of(&runner) {
                super::sessions::RunPath::OneShot(super::sessions::OneShotKind::Http(_)) => {
                    let super::runners::Runner::Http(http) = &runner else { unreachable!("an HTTP run path") };
                    self.http_turn(&turn, http, out, cancel).await
                }
                // A CLI with no resident-session protocol runs one process per turn (RLY-5-102) —
                // never for a conversation the app holds to its own tools: such a CLI's tools cannot
                // be shown removed (`sessions::confinable`). Asked at every turn: the runner may have
                // been edited into a CLI since the start.
                super::sessions::RunPath::OneShot(super::sessions::OneShotKind::Cli) => {
                    let rule = super::sessions::stored_rule(self.ctx.as_ref(), &turn.deployment_id, &turn.conversation_id)
                        .map_err(|e| TurnFailure::new(reject::STORAGE_UNAVAILABLE, format!("대화의 실행 규칙을 읽지 못해 실행하지 않았습니다: {e}")))?;
                    if rule.app_tools_only {
                        return Err(TurnFailure::new(
                            reject::APP_TOOLS_ONLY_UNSUPPORTED,
                            "이 대화는 앱의 도구만 쓸 수 있는데, 이 에이전트는 자기 도구를 끌 수 없습니다.",
                        ));
                    }
                    let runner = launch_form(&runner, turn.unrestricted_allowed)?;
                    let text = self.ask_once(&turn, &runner, out, cancel).await?;
                    out.delta(&text);
                    Ok(TurnDone::default())
                }
                // The runner was edited into one that holds a session since this conversation
                // started; its stored path is the one-shot one, and it is not switched silently.
                super::sessions::RunPath::Resident(_) => Err(TurnFailure::new(
                    reject::RUNNER_CHANGED,
                    "이 대화를 시작한 뒤 에이전트가 바뀌었습니다. 새 대화를 시작하세요.",
                )),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A turn's output, collected: the text, and nothing else is expected of a CLI turn. The tests
    /// that run a turn spawn a shell script, so they and their helpers are unix-only.
    #[cfg(unix)]
    #[derive(Default)]
    struct Collect(Mutex<String>);
    #[cfg(unix)]
    impl TurnOutput for Collect {
        fn delta(&self, text: &str) {
            self.0.lock().unwrap().push_str(text);
        }
        fn tool_call(&self, call: &ToolCallShown) {
            panic!("a CLI turn called a host tool: {call:?}");
        }
        fn tool_result(&self, _: &str, _: bool, _: &str, _: bool) {
            panic!("a CLI turn reported a host tool result");
        }
    }

    /// S-11, plan §3.3. The restricted form is the app's fixed argv, whole: none of the preset's
    /// acting flags (`aider --yes`) and no resume flags survive into it.
    #[test]
    fn a_restricted_launch_never_carries_the_presets_acting_flags() {
        let preset = super::super::runners::cli_preset("aider").expect("aider preset");
        assert!(preset.args_template.contains(&"--yes"), "the preset acts without asking: {:?}", preset.args_template);
        let runner = super::super::runners::Runner::Cli(super::super::runners::CliRunner {
            id: "rnr_aider".into(),
            r#type: "aider".into(),
            args_template: preset.args_template.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        });
        let restricted = form_for(
            &runner,
            super::super::runners::OneshotPolicy::Restricted { args: super::super::runners::AIDER_RESTRICTED },
            false,
        )
        .expect("a restricted form needs no grant");
        let super::super::runners::Runner::Cli(cli) = restricted else { unreachable!() };
        assert!(!cli.args_template.iter().any(|a| a == "--yes"), "{:?}", cli.args_template);
        assert!(cli.args_template.windows(2).any(|w| w == ["--chat-mode", "ask"]), "{:?}", cli.args_template);
        assert!(cli.args_template.iter().any(|a| a == "{{prompt_file}}"), "the prompt by file, not argv (S-36)");
        assert!(cli.native_session.is_none());
    }

    /// S-11. The unrestricted form without this computer's grant is no runner at all: the spawn
    /// site refuses, whatever the caller said before.
    #[test]
    fn an_unrestricted_form_without_the_grant_is_refused_at_the_spawn() {
        let runner = super::super::runners::Runner::Cli(super::super::runners::CliRunner {
            id: "rnr_custom".into(),
            r#type: "custom".into(),
            args_template: vec!["{{prompt}}".into()],
            ..Default::default()
        });
        let refused = launch_form(&runner, false).expect_err("no grant, no child");
        assert_eq!(refused.code, reject::NATIVE_CONFIRM_REQUIRED);
        assert!(launch_form(&runner, true).is_ok());
    }

    /// A slow fake CLI that prints `canary` at once, records its pid, then sleeps; the context, its
    /// default folder and the runner, as a one-shot conversation would have them.
    #[cfg(unix)]
    async fn slow_cli(canary: &str) -> (super::super::SharedRuntime, std::path::PathBuf, tempfile::TempDir) {
        use std::os::unix::fs::PermissionsExt;
        const SERVER: &str = "https://issue.example-a.test";
        let mem = crate::runtime::test_ctx::InMemoryRuntimeContext::new();
        crate::runtime::origins::ensure_origin(&mem, SERVER, crate::runtime::origins::TrustKind::Standalone, "test").expect("origin");
        let work = tempfile::tempdir().unwrap();
        let pid_file = work.path().join("pid");
        let script = work.path().join("slow-cli.sh");
        std::fs::write(&script, format!("#!/bin/sh\necho $$ > '{}'\necho {canary}\nsleep 30\n", pid_file.display())).expect("write");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let ctx: super::super::SharedRuntime = Arc::new(mem);
        let mut settings = super::super::sessions::load_settings(ctx.as_ref()).await.unwrap();
        settings.default_cwd = Some(work.path().canonicalize().unwrap().display().to_string());
        super::super::sessions::save_settings(ctx.as_ref(), settings).await.unwrap();
        super::super::runners::save(
            ctx.as_ref(),
            &[super::super::runners::Runner::Cli(super::super::runners::CliRunner {
                id: "rnr_slow".into(),
                r#type: "custom".into(),
                name: "slow".into(),
                binary: script.display().to_string(),
                args_template: vec!["{{prompt}}".into()],
                stdin_mode: "arg".into(),
                cwd_required: true,
                ..Default::default()
            })],
        )
        .await
        .expect("seed the runner");
        (ctx, pid_file, work)
    }

    /// Files under the origin's scratch folder holding `canary`.
    #[cfg(unix)]
    fn scratch_holding(ctx: &super::super::SharedRuntime, canary: &str) -> Vec<std::path::PathBuf> {
        let mut stack = vec![ctx.origin_file("https://issue.example-a.test", super::super::context::OriginFile::Scratch)];
        let mut found = Vec::new();
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else if std::fs::read_to_string(&p).unwrap_or_default().contains(canary) {
                    found.push(p);
                }
            }
        }
        found
    }

    /// Whether the process whose pid the fake CLI wrote is still alive, waiting up to a second for
    /// a kill to land.
    #[cfg(unix)]
    async fn still_alive(pid_file: &std::path::Path) -> bool {
        let pid: i32 = std::fs::read_to_string(pid_file).expect("the CLI ran").trim().parse().expect("pid");
        for _ in 0..100 {
            // SAFETY: signal 0 only checks that the process exists.
            if unsafe { libc::kill(pid, 0) } != 0 {
                return false;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        true
    }

    /// Verifier finding F1 (P3 verification). A one-shot turn whose future is dropped — the model
    /// timeout, the app quitting — must stop its child (by process group) and remove its scratch
    /// folder: before, the CLI ran on unsupervised and its answer stayed in clear in
    /// `scratch/<uuid>/stdout.log`, which nothing ever swept.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_dropped_one_shot_turn_kills_its_child_and_leaves_no_plaintext_log() {
        const CANARY: &str = "ONESHOT-ANSWER-CANARY-77aa";
        let (ctx, pid_file, _work) = slow_cli(CANARY).await;
        let model = RuntimeModelRunner::new(ctx.clone(), super::super::sessions::SessionStore::new());
        let turn = ModelTurn {
            deployment_id: "https://issue.example-a.test".into(),
            conversation_id: "conv_p3vSlowTurnAAAAAAAAA".into(),
            turn_id: "turn_t".into(),
            runner_id: "rnr_slow".into(),
            model: String::new(),
            mode: String::new(),
            prompt: "질문".into(),
            workspace_id: None,
            cwd: None,
            effort: None,
            unrestricted_allowed: true,
            stop_epoch: 0,
            ..Default::default()
        };
        let out = Collect::default();
        let cancel = Cancel::new();
        // What `within_model_timeout` does when the limit passes: the turn's future is dropped.
        let dropped = tokio::time::timeout(std::time::Duration::from_millis(6000), model.send(turn, &out, &cancel)).await;
        assert!(dropped.is_err(), "the fake CLI answered before the drop");
        assert!(!still_alive(&pid_file).await, "the dropped turn's CLI is still running");
        assert!(scratch_holding(&ctx, CANARY).is_empty(), "a dropped one-shot turn left its answer in clear in scratch/");
    }

    /// The same through the coordinator: a turn that goes silent past the model timeout fails, and
    /// leaves neither a process nor a file behind.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_timed_out_one_shot_turn_kills_its_child_and_leaves_no_plaintext_log() {
        const CANARY: &str = "ONESHOT-TIMEOUT-CANARY-31bc";
        const SERVER: &str = "https://issue.example-a.test";
        const CONV: &str = "conv_p3vTimeoutTurnAAAAAA";
        let (ctx, pid_file, _work) = slow_cli(CANARY).await;
        crate::runtime::turns::create(
            ctx.as_ref(),
            &crate::runtime::turns::ConversationRow { deployment_id: SERVER.into(), conversation_id: CONV.into(), run_path: "oneshot".into(), revision: 1, generation: 1 },
        )
        .expect("row");
        super::super::conversations::save_start(
            ctx.as_ref(),
            SERVER,
            CONV,
            &super::super::conversations::StartMeta { runner_id: "rnr_slow".into(), ..Default::default() },
        )
        .expect("start");
        let oneshot = Arc::new(Oneshot::with_config(
            ctx.clone(),
            Arc::new(RuntimeModelRunner::new(ctx.clone(), super::super::sessions::SessionStore::new())),
            OneshotConfig { model_timeout: std::time::Duration::from_millis(6000) },
        ));
        oneshot.prompt(SERVER, CONV, PromptInput { command_id: "cmd_t".into(), text: "질문".into(), unrestricted_allowed: true, stop_epoch: 0, ..Default::default() }).expect("accepted");
        assert!(oneshot.wait_for_idle(SERVER, CONV, std::time::Duration::from_secs(20)).await);
        assert!(!still_alive(&pid_file).await, "the timed-out turn's CLI is still running");
        assert!(scratch_holding(&ctx, CANARY).is_empty(), "a timed-out turn left its answer in clear in scratch/");
    }

    /// Review finding (lane L): 전체 작업 중단 between a prompt's acceptance and its turn running —
    /// before the turn could be registered for it — still stops the turn: nothing is spawned.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_stop_between_acceptance_and_the_turn_spawns_nothing() {
        const CANARY: &str = "ONESHOT-EPOCH-CANARY-0e1f";
        let (ctx, pid_file, _work) = slow_cli(CANARY).await;
        let store = super::super::sessions::SessionStore::new();
        let accepted = store.stop_epoch("https://issue.example-a.test");
        super::super::sessions::stop_deployment(&store, "https://issue.example-a.test").await;
        let model = RuntimeModelRunner::new(ctx.clone(), store);
        let failure = model
            .send(
                ModelTurn {
                    deployment_id: "https://issue.example-a.test".into(),
                    conversation_id: "conv_p3vEpochAAAAAAAAAAAA".into(),
                    turn_id: "turn_t".into(),
                    runner_id: "rnr_slow".into(),
                    model: String::new(),
                    mode: String::new(),
                    prompt: "질문".into(),
                    workspace_id: None,
                    cwd: None,
                    effort: None,
                    unrestricted_allowed: true,
                    stop_epoch: accepted,
                    ..Default::default()
                },
                &Collect::default(),
                &Cancel::new(),
            )
            .await
            .expect_err("stopped before it ran");
        assert_eq!(failure.code, reject::PREEMPTED);
        assert!(!pid_file.exists(), "a child was spawned after the stop");
    }

    /// The app's start-up runs the sweep, and before the loopback transport starts — so it cannot
    /// remove the folder of a turn or an ask that is already running.
    #[test]
    fn the_app_sweeps_scratch_before_the_transport_admits_anything() {
        let setup = include_str!("../../lib.rs");
        let swept = setup.find("runtime::oneshot::sweep_scratch(").expect("lib.rs calls the sweep");
        let started = setup.find("transport::start(").expect("lib.rs starts the transport");
        assert!(swept < started, "the sweep runs after the transport started");
    }

    /// A crash runs no drop guard: what is left under each origin's `scratch/` goes at start-up.
    #[test]
    fn the_start_up_sweep_empties_every_origins_scratch() {
        let mem = crate::runtime::test_ctx::InMemoryRuntimeContext::new();
        for origin in ["https://one.example-a.test", "https://two.example-b.test"] {
            crate::runtime::origins::ensure_origin(&mem, origin, crate::runtime::origins::TrustKind::Standalone, "test").expect("origin");
            let left = mem.origin_file(origin, super::super::context::OriginFile::Scratch).join("0123abcd");
            std::fs::create_dir_all(&left).unwrap();
            std::fs::write(left.join("stdout.log"), "an answer in clear").unwrap();
        }
        assert_eq!(sweep_scratch(&mem), 2);
        for origin in ["https://one.example-a.test", "https://two.example-b.test"] {
            let scratch = mem.origin_file(origin, super::super::context::OriginFile::Scratch);
            assert_eq!(std::fs::read_dir(&scratch).map(|d| d.count()).unwrap_or(0), 0, "{origin}");
        }
    }

    #[cfg(unix)]
    impl RuntimeModelRunner {
        /// The test's view of a turn: its text, or why it failed.
        async fn answer(&self, turn: ModelTurn) -> Result<String, String> {
            let out = Collect::default();
            self.send(turn, &out, &Cancel::new()).await.map_err(|f| f.message)?;
            let text = out.0.lock().unwrap().clone();
            Ok(text)
        }
    }

    /// RLY-5-102. A CLI outside the resident-session allowlist (Antigravity here) answers a quick
    /// chat one process per turn, and continues its own thread by the id its first answer carried.
    /// The script stands in for `agy`: a prompt as one stdin event line (S-36) answers
    /// `{ conversation_id, response }`, and the second turn has to arrive with
    /// `--conversation <that id>`, which is the preset's `resume_args`. Neither prompt is in argv.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_cli_without_a_session_protocol_answers_per_turn_and_continues_by_id() {
        use std::os::unix::fs::PermissionsExt;
        const SERVER: &str = "https://issue.example-a.test";

        let mem = crate::runtime::test_ctx::InMemoryRuntimeContext::new();
        // The default folder is for the app's own screens (Q2); this conversation is one.
        crate::runtime::origins::ensure_origin(&mem, SERVER, crate::runtime::origins::TrustKind::Standalone, "test")
            .expect("origin");
        for _ in 0..2 {
            mem.ui_script()
                .push_decision(crate::runtime::NativeDecision::Approved);
        }
        let dir = mem.dir().to_path_buf();
        let argv_log = dir.join("argv.log");
        let stdin_log = dir.join("stdin.log");
        let script = dir.join("fake-agy.sh");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\ncat >> '{}'\nprintf '{{\"event\":\"result\",\"result\":{{\"conversation_id\":\"c-fake\",\"response\":\"reply %s\"}}}}\\n' \"$#\"\n",
                argv_log.display(),
                stdin_log.display()
            ),
        )
        .expect("write the fake CLI");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let ctx: super::super::SharedRuntime = Arc::new(mem);

        // Where a quick chat runs when it names no workspace: the configured default.
        let mut settings = super::super::sessions::load_settings(ctx.as_ref())
            .await
            .unwrap();
        // A folder of its own: the context's data directory is never a working folder (S-14).
        let work = tempfile::tempdir().unwrap();
        settings.default_cwd = Some(work.path().canonicalize().unwrap().display().to_string());
        super::super::sessions::save_settings(ctx.as_ref(), settings)
            .await
            .unwrap();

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
                stdin_mode: preset.stdin_mode.into(),
                models: vec![],
                cwd_required: true,
                env: Default::default(),
                native_session: preset
                    .native_session
                    .as_ref()
                    .map(super::super::runners::NativeSessionSpec::from),
                default_mode: None,
                default_effort: None,
                account: None,
                account_dir: None,
            }),
        )
        .await
        .expect("register the fake CLI");
        assert!(
            super::super::sessions::session_protocol(&runner).is_none(),
            "the test is about a runner with no resident session"
        );

        let model =
            RuntimeModelRunner::new(ctx.clone(), super::super::sessions::SessionStore::new());
        let turn = |prompt: &str| ModelTurn {
            deployment_id: SERVER.into(),
            conversation_id: "conv_q".into(),
            turn_id: "turn_t".into(),
            runner_id: runner.id().to_string(),
            model: String::new(),
            mode: String::new(),
            prompt: prompt.into(),
            workspace_id: None,
            cwd: None,
            effort: None,
            // Granted, as the core's mode gate would have: the test is about the spawn, not the ask.
            unrestricted_allowed: true,
            stop_epoch: 0,
            ..Default::default()
        };

        let first = model
            .answer(turn("첫 질문"))
            .await
            .expect("first turn answers");
        let second = model
            .answer(turn("둘째 질문"))
            .await
            .expect("second turn answers");
        assert!(first.starts_with("reply "), "{first}");
        assert!(second.starts_with("reply "), "{second}");

        let argv = std::fs::read_to_string(&argv_log).expect("the CLI ran");
        let lines: Vec<&str> = argv.lines().collect();
        assert_eq!(lines.len(), 2, "one process per turn: {argv}");
        assert!(!argv.contains("질문"), "S-36: no prompt in argv: {argv}");
        assert!(
            !lines[0].contains("--conversation"),
            "a first turn opens a thread: {}",
            lines[0]
        );
        assert!(
            lines[1].contains("--conversation c-fake"),
            "the second continues it: {}",
            lines[1]
        );
        assert!(lines.iter().all(|l| l.contains("--input-format stream-json")), "{argv}");
        // Each turn's prompt, as the one event line agy reads from stdin.
        let stdin = std::fs::read_to_string(&stdin_log).expect("stdin");
        let prompts: Vec<String> = stdin
            .lines()
            .map(|l| serde_json::from_str::<serde_json::Value>(l).expect("one event per line"))
            .map(|e| e["message"]["content"].as_str().unwrap_or_default().to_string())
            .collect();
        assert_eq!(prompts, ["첫 질문", "둘째 질문"], "{stdin}");
        // RLY-5-116 — agy is asked for its event stream, which is what carries progress.
        assert!(
            lines
                .iter()
                .all(|l| l.contains("--output-format stream-json")),
            "{argv}"
        );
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
        // The default folder is for the app's own screens (Q2); this conversation is one.
        crate::runtime::origins::ensure_origin(&mem, SERVER, crate::runtime::origins::TrustKind::Standalone, "test")
            .expect("origin");
        mem.ui_script()
            .push_decision(crate::runtime::NativeDecision::Approved);
        let dir = mem.dir().to_path_buf();
        let script = dir.join("fake-agy-denied.sh");
        std::fs::write(
            &script,
            "#!/bin/sh\necho 'jetski: no output produced — a tool required the \"command\" permission' >&2\nprintf '{\"event\":\"result\",\"result\":{\"conversation_id\":\"c-fake\",\"response\":\"\"}}\\n'\n",
        )
        .expect("write the fake CLI");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let ctx: super::super::SharedRuntime = Arc::new(mem);
        let mut settings = super::super::sessions::load_settings(ctx.as_ref())
            .await
            .unwrap();
        // A folder of its own: the context's data directory is never a working folder (S-14).
        let work = tempfile::tempdir().unwrap();
        settings.default_cwd = Some(work.path().canonicalize().unwrap().display().to_string());
        super::super::sessions::save_settings(ctx.as_ref(), settings)
            .await
            .unwrap();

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
                account: None,
                account_dir: None,
            }),
        )
        .await
        .expect("register the fake CLI");

        let model =
            RuntimeModelRunner::new(ctx.clone(), super::super::sessions::SessionStore::new());
        let err = model
            .answer(ModelTurn {
                deployment_id: SERVER.into(),
                conversation_id: "conv_q".into(),
                turn_id: "turn_t".into(),
                runner_id: runner.id().to_string(),
                model: String::new(),
                mode: String::new(),
                prompt: "질문".into(),
                workspace_id: None,
                cwd: None,
                effort: None,
                unrestricted_allowed: true,
                stop_epoch: 0,
                ..Default::default()
            })
            .await
            .expect_err("an empty answer is not an answer");

        assert!(err.contains("답 없이"), "{err}");
        assert!(
            err.contains("\"command\" permission"),
            "the CLI's own reason travels: {err}"
        );
    }

    /// Security review S-02 and S-18. A one-shot CLI's logs went in a folder per conversation, and
    /// the conversation id is the page's: as a path component, an absolute one put `stdout.log` and
    /// `stderr.log` in any folder this user can write. The folder is the turn's own now, named by the
    /// app, and removed when the turn is over.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_one_shot_turn_never_writes_its_logs_where_the_conversation_id_points() {
        use std::os::unix::fs::PermissionsExt;
        const SERVER: &str = "https://issue.example-a.test";

        let mem = crate::runtime::test_ctx::InMemoryRuntimeContext::new();
        // The default folder is for the app's own screens (Q2); this conversation is one.
        crate::runtime::origins::ensure_origin(&mem, SERVER, crate::runtime::origins::TrustKind::Standalone, "test")
            .expect("origin");
        let dir = mem.dir().to_path_buf();
        let script = dir.join("fake-cli.sh");
        std::fs::write(&script, "#!/bin/sh\necho answer\n").expect("write the fake CLI");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let ctx: super::super::SharedRuntime = Arc::new(mem);
        let mut settings = super::super::sessions::load_settings(ctx.as_ref())
            .await
            .unwrap();
        // A folder of its own: the context's data directory is never a working folder (S-14).
        let work = tempfile::tempdir().unwrap();
        settings.default_cwd = Some(work.path().canonicalize().unwrap().display().to_string());
        super::super::sessions::save_settings(ctx.as_ref(), settings)
            .await
            .unwrap();
        super::super::runners::save(
            ctx.as_ref(),
            &[super::super::runners::Runner::Cli(
                super::super::runners::CliRunner {
                    id: "rnr_fake".into(),
                    r#type: "custom".into(),
                    name: "fake".into(),
                    binary: script.display().to_string(),
                    args_template: vec!["{{prompt}}".into()],
                    stdin_mode: "arg".into(),
                    cwd_required: true,
                    ..Default::default()
                },
            )],
        )
        .await
        .expect("seed the runner");

        let victim = tempfile::tempdir().unwrap();
        let model =
            RuntimeModelRunner::new(ctx.clone(), super::super::sessions::SessionStore::new());
        let answer = model
            .answer(ModelTurn {
                deployment_id: SERVER.into(),
                conversation_id: victim.path().display().to_string(),
                turn_id: "turn_t".into(),
                runner_id: "rnr_fake".into(),
                model: String::new(),
                mode: String::new(),
                prompt: "질문".into(),
                workspace_id: None,
                cwd: None,
                effort: None,
                unrestricted_allowed: true,
                stop_epoch: 0,
                ..Default::default()
            })
            .await
            .expect("the turn answers");

        assert_eq!(answer.trim(), "answer");
        let written: Vec<_> = std::fs::read_dir(victim.path())
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .collect();
        assert!(
            written.is_empty(),
            "the logs landed where the page pointed: {written:?}"
        );
        // S-18: the turn's own log directory is gone once the turn is over.
        let logs = ctx.origin_file(SERVER, super::super::context::OriginFile::Scratch);
        let left: Vec<_> = std::fs::read_dir(&logs)
            .map(|d| d.flatten().map(|e| e.path()).collect())
            .unwrap_or_default();
        assert!(
            left.is_empty(),
            "a one-shot turn left its output on disk: {left:?}"
        );
    }
}
