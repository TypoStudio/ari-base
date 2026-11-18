//! One-shot conversations — one model call per prompt (plan P3 §1.7).
//!
//! A conversation's run path is chosen once, at `conversation.start`, from its runner
//! ([`run_path`]): a runner that speaks a resident-session protocol (`sessions::session_protocol`)
//! holds a CLI session for the conversation, and every other runner — an HTTP endpoint, a CLI with
//! no session protocol — answers each prompt with one call. This module is the second path.
//!
//! The coordinator spawns the turn and answers the command at once (§4.2: accepted is not
//! completed); what the page then sees are the turn's events — `turn.started`, the answer as one
//! `conversation.delta`, `turn.ended`, or a `runtime.error { code: "model_error" }` when the model
//! could not answer. Closing the tab cancels nothing; only `conversation.interrupt` does.
//!
//! **No tools.** The quick chat this file grew out of ran a model↔tool loop against a tracker
//! server's intent endpoint, with a tool call read out of the model's prose. That loop, its
//! proposals, its navigation and its parser are gone: the parser is not to be ported (security
//! review S-13), and P4's `ToolHost` is where tools come back, through `conversation.tool-call` and
//! `conversation.tool-result`.

use std::collections::HashMap;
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
    reject, ConversationDelta, InnerEvent, RuntimeErrorEvent, TurnEnded, TurnStarted,
};
use super::turns;

/// A future one of this module's traits returns. Same shape as `commands::BackendFuture` — one
/// boxed future does not justify pulling in `async-trait`.
pub type OneshotFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The stored run path of a conversation that holds a resident CLI session.
pub const RUN_PATH_RESIDENT: &str = "resident";
/// The stored run path of a conversation answered one model call per prompt.
pub const RUN_PATH_ONESHOT: &str = "oneshot";

/// Which path a conversation on this runner takes. Decided once, at `conversation.start`.
///
/// A runner that cannot be found is `resident`: the start then goes through `sessions::start`, which
/// refuses it with `runner_not_found` exactly as before, rather than starting a conversation whose
/// first prompt fails.
pub async fn run_path(ctx: &dyn RuntimeContext, runner_id: &str) -> &'static str {
    match super::runners::find(ctx, runner_id).await {
        Ok(runner) if super::sessions::session_protocol(&runner).is_none() => RUN_PATH_ONESHOT,
        _ => RUN_PATH_RESIDENT,
    }
}

/// The ceilings one turn runs under.
#[derive(Debug, Clone, Copy)]
pub struct OneshotConfig {
    /// How long one model call may take before the turn is abandoned.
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
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelTurn {
    pub deployment_id: String,
    pub conversation_id: String,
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
}

/// One prompt in, one assistant reply out.
pub trait ModelRunner: Send + Sync {
    fn send<'a>(&'a self, turn: ModelTurn) -> OneshotFuture<'a, Result<String, String>>;
    /// Stops whatever the runner has in flight for this conversation. Best effort: the turn's own
    /// cancellation flag is what guarantees the turn ends.
    fn interrupt<'a>(
        &'a self,
        deployment_id: String,
        conversation_id: String,
    ) -> OneshotFuture<'a, ()>;
}

#[derive(Default)]
struct ConversationState {
    /// Set by `conversation.interrupt`, read on both sides of the model call.
    cancel: Arc<AtomicBool>,
    running: bool,
}

/// The coordinator. One per app; the key is the `(origin, conversation)` pair.
pub struct Oneshot {
    ctx: Arc<dyn RuntimeContext>,
    log: EventLog,
    model: Arc<dyn ModelRunner>,
    config: OneshotConfig,
    state: Mutex<HashMap<(String, String), ConversationState>>,
}

/// What `conversation.prompt` carries into a one-shot conversation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptInput {
    pub command_id: String,
    pub text: String,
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
    /// one loopback request.
    pub fn prompt(
        self: &Arc<Self>,
        deployment_id: &str,
        conversation_id: &str,
        input: PromptInput,
    ) -> Result<serde_json::Value, String> {
        let turn_id = new_turn_id();
        let cancel = {
            let mut state = self.state.lock().expect("oneshot lock");
            let entry = state
                .entry(key(deployment_id, conversation_id))
                .or_default();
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
            me.run_turn(&deployment, &conversation, input, &started, cancel)
                .await;
            if let Some(entry) = me
                .state
                .lock()
                .expect("oneshot lock")
                .get_mut(&key(&deployment, &conversation))
            {
                entry.running = false;
            }
        });

        Ok(serde_json::json!({ "accepted": true, "turnId": turn_id }))
    }

    /// Awaits one model call under [`OneshotConfig::model_timeout`], not counting the time a
    /// permission prompt of this conversation waits on the user (IST-22).
    ///
    /// A CLI that asked a question is blocked until it is answered, and a prompt no longer expires.
    /// Timing out here would end the turn while the question is still on screen. So when the limit
    /// passes with a prompt open, the clock starts again. `None` is the timeout.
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

    /// Ends the turn in flight: the runner is interrupted and the turn stops at its next check.
    pub async fn interrupt(
        &self,
        deployment_id: &str,
        conversation_id: &str,
    ) -> Result<serde_json::Value, String> {
        let cancel = self
            .state
            .lock()
            .expect("oneshot lock")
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

    async fn run_turn(
        &self,
        deployment_id: &str,
        conversation_id: &str,
        input: PromptInput,
        turn_id: &str,
        cancel: Arc<AtomicBool>,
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
                usage: None,
            }),
        );
    }

    /// One model call. Returns §4.2's `turn.ended.outcome`.
    async fn answer(
        &self,
        deployment_id: &str,
        conversation_id: &str,
        input: &PromptInput,
        turn_id: &str,
        cancel: &AtomicBool,
    ) -> &'static str {
        let start =
            super::conversations::load_start(self.ctx.as_ref(), deployment_id, conversation_id)
                .unwrap_or_default();
        let workspace_id = start.workspace();
        // Derived now (S-29): a workspace that is unknown, rootless, foreign or no longer allowed —
        // or no workspace, for an origin the default folder is not for — fails the turn before the
        // model is asked anything.
        let cwd = match super::sandbox::cwd_for(self.ctx.as_ref(), deployment_id, workspace_id.as_deref()).await {
            Ok(cwd) => cwd.display().to_string(),
            Err(e) => {
                self.fail(deployment_id, conversation_id, &input.command_id, e.code(), &e.message());
                return "failed";
            }
        };
        if cancel.load(Ordering::SeqCst) {
            return "interrupted";
        }
        let reply = self
            .within_model_timeout(
                deployment_id,
                conversation_id,
                self.model.send(ModelTurn {
                    deployment_id: deployment_id.to_string(),
                    conversation_id: conversation_id.to_string(),
                    runner_id: start.runner_id.clone(),
                    model: start.model.clone(),
                    mode: start.mode.clone(),
                    prompt: input.text.clone(),
                    workspace_id,
                    cwd: Some(cwd),
                    effort: start.effort.clone(),
                }),
            )
            .await;
        // Checked after the wait too: a cancel that lands mid-reply is honoured before the reply is
        // recorded.
        if cancel.load(Ordering::SeqCst) {
            return "interrupted";
        }
        match reply {
            Some(Ok(reply)) => {
                self.delta(deployment_id, conversation_id, turn_id, &reply);
                "completed"
            }
            Some(Err(e)) => {
                self.fail(
                    deployment_id,
                    conversation_id,
                    &input.command_id,
                    reject::MODEL_ERROR,
                    &e,
                );
                "failed"
            }
            None => {
                self.fail(
                    deployment_id,
                    conversation_id,
                    &input.command_id,
                    reject::MODEL_ERROR,
                    "모델이 제한 시간 안에 응답하지 않았습니다.",
                );
                "failed"
            }
        }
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

fn key(a: &str, b: &str) -> (String, String) {
    (a.to_string(), b.to_string())
}

fn new_turn_id() -> String {
    let mut bytes = [0u8; 16];
    OsRng.fill_bytes(&mut bytes);
    format!("turn_{}", URL_SAFE_NO_PAD.encode(bytes))
}

fn first_line(text: &str) -> String {
    let line = text.lines().next().unwrap_or_default().trim();
    if line.chars().count() <= 120 {
        return line.to_string();
    }
    line.chars().take(120).collect()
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
    history: Mutex<HashMap<(String, String), Vec<super::transports::ChatMessage>>>,
    /// `(deployment, conversation) -> the CLI's own conversation id`, for a one-shot CLI that can
    /// continue a thread by id (`agy --conversation <id>`) rather than by replaying it.
    oneshot_ids: Mutex<HashMap<(String, String), String>>,
}

/// How long a runner may go completely quiet before the turn is treated as stuck. The browser
/// loop's `IDLE_LIMIT_MS`, unchanged: inactivity rather than wall clock, because a run of tool
/// calls on a large repo passes three minutes without being stuck.
const IDLE_LIMIT: Duration = Duration::from_secs(180);

impl RuntimeModelRunner {
    pub fn new(
        ctx: super::SharedRuntime,
        sessions: super::sessions::SessionStore,
    ) -> RuntimeModelRunner {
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
            .expect("oneshot lock")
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
            let dead = live.as_ref().is_none_or(|s| {
                matches!(
                    s.status,
                    super::sessions::SessionStatus::Exited | super::sessions::SessionStatus::Failed
                )
            });
            if !dead {
                return Ok(id);
            }
            resume = live.and_then(|s| s.native_session_id);
        }
        let session = super::sessions::start(
            &self.ctx,
            &self.sessions,
            super::sessions::StartInput {
                issue_code: SESSION_CODE.to_string(),
                issue_title: None,
                deployment_id: turn.deployment_id.clone(),
                // Without this the session is labelled with the first line of what is actually
                // sent — the system preamble — so every quick conversation appeared under the
                // same name (`agentAskStore`).
                title: Some(first_line(&turn.prompt)),
                runner_id: turn.runner_id.clone(),
                model: turn.model.clone(),
                // No absolute path crosses the protocol (design §5): `launch` derives the folder
                // from the workspace at this spawn (S-29).
                workspace_id: turn.workspace_id.clone(),
                resume_session_id: resume,
                permission_mode: (!turn.mode.is_empty()).then(|| turn.mode.clone()),
                effort: turn.effort.clone(),
                isolated: true,
                // A one-shot conversation has no tools until P4's ToolHost, so no MCP door either.
                connect_mcp: Some(false),
                // Never for this child (S-01): the coordinator does not know the page's elevation.
                // Its mode is the start record's, passed as `--permission-mode`, and the prompt arm
                // clamps that record to what the page holds before the turn runs.
                allow_skip_permissions: false,
            },
        )
        .await?;
        self.session_ids.lock().expect("oneshot lock").insert(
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
        let mut rx = self
            .ctx
            .events()
            .subscribe(super::events::EventFilter::Conversation {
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
    async fn ask_once(
        &self,
        turn: &ModelTurn,
        runner: &super::runners::Runner,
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
        // Derived at this spawn (S-29), not taken from the turn.
        let cwd = super::sandbox::cwd_for(self.ctx.as_ref(), &turn.deployment_id, turn.workspace_id.as_deref())
            .await
            .map_err(|e| e.message())?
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
        let answer: Result<String, String> = async {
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
        let _ = std::fs::remove_dir_all(&log_dir);
        answer
    }

    async fn ask_http(
        &self,
        turn: &ModelTurn,
        runner: &super::runners::Runner,
    ) -> Result<String, String> {
        let messages = self
            .history
            .lock()
            .expect("oneshot lock")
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

        let mut history = self.history.lock().expect("oneshot lock");
        let thread = history
            .entry(key(&turn.deployment_id, &turn.conversation_id))
            .or_default();
        thread.push(super::transports::ChatMessage {
            role: "user".into(),
            content: turn.prompt.clone(),
        });
        thread.push(super::transports::ChatMessage {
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
    let text = |v: Option<&serde_json::Value>| {
        v.and_then(|m| m.as_str())
            .map(|m| m.trim().to_string())
            .filter(|m| !m.is_empty())
    };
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
            text(inner.get("result"))
                .or_else(|| Some("러너가 이 턴을 실패로 끝냈습니다.".to_string()))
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

/// The issue code a one-shot conversation's session is recorded under, when its runner holds one.
///
/// Deliberately not the issue the user happens to be looking at: that made the conversation
/// indistinguishable from an agent working on that issue's code (`agentAskStore`).
pub const SESSION_CODE: &str = "AGENT";

impl ModelRunner for RuntimeModelRunner {
    fn send<'a>(&'a self, turn: ModelTurn) -> OneshotFuture<'a, Result<String, String>> {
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

    fn interrupt<'a>(
        &'a self,
        deployment_id: String,
        conversation_id: String,
    ) -> OneshotFuture<'a, ()> {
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
        // The default folder is for the app's own screens (Q2); this conversation is one.
        crate::runtime::origins::ensure_origin(&mem, SERVER, crate::runtime::origins::TrustKind::Standalone, "test")
            .expect("origin");
        for _ in 0..2 {
            mem.ui_script()
                .push_decision(crate::runtime::NativeDecision::Approved);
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
        let mut settings = super::super::sessions::load_settings(ctx.as_ref())
            .await
            .unwrap();
        // A folder of its own: the context's data directory is never a working folder (S-14).
        let work = tempfile::tempdir().unwrap();
        settings.default_cwd = Some(work.path().display().to_string());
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
            runner_id: runner.id().to_string(),
            model: String::new(),
            mode: String::new(),
            prompt: prompt.into(),
            workspace_id: None,
            cwd: None,
            effort: None,
        };

        let first = model
            .send(turn("첫 질문"))
            .await
            .expect("first turn answers");
        let second = model
            .send(turn("둘째 질문"))
            .await
            .expect("second turn answers");
        assert!(first.starts_with("reply "), "{first}");
        assert!(second.starts_with("reply "), "{second}");

        let argv = std::fs::read_to_string(&argv_log).expect("the CLI ran");
        let lines: Vec<&str> = argv.lines().collect();
        assert_eq!(lines.len(), 2, "one process per turn: {argv}");
        assert!(lines[0].contains("-p 첫 질문"), "{}", lines[0]);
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
        assert!(lines[1].contains("-p 둘째 질문"), "{}", lines[1]);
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
        settings.default_cwd = Some(work.path().display().to_string());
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
            }),
        )
        .await
        .expect("register the fake CLI");

        let model =
            RuntimeModelRunner::new(ctx.clone(), super::super::sessions::SessionStore::new());
        let err = model
            .send(ModelTurn {
                deployment_id: SERVER.into(),
                conversation_id: "conv_q".into(),
                runner_id: runner.id().to_string(),
                model: String::new(),
                mode: String::new(),
                prompt: "질문".into(),
                workspace_id: None,
                cwd: None,
                effort: None,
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
        settings.default_cwd = Some(work.path().display().to_string());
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
            .send(ModelTurn {
                deployment_id: SERVER.into(),
                conversation_id: victim.path().display().to_string(),
                runner_id: "rnr_fake".into(),
                model: String::new(),
                mode: String::new(),
                prompt: "질문".into(),
                workspace_id: None,
                cwd: None,
                effort: None,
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
        assert_eq!(
            error_of(&failed).as_deref(),
            Some("Credit balance is too low")
        );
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
}
