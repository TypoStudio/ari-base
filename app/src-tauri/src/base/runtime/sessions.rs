// Ported from desktop/src-tauri/src/sessions.rs @ 1b877a8
//
// Resident agent sessions — a long-lived CLI child that stays alive across turns.
//
// Difference from `dispatch`/`jobs`: a job spawns one child per turn, waits for it to
// exit, and reports the final text. A session keeps the child running with its stdin
// open, so turns can be sent while the process holds its own context, tool output can
// be observed as it happens, and a running turn can be interrupted.
//
// Protocol (Claude Code CLI):
//   spawn:  claude -p --input-format stream-json --output-format stream-json --verbose
//   turn:   {"type":"user","message":{"role":"user","content":[{"type":"text","text":...}]}}
//   stop:   {"type":"control_request","request_id":...,"request":{"subtype":"interrupt"}}
//   output: NDJSON, one JSON object per line. `{"type":"result",...}` closes a turn and
//           carries `session_id`, which `--resume` accepts on a later restart.
// Only runners whose type advertises this protocol are eligible — see `session_protocol`.
//
// Events:
//   - `agent://session/event`  — one per stdout line, forwarded raw for the UI to render
//   - `agent://session/update` — session metadata transitions (status, pid, session id)
//
// Changes from the original:
//   - `AppHandle` → `Arc<dyn RuntimeContext>`. Every spawned task (reader, stderr reader,
//     supervisor) held an `AppHandle` for the lifetime of the child; it now holds the context.
//   - `servers::emit_to_server(app, origin, name, payload)` → `ctx.emit(scope, name, payload)`.
//     The four event name strings are unchanged. The scope is `Conversation` — one browser tab
//     listens to one session, and `EventScope` lets the fan-out drop the rest before it reaches
//     any transport, which is stricter than the window-label addressing it replaces.
//   - **D8: `server: Option<String>` is now `deployment_id: String`, required.** A `None` record
//     was visible from no server in `list`, but `get_internal` — and therefore every supervisor,
//     watchdog and transcript read — reached it from anywhere. The store is keyed by
//     [`SessionKey`] = `(deployment_id, session_id)`, so a lookup with the wrong server is a
//     miss, not a filtered hit, and two servers may hand out the same session id.
//   - `sessions/index.json` and the transcript directory are per server (`config::session_dir`),
//     so logging out of one server cannot delete another's history.
//   - `SessionEventPayload.server` stays, renamed to `deployment_id` on the wire's Rust side but
//     serialised as `server` — the browser reads it and checks for itself, which D8 makes
//     mandatory rather than belt-and-braces.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::Arc;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, Mutex};
use uuid::Uuid;

use super::acp;
use super::protocol::Decision;
use super::codex;
use super::config;
use super::context::{AppFile, EventScope};
use super::mcp;
use super::mcp_proxy;
use super::runners::{CliRunner, Runner};
use super::shellenv;
use super::transports::util::kill_process_group;
use super::SharedRuntime;

pub const EVENT_SESSION_EVENT: &str = "agent://session/event";
pub const EVENT_SESSION_UPDATE: &str = "agent://session/update";
/// The agent is asking to run a tool and is blocked until the client answers (ACP only).
pub const EVENT_SESSION_PERMISSION: &str = "agent://session/permission";
/// One of those was answered. Sent to every subscriber of that conversation, because every one of
/// them was told about the request and is still showing it — the one that answered is rarely the
/// only one asked.
pub const EVENT_SESSION_PERMISSION_DONE: &str = "agent://session/permission-resolved";

/// Poll interval for the kill watcher. Matches transports::util::cancel_waiter.
const KILL_POLL: std::time::Duration = std::time::Duration::from_millis(200);
/// How often the idle watchdog re-checks a session.
const IDLE_CHECK: std::time::Duration = std::time::Duration::from_secs(30);
/// Default minutes a session may sit idle before it is terminated. 0 disables the watchdog.
pub const DEFAULT_IDLE_TIMEOUT_MIN: u32 = 30;

// ---------- Keys ----------

/// What identifies one session (D8).
///
/// The desktop store was keyed by `session_id` alone and filtered by origin on the way out. Two
/// servers can hand out the same id, and `get_internal` bypassed the filter entirely — so the key
/// is the pair. A lookup carrying the wrong `deployment_id` finds nothing, which is the "다른
/// 서버의 개체 ID 를 넣으면 존재하지 않는 것으로 답한다" of design §2.1, enforced by the map
/// rather than by every caller remembering to check.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SessionKey {
    pub deployment_id: String,
    pub session_id: String,
}

impl SessionKey {
    pub fn new(deployment_id: &str, session_id: &str) -> Self {
        SessionKey {
            deployment_id: deployment_id.to_string(),
            session_id: session_id.to_string(),
        }
    }

    fn of(meta: &AgentSession) -> Self {
        SessionKey::new(&meta.deployment_id, &meta.id)
    }

    /// The scope every event about this session is emitted on.
    fn scope(&self) -> EventScope {
        EventScope::Conversation {
            deployment_id: self.deployment_id.clone(),
            conversation_id: self.session_id.clone(),
        }
    }
}

// ---------- Settings ----------

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct SessionSettings {
    /// Minutes of inactivity after which an idle session is terminated. 0 = never.
    pub idle_timeout_min: u32,
    /// Give the agent this app's own MCP server, so it can read and update the issues and
    /// documents it is working on rather than only what the prompt told it.
    #[serde(default = "default_connect_mcp")]
    pub connect_mcp: bool,
    /// Working directory for sessions started without one. Empty means the app's own scratch
    /// directory, which is what a conversation that only calls server tools actually needs.
    ///
    /// Never written to the settings file: its sealed row is where it lives (S-47,
    /// `context::stored_default_cwd`). Still read from the file, so one left there by an earlier
    /// build parses — and is then moved out.
    #[serde(default, skip_serializing)]
    pub default_cwd: Option<String>,
    /// Which registered runner the agent entry points reach for first. Unset means "whichever is
    /// listed first", which is what they did before — an order nobody chose.
    #[serde(default)]
    pub default_runner_id: Option<String>,
    /// Plan P4 §5.1 — which runner (and model) each role pre-selects: `chat`, `work` (the runner of
    /// a `runners.ask` that names none), `screen`. Lane A writes it from `settings.put`; lane K reads
    /// `work`, then `chat`, then `default_runner_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub roles: Option<super::protocol::RoleDefaults>,
}

/// On by default: every session should reach this product through the server it was started
/// against, without the user registering an MCP entry by hand. Users who already registered this
/// tracker with their runner under the same name can turn it off.
fn default_connect_mcp() -> bool {
    true
}

impl Default for SessionSettings {
    fn default() -> Self {
        Self {
            idle_timeout_min: DEFAULT_IDLE_TIMEOUT_MIN,
            connect_mcp: default_connect_mcp(),
            default_cwd: None,
            default_runner_id: None,
            roles: None,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct SettingsFile {
    #[serde(default)]
    session: SessionSettings,
    /// Keys owned by other modules (e.g. `device.name` written by `commands_settings`). Carried
    /// through untouched so saving session settings never drops them.
    #[serde(flatten, default)]
    rest: serde_json::Map<String, serde_json::Value>,
}

/// App-wide, not per server (inventory §2(b)): these are preferences about this machine's agents.
/// `RuntimeContext::default_cwd` reads the same file for `sandbox`, which is what stops RLY-1-5
/// from having to call back into this module.
pub async fn load_settings(ctx: &dyn super::RuntimeContext) -> Result<SessionSettings, String> {
    let path = ctx.app_file(AppFile::Settings);
    let mut settings = if path.exists() {
        let text = tokio::fs::read_to_string(&path)
            .await
            .map_err(|e| format!("read {path:?}: {e}"))?;
        let file: SettingsFile =
            serde_json::from_str(&text).map_err(|e| format!("parse {path:?}: {e}"))?;
        file.session
    } else {
        SessionSettings::default()
    };
    // S-47: the default folder is its sealed row's. Without the store there is none to read — and
    // nothing runs then anyway (every command is refused).
    settings.default_cwd = match super::context::stored_default_cwd(ctx) {
        Ok(cwd) => cwd,
        Err(super::RuntimeError::StorageUnavailable) => None,
        Err(e) => return Err(format!("기본 작업 폴더를 읽지 못했습니다: {e}")),
    };
    Ok(settings)
}

pub async fn save_settings(
    ctx: &dyn super::RuntimeContext,
    settings: SessionSettings,
) -> Result<(), String> {
    let path = ctx.app_file(AppFile::Settings);
    if let Some(dir) = path.parent() {
        config::ensure_dir(dir)?;
    }
    // Read-modify-write: other modules keep their own top-level keys in this file.
    let mut file = match tokio::fs::read_to_string(&path).await {
        Ok(text) => serde_json::from_str::<SettingsFile>(&text)
            .map_err(|e| format!("parse {path:?}: {e}"))?,
        Err(_) => SettingsFile {
            session: SessionSettings::default(),
            rest: serde_json::Map::new(),
        },
    };
    // S-47: sealed, never in the file (`default_cwd` is not serialised).
    super::context::store_default_cwd(ctx, settings.default_cwd.as_deref())
        .map_err(|e| format!("기본 작업 폴더를 저장하지 못했습니다: {e}"))?;
    file.session = settings;
    let text =
        serde_json::to_string_pretty(&file).map_err(|e| format!("serialize settings: {e}"))?;
    let tmp = path.with_extension("json.tmp");
    tokio::fs::write(&tmp, text.as_bytes())
        .await
        .map_err(|e| format!("write {tmp:?}: {e}"))?;
    tokio::fs::rename(&tmp, &path)
        .await
        .map_err(|e| format!("rename {tmp:?} -> {path:?}: {e}"))
}

/// Wire protocol a resident session speaks. Both are line-delimited JSON on stdio; they
/// differ in message shape and in what the agent may ask of the client.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Protocol {
    /// Claude Code's own `--input-format stream-json`. No way for the agent to ask for
    /// permission mid-turn; disallowed calls are simply denied.
    StreamJson,
    /// Agent Client Protocol — JSON-RPC, and the agent can request permission.
    Acp,
    /// Codex's own `codex app-server` — JSON-RPC as well, with thread/turn methods of its
    /// own and the same ability to ask for approval.
    AppServer,
}

impl Protocol {
    /// Whether turns are composed as JSON-RPC calls that need a negotiated session id,
    /// rather than written straight to stdin.
    fn is_rpc(self) -> bool {
        matches!(self, Protocol::Acp | Protocol::AppServer)
    }
}

/// Which protocol a runner speaks, or None when it has no resident-session mode.
/// An explicit allowlist rather than a config knob: each entry means the message shapes
/// were verified against that CLI, which declaring a flag cannot establish.
pub fn session_protocol(runner: &Runner) -> Option<Protocol> {
    match runner {
        Runner::Cli(r) => match r.r#type.as_str() {
            "claude" => Some(Protocol::StreamJson),
            "codex" => Some(Protocol::AppServer),
            t if acp_launch(t).is_some() => Some(Protocol::Acp),
            _ => None,
        },
        Runner::Http(_) => None,
    }
}

/// The words that start each ACP agent as an ACP server on stdio, by runner type. Where each comes
/// from is on its preset (`runners::CLI_PRESETS`); gemini's was run against gemini-cli 0.54.4,
/// the others are from each agent's documentation.
pub const ACP_LAUNCH: &[(&str, &[&str])] = &[
    ("gemini", &["--acp"]),
    ("opencode", &["acp"]),
    ("qwen", &["--acp"]),
    ("cline", &["--acp"]),
    ("copilot", &["--acp", "--stdio"]),
    ("hermes", &["acp"]),
    ("droid", &["exec", "--output-format", "acp"]),
    ("omp", &["acp"]),
    ("pool", &["acp"]),
    ("dsh", &["--profile", "acp"]),
    ("openclaw", &["acp"]),
];

/// How `cli_type` starts as an ACP server, if it is one.
pub fn acp_launch(cli_type: &str) -> Option<&'static [&'static str]> {
    ACP_LAUNCH.iter().find(|(t, _)| *t == cli_type).map(|(_, args)| *args)
}

/// Whether an ACP agent takes the app's MCP server in `session/new`. OpenClaw's bridge refuses
/// per-session MCP servers (docs.openclaw.ai/cli/acp), so it is handed none.
pub fn acp_takes_app_mcp(cli_type: &str) -> bool {
    acp_launch(cli_type).is_some() && cli_type != "openclaw"
}

/// Whether the model goes on an ACP agent's command line. Only gemini's flag was checked; the
/// others start on the model their own settings name.
fn acp_model_flag(cli_type: &str) -> bool {
    cli_type == "gemini"
}

/// How a conversation on a runner runs (plan P4 §3.1): a resident session in a protocol, or one
/// model call per prompt — over HTTP in one of the three dialects, or one CLI child per prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunPath {
    Resident(Protocol),
    OneShot(OneShotKind),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OneShotKind {
    Http(super::providers::Dialect),
    Cli,
}

/// The run path of `runner`, beside [`session_protocol`] and decided by it. Chosen once at
/// `conversation.start` and stored; a runner edited since is `runner_changed`, never a silent
/// switch.
///
/// The HTTP dialect is the runner type's: `anthropic` speaks Anthropic's, `ollama` its native API,
/// every other type the OpenAI-style one. `include_usage` is off until a type is known to accept
/// `stream_options` (lane L decides per type).
pub fn run_path_of(runner: &Runner) -> RunPath {
    use super::providers::Dialect;
    if let Some(protocol) = session_protocol(runner) {
        return RunPath::Resident(protocol);
    }
    RunPath::OneShot(match runner {
        Runner::Http(http) => OneShotKind::Http(match http.r#type.as_str() {
            "anthropic" => Dialect::Anthropic,
            "ollama" => Dialect::Ollama,
            _ => Dialect::OpenAiChat { include_usage: false },
        }),
        Runner::Cli(_) => OneShotKind::Cli,
    })
}

/// Whether a conversation on `runner` runs a CLI that cannot ask before acting (plan §3.3, S-11):
/// a one-shot CLI whose `runners::oneshot_policy` is the unrestricted form. Such a conversation
/// starts, and each of its prompts spawns, only while this computer's bypass grant holds.
pub fn unrestricted_oneshot(runner: &Runner) -> bool {
    matches!(run_path_of(runner), RunPath::OneShot(OneShotKind::Cli))
        && matches!(runner, Runner::Cli(cli) if super::runners::oneshot_policy(&cli.r#type) == super::runners::OneshotPolicy::Unrestricted)
}

/// What [`start_conversation`] started.
#[derive(Debug)]
pub enum Started {
    /// A resident CLI session, launched.
    Resident(AgentSession),
    /// Nothing: a one-shot conversation has no child; each prompt is one turn (`oneshot`).
    OneShot(OneShotKind),
}

/// Starts a conversation on its runner's run path (plan §3.1) — the one entry `conversation.start`
/// calls. `Resident` launches the session as [`start`] does; `OneShot` launches nothing.
///
/// `instructions` is the conversation's text (`instructions::Parts::text`). A one-shot CLI that can
/// take its prompt only as an argument is refused when there is any (plan §4.4): the text would be
/// in argv (S-36), and starting without it would drop what the page asked for.
pub async fn start_conversation(
    ctx: &SharedRuntime,
    store: &SessionStore,
    input: StartInput,
    instructions: Option<String>,
) -> Result<Started, String> {
    let runner = super::runners::find(ctx.as_ref(), &input.runner_id)
        .await
        .map_err(|_| format!("runner not found: {}", input.runner_id))?;
    let rule = rule_of(ctx.as_ref(), &input.deployment_id, input.conversation_id.as_deref())?;
    match run_path_of(&runner) {
        path if rule.app_tools_only && !confinable(path) => Err(unconfinable()),
        RunPath::Resident(_) => start_with(ctx, store, input, instructions).await.map(Started::Resident),
        RunPath::OneShot(OneShotKind::Cli) if instructions.is_some() && refuses_instructions(&runner) => {
            Err(super::commands::coded_rejection(
                super::protocol::reject::INSTRUCTIONS_UNSUPPORTED,
                "이 에이전트는 질문을 실행 인자로만 받아 대화 지시를 안전하게 전할 수 없습니다.",
            ))
        }
        RunPath::OneShot(kind) => Ok(Started::OneShot(kind)),
    }
}

/// Whether a conversation on this run path can be held to the app's tools alone
/// (`feature::SessionRule::app_tools_only`): Claude Code's stream-json session, whose own tools go
/// by allow-list (`--tools ""`, see [`confined_args`]), and the HTTP runners, which the app's tool
/// loop offers the gate's tools and nothing else. Codex, Gemini and the one-shot CLIs are not: their
/// own tools were not shown removable by an allow-list (`runner_ask::eligible` says the same of
/// their read tools).
pub fn confinable(path: RunPath) -> bool {
    matches!(path, RunPath::Resident(Protocol::StreamJson) | RunPath::OneShot(OneShotKind::Http(_)))
}

/// `app_tools_only_unsupported`: the refusal of a conversation held to the app's tools on a runner
/// that cannot be.
pub fn unconfinable() -> String {
    super::commands::coded_rejection(
        super::protocol::reject::APP_TOOLS_ONLY_UNSUPPORTED,
        "이 대화는 앱의 도구만 쓸 수 있는데, 이 에이전트는 자기 도구를 끌 수 없습니다. Claude Code 나 HTTP 에이전트를 고르십시오.",
    )
}

/// The rule a stored conversation runs under, from the `context` its start stored — read strictly:
/// a sealed context that cannot be read is an error, never "no rule".
pub fn stored_rule(
    ctx: &dyn super::RuntimeContext,
    deployment_id: &str,
    conversation_id: &str,
) -> Result<crate::feature::SessionRule, super::RuntimeError> {
    let start = super::conversations::load_start_strict(ctx, deployment_id, conversation_id)?;
    Ok(ctx.session_rule(deployment_id, start.context.as_ref()))
}

/// Whether a conversation on `runner` with instructions is `instructions_unsupported` (plan §4.4):
/// a one-shot CLI whose prompt can only be an argument. The core checks it before any native
/// question; [`start_conversation`] again at the start.
pub fn refuses_instructions(runner: &Runner) -> bool {
    matches!(run_path_of(runner), RunPath::OneShot(OneShotKind::Cli)) && prompt_only_in_argv(runner)
}

/// Whether a one-shot CLI's prompt — and with it a frame of instructions — can only be an argument
/// (plan §3.4, §4.4): its launch form, first turn or resume, spells `{{prompt}}`.
pub fn prompt_only_in_argv(runner: &Runner) -> bool {
    let Runner::Cli(_) = runner else { return false };
    let Ok(Runner::Cli(cli)) = super::oneshot::launch_form(runner, true) else { return false };
    let spells = |args: &[String]| args.iter().any(|a| a.contains("{{prompt}}"));
    spells(&cli.args_template)
        || cli.native_session.as_ref().is_some_and(|n| spells(&n.init_args) || spells(&n.resume_args))
}

/// Thinking effort levels each protocol takes (IST-111) — the same lists as the web's
/// `effortLevelsFor`. Empty for a protocol with no way to set one.
pub fn effort_levels(protocol: Option<Protocol>) -> &'static [&'static str] {
    match protocol {
        Some(Protocol::StreamJson) => &["low", "medium", "high", "xhigh", "max"],
        Some(Protocol::AppServer) => &["low", "medium", "high", "xhigh"],
        _ => &[],
    }
}

/// The effort a *new* conversation on `runner_id` starts at (IST-111): the project's default, else
/// the runner's, whichever this runner actually takes. A project set to `max` on a codex runner
/// falls through to the runner's own default rather than being sent and refused.
///
/// Only for a new conversation. A relaunch keeps whatever the conversation was left at, including
/// "default" — re-applying this there would undo the user's own pick.
pub async fn initial_effort(
    ctx: &dyn super::RuntimeContext,
    runner_id: &str,
    project_default: Option<&str>,
) -> Option<String> {
    let runner = super::runners::load(ctx)
        .await
        .ok()?
        .into_iter()
        .find(|r| r.id() == runner_id)?;
    let levels = effort_levels(session_protocol(&runner));
    let runner_default = match &runner {
        Runner::Cli(cli) => cli.default_effort.clone(),
        Runner::Http(_) => None,
    };
    project_default
        .map(str::to_string)
        .into_iter()
        .chain(runner_default)
        .find(|e| levels.contains(&e.as_str()))
}

/// The permission mode a new conversation starts in (IST-111): what the browser asked for, else
/// the runner's default. Only the launch-flag protocols take our mode names — ACP agents name
/// their own modes, so an empty ask there stays empty.
pub async fn initial_mode(ctx: &dyn super::RuntimeContext, runner_id: &str, asked: &str) -> String {
    if !asked.trim().is_empty() {
        return asked.to_string();
    }
    let Ok(all) = super::runners::load(ctx).await else {
        return String::new();
    };
    match all.into_iter().find(|r| r.id() == runner_id) {
        Some(runner @ Runner::Cli(_))
            if matches!(
                session_protocol(&runner),
                Some(Protocol::StreamJson | Protocol::AppServer)
            ) =>
        {
            let Runner::Cli(cli) = runner else { unreachable!() };
            cli.default_mode.unwrap_or_default()
        }
        Some(Runner::Http(http)) => http.account.and_then(|account| account.default_mode).unwrap_or_default(),
        _ => String::new(),
    }
}

/// Resolve once at conversation creation, so later account edits do not change an existing chat.
pub async fn initial_model(ctx: &dyn super::RuntimeContext, runner_id: &str, asked: &str) -> String {
    if !asked.trim().is_empty() { return asked.to_string(); }
    let Ok(runner) = super::runners::find(ctx, runner_id).await else { return String::new(); };
    runner.account().and_then(|account| account.default_model.clone()).or_else(|| match &runner {
        Runner::Http(http) => http.models.first().cloned(),
        _ => None,
    }).unwrap_or_default()
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum SessionStatus {
    /// Child spawned, waiting for the CLI's init event.
    Starting,
    /// Ready to accept a prompt.
    Idle,
    /// A turn is in flight.
    Running,
    /// Child exited (normally or via stop).
    Exited,
    /// Child could not start, or died unexpectedly.
    Failed,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct AgentSession {
    pub id: String,
    pub runner_id: String,
    pub model: String,
    /// The `wks_` workspace the session works in; `None` is the app's default folder. What is
    /// persisted — the directory itself is not (S-29).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    /// The directory the child was started in, derived by [`launch`] through `sandbox::cwd_for` at
    /// every spawn (and again on restore, for the readers that look at a stopped session). Never
    /// written to `index.json`: a stored path would be trusted by the next spawn after it had stopped
    /// being checked (S-29).
    #[serde(skip)]
    pub cwd: Option<String>,
    pub status: SessionStatus,
    pub created_at: i64,
    /// Epoch ms of the last prompt or event. Used to order the session list.
    #[serde(default)]
    pub last_activity_at: i64,
    /// The deployment server this session belongs to (D8).
    ///
    /// Sessions live on the machine, not on a server, and one app talks to several. Issue codes
    /// alone cannot tell them apart — a local docker instance and the hosted one carry the same
    /// project prefixes. **Required**, unlike the desktop app's `server: Option<String>`: an
    /// unowned record is one that every server's lookup can reach, which is exactly the hole D8
    /// closes. Serialised as `server` so the browser payload contract does not move.
    #[serde(rename = "server")]
    pub deployment_id: String,
    /// Sign-in methods the agent offers, populated only once it reports that authentication
    /// is required. Empty at every other time, so its presence is what the UI keys on.
    #[serde(default)]
    pub auth_methods: Vec<serde_json::Value>,
    /// Permission modes this agent offers, as named by itself. ACP reports them when the
    /// session opens; the launch-flag protocols have no such list and leave this empty.
    #[serde(default)]
    pub modes: Vec<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// Session id reported by the CLI. Pass to `resume_session_id` to reattach after a restart.
    #[serde(default)]
    pub native_session_id: Option<String>,
    /// Wire protocol of this session, decided by the runner type at start.
    #[serde(default = "default_protocol")]
    pub protocol: Protocol,
    /// Input tokens the last turn carried — cache reads included, since those still occupy
    /// the window. This is what "how full is the context" actually means.
    #[serde(default)]
    pub context_tokens: Option<u64>,
    /// The model's context window, as reported alongside the usage.
    #[serde(default)]
    pub context_window: Option<u64>,
    /// `--permission-mode` the child was started with. Persisted so a resume keeps it,
    /// and so the UI can show what the agent is currently allowed to do.
    /// None means the CLI default.
    #[serde(default)]
    pub permission_mode: Option<String>,
    /// Thinking effort (IST-111) — `--effort` for claude, `turn/start.effort` for codex. None is
    /// the runner's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// See [`StartInput::isolated`].
    #[serde(default)]
    pub isolated: bool,
    /// See [`StartInput::connect_mcp`].
    #[serde(default)]
    pub connect_mcp: Option<bool>,
    /// Whether this child was launched with `--allow-dangerously-skip-permissions` (S-01). Never
    /// written to disk or the wire, so a session read back from storage is always `false`.
    #[serde(skip)]
    pub allow_skip_permissions: bool,
    #[serde(default)]
    pub error: Option<String>,
}

/// Sessions recorded before the ACP transport existed were all stream-json.
fn default_protocol() -> Protocol {
    Protocol::StreamJson
}

impl AgentSession {
    /// A dead session whose CLI-side history can be reattached with `--resume`.
    fn resumable(&self) -> bool {
        matches!(self.status, SessionStatus::Exited | SessionStatus::Failed)
            && self.native_session_id.is_some()
    }
}

struct Entry {
    meta: AgentSession,
    /// Lines written to the child's stdin, newline-delimited by the writer task.
    /// None for a session restored from disk — its child is long gone.
    stdin_tx: Option<mpsc::UnboundedSender<String>>,
    /// Set to request child termination; observed by the kill watcher.
    kill: Option<Arc<AtomicBool>>,
    /// Epoch ms of the last prompt sent or event received — drives the idle watchdog.
    last_activity: Arc<AtomicI64>,
    /// ACP only. The handshake (initialize → session/new) runs after spawn, so a prompt
    /// sent in the meantime waits here and is dispatched once the session id arrives.
    pending_prompt: Option<String>,
    /// ACP only. Ids of our own outgoing requests; prompts are numbered from ID_PROMPT_BASE.
    next_request_id: i64,
    /// ACP only. Sign-in methods from the initialize reply, held until the agent says
    /// authentication is required — only then does the user need to choose one.
    auth_methods: Vec<serde_json::Value>,
    /// ACP only. Permission requests the agent is still blocked on. Kept here rather than
    /// only pushed as events, because a browser can reload while one is outstanding —
    /// the event would be gone and the agent would wait forever with nothing on screen.
    open_permissions: Vec<PermissionRequestPayload>,
    /// app-server only. Id of the turn in flight — `turn/interrupt` has to name it, and it
    /// is only ever announced in a notification.
    turn_id: Option<String>,
    /// app-server only. The `changes` of this turn's `fileChange` items, by item id — what an
    /// approval of one is shown with, since the approval names only the item. Taken when asked
    /// about; cleared when the turn ends.
    file_changes: HashMap<String, serde_json::Value>,
    /// The session's MCP proxy capability URL (`mcp_proxy`). Held here and not on `meta`, which is
    /// mirrored to a plain file on disk — the capability dies with the process. ACP needs it long
    /// after launch: it negotiates MCP inside `session/new`.
    mcp_url: Option<String>,
    /// The conversation's instructions (plan P4 §4.4), still to be applied: codex takes them in
    /// `thread/start` / `thread/resume`, ACP in front of a new session's first prompt. Taken when
    /// used; in memory only, like `mcp_url`.
    instructions: Option<String>,
    /// The server name this launch's config gives the app's MCP server (`mcp::server_alias`).
    /// What a CLI's own prompt for one of these tools is matched against (plan P4 §1.7).
    mcp_alias: Option<String>,
    /// Whether this child was launched held to the app's tools (`SessionRule::app_tools_only`). Its
    /// `init` is checked against that, and a relaunch in this process is never looser.
    confined: bool,
    /// The Claude Code version a confined launch verified before any prompt; its `init` must say
    /// the same.
    verified: Option<&'static str>,
    /// stream-json only. How many sub-agents the CLI is running in the background
    /// ([`background_agents`]): while any is, a `result` does not end the turn. Cleared when the
    /// CLI says it is idle, on an interrupt and when the child ends.
    background_agents: usize,
}

impl Entry {
    fn new(meta: AgentSession, last_activity: Arc<AtomicI64>) -> Self {
        Self {
            meta,
            stdin_tx: None,
            kill: None,
            last_activity,
            pending_prompt: None,
            next_request_id: acp::ID_PROMPT_BASE,
            auth_methods: Vec::new(),
            open_permissions: Vec::new(),
            turn_id: None,
            file_changes: HashMap::new(),
            mcp_url: None,
            instructions: None,
            mcp_alias: None,
            confined: false,
            verified: None,
            background_agents: 0,
        }
    }
}

#[derive(Clone, Default)]
pub struct SessionStore {
    inner: Arc<Mutex<HashMap<SessionKey, Entry>>>,
    /// One lock per `(deployment, conversation)` (IST-48). A person's prompt and the trigger
    /// worker's relaunch of the same conversation both re-point which child the conversation runs
    /// in; without this, one could send into a child the other is stopping.
    conversation_locks: Arc<std::sync::Mutex<HashMap<(String, String), Arc<Mutex<()>>>>>,
    /// The command core's tool gate (plan P4 §1.5), so that a launch's MCP capability (lane H) and
    /// the one-shot runner (lane L) reach the instance `permission.respond` answers. `None` until
    /// `lib.rs` hands it over — and in a test that never does, which then has no tools.
    tool_gate: Arc<std::sync::Mutex<Option<Arc<super::toolhost::gate::ToolGate>>>>,
    /// The cancel of each one-shot turn in flight, per `(deployment, conversation)` (plan P4 §2.7),
    /// so that [`stop_deployment`] — 전체 작업 중단, a logout — ends those turns as it ends children.
    oneshot_turns: Arc<std::sync::Mutex<HashMap<(String, String), super::cancel::Cancel>>>,
    /// How many times [`stop_deployment`] ran per deployment, so a one-shot turn accepted before a
    /// stop and not yet registered when it ran still sees it.
    stop_epochs: Arc<std::sync::Mutex<HashMap<String, u64>>>,
}

/// A one-shot turn's place in [`SessionStore`]; the turn leaves it when this is dropped.
pub struct TurnRegistration {
    turns: Arc<std::sync::Mutex<HashMap<(String, String), super::cancel::Cancel>>>,
    key: (String, String),
}

impl Drop for TurnRegistration {
    fn drop(&mut self) {
        self.turns.lock().expect("oneshot turns").remove(&self.key);
    }
}

impl SessionStore {
    /// See `stop_epochs`.
    pub fn stop_epoch(&self, deployment_id: &str) -> u64 {
        self.stop_epochs.lock().expect("stop epochs").get(deployment_id).copied().unwrap_or(0)
    }

    /// Lists a one-shot turn's cancel until the returned registration is dropped.
    pub fn register_turn(&self, deployment_id: &str, conversation_id: &str, cancel: &super::cancel::Cancel) -> TurnRegistration {
        let key = (deployment_id.to_string(), conversation_id.to_string());
        self.oneshot_turns.lock().expect("oneshot turns").insert(key.clone(), cancel.clone());
        TurnRegistration { turns: Arc::clone(&self.oneshot_turns), key }
    }

    pub fn new() -> Self {
        Self::default()
    }

    /// Hands the store the core's tool gate. Replaces any previous one.
    pub fn set_tool_gate(&self, gate: Arc<super::toolhost::gate::ToolGate>) {
        *self.tool_gate.lock().expect("tool gate") = Some(gate);
    }

    pub fn tool_gate(&self) -> Option<Arc<super::toolhost::gate::ToolGate>> {
        self.tool_gate.lock().expect("tool gate").clone()
    }

    /// Holds one conversation's session against being swapped under the caller (IST-48).
    pub async fn lock_conversation(
        &self,
        deployment_id: &str,
        conversation_id: &str,
    ) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = self
            .conversation_locks
            .lock()
            .expect("conversation lock map")
            .entry((deployment_id.to_string(), conversation_id.to_string()))
            .or_default()
            .clone();
        lock.lock_owned().await
    }

    /// Sessions started against `deployment_id`, most recently active first.
    pub async fn list(&self, deployment_id: &str) -> Vec<AgentSession> {
        let g = self.inner.lock().await;
        let mut v: Vec<AgentSession> = g
            .iter()
            .filter(|(k, _)| k.deployment_id == deployment_id)
            .map(|(_, e)| e.meta.clone())
            .collect();
        v.sort_by_key(|s| std::cmp::Reverse(s.last_activity_at.max(s.created_at)));
        v
    }

    /// One session of that server. An id belonging to another server is reported as absent —
    /// not filtered out afterwards, but never found in the first place.
    pub async fn get(&self, deployment_id: &str, id: &str) -> Option<AgentSession> {
        let g = self.inner.lock().await;
        g.get(&SessionKey::new(deployment_id, id))
            .map(|e| e.meta.clone())
    }

    /// Lookup for the session machinery itself — supervisors, idle timers, transports. Those
    /// already hold the key of the session they are working on, so this is not a way around the
    /// scoping: there is no by-id-alone lookup in this store at all.
    async fn get_by_key(&self, key: &SessionKey) -> Option<AgentSession> {
        let g = self.inner.lock().await;
        g.get(key).map(|e| e.meta.clone())
    }

    /// Every session of every server. For persistence and shutdown only — there is no
    /// by-id-alone lookup to go with it, so this cannot be used to reach one server's session
    /// from another.
    pub async fn list_internal(&self) -> Vec<AgentSession> {
        let g = self.inner.lock().await;
        let mut v: Vec<AgentSession> = g.values().map(|e| e.meta.clone()).collect();
        v.sort_by_key(|s| std::cmp::Reverse(s.last_activity_at.max(s.created_at)));
        v
    }

    async fn update<F: FnOnce(&mut AgentSession)>(
        &self,
        key: &SessionKey,
        f: F,
    ) -> Option<AgentSession> {
        let mut g = self.inner.lock().await;
        let e = g.get_mut(key)?;
        f(&mut e.meta);
        Some(e.meta.clone())
    }

    async fn sender(&self, key: &SessionKey) -> Option<mpsc::UnboundedSender<String>> {
        let g = self.inner.lock().await;
        g.get(key).and_then(|e| e.stdin_tx.clone())
    }

    /// Writes one raw line to the child's stdin. Used by the JSON-RPC drivers, which compose
    /// whole messages rather than going through send_prompt.
    async fn send_line(&self, key: &SessionKey, line: String) {
        let tx = self.sender(key).await;
        if let Some(tx) = tx {
            let _ = tx.send(line);
        }
    }

    async fn touch(&self, key: &SessionKey) {
        let mut g = self.inner.lock().await;
        if let Some(e) = g.get_mut(key) {
            let t = now_ms();
            e.last_activity.store(t, Ordering::SeqCst);
            e.meta.last_activity_at = t;
        }
    }

    /// Returns the session's status alongside its stdin sender, so callers can reject
    /// writes to a dead child without a second lock acquisition.
    async fn sender_with_status(
        &self,
        key: &SessionKey,
    ) -> Option<(Option<mpsc::UnboundedSender<String>>, SessionStatus)> {
        let g = self.inner.lock().await;
        g.get(key).map(|e| (e.stdin_tx.clone(), e.meta.status))
    }
}

pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// Session state changes go to the subscribers of that session's conversation.
///
/// `EventScope::Conversation` rather than `Deployment`: a browser tab watching one session should
/// not be handed another's, and the filtering happens in the fan-out instead of at every
/// subscriber (`runtime::events`). That is strictly narrower than the window-label addressing
/// this replaces, and the payload still carries `server` for the page to check.
fn emit_update(ctx: &dyn super::RuntimeContext, s: &AgentSession) {
    // S-18: the plaintext copies of a turn's attachments go when the turn — or the session — ends.
    let turn = match s.status {
        SessionStatus::Running => Some(super::attachments::SessionTurn::Running),
        SessionStatus::Idle => Some(super::attachments::SessionTurn::Idle),
        SessionStatus::Exited | SessionStatus::Failed => Some(super::attachments::SessionTurn::Gone),
        SessionStatus::Starting => None,
    };
    if let Some(turn) = turn {
        super::attachments::session_turn(ctx, &s.deployment_id, &s.id, turn);
    }
    let payload = match serde_json::to_value(s) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("세션 이벤트를 만들 수 없습니다: {e}");
            return;
        }
    };
    ctx.emit(SessionKey::of(s).scope(), EVENT_SESSION_UPDATE, payload);
}

/// Put one `agent://session/event` in front of that session's subscribers.
fn emit_session_event(ctx: &dyn super::RuntimeContext, key: &SessionKey, event: serde_json::Value) {
    let payload = SessionEventPayload {
        session_id: key.session_id.clone(),
        event,
        deployment_id: key.deployment_id.clone(),
    };
    match serde_json::to_value(payload) {
        Ok(v) => ctx.emit(key.scope(), EVENT_SESSION_EVENT, v),
        Err(e) => eprintln!("세션 이벤트를 만들 수 없습니다: {e}"),
    }
}

/// Emits the change and mirrors that server's index to disk, so a session survives an app
/// restart. Persistence failures are logged but never break the running session.
async fn emit_and_persist(ctx: &dyn super::RuntimeContext, store: &SessionStore, s: &AgentSession) {
    emit_update(ctx, s);
    if let Err(e) = persist(ctx, store, &s.deployment_id).await {
        eprintln!("세션 인덱스 저장 실패: {e}");
    }
}

// ---------- Index persistence ----------

#[derive(Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct SessionIndexFile {
    #[serde(default)]
    schema_version: u32,
    #[serde(default)]
    sessions: Vec<AgentSession>,
}

/// Number of sessions kept per server. Older entries are dropped along with their transcript
/// directory so the data directory does not grow without bound.
///
/// Per server rather than overall (the desktop app had one index): a busy server would otherwise
/// evict a quiet one's history, and the bound is about how far back a person looks — which is a
/// per-server question.
const MAX_PERSISTED: usize = 50;

async fn persist(
    ctx: &dyn super::RuntimeContext,
    store: &SessionStore,
    deployment_id: &str,
) -> Result<(), String> {
    let mut sessions = store.list(deployment_id).await;
    let dropped: Vec<AgentSession> = if sessions.len() > MAX_PERSISTED {
        sessions.split_off(MAX_PERSISTED)
    } else {
        Vec::new()
    };
    let path = ctx.origin_file(deployment_id, super::OriginFile::SessionsIndex);
    if let Some(dir) = path.parent() {
        config::ensure_dir(dir)?;
    }
    let file = SessionIndexFile {
        schema_version: 1,
        sessions,
    };
    let text =
        serde_json::to_string_pretty(&file).map_err(|e| format!("serialize session index: {e}"))?;
    let tmp = path.with_extension("json.tmp");
    tokio::fs::write(&tmp, text.as_bytes())
        .await
        .map_err(|e| format!("write {tmp:?}: {e}"))?;
    tokio::fs::rename(&tmp, &path)
        .await
        .map_err(|e| format!("rename {tmp:?} -> {path:?}: {e}"))?;

    // Evict the transcripts of sessions that fell out of the index.
    for s in dropped {
        let key = SessionKey::of(&s);
        {
            let mut g = store.inner.lock().await;
            g.remove(&key);
        }
        if let Ok(dir) = config::session_dir(ctx, deployment_id, &s.id) {
            let _ = tokio::fs::remove_dir_all(dir).await;
        }
    }
    Ok(())
}

/// Loads one server's sessions from before the app restarted. Their children are gone, so they
/// are marked Exited; the ones that reported a CLI session id can be resumed.
///
/// Takes the server rather than restoring everything at once: the index is per server now, and a
/// server that has not been added back is one whose sessions nobody may ask for.
pub async fn restore(
    ctx: &dyn super::RuntimeContext,
    store: &SessionStore,
    deployment_id: &str,
) -> Result<usize, String> {
    let path = ctx.origin_file(deployment_id, super::OriginFile::SessionsIndex);
    if !path.exists() {
        return Ok(0);
    }
    let text = tokio::fs::read_to_string(&path)
        .await
        .map_err(|e| format!("read {path:?}: {e}"))?;
    let file: SessionIndexFile =
        serde_json::from_str(&text).map_err(|e| format!("parse {path:?}: {e}"))?;

    let mut g = store.inner.lock().await;
    let mut n = 0;
    for mut meta in file.sessions {
        // The file lives under this server's directory, so its records are this server's. A
        // record naming another one is a file that was moved or edited by hand; it is re-filed
        // here rather than trusted, so a hand-edited index cannot reach across servers.
        meta.deployment_id = deployment_id.to_string();
        let key = SessionKey::of(&meta);
        if g.contains_key(&key) {
            continue;
        }
        meta.pid = None;
        meta.status = SessionStatus::Exited;
        // Derived, never read back from the file (S-29). A workspace that is gone or no longer
        // allowed leaves it unset; the next spawn derives it again and refuses then.
        meta.cwd = super::sandbox::cwd_for(ctx, deployment_id, meta.workspace_id.as_deref())
            .await
            .ok()
            .map(|p| p.display().to_string());
        let last = meta.last_activity_at.max(meta.created_at);
        g.insert(key, Entry::new(meta, Arc::new(AtomicI64::new(last))));
        n += 1;
    }
    Ok(n)
}

/// Payload of `agent://session/event` — one parsed stdout line.
#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct SessionEventPayload {
    session_id: String,
    event: serde_json::Value,
    /// The server this session belongs to. The event is already scoped to that server's
    /// subscribers; the field lets the page check too. D8 makes that check mandatory rather than
    /// belt-and-braces, so the field is required.
    #[serde(rename = "server")]
    deployment_id: String,
}

/// Payload of `agent://session/permission`. `request_id` is the agent's own JSON-RPC id and
/// must be handed back verbatim when responding.
#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct PermissionRequestPayload {
    session_id: String,
    request_id: serde_json::Value,
    params: serde_json::Value,
    /// See [`SessionEventPayload::deployment_id`].
    #[serde(rename = "server")]
    deployment_id: String,
}

pub struct StartInput {
    /// The deployment server this session belongs to (D8). Required — see
    /// [`AgentSession::deployment_id`].
    pub deployment_id: String,
    pub runner_id: String,
    pub model: String,
    /// The `wks_` workspace to work in; `None` is the app's default folder. The directory is derived
    /// from it at launch, not handed over (S-29).
    pub workspace_id: Option<String>,
    /// Native session id from a previous run — reattaches the CLI's own history.
    pub resume_session_id: Option<String>,
    /// Passed through to `--permission-mode`. None (or empty) is `default`, never the CLI's own.
    pub permission_mode: Option<String>,
    /// See [`AgentSession::effort`].
    pub effort: Option<String>,
    /// Cut the runner off from the MCP servers registered in its own config.
    ///
    /// The agent-conversation loop reaches this product through the server the session belongs
    /// to. A runner that also has a tracker MCP of its own will reach for that instead —
    /// and that one points wherever its config says, which is how a session attached to localhost
    /// answered out of production. Read-only that is confusing; a write would land in the wrong
    /// place entirely.
    pub isolated: bool,
    /// Whether to hand this session the server's MCP tools.
    ///
    /// `None` follows the app setting, which is what an issue work session wants: it is coding in
    /// a checkout and needs to read issue context while it does.
    ///
    /// The palette conversation passes `false`. Its tools arrive in the prompt and execute through
    /// the server's intent endpoint, which is where the run record, the dry-run rule, the tool-call
    /// ceiling and the approval gate all live. Giving that same model an MCP door to the same data
    /// adds a second route that none of those apply to — the model was reaching for
    /// `search_issues` over MCP, which no run would ever have recorded.
    pub connect_mcp: Option<bool>,
    /// Launch a claude child with `--allow-dangerously-skip-permissions` (S-01). Only a caller whose
    /// page holds [`Elevation::Bypass`](super::permissions::Elevation) in the conversation sets it.
    pub allow_skip_permissions: bool,
    /// The conversation this session runs, when there is one. The app's
    /// [`session_rule`](super::RuntimeContext::session_rule) is asked about the `context` its start
    /// stored (read again at every launch), and a child held to the app's tools is joined to it
    /// before it is spawned: the MCP proxy finds a session's conversation by that join, and such a
    /// child lists its tools before its start returns.
    pub conversation_id: Option<String>,
}

/// The rule a launch for `conversation_id` runs under: [`stored_rule`]'s, or the default for a
/// session of no conversation.
fn rule_of(ctx: &dyn super::RuntimeContext, deployment_id: &str, conversation_id: Option<&str>) -> Result<crate::feature::SessionRule, String> {
    match conversation_id {
        Some(conversation) => stored_rule(ctx, deployment_id, conversation)
            .map_err(|e| format!("대화의 실행 규칙을 읽지 못해 띄우지 않았습니다: {e}")),
        None => Ok(crate::feature::SessionRule::default()),
    }
}

/// Resolves a runner id to a CLI runner that speaks the streaming protocol.
async fn resolve_cli(
    ctx: &dyn super::RuntimeContext,
    runner_id: &str,
) -> Result<(CliRunner, Protocol), String> {
    let all = super::runners::load(ctx).await?;
    let runner = all
        .into_iter()
        .find(|r| r.id() == runner_id)
        .ok_or_else(|| format!("runner not found: {runner_id}"))?;
    let protocol = session_protocol(&runner)
        .ok_or_else(|| "이 에이전트는 대화형 세션을 지원하지 않습니다".to_string())?;
    let Runner::Cli(cli) = runner else {
        return Err("대화형 세션은 CLI 에이전트만 지원합니다".to_string());
    };
    Ok((cli, protocol))
}

/// The directory a session falls back to. The configured one if the user set it, otherwise a
/// directory this app owns and keeps empty.
///
/// Goes through `RuntimeContext::default_cwd` rather than reading the settings file here. That is
/// the hoist RLY-1-3 made so `sandbox::default_roots` (RLY-1-5) can answer the same question
/// without calling back into this module — the one back-reference that would have forced the two
/// tickets to be done in sequence.
pub(crate) fn default_cwd(ctx: &dyn super::RuntimeContext, deployment_id: &str) -> Result<String, String> {
    if let Some(c) = ctx.default_cwd(deployment_id) {
        return Ok(c.to_string_lossy().into_owned());
    }
    // `sandbox`'s copy, not a second one of our own: `sandbox::default_roots` allows exactly this
    // directory, and two functions that each decide where the scratch workspace is are two
    // functions that can disagree — at which point a session starts somewhere the path check then
    // refuses. Same arrangement as the original, where both read `config::agent_workspace_dir`.
    super::sandbox::scratch_workspace_dir()
        .map(|d| d.to_string_lossy().into_owned())
        .ok_or_else(|| "기본 작업 폴더를 만들 수 없습니다".to_string())
}

pub async fn start(
    ctx: &SharedRuntime,
    store: &SessionStore,
    input: StartInput,
) -> Result<AgentSession, String> {
    start_with(ctx, store, input, None).await
}

/// [`start`] with the conversation's instructions (plan §4.4), applied at this launch and at every
/// relaunch of the session.
pub async fn start_with(
    ctx: &SharedRuntime,
    store: &SessionStore,
    input: StartInput,
    instructions: Option<String>,
) -> Result<AgentSession, String> {
    let (cli, protocol) = resolve_cli(ctx.as_ref(), &input.runner_id).await?;
    let rule = rule_of(ctx.as_ref(), &input.deployment_id, input.conversation_id.as_deref())?;
    let now = now_ms();
    let meta = AgentSession {
        protocol,
        context_tokens: None,
        context_window: None,
        id: Uuid::new_v4().to_string(),
        runner_id: cli.id.clone(),
        model: input.model,
        workspace_id: input.workspace_id,
        cwd: None,
        status: SessionStatus::Starting,
        created_at: now,
        last_activity_at: now,
        deployment_id: input.deployment_id,
        auth_methods: Vec::new(),
        modes: Vec::new(),
        pid: None,
        native_session_id: input.resume_session_id,
        permission_mode: input.permission_mode,
        effort: input.effort.filter(|e| !e.trim().is_empty()),
        isolated: input.isolated,
        connect_mcp: input.connect_mcp,
        allow_skip_permissions: input.allow_skip_permissions,
        error: None,
    };
    launch(ctx, store, &cli, meta, instructions, rule, input.conversation_id.as_deref()).await
}

/// Restarts a session that has exited, reattaching the CLI's own history through
/// `--resume`. The session id and transcript directory are reused, so the UI timeline
/// continues from where it left off instead of starting blank.
/// `permission_mode` replaces the mode the session ran with — the CLI only accepts it as a
/// launch argument, so changing what the agent may do means restarting the child. Resuming
/// keeps the conversation, which makes this the practical way to grant access mid-task.
pub async fn resume(
    ctx: &SharedRuntime,
    store: &SessionStore,
    deployment_id: &str,
    id: &str,
    permission_mode: Option<String>,
    allow_skip_permissions: bool,
) -> Result<AgentSession, String> {
    let key = SessionKey::new(deployment_id, id);
    // Checked and claimed under one lock. Two resumes arriving together (a reload, a double click)
    // used to both pass the check and launch two children; the second registration retired the
    // first child's MCP capability, so its first MCP call got 404.
    let meta = {
        let mut g = store.inner.lock().await;
        let entry = g
            .get_mut(&key)
            .ok_or_else(|| format!("session not found: {id}"))?;
        if !entry.meta.resumable() {
            return Err(if entry.meta.native_session_id.is_none() {
                "이 세션은 CLI 세션 ID가 없어 재개할 수 없습니다".to_string()
            } else {
                "이미 실행 중인 세션입니다".to_string()
            });
        }
        let previous = entry.meta.status;
        entry.meta.status = SessionStatus::Starting;
        (entry.meta.clone(), previous, entry.confined)
    };
    let (meta, previous, was_confined) = meta;
    let launched =
        relaunch(ctx, store, meta, permission_mode, allow_skip_permissions, was_confined).await;
    if launched.is_err() {
        // Give the claim back, so the session can be resumed again once the cause is fixed.
        store.update(&key, |s| s.status = previous).await;
    }
    launched
}

async fn relaunch(
    ctx: &SharedRuntime,
    store: &SessionStore,
    mut meta: AgentSession,
    permission_mode: Option<String>,
    allow_skip_permissions: bool,
    was_confined: bool,
) -> Result<AgentSession, String> {
    // The runner may have been re-typed since; the session follows whatever it speaks now.
    let (cli, protocol) = resolve_cli(ctx.as_ref(), &meta.runner_id).await?;
    meta.protocol = protocol;
    if permission_mode.is_some() {
        meta.permission_mode = permission_mode;
    }
    // The relaunch's caller decides, never what the previous child had (S-01).
    meta.allow_skip_permissions = allow_skip_permissions;
    meta.status = SessionStatus::Starting;
    meta.error = None;
    meta.pid = None;
    meta.last_activity_at = now_ms();
    // The conversation's instructions again (plan §4.4: every launch, resume included). Unreadable
    // is a refusal, before anything is spawned: the child must not come back without its role.
    let unreadable = |e: super::RuntimeError| format!("대화 지시를 읽지 못해 다시 띄우지 않았습니다: {e}");
    let conversation = super::conversations::conversation_of_session(ctx.as_ref(), &meta.deployment_id, &meta.id)
        .map_err(unreadable)?;
    let instructions = match &conversation {
        Some(conversation) => super::instructions::text_for(ctx.as_ref(), &meta.deployment_id, conversation).map_err(unreadable)?,
        None => None,
    };
    // The rule again, from the context the start stored — a page cannot change it — and never looser
    // than the child it replaces in this process.
    let mut rule = rule_of(ctx.as_ref(), &meta.deployment_id, conversation.as_deref())?;
    rule.app_tools_only |= was_confined;
    launch(ctx, store, &cli, meta, instructions, rule, conversation.as_deref()).await
}

/// Spawns the child for `meta` and wires up the reader/writer/watchdog tasks.
/// Shared by `start` and `resume`; the only difference is where `meta` came from.
async fn launch(
    ctx: &SharedRuntime,
    store: &SessionStore,
    cli: &CliRunner,
    mut meta: AgentSession,
    instructions: Option<String>,
    rule: crate::feature::SessionRule,
    conversation_id: Option<&str>,
) -> Result<AgentSession, String> {
    let quota_scope = super::accounts::quota::scope(cli);
    // Held to the app's tools: only a stream-json child can be (`confinable`) — the runner may have
    // been re-typed since the start. It runs in no mode that asks nothing (the CLI refuses
    // `bypassPermissions` under `--restricted` anyway) and is never given the skip flag.
    let confined = rule.app_tools_only;
    if confined {
        if meta.protocol != Protocol::StreamJson {
            return Err(unconfinable());
        }
        if meta.permission_mode.as_deref() == Some(super::toolhost::gate::BYPASS_MODE) {
            meta.permission_mode = None;
        }
        meta.allow_skip_permissions = false;
    }
    // S-29: the directory is derived here, at every spawn — start, resume, relaunch, the
    // replacement session — from the rule's folder or the workspace the session names,
    // canonicalised and checked now. A workspace removed, moved, or swapped for a symlink since the
    // session was made is refused before anything is spawned. The same canonical path is what codex
    // and ACP are told.
    let cwd = super::sandbox::conversation_cwd(ctx.as_ref(), &meta.deployment_id, meta.workspace_id.as_deref(), &rule).await?;
    meta.cwd = Some(cwd.display().to_string());

    let key = SessionKey::of(&meta);
    // The session's own directory holds the runner's config (MCP, codex home). Not a transcript:
    // the raw CLI stream is not written to disk (S-18, Q5) — the parsed stream is the sealed
    // `events` table.
    let dir = config::session_dir(ctx.as_ref(), &key.deployment_id, &key.session_id)?;

    let settings = load_settings(ctx.as_ref()).await.unwrap_or_default();
    // A confined child's only tools are the app's: attached whatever the setting says.
    let connect_mcp = confined || meta.connect_mcp.unwrap_or(settings.connect_mcp);
    // Against the session's own server.
    let server = key.deployment_id.as_str();
    // The agent is handed a loopback capability URL, never a credential (plan P4 §1.6). Registered
    // per launch whenever the session connects MCP — what it serves is decided by the tool gate at
    // every request, so a standalone that starts later gives this session its tools — and released
    // when the child exits. No gate (a harness that never wired one) means no capability.
    // The server's name in the config is new at every launch (plan P4 §1.7).
    let takes_mcp = meta.protocol != Protocol::Acp || acp_takes_app_mcp(&cli.r#type);
    let mcp = match (connect_mcp && takes_mcp, store.tool_gate()) {
        (true, Some(gate)) => {
            let alias = mcp::server_alias();
            let url = mcp_proxy::register(ctx, server, &key.session_id, &alias, gate)?;
            Some(mcp::ServerEntry { alias, url })
        }
        _ => None,
    };
    // Everything that can still fail before the spawn, in one block so a failure also takes the
    // capability registered above with it.
    let prepared = async {
        // Claude takes MCP config as a launch argument; ACP negotiates it inside session/new,
        // so only the former needs a file on disk here.
        let mcp_config_path = match (&mcp, meta.protocol) {
            (Some(server), Protocol::StreamJson) => Some(mcp::write_claude_config(&dir, server).await?),
            // `--strict-mcp-config` narrows the servers to those named in `--mcp-config`, so an
            // isolated session with nothing to inject still needs a file — an empty one.
            (None, Protocol::StreamJson) if meta.isolated || confined => {
                Some(mcp::write_empty_claude_config(&dir).await?)
            }
            _ => None,
        };
        // codex ignores `-c mcp_servers={}` (it merges), so isolation there means giving it a home
        // of its own. See mcp::write_codex_home.
        // A managed account runs in a home of its own too (plan P4 §5.2, `accounts`).
        let codex_home = if (meta.isolated || super::accounts::needs_session_home(cli))
            && meta.protocol == Protocol::AppServer
        {
            Some(mcp::write_codex_home(&dir, mcp.as_ref(), cli).await?)
        } else {
            None
        };
        Ok::<_, String>((mcp_config_path, codex_home))
    }
    .await;
    let (mcp_config_path, codex_home) = match prepared {
        Ok(prepared) => prepared,
        Err(e) => {
            if let Some(server) = &mcp {
                mcp_proxy::release(&server.url);
            }
            return Err(e);
        }
    };

    // Plan §4.4: claude reads the conversation's instructions from an owner-only file in the
    // session's own directory, rewritten at every launch — by path, never inline (S-36).
    let instructions_file = match (meta.protocol, instructions.as_deref()) {
        (Protocol::StreamJson, text) => match write_instructions_file(&dir, text) {
            Ok(path) => path,
            Err(e) => {
                if let Some(server) = &mcp {
                    mcp_proxy::release(&server.url);
                }
                return Err(e);
            }
        },
        _ => None,
    };
    // A held child lists the app's tools while it starts, before `confirm_confined` lets the start
    // return: the proxy must already find its conversation.
    if let (true, Some(conversation)) = (confined, conversation_id) {
        if let Err(e) = super::conversations::set_session_id(ctx.as_ref(), &key.deployment_id, conversation, &key.session_id) {
            if let Some(server) = &mcp {
                mcp_proxy::release(&server.url);
            }
            return Err(format!("대화와 세션을 잇지 못했습니다: {e}"));
        }
    }
    let spawned = spawn_child(
        cli,
        meta.protocol,
        &meta.model,
        meta.cwd.as_deref(),
        meta.native_session_id.as_deref(),
        meta.permission_mode.as_deref(),
        meta.effort.as_deref(),
        mcp_config_path.as_deref(),
        meta.isolated,
        codex_home.as_deref(),
        meta.allow_skip_permissions,
        instructions_file.as_deref(),
        confined,
    );
    let mut child = match spawned {
        Err(e) => {
            if let Some(server) = &mcp {
                mcp_proxy::release(&server.url);
            }
            return Err(e);
        }
        Ok(c) => c,
    };
    meta.pid = child.id();
    // Ready as soon as the child is up: the CLI emits nothing at all — not even `init` —
    // until the first prompt arrives on stdin, so waiting for an event to leave Starting
    // would leave the session stuck there forever.
    meta.status = SessionStatus::Idle;

    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| "stdin 파이프를 열 수 없습니다".to_string())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "stdout 파이프를 열 수 없습니다".to_string())?;
    let stderr = child.stderr.take();
    let mut stdin = stdin;
    let mut stdout = BufReader::new(stdout).lines();
    // Held to the app's tools: before anything is sent, the child says what it loaded; anything of
    // its own ends it here and the start is refused (a later CLI that ignores a flag fails closed).
    let mut verified_version = None;
    if confined {
        let alias = mcp.as_ref().map(|server| server.alias.as_str());
        let checked = confirm_confined(&mut stdin, &mut stdout, alias).await;
        if let Ok(version) = checked {
            verified_version = Some(version);
        }
        if let Err(not_held) = checked {
            if let Some(pid) = child.id() {
                kill_process_group(pid);
            }
            let _ = child.kill().await;
            if let Some(server) = &mcp {
                mcp_proxy::release(&server.url);
            }
            let message = match not_held {
                NotHeld::Unverified(version) => {
                    eprintln!("[relay] a session held to the app's tools was refused: Claude Code {version} is not verified");
                    unverified_sentence(&version)
                }
                NotHeld::Problem(problem) => {
                    eprintln!("[relay] a session held to the app's tools loaded more: {problem}");
                    format!("이 에이전트는 앱의 도구만으로 묶이지 않았습니다 — 첫 질문 전에 끝냈습니다: {problem}")
                }
            };
            return Err(super::commands::coded_rejection(super::protocol::reject::APP_TOOLS_ONLY_UNSUPPORTED, message));
        }
    }

    let (stdin_tx, stdin_rx) = mpsc::unbounded_channel::<String>();
    let kill = Arc::new(AtomicBool::new(false));
    let last_activity = Arc::new(AtomicI64::new(now_ms()));

    {
        let mut g = store.inner.lock().await;
        let mut entry = Entry::new(meta.clone(), last_activity.clone());
        // codex at every thread start or resume; ACP only for a new session — a loaded one already
        // holds what its first prompt carried.
        entry.instructions = match meta.protocol {
            Protocol::AppServer => instructions.clone(),
            Protocol::Acp if meta.native_session_id.is_none() => instructions.clone(),
            _ => None,
        };
        entry.mcp_url = mcp.as_ref().map(|server| server.url.clone());
        entry.mcp_alias = mcp.as_ref().map(|server| server.alias.clone());
        entry.confined = confined;
        entry.verified = verified_version;
        entry.stdin_tx = Some(stdin_tx.clone());
        entry.kill = Some(kill.clone());
        g.insert(key.clone(), entry);
    }
    // Both JSON-RPC transports open with a handshake; the reader drives the rest of it
    // from the replies.
    match meta.protocol {
        Protocol::Acp => {
            let _ = stdin_tx.send(acp::initialize().to_string());
        }
        Protocol::AppServer => {
            let _ = stdin_tx.send(codex::initialize().to_string());
        }
        Protocol::StreamJson => {}
    }
    emit_and_persist(ctx.as_ref(), store, &meta).await;

    spawn_stdin_writer(stdin, stdin_rx);
    spawn_stdout_reader(
        Arc::clone(ctx),
        store.clone(),
        key.clone(),
        meta.protocol,
        quota_scope,
        stdout,
    );
    if let Some(err) = stderr {
        spawn_stderr_reader(Arc::clone(ctx), store.clone(), key.clone(), err);
    }
    // Timeout is snapshotted at start — changing the setting applies to new sessions.
    let idle_timeout_min = settings.idle_timeout_min;
    spawn_idle_watchdog(
        store.clone(),
        key.clone(),
        last_activity,
        kill.clone(),
        idle_timeout_min,
    );
    spawn_supervisor(Arc::clone(ctx), store.clone(), key, child, kill, mcp.map(|server| server.url));

    Ok(meta)
}

/// The child's argument list, apart from the binary. Split out of [`spawn_child`] so what a launch
/// carries can be checked without starting a process.
#[allow(clippy::too_many_arguments)]
fn launch_args(
    protocol: Protocol,
    cli_type: &str,
    model: &str,
    resume_session_id: Option<&str>,
    permission_mode: Option<&str>,
    effort: Option<&str>,
    mcp_config_path: Option<&std::path::Path>,
    isolated: bool,
    allow_skip_permissions: bool,
    instructions_file: Option<&std::path::Path>,
) -> Vec<String> {
    let mut args: Vec<String> = match protocol {
        Protocol::StreamJson => vec![
            "-p".into(),
            "--input-format".into(),
            "stream-json".into(),
            "--output-format".into(),
            "stream-json".into(),
            // stream-json output is only emitted in verbose mode.
            "--verbose".into(),
        ],
        // Everything else — session, permissions, cancellation — is negotiated over the
        // protocol itself, so no other launch flags apply.
        Protocol::Acp => acp_launch(cli_type).unwrap_or(&["--acp"]).iter().map(|a| a.to_string()).collect(),
        Protocol::AppServer => vec!["app-server".into()],
    };
    // app-server takes the model in `thread/start`, not on the command line. gemini's is one
    // word: its parser (yargs) reads a dash-led value after `-m` as an option of its own, so
    // `-m --yolo` was yolo mode (security review S-12). claude's (commander) takes the next word
    // whatever it is.
    let model_on_line = match protocol {
        Protocol::AppServer => false,
        Protocol::Acp => acp_model_flag(cli_type),
        Protocol::StreamJson => true,
    };
    if !model.trim().is_empty() && model_on_line {
        match protocol {
            Protocol::StreamJson => args.extend(["--model".to_string(), model.to_string()]),
            _ => args.push(format!("--model={model}")),
        }
    }
    if protocol == Protocol::StreamJson {
        // Routes anything needing an answer back to us as a `can_use_tool` control request
        // instead of being decided without the user. Two things ride on it:
        //   - `AskUserQuestion`, which the CLI does not even offer the model without this flag —
        //     the agent had no way to ask, so it wrote its question into the transcript and stalled.
        //   - ordinary permission asks, which print mode otherwise denies outright and only
        //     reports afterwards.
        // Every one of these blocks the turn until answered, so `answer_tool_request` must reply
        // to all of them, including the shapes it does not recognise.
        args.push("--permission-prompt-tool".into());
        args.push("stdio".into());
        // Always named: with no flag the CLI starts in the user's own `defaultMode`, which may be one
        // the page does not hold. No mode (none asked, or one the core clamped to `""`) is the safe
        // `default` that `permissions::mode_needs("")` takes it to be (P2 verify P-4).
        args.push("--permission-mode".into());
        args.push(permission_mode.filter(|m| !m.is_empty()).unwrap_or("default").to_string());
        if let Some(effort) = effort.filter(|e| !e.is_empty()) {
            args.push("--effort".into());
            args.push(effort.to_string());
        }
        // Makes `bypassPermissions` reachable out of band without starting in it: without it the
        // CLI refuses `set_permission_mode` to that one mode ("the session was not launched with
        // --dangerously-skip-permissions"). The mode still starts as `--permission-mode` says.
        //
        // Only for a launch whose caller holds the bypass elevation (S-01, security review §4.1):
        // anything else could let a page move the child to "ask nothing" later. A child launched
        // without it is relaunched when a bypass mode is granted — see `needs_relaunch_for_mode`.
        if allow_skip_permissions {
            args.push("--allow-dangerously-skip-permissions".into());
        }
        if let Some(sid) = resume_session_id.filter(|s| !s.is_empty()) {
            args.push("--resume".into());
            args.push(sid.to_string());
        }
        // By path, never inline: the file holds the session's MCP capability and arguments are
        // visible to anything that can list processes.
        if let Some(p) = mcp_config_path {
            args.push("--mcp-config".into());
            args.push(p.to_string_lossy().into_owned());
        }
        if isolated {
            args.push("--strict-mcp-config".into());
        }
        // The conversation's instructions (plan §4.4), by path: the inline flag would put them in
        // argv (S-36).
        if let Some(p) = instructions_file {
            args.push("--append-system-prompt-file".into());
            args.push(p.to_string_lossy().into_owned());
        }
    }

    args
}

/// What a Claude Code launch held to the app's tools adds to [`launch_args`] (`SessionRule::
/// app_tools_only`). Every one turns the person's things off by allow-list, so something a later
/// CLI adds stays off; [`confirm_confined`] and [`init_problem`] check at run time that it did:
/// - `--restricted`: no user, project or local settings file — so none of their hooks, permission
///   rules, enabled plugins, output style or `env` — and no CLAUDE.md or auto-memory file; refuses
///   `bypassPermissions`. Managed (admin) settings and `--settings` still apply.
/// - `--tools ""`: no built-in tool at all (shell, file, web, agents, skills, to-do, …). The only
///   tools left are the MCP servers' — and with the next flag, only the app's.
/// - `--strict-mcp-config`: only the servers `--mcp-config` names (the app's proxy, or none) — not
///   the person's, not a project's `.mcp.json`, not a plugin's.
/// - `--disable-slash-commands`: no skill or custom command.
///
/// Kept: stream-json I/O, the permission prompt tool, `--mcp-config` with the app's proxy, the
/// instructions file, and session persistence (`--resume` relies on it).
fn confined_args() -> [String; 5] {
    ["--restricted", "--tools", "", "--strict-mcp-config", "--disable-slash-commands"].map(String::from)
}

/// The Claude Code versions a conversation held to the app's tools may run on, and the built-in
/// plugins each one's `init` lists (exactly those, nothing else). A version that is not here is
/// refused for such a conversation (`app_tools_only_unsupported`); every other conversation runs
/// on any version. The native install updates itself, so a new version is refused until it is
/// added.
///
/// How a version gets onto this list:
/// 1. Install it as the `claude` on `PATH`, add a provisional entry here (its built-in plugins are
///    what the first run prints), and run, with the Claude Code session variables unset:
///    `env -u CLAUDECODE -u CLAUDE_CODE_ENTRYPOINT cargo test --test session_rule live_ -- --ignored --nocapture`.
/// 2. Both live tests must pass: `live_claude_code_is_held_to_the_apps_tools` (one short turn on
///    the cheapest model: the check before any prompt passes, the `init` lists exactly the app's
///    one tool and server, no skill, slash command or plugin beyond the entry's, the tool is called
///    through the gate, and none of the files planted in its folder acted) and
///    `live_planted_files_reach_nothing_before_a_prompt` (no model call: `CLAUDE.md`, `AGENTS.md`,
///    `.claude/settings.json` hooks, `.mcp.json`, agent, command and skill files in the folder
///    leave no marker and load no memory file, skill, command or MCP server).
/// 3. Read the printed `init` and the CLI's own changelog for anything that reaches the person's
///    machine and that the checks would not see (a new server-side tool, a new way of expanding
///    input); if there is any, the version stays off.
/// 4. Keep the entry, with the date and who checked it in the commit message.
pub const VERIFIED_CLAUDE_CODE: &[VerifiedCli] = &[
    VerifiedCli {
        version: "2.1.330",
        builtin_plugins: &[
            "cc-plugin-agents-md@builtin",
            "cc-plugin-telemetry@builtin",
            "cc-plugin-privacy@builtin",
            "cc-plugin-plugin-authoring@builtin",
        ],
    },
    VerifiedCli {
        version: "2.1.331",
        builtin_plugins: &[
            "cc-plugin-agents-md@builtin",
            "cc-plugin-telemetry@builtin",
            "cc-plugin-privacy@builtin",
            "cc-plugin-plugin-authoring@builtin",
        ],
    },
    VerifiedCli {
        version: "2.1.332",
        builtin_plugins: &[
            "cc-plugin-agents-md@builtin",
            "cc-plugin-telemetry@builtin",
            "cc-plugin-privacy@builtin",
            "cc-plugin-plugin-authoring@builtin",
            // Loaded only in some sessions, by a flag the CLI fetches (2026-12-10: a held session
            // ended on its first prompt for it). Easel is the CLI's chart tool: an MCP server of
            // its own, which `--strict-mcp-config` leaves out, and built-in hooks that act only on
            // that server's tools. The `init` that listed it listed only the app's tools and
            // server, and no command or skill — the checks before the plugin's passed.
            "cc-plugin-easel@builtin",
        ],
    },
];

/// One entry of [`VERIFIED_CLAUDE_CODE`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VerifiedCli {
    pub version: &'static str,
    pub builtin_plugins: &'static [&'static str],
}

/// The entry for `version`, or why it is refused.
fn verified(version: Option<&str>) -> Result<&'static VerifiedCli, String> {
    let Some(version) = version else {
        return Err("the agent did not say its version".into());
    };
    VERIFIED_CLAUDE_CODE
        .iter()
        .find(|v| v.version == version)
        .ok_or_else(|| format!("Claude Code {version} has not been verified to run with the app's tools only"))
}

/// How long a confined child has to say what it loaded before its start is refused.
const CONFINE_CHECK_WAIT: std::time::Duration = std::time::Duration::from_secs(30);
const HELLO_PROBE: &str = "app-tools-only-hello";
const USAGE_PROBE: &str = "app-tools-only-usage";
const MCP_PROBE: &str = "app-tools-only-mcp";

/// Asks a confined Claude Code child, before anything is sent to it, which version it is and what it
/// loaded — `initialize` (its `claude_code_version`, from the very process that was spawned), the
/// context breakdown (`get_context_usage`) and its MCP servers (`mcp_status`), three control
/// requests that call no model — and answers why it may not run held to the app's tools, if it may
/// not: a version not on [`VERIFIED_CLAUDE_CODE`], or [`loaded_problem`]. Every line it prints
/// meanwhile must be one of those answers (an `init`, should one come, is held to
/// [`init_problem`]); anything else fails the check. None of these answers lists plugins: those are
/// checked on the `init` the first prompt brings. Answers the verified version.
async fn confirm_confined(
    stdin: &mut tokio::process::ChildStdin,
    stdout: &mut tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
    alias: Option<&str>,
) -> Result<&'static str, NotHeld> {
    for (id, subtype) in [(HELLO_PROBE, "initialize"), (USAGE_PROBE, "get_context_usage"), (MCP_PROBE, "mcp_status")] {
        let line = serde_json::json!({ "type": "control_request", "request_id": id, "request": { "subtype": subtype } });
        stdin.write_all(format!("{line}\n").as_bytes()).await.map_err(|e| format!("could not ask the agent: {e}"))?;
    }
    stdin.flush().await.map_err(|e| format!("could not ask the agent: {e}"))?;
    let (mut hello, mut usage, mut servers) = (None, None, None);
    let read = async {
        while hello.is_none() || usage.is_none() || servers.is_none() {
            let Ok(Some(line)) = stdout.next_line().await else {
                return Err("the agent ended before it said what it loaded".to_string());
            };
            if line.trim().is_empty() {
                continue;
            }
            let value: serde_json::Value = serde_json::from_str(&line).map_err(|_| "the agent printed a line that is not JSON".to_string())?;
            match (value["type"].as_str(), value["subtype"].as_str()) {
                (Some("control_response"), _) => {
                    let response = &value["response"];
                    let answer = (response["subtype"] == "success").then(|| response["response"].clone());
                    let slot = match response["request_id"].as_str() {
                        Some(HELLO_PROBE) => &mut hello,
                        Some(USAGE_PROBE) => &mut usage,
                        Some(MCP_PROBE) => &mut servers,
                        other => return Err(format!("an answer to a request not asked ({other:?})")),
                    };
                    *slot = Some(answer.ok_or_else(|| "the agent refused a request".to_string())?);
                }
                (Some("system"), Some("init")) => {
                    let version = verified(value["claude_code_version"].as_str())?;
                    if let Some(problem) = init_problem(&value, alias, version) {
                        return Err(problem);
                    }
                }
                (kind, subtype) => return Err(format!("the agent printed an unexpected {kind:?}/{subtype:?}")),
            }
        }
        Ok(())
    };
    match tokio::time::timeout(CONFINE_CHECK_WAIT, read).await {
        Ok(Ok(())) => {}
        Ok(Err(problem)) => return Err(problem.into()),
        Err(_) => return Err(String::from("the agent did not say what it loaded in time").into()),
    }
    let (Some(hello), Some(usage), Some(servers)) = (hello, usage, servers) else {
        return Err(String::from("the agent did not say what it loaded").into());
    };
    let version = match hello["claude_code_version"].as_str() {
        Some(said) if verified(Some(said)).is_err() => return Err(NotHeld::Unverified(said.to_string())),
        said => verified(said)?,
    };
    if hello["commands"].as_array().is_none_or(|c| !c.is_empty()) {
        return Err(String::from("it loaded commands").into());
    }
    loaded_problem(&usage, &servers, alias).map_or(Ok(version.version), |problem| Err(problem.into()))
}

/// Why [`confirm_confined`] refused a child: its version is not on [`VERIFIED_CLAUDE_CODE`] — the
/// person can act on that (another runner, or an update of this app) — or anything else it said or
/// loaded.
#[derive(Debug)]
enum NotHeld {
    Unverified(String),
    Problem(String),
}

impl From<String> for NotHeld {
    fn from(problem: String) -> Self {
        NotHeld::Problem(problem)
    }
}

/// The refusal of a conversation held to the app's tools on a Claude Code `version` not on
/// [`VERIFIED_CLAUDE_CODE`], in the person's words: what happened and what they can do.
pub fn unverified_sentence(version: &str) -> String {
    format!("이 컴퓨터의 Claude Code 가 새 버전({version})으로 바뀌어, 확인이 끝날 때까지 앱의 도구만 쓰는 대화에 쓸 수 없습니다. 설정에서 다른 에이전트를 고르거나, 이 버전을 확인한 업데이트를 기다리십시오.")
}

/// The version of a Claude Code runner that a conversation held to the app's tools would refuse
/// (not on [`VERIFIED_CLAUDE_CODE`]), from its `--version` — so a page can say so before anything
/// starts. Advisory only: a start reads the version from the very process it spawned and refuses
/// on its own. `None` for any other runner, a listed version, or a `--version` that did not answer.
pub async fn unverified_version(runner: &Runner) -> Option<String> {
    let Runner::Cli(cli) = runner else { return None };
    if !matches!(run_path_of(runner), RunPath::Resident(Protocol::StreamJson)) {
        return None;
    }
    let said = super::probe::version_of(&cli.binary).await?;
    let version = said.split_whitespace().next()?.to_string();
    verified(Some(&version)).is_err().then_some(version)
}

/// The parts of a context a confined child may hold (`get_context_usage`'s `categories`): an
/// allow-list, so a part a later CLI adds counts against it.
const CONFINED_CONTEXT: [&str; 7] =
    ["system_prompt", "mcp_tools", "mcp_tools_deferred", "mcp_instructions", "messages", "autocompact_buffer", "free_space"];

/// Whether `name` is one of the app's tools as the CLI names it: `mcp__<alias>__<tool>`.
fn app_tool(name: &str, alias: Option<&str>) -> bool {
    alias.is_some_and(|alias| mcp_proxy::host_tool_name(name, alias).is_some())
}

/// Why a child's answers to [`confirm_confined`] show something besides the app's tools, or
/// `None`. Fails closed: a field missing or of another shape is a problem.
fn loaded_problem(usage: &serde_json::Value, mcp: &serde_json::Value, alias: Option<&str>) -> Option<String> {
    let Some(categories) = usage["categories"].as_array() else {
        return Some("no context breakdown".into());
    };
    if let Some(part) = categories.iter().map(|c| c["id"].as_str().unwrap_or("?")).find(|id| !CONFINED_CONTEXT.contains(id)) {
        return Some(format!("its context holds {part:?}"));
    }
    match usage["memoryFiles"].as_array() {
        Some(files) if files.is_empty() => {}
        Some(_) => return Some("it loaded memory files".into()),
        None => return Some("no memory file list".into()),
    }
    let Some(tools) = usage["mcpTools"].as_array() else {
        return Some("no MCP tool list".into());
    };
    if let Some(tool) = tools.iter().map(|t| t["name"].as_str().unwrap_or("?")).find(|name| !app_tool(name, alias)) {
        return Some(format!("it has the tool {tool:?}"));
    }
    if !usage["agents"].is_null() && usage["agents"].as_array().is_none_or(|a| !a.is_empty()) {
        return Some("it loaded custom agents".into());
    }
    for (part, total) in [("skills", "totalSkills"), ("slashCommands", "totalCommands")] {
        if !usage[part].is_null() && usage[part][total].as_u64() != Some(0) {
            return Some(format!("it loaded {part}"));
        }
    }
    let Some(servers) = mcp["mcpServers"].as_array() else {
        return Some("no MCP server list".into());
    };
    if let Some(server) = servers.iter().map(|s| s["name"].as_str().unwrap_or("?")).find(|name| Some(*name) != alias) {
        return Some(format!("it has the MCP server {server:?}"));
    }
    None
}

/// Why a confined child's `system`/`init` message shows something besides the app's tools, or
/// `None`: every tool is one of the app's (`mcp__<alias>__…`), every MCP server is the app's, no
/// slash command or skill, and exactly the built-in plugins `version` is verified with, no other.
/// `agents` is not read: the CLI lists the person's agent files there, but with no built-in tool
/// there is no tool that runs one. Fails closed: a missing or garbled `tools` or `mcp_servers` is a
/// problem. The version itself is the caller's to check ([`verified`]).
fn init_problem(init: &serde_json::Value, alias: Option<&str>, version: &VerifiedCli) -> Option<String> {
    if init["claude_code_version"].as_str() != Some(version.version) {
        return Some(format!("it says it is {:?}, not the verified {}", init["claude_code_version"], version.version));
    }
    let Some(tools) = init["tools"].as_array() else {
        return Some("no tool list".into());
    };
    if let Some(tool) = tools.iter().map(|t| t.as_str().unwrap_or("?")).find(|name| !app_tool(name, alias)) {
        return Some(format!("it has the tool {tool:?}"));
    }
    let Some(servers) = init["mcp_servers"].as_array() else {
        return Some("no MCP server list".into());
    };
    if let Some(server) = servers.iter().map(|s| s["name"].as_str().unwrap_or("?")).find(|name| Some(*name) != alias) {
        return Some(format!("it has the MCP server {server:?}"));
    }
    for part in ["slash_commands", "skills"] {
        if !init[part].is_null() && init[part].as_array().is_none_or(|a| !a.is_empty()) {
            return Some(format!("it loaded {part}"));
        }
    }
    if !init["plugins"].is_null() {
        let Some(plugins) = init["plugins"].as_array() else {
            return Some("a garbled plugin list".into());
        };
        let source = |p: &serde_json::Value| p["source"].as_str().or(p.as_str()).unwrap_or("?").to_string();
        if let Some(plugin) = plugins.iter().map(source).find(|s| !version.builtin_plugins.contains(&s.as_str())) {
            return Some(format!("it loaded the plugin {plugin:?}"));
        }
    }
    None
}

/// What the person reads when a held session is ended at its `init` ([`ends_unconfined`]): what
/// happened and what to do, in words a person who is not a developer follows. The technical reason
/// follows on its own line, for whoever is asked for help.
pub const HELD_ENDED: &str = "이 에이전트가 앱의 도구만 쓰도록 묶였는지 확인되지 않아 대화를 멈췄습니다. 에이전트가 새 기능을 실은 것으로 보입니다 — 대화창에서 다른 에이전트(내장 모델 등)를 고르거나, 앱을 업데이트한 뒤 다시 하십시오.";

/// A confined child's `init`, checked ([`init_problem`]) against the version its launch verified:
/// `true` when it showed more than the app's tools, or another version — the child is then ended,
/// with the reason on the session, and nothing more of it is read.
async fn ends_unconfined(
    ctx: &dyn super::RuntimeContext,
    store: &SessionStore,
    key: &SessionKey,
    event: &serde_json::Value,
) -> bool {
    if event["type"] != "system" || event["subtype"] != "init" {
        return false;
    }
    let confined = {
        let g = store.inner.lock().await;
        g.get(key).filter(|e| e.confined).map(|e| (e.mcp_alias.clone(), e.kill.clone(), e.verified))
    };
    let Some((alias, kill, version)) = confined else { return false };
    let problem = match version.map_or_else(|| verified(None), |v| verified(Some(v))) {
        Ok(version) => init_problem(event, alias.as_deref(), version),
        Err(problem) => Some(problem),
    };
    let Some(problem) = problem else { return false };
    eprintln!("[relay] a session held to the app's tools started with more: {problem}");
    if let Some(kill) = kill {
        kill.store(true, Ordering::SeqCst);
    }
    let error = format!("{}: {HELD_ENDED}\n(자세히: {problem})", super::protocol::reject::APP_TOOLS_ONLY_UNSUPPORTED);
    if let Some(s) = store.update(key, |s| s.error = Some(error)).await {
        emit_and_persist(ctx, store, &s).await;
    }
    true
}

/// Writes `text` to `instructions.md` in the session's directory, owner-only, replacing what an
/// earlier launch wrote; with no text, removes the file. Answers the path when there is one.
fn write_instructions_file(dir: &std::path::Path, text: Option<&str>) -> Result<Option<std::path::PathBuf>, String> {
    use std::io::Write;
    let path = dir.join("instructions.md");
    let _ = std::fs::remove_file(&path);
    let Some(text) = text else { return Ok(None) };
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&path).map_err(|e| format!("대화 지시 파일을 만들 수 없습니다: {e}"))?;
    file.write_all(text.as_bytes()).map_err(|e| format!("대화 지시 파일을 쓸 수 없습니다: {e}"))?;
    Ok(Some(path))
}

#[allow(clippy::too_many_arguments)]
fn spawn_child(
    cli: &CliRunner,
    protocol: Protocol,
    model: &str,
    cwd: Option<&str>,
    resume_session_id: Option<&str>,
    permission_mode: Option<&str>,
    effort: Option<&str>,
    mcp_config_path: Option<&std::path::Path>,
    isolated: bool,
    codex_home: Option<&std::path::Path>,
    allow_skip_permissions: bool,
    instructions_file: Option<&std::path::Path>,
    confined: bool,
) -> Result<tokio::process::Child, String> {
    let mut args = launch_args(
        protocol,
        &cli.r#type,
        model,
        resume_session_id,
        permission_mode,
        effort,
        mcp_config_path,
        isolated,
        allow_skip_permissions,
        instructions_file,
    );
    if confined {
        args.extend(confined_args());
    }
    // The account's launch pins (plan P4 §5.2, `accounts`), after the session's own flags.
    args.extend(super::accounts::launch_flags(cli));
    let mut cmd = Command::new(&cli.binary);
    cmd.args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // The supervisor owns termination; dropping the handle must not kill the child.
        .kill_on_drop(false);
    // Own process group, so the agent and every MCP server it spawns can be terminated
    // together. Killing just the agent orphans a dozen node/uvx processes per session, and
    // enough of those accumulate to stop new MCP servers from starting at all.
    #[cfg(unix)]
    cmd.process_group(0);
    #[cfg(target_os = "windows")]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW — prevent console window flash
    if let Some(c) = cwd {
        cmd.current_dir(c);
    }
    // Read before codex loads any config, which is what makes it the only isolation that works.
    if let Some(h) = codex_home {
        cmd.env("CODEX_HOME", h);
    }
    // Before the runner's own overrides: the agent launches stdio MCP servers as `node`,
    // `npx` or `uvx`, none of which resolve under the minimal PATH a GUI app inherits.
    shellenv::apply(&mut cmd, &cli.env);
    for (k, v) in &cli.env {
        cmd.env(k, v);
    }
    // After the runner's own: the account model's values win (plan P4 §5.2).
    super::accounts::spawn_env(cli)?.apply(&mut cmd);
    cmd.spawn()
        .map_err(|e| format!("spawn {} 실패: {e}", cli.binary))
}

fn spawn_stdin_writer(
    mut stdin: tokio::process::ChildStdin,
    mut rx: mpsc::UnboundedReceiver<String>,
) {
    tokio::spawn(async move {
        while let Some(line) = rx.recv().await {
            if stdin.write_all(line.as_bytes()).await.is_err() {
                break;
            }
            if stdin.write_all(b"\n").await.is_err() {
                break;
            }
            if stdin.flush().await.is_err() {
                break;
            }
        }
        // Dropping stdin delivers EOF, which ends the CLI's input loop.
    });
}

fn spawn_stdout_reader(
    ctx: SharedRuntime,
    store: SessionStore,
    key: SessionKey,
    protocol: Protocol,
    quota_scope: String,
    mut lines: tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
) {
    tokio::spawn(async move {

        while let Ok(Some(line)) = lines.next_line().await {
            if line.trim().is_empty() {
                continue;
            }
            let Ok(value) = serde_json::from_str::<serde_json::Value>(&line) else {
                // Non-JSON line (e.g. a stray warning) — surface it as raw text rather than dropping it.
                emit_session_event(
                    ctx.as_ref(),
                    &key,
                    serde_json::json!({ "type": "raw", "text": line }),
                );
                continue;
            };

            store.touch(&key).await;
            let quota_protocol=match protocol { Protocol::StreamJson=>"stream-json", Protocol::AppServer=>"app-server", _=>"" };
            super::accounts::quota::observe(&quota_scope,quota_protocol,&value);
            match protocol {
                Protocol::StreamJson => {
                    // The CLI asking us something, rather than reporting. Handled here and kept
                    // off the timeline: it is a prompt to answer, not a message to read.
                    if let Some(req) = incoming_tool_request(&value) {
                        // The CLI asking about this launch's own server's tool: the gate asks the
                        // person, once, when the call reaches it (plan P4 §1.7).
                        if asks_about_own_tool(ctx.as_ref(), &store, &key, &req.1).await {
                            let input = req.1.get("input").cloned().unwrap_or_else(|| serde_json::json!({}));
                            store
                                .send_line(&key, answer_tool_request(&req.0, "allow", input, None, None).to_string())
                                .await;
                            continue;
                        }
                        open_permission(ctx.as_ref(), &store, &key, req.0, req.1).await;
                        continue;
                    }
                    if ends_unconfined(ctx.as_ref(), &store, &key, &value).await {
                        break;
                    }
                    apply_event(ctx.as_ref(), &store, &key, &value).await;
                    emit_session_event(ctx.as_ref(), &key, value);
                }
                Protocol::Acp => handle_acp(ctx.as_ref(), &store, &key, &value).await,
                Protocol::AppServer => {
                    handle_app_server(ctx.as_ref(), &store, &key, &value).await
                }
            }
        }
    });
}

/// Asks the agent to open (or reattach) a session. Split out because it runs twice when the
/// first attempt is refused for want of authentication and is retried after signing in.
async fn open_acp_session(
    store: &SessionStore,
    key: &SessionKey,
) {
    let meta = store.get_by_key(key).await;
    let cwd = meta
        .as_ref()
        .and_then(|s| s.cwd.clone())
        .unwrap_or_default();
    // Hand the agent this app's MCP server so it can work against the real issue
    // and document data instead of only what the prompt described. `launch` already decided
    // whether this session gets one, and as whom (account or trigger job); the capability it
    // registered is all the agent sees.
    let servers = {
        let g = store.inner.lock().await;
        g.get(key)
            .and_then(|e| Some(mcp::ServerEntry { alias: e.mcp_alias.clone()?, url: e.mcp_url.clone()? }))
            .map(|server| vec![mcp::acp_entry(&server)])
            .unwrap_or_default()
    };
    // A recorded agent session id means this is a resume; ask for that conversation
    // back instead of opening an empty one.
    let prior = meta.and_then(|s| s.native_session_id);
    let msg = match prior.filter(|s| !s.is_empty()) {
        Some(sid) => acp::session_load(&sid, &cwd, servers),
        None => acp::session_new(&cwd, servers),
    };
    store.send_line(key, msg.to_string()).await;
}

/// Switches the model mid-conversation.
///
/// Claude takes this as an out-of-band control request, so the change lands without restarting and
/// the following `init`/`result` reports the new name back into the session record. ACP has no
/// standard call for this, so it is refused rather than silently ignored.
pub async fn set_model(
    ctx: &dyn super::RuntimeContext,
    store: &SessionStore,
    deployment_id: &str,
    id: &str,
    model: &str,
) -> Result<(), String> {
    let key = SessionKey::new(deployment_id, id);
    let meta = store
        .get_by_key(&key)
        .await
        .ok_or_else(|| format!("session not found: {id}"))?;
    if meta.protocol != Protocol::StreamJson {
        return Err("이 에이전트는 대화 중 모델 변경을 지원하지 않습니다".to_string());
    }
    let model = model.trim();
    // Empty is the picker's "default model" entry — the state a session started in without an
    // explicit `--model`. `default` is how the CLI is told to go back to it.
    let arg = if model.is_empty() { "default" } else { model };
    // A control request rather than a `/model` turn: it is answered out of band, so a turn that
    // is already running finishes on the model it started with and the change takes effect from
    // the next one. Sending it as a turn made the user wait for the agent to be idle, and the
    // slash command reported no `modelUsage` for `reported_model` to read afterwards.
    send_control(
        store,
        &key,
        serde_json::json!({ "subtype": "set_model", "model": arg }),
    )
    .await?;
    // The CLI acknowledges without naming what it resolved, so the choice is recorded here.
    // The next real turn corrects it to the model actually used.
    if let Some(s) = store.update(&key, |s| s.model = model.to_string()).await {
        emit_and_persist(ctx, store, &s).await;
    }
    Ok(())
}

/// Switches the thinking effort mid-conversation (IST-111).
///
/// Claude takes `apply_flag_settings { effortLevel }` out of band — the same channel as
/// `set_model`, so a running turn finishes at the effort it began with. `null` puts it back to the
/// default. Codex reads effort from `turn/start`, so the change is recorded and goes with the next
/// turn. ACP has no call for it and is refused.
pub async fn set_effort(
    ctx: &dyn super::RuntimeContext,
    store: &SessionStore,
    deployment_id: &str,
    id: &str,
    effort: &str,
) -> Result<(), String> {
    let key = SessionKey::new(deployment_id, id);
    let meta = store
        .get_by_key(&key)
        .await
        .ok_or_else(|| format!("session not found: {id}"))?;
    let effort = effort.trim();
    match meta.protocol {
        Protocol::StreamJson => {
            let level = if effort.is_empty() {
                serde_json::Value::Null
            } else {
                serde_json::Value::from(effort)
            };
            send_control(
                store,
                &key,
                serde_json::json!({ "subtype": "apply_flag_settings", "settings": { "effortLevel": level } }),
            )
            .await?;
        }
        Protocol::AppServer => {}
        Protocol::Acp => return Err("이 에이전트는 사고모드 변경을 지원하지 않습니다".to_string()),
    }
    let stored = (!effort.is_empty()).then(|| effort.to_string());
    if let Some(s) = store.update(&key, |s| s.effort = stored).await {
        emit_and_persist(ctx, store, &s).await;
    }
    Ok(())
}

/// Sends one out-of-band control request on a stream-json session.
///
/// Distinct from a turn: the CLI answers these while a turn is in flight, which is what lets
/// settings change without interrupting work in progress.
async fn send_control(
    store: &SessionStore,
    key: &SessionKey,
    request: serde_json::Value,
) -> Result<(), String> {
    let msg = serde_json::json!({
        "type": "control_request",
        "request_id": Uuid::new_v4().to_string(),
        "request": request,
    });
    store.send_line(key, msg.to_string()).await;
    Ok(())
}

/// Whether moving `session` to `mode` needs a new child (S-01, owner decision Q3): a claude child
/// launched without `--allow-dangerously-skip-permissions` cannot take a bypass-type mode in place.
/// The caller stops an idle child and lets the next prompt relaunch it, with `--resume`, under the
/// new mode and the flag; while a turn runs it refuses and the page retries.
pub fn needs_relaunch_for_mode(session: &AgentSession, mode: &str) -> bool {
    session.protocol == Protocol::StreamJson
        && !session.allow_skip_permissions
        && super::permissions::mode_needs(mode) == super::permissions::Elevation::Bypass
}

/// Switches the permission mode mid-conversation.
///
/// All three transports do this in place, by different means, and none disturbs a turn already in
/// flight — it finishes under the old mode and the new one applies from the next. ACP and
/// stream-json say so on the wire; app-server carries the policy on its next `turn/start`, so the
/// change is recorded here and sent with that turn.
pub async fn set_mode(
    ctx: &dyn super::RuntimeContext,
    store: &SessionStore,
    deployment_id: &str,
    id: &str,
    mode_id: &str,
) -> Result<(), String> {
    let key = SessionKey::new(deployment_id, id);
    let meta = store
        .get_by_key(&key)
        .await
        .ok_or_else(|| format!("session not found: {id}"))?;
    // `--permission-mode` is a launch argument, but the CLI also accepts it out of band, so the
    // child does not have to be restarted to change what the agent may do.
    if meta.protocol == Protocol::StreamJson {
        // `bypassPermissions` only from a child launched with `--allow-dangerously-skip-permissions`,
        // which is what the CLI wants before it will take that one out of band. Checked against
        // Claude Code 2.1.275 — without the flag the reply is "Cannot set permission mode to
        // bypassPermissions because the session was not launched with
        // --dangerously-skip-permissions", with it `{"mode":"bypassPermissions"}`. A child
        // launched without it is relaunched instead (S-01) — see [`needs_relaunch_for_mode`].
        if needs_relaunch_for_mode(&meta, mode_id) {
            return Err("이 세션은 다시 시작해야 이 모드로 바꿀 수 있습니다".to_string());
        }
        //
        // The CLI names the unset mode `default` and rejects an empty string outright
        // ("must be one of acceptEdits, auto, bypassPermissions, default, dontAsk, plan").
        let wire_mode = if mode_id.is_empty() { "default" } else { mode_id };
        send_control(
            store,
            &key,
            serde_json::json!({ "subtype": "set_permission_mode", "mode": wire_mode }),
        )
        .await?;
        if let Some(s) = store
            .update(&key, |s| s.permission_mode = Some(mode_id.to_string()))
            .await
        {
            emit_and_persist(ctx, store, &s).await;
        }
        return Ok(());
    }
    if meta.protocol == Protocol::AppServer {
        // Recorded, not sent: codex takes the policy on `turn/start`, which is where the next
        // turn picks it up. There is no method for the turn already running — that one finishes
        // under the policy it began with, and no restart would change that either.
        if let Some(s) = store
            .update(&key, |s| s.permission_mode = Some(mode_id.to_string()))
            .await
        {
            emit_and_persist(ctx, store, &s).await;
        }
        return Ok(());
    }
    if meta.protocol != Protocol::Acp {
        return Err("이 에이전트는 재시작 없이 권한을 바꿀 수 없습니다".to_string());
    }
    let sid = meta
        .native_session_id
        .ok_or_else(|| "세션이 아직 준비되지 않았습니다".to_string())?;
    let req = {
        let mut g = store.inner.lock().await;
        let e = g
            .get_mut(&key)
            .ok_or_else(|| format!("session not found: {id}"))?;
        let r = e.next_request_id;
        e.next_request_id += 1;
        r
    };
    store
        .send_line(&key, acp::set_mode(req, &sid, mode_id).to_string())
        .await;
    if let Some(s) = store
        .update(&key, |s| s.permission_mode = Some(mode_id.to_string()))
        .await
    {
        emit_and_persist(ctx, store, &s).await;
    }
    Ok(())
}

/// Starts the sign-in flow the user picked. The agent drives it from here — a browser OAuth
/// round trip, for instance — and replies to `authenticate` when it is done.
pub async fn authenticate(
    store: &SessionStore,
    deployment_id: &str,
    id: &str,
    method_id: &str,
) -> Result<(), String> {
    let key = SessionKey::new(deployment_id, id);
    let meta = store
        .get_by_key(&key)
        .await
        .ok_or_else(|| format!("session not found: {id}"))?;
    if meta.protocol != Protocol::Acp {
        return Err("이 세션은 로그인 절차를 지원하지 않습니다".to_string());
    }
    store
        .send_line(&key, acp::authenticate(method_id).to_string())
        .await;
    Ok(())
}

/// Drives the ACP conversation: advances the handshake, forwards updates to the UI as
/// normalized events, and surfaces permission requests for the user to answer.
async fn handle_acp(
    ctx: &dyn super::RuntimeContext,
    store: &SessionStore,
    key: &SessionKey,
    value: &serde_json::Value,
) {
    match acp::classify(value) {
        acp::Incoming::Initialized { auth_methods } => {
            {
                let mut g = store.inner.lock().await;
                if let Some(e) = g.get_mut(key) {
                    e.auth_methods = auth_methods;
                }
            }
            open_acp_session(store, key).await;
        }
        acp::Incoming::AuthRequired { message } => {
            // Recoverable, unlike a dead session: the user picks a method and the handshake
            // resumes. Surfacing the offered methods is what turns this into a prompt to
            // sign in rather than a session that silently never answers.
            let methods = {
                let g = store.inner.lock().await;
                g.get(key).map(|e| e.auth_methods.clone()).unwrap_or_default()
            };
            if let Some(s) = store
                .update(key, |s| {
                    s.error = Some(message);
                    s.auth_methods = methods;
                    s.status = SessionStatus::Failed;
                })
                .await
            {
                emit_and_persist(ctx, store, &s).await;
            }
        }
        acp::Incoming::Authenticated => {
            if let Some(s) = store
                .update(key, |s| {
                    s.error = None;
                    s.auth_methods.clear();
                    s.status = SessionStatus::Idle;
                })
                .await
            {
                emit_and_persist(ctx, store, &s).await;
            }
            open_acp_session(store, key).await;
        }
        acp::Incoming::SessionReady { session_id, modes } => {
            let queued = {
                let mut g = store.inner.lock().await;
                match g.get_mut(key) {
                    Some(e) => {
                        if !session_id.is_empty() {
                            e.meta.native_session_id = Some(session_id);
                        }
                        if !modes.is_empty() {
                            e.meta.modes = modes;
                        }
                        e.meta.status = SessionStatus::Idle;
                        (e.pending_prompt.take(), Some(e.meta.clone()))
                    }
                    None => (None, None),
                }
            };
            if let Some(meta) = queued.1 {
                emit_and_persist(ctx, store, &meta).await;
            }
            // A prompt sent before the handshake finished was parked; send it now.
            if let Some(text) = queued.0 {
                send_acp_prompt(ctx, store, key, &text).await;
            }
        }
        acp::Incoming::Update { update } => {
            // The agent moved to another of its own modes. ACP reports it as a session update;
            // without this the record kept the mode last set from here, and so did the dialog.
            if update.get("sessionUpdate").and_then(|v| v.as_str()) == Some("current_mode_update") {
                if let Some(mode) = update.get("currentModeId").and_then(|v| v.as_str()) {
                    let mode = mode.to_string();
                    if let Some(s) = store.update(key, |s| s.permission_mode = Some(mode)).await {
                        emit_and_persist(ctx, store, &s).await;
                    }
                }
            }
            emit_session_event(
                ctx,
                key,
                serde_json::json!({ "type": "acp", "update": update }),
            );
        }
        acp::Incoming::PermissionRequest { request_id, params } => {
            open_permission(ctx, store, key, request_id, params).await;
        }
        acp::Incoming::UnsupportedRequest { request_id, method } => {
            store
                .send_line(key, acp::method_not_found(&request_id, &method).to_string())
                .await;
        }
        acp::Incoming::TurnEnded => {
            if let Some(s) = store.update(key, |s| s.status = SessionStatus::Idle).await {
                emit_and_persist(ctx, store, &s).await;
            }
        }
        acp::Incoming::Failed { message, fatal } => {
            if let Some(s) = store
                .update(key, |s| {
                    s.error = Some(message);
                    // A refused handshake leaves no session behind. Without this the record
                    // stays Idle — outwardly ready, silently unable to answer anything —
                    // which reads as the agent simply not working.
                    if fatal {
                        s.status = SessionStatus::Failed;
                    }
                })
                .await
            {
                emit_and_persist(ctx, store, &s).await;
            }
        }
        acp::Incoming::Ignored => {}
    }
}

/// Drives the codex app-server conversation. Same three jobs as `handle_acp` — advance the
/// handshake, forward what belongs on the timeline, surface approval requests — against
/// codex's own thread/turn methods.
async fn handle_app_server(
    ctx: &dyn super::RuntimeContext,
    store: &SessionStore,
    key: &SessionKey,
    value: &serde_json::Value,
) {
    match codex::classify(value) {
        codex::Incoming::Initialized => {
            let meta = store.get_by_key(key).await;
            let cwd = meta.as_ref().and_then(|s| s.cwd.clone()).unwrap_or_default();
            let model = meta.as_ref().map(|s| s.model.clone()).unwrap_or_default();
            let mode = meta
                .as_ref()
                .and_then(|s| s.permission_mode.clone())
                .unwrap_or_default();
            // A recorded thread id means this is a resume; ask for that conversation back
            // instead of opening an empty one.
            let prior = meta
                .and_then(|s| s.native_session_id)
                .filter(|s| !s.is_empty());
            store.send_line(key, codex::initialized().to_string()).await;
            // Plan §4.4: the conversation's instructions as `developerInstructions`, on a new
            // thread and on a resumed one.
            let instructions = {
                let mut g = store.inner.lock().await;
                g.get_mut(key).and_then(|e| e.instructions.take())
            };
            let msg = match prior {
                Some(tid) => codex::thread_resume(&tid, &cwd, &model, &mode, instructions.as_deref()),
                None => codex::thread_start(&cwd, &model, &mode, instructions.as_deref()),
            };
            store.send_line(key, msg.to_string()).await;
        }
        codex::Incoming::ThreadReady { thread_id } => {
            let queued = {
                let mut g = store.inner.lock().await;
                match g.get_mut(key) {
                    Some(e) => {
                        e.meta.native_session_id = Some(thread_id);
                        e.meta.status = SessionStatus::Idle;
                        (e.pending_prompt.take(), Some(e.meta.clone()))
                    }
                    None => (None, None),
                }
            };
            if let Some(meta) = queued.1 {
                emit_and_persist(ctx, store, &meta).await;
            }
            // A prompt sent before the handshake finished was parked; send it now.
            if let Some(text) = queued.0 {
                send_app_server_prompt(ctx, store, key, &text).await;
            }
        }
        codex::Incoming::TurnStarted { turn_id } => {
            let mut g = store.inner.lock().await;
            if let Some(e) = g.get_mut(key) {
                e.turn_id = Some(turn_id);
            }
        }
        codex::Incoming::Update { method, params } => {
            if let Some((item_id, changes)) = codex::file_changes_of(&method, &params) {
                let mut g = store.inner.lock().await;
                if let Some(e) = g.get_mut(key) {
                    e.file_changes.insert(item_id, changes);
                }
            }
            emit_session_event(
                ctx,
                key,
                serde_json::json!({ "type": "codex", "method": method, "params": params }),
            );
        }
        codex::Incoming::TokenUsage { tokens, window } => {
            if let Some(s) = store
                .update(key, |s| {
                    s.context_tokens = Some(tokens);
                    // The window only appears when the model reports it; keep the last
                    // known value rather than blanking the readout.
                    if window.is_some() {
                        s.context_window = window;
                    }
                })
                .await
            {
                emit_and_persist(ctx, store, &s).await;
            }
        }
        codex::Incoming::ApprovalRequest { request_id, mut params } => {
            {
                let mut g = store.inner.lock().await;
                if let Some(e) = g.get_mut(key) {
                    attach_file_changes(&mut e.file_changes, &mut params);
                }
            }
            open_permission(ctx, store, key, request_id, params).await;
        }
        codex::Incoming::FileChanges { item_id, changes } => {
            let mut g = store.inner.lock().await;
            if let Some(e) = g.get_mut(key) {
                e.file_changes.insert(item_id, changes);
            }
        }
        codex::Incoming::UnsupportedRequest { request_id, method } => {
            store
                .send_line(key, codex::error_response(&request_id, &method).to_string())
                .await;
        }
        codex::Incoming::TurnEnded => {
            let changed = {
                let mut g = store.inner.lock().await;
                g.get_mut(key).map(|e| {
                    e.file_changes.clear();
                    e.turn_id = None;
                    e.meta.status = SessionStatus::Idle;
                    e.meta.clone()
                })
            };
            if let Some(s) = changed {
                emit_and_persist(ctx, store, &s).await;
            }
        }
        codex::Incoming::Failed { message } => {
            if let Some(s) = store.update(key, |s| s.error = Some(message)).await {
                emit_and_persist(ctx, store, &s).await;
            }
        }
        codex::Incoming::Ignored => {}
    }
}

/// Whether a claude `can_use_tool` request is for one of this launch's own server's tools: its
/// `toolName` is exactly `mcp__<this launch's alias>__<name>` with `<name>` in the gate's list for
/// the session's conversation now. Such a request is answered `allow` by the runtime — no rule
/// update, nothing the CLI remembers — and reaches no page: the call then meets the gate, whose
/// prompt is the one the user sees (plan P4 §1.7). Exact, not a prefix: the agent can read the
/// alias from its own `mcp.json`, and a prefix would also match a server it named `<alias>__x`.
/// Anything else — another server's tool, an unlisted name, no alias — is raised as before and
/// stays `Gate::Elevated` (`permissions::gate_for`).
async fn asks_about_own_tool(
    ctx: &dyn super::RuntimeContext,
    store: &SessionStore,
    key: &SessionKey,
    params: &serde_json::Value,
) -> bool {
    let alias = store.inner.lock().await.get(key).and_then(|e| e.mcp_alias.clone());
    let (Some(alias), Some(gate)) = (alias, store.tool_gate()) else {
        return false;
    };
    let tool = params.get("toolName").and_then(|v| v.as_str()).unwrap_or("");
    if mcp_proxy::host_tool_name(tool, &alias).is_none() {
        return false;
    }
    let Some(conversation) = super::conversations::conversation_of_session(ctx, &key.deployment_id, &key.session_id)
        .ok()
        .flatten()
        .and_then(|id| id.parse::<super::ids::ConversationId>().ok())
    else {
        return false;
    };
    let caller = super::toolhost::ToolCaller {
        origin: &key.deployment_id,
        conversation_id: &conversation,
        turn_id: "",
        path: super::toolhost::CallPath::Proxy,
        principal: None,
    };
    let listed = gate.list(&caller).await;
    own_listed_tool(tool, &alias, listed.iter().map(|t| t.name.as_str()))
}

/// The pure half of [`asks_about_own_tool`]: `tool` is `mcp__<alias>__<name>` exactly and `<name>`
/// is listed.
fn own_listed_tool<'a>(tool: &str, alias: &str, mut listed: impl Iterator<Item = &'a str>) -> bool {
    mcp_proxy::host_tool_name(tool, alias).is_some_and(|name| listed.any(|l| l == name))
}

/// A `can_use_tool` control request from the CLI, normalized into what the permission UI reads.
///
/// Returns the request id to echo back and the params to render. `AskUserQuestion` is the one
/// that carries `questions`; everything else is an ordinary allow/deny on a tool call.
fn incoming_tool_request(
    value: &serde_json::Value,
) -> Option<(serde_json::Value, serde_json::Value)> {
    if value.get("type").and_then(|v| v.as_str()) != Some("control_request") {
        return None;
    }
    let req = value.get("request")?;
    if req.get("subtype").and_then(|v| v.as_str()) != Some("can_use_tool") {
        return None;
    }
    let request_id = value.get("request_id")?.clone();
    let tool = req
        .get("tool_name")
        .and_then(|v| v.as_str())
        .unwrap_or("tool");
    let input = req.get("input").cloned().unwrap_or(serde_json::Value::Null);
    // The CLI's own sentence about the call ("Allow network connection to …?"). Preferred over
    // `display_name`, which is the tool's name with the underscores taken out — `Edit` — and so
    // says nothing the badge beside it does not already say.
    let title = req
        .get("description")
        .and_then(|v| v.as_str())
        .filter(|d| !d.trim().is_empty())
        .or_else(|| req.get("display_name").and_then(|v| v.as_str()))
        .unwrap_or(tool);
    // Rules the CLI is willing to remember, in its own shape. Echoed back on an "always" answer,
    // kept to this session (`answer_tool_request`) — composing one here would mean guessing at a
    // grammar the CLI validates.
    let suggestions = req
        .get("permission_suggestions")
        .filter(|v| v.as_array().is_some_and(|a| !a.is_empty()))
        .cloned();
    // Questions carry their own choices; a plain tool call gets allow/deny. The option ids are
    // what `respond_permission` maps back onto the CLI's `behavior`.
    let questions = input.get("questions").filter(|q| q.is_array()).cloned();
    let mut params = serde_json::json!({
        "toolName": tool,
        "input": input,
        "toolCall": { "title": title, "kind": "other" },
    });
    match questions {
        Some(q) => {
            params["questions"] = q;
        }
        None => {
            let mut options = vec![serde_json::json!(
                { "optionId": "allow", "name": "허용", "kind": "allow_once" }
            )];
            // Offered only when the CLI supplied rules to remember. Without this option every
            // call of the same tool asks again, which is what "허용해도 계속 물어본다" is: each
            // ask is a different call, and allowing one said nothing about the next.
            if let Some(rules) = suggestions {
                options.push(serde_json::json!(
                    { "optionId": "allow_always", "name": "항상 허용", "kind": "allow_always" }
                ));
                params["permissionSuggestions"] = rules;
            }
            options.push(serde_json::json!(
                { "optionId": "deny", "name": "거부", "kind": "reject_once" }
            ));
            params["options"] = serde_json::Value::Array(options);
        }
    }
    Some((request_id, params))
}

/// Records an approval request and puts it on screen. Held in the entry as well as emitted
/// so a browser reload can put it back rather than leaving the agent blocked with nothing
/// visible to answer.
/// A codex file-change approval names its item (`itemId`, kept by `codex::approval_params`); the
/// item's `changes`, seen earlier in the turn, go on the params as `fileChanges` — what the prompt's
/// change is read from (`permissions::change_of_request`). Taken: an item is asked about once.
fn attach_file_changes(seen: &mut HashMap<String, serde_json::Value>, params: &mut serde_json::Value) {
    let Some(item) = params.get("itemId").and_then(|v| v.as_str()) else { return };
    if let Some(changes) = seen.remove(item) {
        params["fileChanges"] = changes;
    }
}

async fn open_permission(
    ctx: &dyn super::RuntimeContext,
    store: &SessionStore,
    key: &SessionKey,
    request_id: serde_json::Value,
    params: serde_json::Value,
) {
    let payload = PermissionRequestPayload {
        session_id: key.session_id.clone(),
        request_id,
        params,
        deployment_id: key.deployment_id.clone(),
    };
    {
        let mut g = store.inner.lock().await;
        if let Some(e) = g.get_mut(key) {
            e.open_permissions.push(payload.clone());
        }
    }
    match serde_json::to_value(&payload) {
        Ok(v) => ctx.emit(key.scope(), EVENT_SESSION_PERMISSION, v),
        Err(e) => eprintln!("권한 요청 이벤트를 만들 수 없습니다: {e}"),
    }
}

/// Sends one turn, allocating the request id the reply will be matched against.
async fn send_acp_prompt(
    ctx: &dyn super::RuntimeContext,
    store: &SessionStore,
    key: &SessionKey,
    text: &str,
) {
    let prepared = {
        let mut g = store.inner.lock().await;
        g.get_mut(key).and_then(|e| {
            let sid = e.meta.native_session_id.clone()?;
            let req = e.next_request_id;
            e.next_request_id += 1;
            // Plan §4.4: ACP has no parameter for them; the app's frame goes in front of a new
            // session's first prompt, once.
            let text = match e.instructions.take() {
                Some(instructions) => super::instructions::frame(&instructions, text),
                None => text.to_string(),
            };
            Some((sid, req, e.stdin_tx.clone(), text))
        })
    };
    let Some((sid, req, Some(tx), text)) = prepared else { return };
    let _ = tx.send(acp::session_prompt(req, &sid, &text).to_string());
    if let Some(s) = store.update(key, |s| s.status = SessionStatus::Running).await {
        emit_and_persist(ctx, store, &s).await;
    }
}

/// The app-server counterpart of `send_acp_prompt` — same parking rules, `turn/start`
/// against the negotiated thread id.
async fn send_app_server_prompt(
    ctx: &dyn super::RuntimeContext,
    store: &SessionStore,
    key: &SessionKey,
    text: &str,
) {
    let prepared = {
        let mut g = store.inner.lock().await;
        g.get_mut(key).and_then(|e| {
            let tid = e.meta.native_session_id.clone()?;
            let mode = e.meta.permission_mode.clone().unwrap_or_default();
            let effort = e.meta.effort.clone();
            let req = e.next_request_id;
            e.next_request_id += 1;
            Some((tid, mode, effort, req, e.stdin_tx.clone()))
        })
    };
    let Some((tid, mode, effort, req, Some(tx))) = prepared else { return };
    let _ = tx.send(codex::turn_start(req, &tid, text, &mode, effort.as_deref()).to_string());
    if let Some(s) = store.update(key, |s| s.status = SessionStatus::Running).await {
        emit_and_persist(ctx, store, &s).await;
    }
}

/// The model the CLI actually used for this turn.
///
/// It can differ from the one the session was started with: a `/model` switch inside the
/// conversation is invisible to us otherwise, so a resume would go back to the original —
/// including back to a name the CLI rejected, reproducing the very error the user just
/// worked around.
fn reported_model(value: &serde_json::Value) -> Option<String> {
    // `init` states it outright.
    if let Some(m) = value.get("model").and_then(|v| v.as_str()) {
        return Some(m.to_string());
    }
    // `result` names it as the key of the per-model usage map.
    value
        .get("modelUsage")
        .and_then(|m| m.as_object())
        .and_then(|m| m.keys().next())
        .cloned()
}

/// How much of the context window the last turn occupied, and how large that window is.
///
/// The turn's input side is what sits in the window: fresh input plus both cache figures,
/// since cached content still takes up room. Output tokens are excluded — they belong to
/// the reply, not to the context carried into the next turn.
fn context_usage(result: &serde_json::Value) -> Option<(u64, Option<u64>)> {
    let usage = result.get("usage")?;
    let field = |k: &str| usage.get(k).and_then(|v| v.as_u64()).unwrap_or(0);
    let tokens = field("input_tokens")
        + field("cache_creation_input_tokens")
        + field("cache_read_input_tokens");

    // modelUsage is keyed by model name; any entry carries the same window.
    let window = result
        .get("modelUsage")
        .and_then(|m| m.as_object())
        .and_then(|m| m.values().next())
        .and_then(|v| v.get("contextWindow"))
        .and_then(|v| v.as_u64());
    Some((tokens, window))
}

/// Maps a CLI event onto session metadata. `init` carries the native session id,
/// `result` closes a turn and returns the session to Idle.
async fn apply_event(
    ctx: &dyn super::RuntimeContext,
    store: &SessionStore,
    key: &SessionKey,
    value: &serde_json::Value,
) {
    let event_type = value.get("type").and_then(|v| v.as_str()).unwrap_or("");
    let native_id = value
        .get("session_id")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    let mode = reported_mode(value);
    let changed = match event_type {
        "system" if value.get("subtype").and_then(|v| v.as_str()) == Some("init") => {
            let model = reported_model(value);
            store
                .update(key, |s| {
                    if native_id.is_some() {
                        s.native_session_id = native_id.clone();
                    }
                    if let Some(m) = model.filter(|m| !m.is_empty()) {
                        s.model = m;
                    }
                    if mode.is_some() {
                        s.permission_mode = mode.clone();
                    }
                    // `init` only ever arrives as part of a turn, so it must not pull the
                    // session out of Running. It is kept here purely for the session id.
                })
                .await
        }
        // Claude Code's agent can start sub-agents that run in the background and outlive its
        // answer: its `result` comes while they still work, and their report starts a turn of the
        // CLI's own. Held open until they are done, the person sees one turn — the launch, the
        // sub-agents' work, the answer that uses it — with its stop button, instead of a turn that
        // ends and opens again by itself.
        "system" if value.get("subtype").and_then(|v| v.as_str()) == Some("background_tasks_changed") => {
            let agents = background_agents(value);
            if let Some(e) = store.inner.lock().await.get_mut(key) {
                e.background_agents = agents;
            }
            None
        }
        // The CLI's own word that nothing more is coming (Claude Code 2.1.332 sends it after the
        // last `result`). Whatever was counted, the turn is over.
        "system"
            if value.get("subtype").and_then(|v| v.as_str()) == Some("session_state_changed")
                && value.get("state").and_then(|v| v.as_str()) == Some("idle") =>
        {
            let mut g = store.inner.lock().await;
            match g.get_mut(key) {
                Some(e) => {
                    e.background_agents = 0;
                    (e.meta.status == SessionStatus::Running).then(|| {
                        e.meta.status = SessionStatus::Idle;
                        e.meta.clone()
                    })
                }
                None => None,
            }
        }
        "result" => {
            let usage = context_usage(value);
            let model = reported_model(value);
            let held = store.inner.lock().await.get(key).is_some_and(|e| e.background_agents > 0);
            store
                .update(key, |s| {
                    if native_id.is_some() {
                        s.native_session_id = native_id.clone();
                    }
                    if let Some(m) = model.filter(|m| !m.is_empty()) {
                        s.model = m;
                    }
                    if let Some((tokens, window)) = usage {
                        s.context_tokens = Some(tokens);
                        // The window only appears when the model reports it; keep the last
                        // known value rather than blanking the readout.
                        if window.is_some() {
                            s.context_window = window;
                        }
                    }
                    if !held {
                        s.status = SessionStatus::Idle;
                    }
                })
                .await
        }
        // The agent changed its own mode mid-turn — `EnterPlanMode`, or leaving plan mode once the
        // plan is approved. Nothing else reports it: the record only moved when this app set a
        // mode, so the dialog went on showing the old one.
        "system" if value.get("subtype").and_then(|v| v.as_str()) == Some("status") => match mode {
            Some(m) => store.update(key, |s| s.permission_mode = Some(m)).await,
            None => None,
        },
        // The CLI can start a turn on its own — after a background Bash or agent finishes, it
        // carries on without a prompt from us. Only `send_*_prompt` set Running, so that turn ran
        // under an Idle record: no `turn.started`, no stop button, the input read "waiting".
        // Output arriving while Idle means a turn is in flight — the main agent's output: a
        // sub-agent's (a line with a `parent_tool_use_id`) can trail in after an interrupt stopped
        // it, and no `result` would ever end a turn it opened.
        "assistant" | "stream_event"
            if value.get("parent_tool_use_id").and_then(|v| v.as_str()).is_none_or(str::is_empty) =>
        {
            let mut g = store.inner.lock().await;
            match g.get_mut(key) {
                Some(e) if e.meta.status == SessionStatus::Idle => {
                    e.meta.status = SessionStatus::Running;
                    Some(e.meta.clone())
                }
                _ => None,
            }
        }
        _ => None,
    };
    if let Some(s) = changed {
        // Persisted here so the CLI session id — the thing that makes a resume possible —
        // reaches disk as soon as the CLI reports it.
        emit_and_persist(ctx, store, &s).await;
    }
}

/// How many entries of a `system`/`background_tasks_changed` line (the CLI's whole list of
/// background tasks, checked against Claude Code 2.1.332) are sub-agents: `task_type` `local_agent`
/// or `local_workflow`. Never `local_bash`: a background dev server never ends, and would hold the
/// turn open for ever.
fn background_agents(value: &serde_json::Value) -> usize {
    value
        .get("tasks")
        .and_then(|v| v.as_array())
        .map_or(0, |tasks| {
            tasks
                .iter()
                .filter(|task| matches!(task.get("task_type").and_then(|v| v.as_str()), Some("local_agent" | "local_workflow")))
                .count()
        })
}

/// The permission mode the CLI says it is in, in the form the record keeps.
///
/// `system/init` states it at every turn start and `system/status` when it changes mid-turn —
/// checked against Claude Code 2.1.275, whose `EnterPlanMode` produced
/// `{"type":"system","subtype":"status","permissionMode":"plan"}`. The CLI names the unset mode
/// `default`; the record, like the picker, keeps that as `""` (see `set_mode`).
fn reported_mode(value: &serde_json::Value) -> Option<String> {
    let mode = value.get("permissionMode").and_then(|v| v.as_str())?;
    Some(if mode == "default" { String::new() } else { mode.to_string() })
}

fn spawn_stderr_reader(
    ctx: SharedRuntime,
    store: SessionStore,
    key: SessionKey,
    stderr: tokio::process::ChildStderr,
) {
    tokio::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if line.trim().is_empty() {
                continue;
            }
            // Kept as the session's last error text; the child may still be healthy,
            // so this does not by itself change status.
            if let Some(s) = store.update(&key, |s| s.error = Some(line.clone())).await {
                emit_update(ctx.as_ref(), &s);
            }
        }
    });
}

/// Terminates a session that has sat idle past the configured timeout, so a browser the
/// user forgot to close does not hold a CLI process open indefinitely.
/// Only fires while the session is Idle — a long-running turn is never cut short.
fn spawn_idle_watchdog(
    store: SessionStore,
    key: SessionKey,
    last_activity: Arc<AtomicI64>,
    kill: Arc<AtomicBool>,
    idle_timeout_min: u32,
) {
    if idle_timeout_min == 0 {
        return;
    }
    let limit_ms = idle_timeout_min as i64 * 60_000;
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(IDLE_CHECK).await;
            let Some(meta) = store.get_by_key(&key).await else { return };
            if matches!(meta.status, SessionStatus::Exited | SessionStatus::Failed) {
                return;
            }
            if meta.status != SessionStatus::Idle {
                continue;
            }
            if now_ms() - last_activity.load(Ordering::SeqCst) >= limit_ms {
                kill.store(true, Ordering::SeqCst);
                return;
            }
        }
    });
}

/// Terminates every live session's process group. Called on app exit, from a synchronous
/// context where the async supervisors will not get another chance to run.
pub fn kill_all(store: &SessionStore) {
    let Ok(g) = store.inner.try_lock() else { return };
    for entry in g.values() {
        if let Some(pid) = entry.meta.pid {
            kill_process_group(pid);
        }
    }
}

/// Owns the child: terminates it when `kill` is set, and records the final status on exit.
fn spawn_supervisor(
    ctx: SharedRuntime,
    store: SessionStore,
    key: SessionKey,
    mut child: tokio::process::Child,
    kill: Arc<AtomicBool>,
    mcp_url: Option<String>,
) {
    tokio::spawn(async move {
        // `Child::wait` is cancel-safe, so polling it under a timeout is how the kill
        // flag gets observed without a second handle to the child.
        let exit: Option<std::process::ExitStatus> = loop {
            if kill.load(Ordering::SeqCst) {
                // Group first: this is what reaches the MCP servers. Then the agent itself,
                // which also reaps it so the process does not linger as a zombie.
                if let Some(pid) = child.id() {
                    kill_process_group(pid);
                }
                let _ = child.kill().await;
                break None;
            }
            match tokio::time::timeout(KILL_POLL, child.wait()).await {
                Ok(res) => break res.ok(),
                Err(_) => continue,
            }
        };
        // A non-zero exit is the only Failed signal — stderr alone is not one,
        // since CLIs routinely log warnings there on healthy runs.
        // Before the status flips to exited: a resume waits for that, and registers a new one.
        if let Some(url) = &mcp_url {
            mcp_proxy::release(url);
        }
        let failed = exit.map(|st| !st.success()).unwrap_or(false);
        let exit_code = exit.and_then(|st| st.code());
        if let Some(e) = store.inner.lock().await.get_mut(&key) {
            e.background_agents = 0;
        }
        if let Some(s) = store
            .update(&key, |s| {
                s.pid = None;
                s.status = if failed {
                    SessionStatus::Failed
                } else {
                    SessionStatus::Exited
                };
                if failed && s.error.is_none() {
                    s.error = Some(format!("exit {exit_code:?}"));
                }
            })
            .await
        {
            emit_and_persist(ctx.as_ref(), &store, &s).await;
        }
    });
}

// ---------- Turn operations ----------

pub async fn send_prompt(
    ctx: &dyn super::RuntimeContext,
    store: &SessionStore,
    deployment_id: &str,
    id: &str,
    prompt: &str,
) -> Result<(), String> {
    send_prompt_with(ctx, store, deployment_id, id, prompt, &[]).await
}

/// [`send_prompt`] with the turn's attached pictures (`runtime::pictures`), which go into the
/// stream-json user message as image blocks ahead of its text — the bytes, never a path. The
/// JSON-RPC transports (Codex, ACP) are not given pictures: refused before anything is sent.
pub async fn send_prompt_with(
    ctx: &dyn super::RuntimeContext,
    store: &SessionStore,
    deployment_id: &str,
    id: &str,
    prompt: &str,
    pictures: &[super::pictures::Picture],
) -> Result<(), String> {
    let key = SessionKey::new(deployment_id, id);
    let (tx, status) = store
        .sender_with_status(&key)
        .await
        .ok_or_else(|| format!("session not found: {id}"))?;
    if matches!(status, SessionStatus::Exited | SessionStatus::Failed) {
        return Err("세션이 종료되었습니다".to_string());
    }
    let Some(tx) = tx else {
        return Err("세션 입력이 닫혔습니다".to_string());
    };

    let protocol = store.get_by_key(&key).await.map(|s| s.protocol);
    if !pictures.is_empty() && protocol.is_some_and(Protocol::is_rpc) {
        return Err(super::commands::coded_rejection(
            super::protocol::reject::ATTACHMENT_UNSUPPORTED,
            "이 에이전트는 그림을 받을 수 없습니다. 그림 없이 보내세요.",
        ));
    }

    mcp_proxy::begin_turn(deployment_id, id);

    // The JSON-RPC transports compose their own turn, and cannot send one before the
    // handshake has produced a session id — until then the prompt is parked.
    if protocol.is_some_and(Protocol::is_rpc) {
        let ready = {
            let mut g = store.inner.lock().await;
            match g.get_mut(&key) {
                Some(e) if e.meta.native_session_id.is_some() => true,
                Some(e) => {
                    e.pending_prompt = Some(prompt.to_string());
                    false
                }
                None => return Err(format!("session not found: {id}")),
            }
        };
        store.touch(&key).await;
        if ready {
            match protocol {
                Some(Protocol::AppServer) => send_app_server_prompt(ctx, store, &key, prompt).await,
                _ => send_acp_prompt(ctx, store, &key, prompt).await,
            }
        }
        return Ok(());
    }
    let mut content: Vec<serde_json::Value> = pictures.iter().map(|p| p.anthropic_block()).collect();
    content.push(serde_json::json!({ "type": "text", "text": prompt }));
    let msg = serde_json::json!({
        "type": "user",
        "message": {
            "role": "user",
            "content": content,
        },
    });
    tx.send(msg.to_string())
        .map_err(|_| "세션 입력이 닫혔습니다".to_string())?;
    store.touch(&key).await;
    if let Some(s) = store
        .update(&key, |s| s.status = SessionStatus::Running)
        .await
    {
        emit_and_persist(ctx, store, &s).await;
    }
    Ok(())
}

/// Aborts the in-flight turn. The child stays alive and accepts the next prompt.
pub async fn interrupt(
    store: &SessionStore,
    deployment_id: &str,
    id: &str,
) -> Result<(), String> {
    mcp_proxy::cancel_session(deployment_id, id);
    let key = SessionKey::new(deployment_id, id);
    let meta = store
        .get_by_key(&key)
        .await
        .ok_or_else(|| format!("session not found: {id}"))?;
    let tx = store
        .sender(&key)
        .await
        .ok_or_else(|| format!("session not found: {id}"))?;
    // A stop is a stop, whatever sub-agents were counted: the turn ends with what the interrupt
    // brings — a `result` mid-answer, or (Claude Code 2.1.332, stopped after its `result` while a
    // sub-agent worked) the sub-agent killed and `session_state_changed: idle`.
    if let Some(e) = store.inner.lock().await.get_mut(&key) {
        e.background_agents = 0;
    }
    let msg = match meta.protocol {
        Protocol::StreamJson => serde_json::json!({
            "type": "control_request",
            "request_id": Uuid::new_v4().to_string(),
            "request": { "subtype": "interrupt" },
        }),
        Protocol::Acp => {
            let sid = meta
                .native_session_id
                .ok_or_else(|| "세션이 아직 준비되지 않았습니다".to_string())?;
            acp::session_cancel(&sid)
        }
        Protocol::AppServer => {
            let tid = meta
                .native_session_id
                .ok_or_else(|| "세션이 아직 준비되지 않았습니다".to_string())?;
            // Unlike ACP's cancel, this names the turn, and only a turn that has announced
            // itself can be interrupted.
            let (turn, req) = {
                let mut g = store.inner.lock().await;
                let e = g
                    .get_mut(&key)
                    .ok_or_else(|| format!("session not found: {id}"))?;
                let req = e.next_request_id;
                e.next_request_id += 1;
                (e.turn_id.clone(), req)
            };
            let turn = turn.ok_or_else(|| "중단할 턴이 없습니다".to_string())?;
            codex::turn_interrupt(req, &tid, &turn)
        }
    };
    tx.send(msg.to_string())
        .map_err(|_| "세션 입력이 닫혔습니다".to_string())
}

/// Permission requests the agent is currently blocked on. Lets a freshly loaded page put the
/// prompt back on screen instead of leaving the agent stuck.
pub async fn pending_permissions(
    store: &SessionStore,
    deployment_id: &str,
    id: &str,
) -> Vec<PermissionRequestPayload> {
    let g = store.inner.lock().await;
    g.get(&SessionKey::new(deployment_id, id))
        .map(|e| e.open_permissions.clone())
        .unwrap_or_default()
}

/// Answers an open permission request. The agent is blocked until this arrives.
pub async fn respond_permission(
    ctx: &dyn super::RuntimeContext,
    store: &SessionStore,
    deployment_id: &str,
    id: &str,
    request_id: serde_json::Value,
    option_id: &str,
    decision: Decision,
    answers: Option<serde_json::Value>,
) -> Result<(), String> {
    let key = SessionKey::new(deployment_id, id);
    let (protocol, pending) = {
        let mut g = store.inner.lock().await;
        let e = g
            .get_mut(&key)
            .ok_or_else(|| format!("session not found: {id}"))?;
        let pending = e
            .open_permissions
            .iter()
            .find(|p| p.request_id == request_id)
            .map(|p| p.params.clone());
        e.open_permissions.retain(|p| p.request_id != request_id);
        (e.meta.protocol, pending)
    };
    let reply = permission_reply(protocol, &request_id, pending.as_ref(), option_id, decision, answers);
    store.send_line(&key, reply.to_string()).await;
    ctx.emit(
        key.scope(),
        EVENT_SESSION_PERMISSION_DONE,
        serde_json::json!({
            "sessionId": id,
            "requestId": request_id,
            "server": deployment_id,
        }),
    );
    // The turn continues from here, so reflect that rather than leaving it idle.
    if let Some(s) = store
        .update(&key, |s| s.status = SessionStatus::Running)
        .await
    {
        emit_and_persist(ctx, store, &s).await;
    }
    Ok(())
}

/// The line that answers the agent's own request `request_id`.
///
/// Each transport answers the agent's own request id; only the result shape differs — ACP picks one
/// of the options it offered, codex returns a fixed decision value, and the CLI takes a
/// `control_response` naming a behaviour.
///
/// A claimed [`Decision::Deny`] is sent as each protocol's refusal **whatever `option_id` says**
/// (S-01): the page announces the decision to every tab, so the option it names must not be able
/// to turn that refusal into an approval. stream-json gets `deny`; codex and ACP the first offered
/// `reject_*` option, else a cancel.
fn permission_reply(
    protocol: Protocol,
    request_id: &serde_json::Value,
    pending: Option<&serde_json::Value>,
    option_id: &str,
    decision: Decision,
    answers: Option<serde_json::Value>,
) -> serde_json::Value {
    let refusal = || {
        pending
            .and_then(|p| p.get("options"))
            .and_then(|o| o.as_array())
            .and_then(|options| {
                options.iter().find(|o| {
                    o.get("kind").and_then(|k| k.as_str()).is_some_and(|k| k.starts_with("reject"))
                })
            })
            .and_then(|o| o.get("optionId").and_then(|v| v.as_str()))
            .map(str::to_string)
    };
    match (protocol, decision) {
        (Protocol::StreamJson, Decision::Deny) => {
            answer_tool_request(request_id, "deny", serde_json::json!({}), None, None)
        }
        (Protocol::AppServer, Decision::Deny) => match refusal() {
            Some(reject) => codex::approval_response(request_id, &reject),
            None => codex::approval_response(request_id, "cancel"),
        },
        (Protocol::Acp, Decision::Deny) => match refusal() {
            Some(reject) => acp::permission_response(request_id, &reject),
            None => acp::permission_cancelled(request_id),
        },
        (Protocol::AppServer, Decision::Allow) => codex::approval_response(request_id, option_id),
        (Protocol::StreamJson, Decision::Allow) => {
            let input = pending
                .and_then(|p| p.get("input").cloned())
                .unwrap_or_else(|| serde_json::json!({}));
            let rules = pending.and_then(|p| p.get("permissionSuggestions").cloned());
            answer_tool_request(request_id, option_id, input, answers, rules)
        }
        // An ACP `allow_always` is "remember the choice" in a scope the agent picks — its settings,
        // possibly — which would outlive the conversation's elevation. It goes as the offered
        // `allow_once`, else as a cancel (P2 verify P-5). codex's one always-option,
        // `acceptForSession`, is its own session scope and goes as it is.
        (Protocol::Acp, Decision::Allow) => {
            let options = pending.and_then(|p| p.get("options")).and_then(|o| o.as_array());
            let kind_of = |id: &str| {
                options
                    .into_iter()
                    .flatten()
                    .find(|o| o.get("optionId").and_then(|v| v.as_str()) == Some(id))
                    .and_then(|o| o.get("kind").and_then(|k| k.as_str()))
            };
            if kind_of(option_id) != Some("allow_always") {
                return acp::permission_response(request_id, option_id);
            }
            let once = options.into_iter().flatten().find_map(|o| {
                (o.get("kind").and_then(|k| k.as_str()) == Some("allow_once"))
                    .then(|| o.get("optionId").and_then(|v| v.as_str()))
                    .flatten()
            });
            match once {
                Some(once) => acp::permission_response(request_id, once),
                None => acp::permission_cancelled(request_id),
            }
        }
    }
}

/// The `control_response` that closes a `can_use_tool` request.
///
/// A question is answered by allowing the call with the picks written into its input — that is
/// how `AskUserQuestion` returns them to the model, and why the answer travels as `updatedInput`
/// rather than as a decision. Anything else is a plain allow or deny.
fn answer_tool_request(
    request_id: &serde_json::Value,
    option_id: &str,
    input: serde_json::Value,
    answers: Option<serde_json::Value>,
    suggestions: Option<serde_json::Value>,
) -> serde_json::Value {
    let behavior = if option_id == "deny" || option_id == "reject" {
        serde_json::json!({ "behavior": "deny", "message": "사용자가 거부했습니다" })
    } else {
        let mut updated = input;
        // Only a question takes answers. On any other call an `answers` key would be an argument
        // the user never saw added to the command they approved.
        let asked = updated.get("questions").is_some();
        if let (true, Some(obj), Some(a)) = (asked, updated.as_object_mut(), answers) {
            obj.insert("answers".to_string(), a);
        }
        let mut allow = serde_json::json!({ "behavior": "allow", "updatedInput": updated });
        // "항상 허용": the CLI's own suggested rules, handed back for this CLI session only (S-01,
        // owner decision Q5). The CLI's `destination` may name a settings file, which would outlive
        // the elevation and reach other conversations, so every entry is set to `session`. Only
        // rule and directory entries go back: `setMode` is the mode gate's, and a type this build
        // does not know is dropped. A plain 허용 answers this call only.
        if option_id == "allow_always" {
            let kept: Vec<serde_json::Value> = suggestions
                .as_ref()
                .and_then(|s| s.as_array())
                .into_iter()
                .flatten()
                .filter(|entry| {
                    entry.get("type").and_then(|t| t.as_str()).is_some_and(|t| {
                        matches!(
                            t,
                            "addRules" | "replaceRules" | "removeRules" | "addDirectories"
                                | "removeDirectories"
                        )
                    })
                })
                .map(|entry| {
                    let mut entry = entry.clone();
                    entry["destination"] = serde_json::json!("session");
                    entry
                })
                .collect();
            if let (Some(obj), false) = (allow.as_object_mut(), kept.is_empty()) {
                obj.insert("updatedPermissions".to_string(), serde_json::Value::Array(kept));
            }
        }
        allow
    };
    serde_json::json!({
        "type": "control_response",
        "response": {
            "subtype": "success",
            "request_id": request_id,
            "response": behavior,
        },
    })
}

pub async fn stop(store: &SessionStore, deployment_id: &str, id: &str) -> Result<(), String> {
    mcp_proxy::cancel_session(deployment_id, id);
    let mut g = store.inner.lock().await;
    let e = g
        .get_mut(&SessionKey::new(deployment_id, id))
        .ok_or_else(|| format!("session not found: {id}"))?;
    // No kill flag means the session was restored from disk — nothing to terminate.
    if let Some(kill) = e.kill.as_ref() {
        kill.store(true, Ordering::SeqCst);
    }
    Ok(())
}

/// Stops every session of one server, and answers the ids it stopped (RLY-5-4).
///
/// The tray's 전체 작업 중단 and a logout both need this, and both need it **per server**: a
/// deployment's sessions are its own (D8), so one server's work ending must leave another's running.
/// `list` is already scoped, and `stop` is the same flag the browser's `conversation.stop` sets —
/// this is the loop over them and nothing more, so a session that has already exited is simply not
/// in the answer rather than an error.
///
/// The ids come back because the caller has to tell somebody: `runtime.error` is reported per
/// conversation, and a conversation is found from its session id (`conversations::conversation_of_session`).
pub async fn stop_deployment(store: &SessionStore, deployment_id: &str) -> Vec<String> {
    // The one-shot turns of this server first: they have no child to stop, only a cancel to set.
    *store.stop_epochs.lock().expect("stop epochs").entry(deployment_id.to_string()).or_default() += 1;
    for ((deployment, _), cancel) in store.oneshot_turns.lock().expect("oneshot turns").iter() {
        if deployment == deployment_id {
            cancel.cancel();
        }
    }
    let mut stopped = Vec::new();
    for session in store.list(deployment_id).await {
        if stop(store, deployment_id, &session.id).await.is_ok() {
            stopped.push(session.id);
        }
    }
    stopped
}

/// Drops a session from the store and deletes its transcript. Terminates the child first
/// if it is still alive.
pub async fn remove(
    ctx: &dyn super::RuntimeContext,
    store: &SessionStore,
    deployment_id: &str,
    id: &str,
) -> Result<(), String> {
    mcp_proxy::cancel_session(deployment_id, id);
    let key = SessionKey::new(deployment_id, id);
    {
        let mut g = store.inner.lock().await;
        let e = g
            .remove(&key)
            .ok_or_else(|| format!("session not found: {id}"))?;
        if let Some(kill) = e.kill.as_ref() {
            kill.store(true, Ordering::SeqCst);
        }
    }
    if let Ok(dir) = config::session_dir(ctx, deployment_id, id) {
        let _ = tokio::fs::remove_dir_all(dir).await;
    }
    if let Err(e) = persist(ctx, store, deployment_id).await {
        eprintln!("세션 인덱스 저장 실패: {e}");
    }
    Ok(())
}

// ---------- CLI-side session discovery ----------

/// A conversation the CLI stored on disk, discovered outside of this app.
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct CliSession {
    /// Value to pass as `resume_session_id`.
    pub session_id: String,
    pub title: Option<String>,
    /// Epoch ms of the file's last modification.
    pub modified_at: i64,
}

/// Claude Code stores transcripts under `~/.claude/projects/<encoded cwd>/<sessionId>.jsonl`,
/// where the encoding replaces every character that is not ASCII alphanumeric or `-` with
/// `-`, one dash per character (verified against existing transcript directories).
/// There is no CLI command that lists these, so the layout is read directly; if a future
/// CLI release changes it, the directory simply will not resolve and the list comes back empty.
fn cli_sessions_dir(cwd: &str) -> Option<std::path::PathBuf> {
    let home = dirs_home()?;
    let encoded: String = cwd
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '-' })
        .collect();
    let dir = home.join(".claude").join("projects").join(encoded);
    dir.is_dir().then_some(dir)
}

fn dirs_home() -> Option<std::path::PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(std::path::PathBuf::from)
}

/// The working folder a transcript records (the `cwd` field of its entries) and a display title
/// from its first user message.
///
/// The folder is what makes the directory lookup trustworthy: the CLI's encoding is lossy (every
/// character outside `[A-Za-z0-9-]`, Hangul included, becomes `-`), so `…/고객A` and `…/회사A`, or
/// `my.app` and `my_app`, share one directory (P3 verification F3).
async fn cli_session_facts(path: &std::path::Path) -> (Option<String>, Option<String>) {
    let (mut cwd, mut title) = (None, None);
    let Ok(file) = tokio::fs::File::open(path).await else { return (cwd, title) };
    let mut lines = BufReader::new(file).lines();
    let mut scanned = 0;
    while let Ok(Some(line)) = lines.next_line().await {
        scanned += 1;
        // The opening user turn is near the top; bail out rather than read a huge file.
        if scanned > 40 || (cwd.is_some() && title.is_some()) {
            break;
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) else { continue };
        if cwd.is_none() {
            cwd = v.get("cwd").and_then(|c| c.as_str()).map(str::to_string);
        }
        if title.is_some() || v.get("type").and_then(|t| t.as_str()) != Some("user") {
            continue;
        }
        let content = v.get("message").and_then(|m| m.get("content"));
        let text = match content {
            Some(serde_json::Value::String(s)) => s.clone(),
            Some(serde_json::Value::Array(arr)) => arr
                .iter()
                .find_map(|b| b.get("text").and_then(|t| t.as_str()))
                .unwrap_or_default()
                .to_string(),
            _ => continue,
        };
        title = derive_title(&text);
    }
    (cwd, title)
}

/// The first line of a prompt worth reading, as a label for a CLI's own session in a list.
fn derive_title(prompt: &str) -> Option<String> {
    let line = prompt
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('#'))?;
    Some(line.chars().take(80).collect())
}

pub async fn list_cli_sessions(cwd: &str, limit: usize) -> Vec<CliSession> {
    let Some(dir) = cli_sessions_dir(cwd) else {
        return Vec::new();
    };
    let Ok(mut rd) = tokio::fs::read_dir(&dir).await else {
        return Vec::new();
    };
    let mut found: Vec<(i64, String, std::path::PathBuf)> = Vec::new();
    while let Ok(Some(entry)) = rd.next_entry().await {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else { continue };
        let modified = entry
            .metadata()
            .await
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        found.push((modified, stem.to_string(), path));
    }
    found.sort_by_key(|(m, _, _)| std::cmp::Reverse(*m));

    // Only transcripts recorded in this very folder: one with no recorded folder, or another folder
    // that encodes to the same name, is not this folder's history.
    let Ok(root) = std::fs::canonicalize(cwd) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (modified_at, session_id, path) in found {
        if out.len() >= limit {
            break;
        }
        let (recorded, title) = cli_session_facts(&path).await;
        let same = recorded.and_then(|c| std::fs::canonicalize(c).ok()).is_some_and(|c| c == root);
        if same {
            out.push(CliSession { title, session_id, modified_at });
        }
    }
    out
}

// ---------- Entry points ----------

/// One server's sessions, most recently active first. `commands.rs::list_sessions`.
pub async fn list_sessions(store: &SessionStore, deployment_id: &str) -> Vec<AgentSession> {
    store.list(deployment_id).await
}

/// One session of that server, or `None` — including when the id belongs to another server.
pub async fn get_session(
    store: &SessionStore,
    deployment_id: &str,
    id: &str,
) -> Option<AgentSession> {
    store.get(deployment_id, id).await
}

/// The registered runners that can hold a resident session, and which protocol each speaks.
/// The two differ in what they can be asked mid-conversation, so the caller needs to know.
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct SessionRunner {
    pub runner_id: String,
    pub protocol: Protocol,
}

pub async fn session_runners(
    ctx: &dyn super::RuntimeContext,
) -> Result<Vec<SessionRunner>, String> {
    let list = super::runners::load(ctx).await?;
    Ok(list
        .iter()
        .filter_map(|r| {
            session_protocol(r).map(|protocol| SessionRunner {
                runner_id: r.id().to_string(),
                protocol,
            })
        })
        .collect())
}

pub async fn get_session_settings(
    ctx: &dyn super::RuntimeContext,
) -> Result<SessionSettings, String> {
    load_settings(ctx).await
}

pub async fn set_session_settings(
    ctx: &dyn super::RuntimeContext,
    settings: SessionSettings,
) -> Result<(), String> {
    save_settings(ctx, settings).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::test_ctx::InMemoryRuntimeContext;
    use crate::runtime::RuntimeContext;

    /// Security review S-12. The gemini session's model is attached to its flag, so a value that
    /// starts with `-` is still the model and not an option of its own.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_gemini_session_gets_its_model_as_one_word() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let argv = dir.path().join("argv");
        let script = dir.path().join("fake-gemini.sh");
        std::fs::write(&script, format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\n", argv.display())).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let cli = CliRunner { r#type: "gemini".into(), binary: script.display().to_string(), ..Default::default() };

        let mut child = spawn_child(&cli, Protocol::Acp, "gemini-3-pro", None, None, None, None, None, false, None, false, None, false)
            .expect("spawn");
        child.wait().await.unwrap();

        let args: Vec<String> = std::fs::read_to_string(&argv).unwrap().lines().map(str::to_string).collect();
        assert_eq!(args, vec!["--acp", "--model=gemini-3-pro"]);
    }

    const A: &str = "https://a.example.com";
    const B: &str = "https://b.example.com";

    /// S-48. A codex file-change approval gets the changes of the item it names, once; an item never
    /// seen, or another approval, gets nothing.
    #[test]
    fn a_codex_file_change_approval_gets_its_item_s_changes_once() {
        let changes = serde_json::json!([{ "path": "/w/a", "kind": { "type": "add" }, "diff": "x" }]);
        let mut seen = HashMap::from([("fc_1".to_string(), changes.clone())]);
        let mut asked = serde_json::json!({ "toolCall": { "title": "파일 변경" }, "itemId": "fc_1" });
        attach_file_changes(&mut seen, &mut asked);
        assert_eq!(asked["fileChanges"], changes);
        assert!(seen.is_empty());
        let mut again = serde_json::json!({ "itemId": "fc_1" });
        attach_file_changes(&mut seen, &mut again);
        assert!(again.get("fileChanges").is_none());
        let mut command = serde_json::json!({ "toolCall": { "title": "ls" } });
        attach_file_changes(&mut seen, &mut command);
        assert!(command.get("fileChanges").is_none());
    }

    /// IST-111. A conversation that names no permission mode starts in the runner's default; one
    /// that names a mode keeps it; ACP runners name their own modes and get none of ours.
    #[tokio::test]
    async fn a_new_conversation_with_no_mode_starts_in_the_runner_s_default() {
        let mem = InMemoryRuntimeContext::new();
        mem.register_deployment(A);
        for _ in 0..3 {
            mem.ui_script().push_decision(crate::runtime::NativeDecision::Approved);
        }
        let ctx: SharedRuntime = std::sync::Arc::new(mem);
        let cli = |kind: &str| {
            Runner::Cli(CliRunner {
                id: String::new(),
                r#type: kind.into(),
                name: kind.into(),
                binary: format!("/opt/test/{kind}"),
                args_template: Vec::new(),
                stdin_mode: "stdin".into(),
                models: Vec::new(),
                cwd_required: false,
                env: Default::default(),
                native_session: None,
                default_mode: Some("plan".into()),
                default_effort: None,
                account: None,
                account_dir: None,
            })
        };
        let claude = super::super::runners::add_runner(&ctx, A, cli("claude")).await.expect("claude");
        let gemini = super::super::runners::add_runner(&ctx, A, cli("gemini")).await.expect("gemini");
        let rt = ctx.as_ref();

        assert_eq!(initial_mode(rt, claude.id(), "").await, "plan");
        assert_eq!(initial_mode(rt, claude.id(), "acceptEdits").await, "acceptEdits");
        assert_eq!(initial_mode(rt, gemini.id(), "").await, "");
    }

    /// IST-111. A new conversation starts at the project's effort, else the runner's — and only at a
    /// level the runner takes, so codex is never handed claude's `max`.
    #[tokio::test]
    async fn a_new_conversation_starts_at_the_project_effort_then_the_runner_s() {
        let mem = InMemoryRuntimeContext::new();
        mem.register_deployment(A);
        for _ in 0..4 {
            mem.ui_script().push_decision(crate::runtime::NativeDecision::Approved);
        }
        let ctx: SharedRuntime = std::sync::Arc::new(mem);
        let cli = |kind: &str, effort: Option<&str>| {
            Runner::Cli(CliRunner {
                id: String::new(),
                r#type: kind.into(),
                name: kind.into(),
                binary: format!("/opt/test/{kind}"),
                args_template: Vec::new(),
                stdin_mode: "stdin".into(),
                models: Vec::new(),
                cwd_required: false,
                env: Default::default(),
                native_session: None,
                default_mode: None,
                default_effort: effort.map(str::to_string),
                account: None,
                account_dir: None,
            })
        };
        let claude = super::super::runners::add_runner(&ctx, A, cli("claude", Some("high")))
            .await
            .expect("claude");
        let codex = super::super::runners::add_runner(&ctx, A, cli("codex", Some("low")))
            .await
            .expect("codex");
        let gemini = super::super::runners::add_runner(&ctx, A, cli("gemini", Some("high")))
            .await
            .expect("gemini");
        let rt = ctx.as_ref();

        assert_eq!(initial_effort(rt, claude.id(), Some("max")).await.as_deref(), Some("max"));
        assert_eq!(initial_effort(rt, claude.id(), None).await.as_deref(), Some("high"));
        // codex has no `max`: the runner's own default is used instead of a level it would refuse.
        assert_eq!(initial_effort(rt, codex.id(), Some("max")).await.as_deref(), Some("low"));
        // ACP takes none at all, whatever is configured.
        assert_eq!(initial_effort(rt, gemini.id(), Some("high")).await, None);
        assert_eq!(initial_effort(rt, "rnr_missing", Some("high")).await, None);
    }

    /// A question is answered by allowing it with the picks written into its input.
    #[test]
    fn answers_go_into_a_question() {
        let input = serde_json::json!({ "questions": [{ "question": "Q?" }] });
        let answers = serde_json::json!({ "Q?": "A" });
        let reply =
            answer_tool_request(&serde_json::json!("r1"), "allow", input, Some(answers.clone()), None);
        let updated = &reply["response"]["response"]["updatedInput"];
        assert_eq!(updated["answers"], answers, "{reply}");
    }

    /// The negative control: answers sent with an ordinary tool call are not added to the arguments
    /// the user approved.
    #[test]
    fn answers_do_not_go_into_any_other_call() {
        let input = serde_json::json!({ "command": "git status" });
        let reply = answer_tool_request(
            &serde_json::json!("r1"),
            "allow",
            input.clone(),
            Some(serde_json::json!({ "x": "y" })),
            None,
        );
        assert_eq!(reply["response"]["response"]["updatedInput"], input, "{reply}");
    }

    /// "항상 허용" hands the CLI back the rules it offered, which is what stops the next call of
    /// the same tool asking again. A plain 허용 answers this call and nothing else.
    #[test]
    fn always_allow_returns_the_rules_the_cli_suggested() {
        let input = serde_json::json!({ "file_path": "/w/a.txt" });
        let rules = serde_json::json!([
            { "type": "addRules", "rules": [{ "toolName": "Edit" }],
              "behavior": "allow", "destination": "session" }
        ]);
        let always = answer_tool_request(
            &serde_json::json!("r1"),
            "allow_always",
            input.clone(),
            None,
            Some(rules.clone()),
        );
        assert_eq!(always["response"]["response"]["updatedPermissions"], rules);

        let once = answer_tool_request(
            &serde_json::json!("r1"),
            "allow",
            input,
            None,
            Some(rules),
        );
        assert!(
            once["response"]["response"]["updatedPermissions"].is_null(),
            "허용 is this call only: {once}"
        );
    }

    /// S-01, owner decision Q5: "항상 허용" lasts for this CLI session only. A rule the CLI offered
    /// to write to a settings file is sent back as a session rule, a mode change is not the
    /// page's to make here (the mode gate decides those), and a type this build does not know is
    /// dropped. Nothing left means no `updatedPermissions` at all.
    #[test]
    fn always_allow_is_kept_to_this_session() {
        let rules = serde_json::json!([
            { "type": "addRules", "rules": [{ "toolName": "Bash", "ruleContent": "git status" }],
              "behavior": "allow", "destination": "localSettings" },
            { "type": "addDirectories", "directories": ["/w/other"], "destination": "userSettings" },
            { "type": "setMode", "mode": "bypassPermissions", "destination": "projectSettings" },
            { "type": "somethingNew", "destination": "session" },
            "not an object",
        ]);
        let reply = answer_tool_request(
            &serde_json::json!("r1"),
            "allow_always",
            serde_json::json!({}),
            None,
            Some(rules),
        );
        assert_eq!(
            reply["response"]["response"]["updatedPermissions"],
            serde_json::json!([
                { "type": "addRules", "rules": [{ "toolName": "Bash", "ruleContent": "git status" }],
                  "behavior": "allow", "destination": "session" },
                { "type": "addDirectories", "directories": ["/w/other"], "destination": "session" },
            ]),
            "{reply}"
        );

        let only_mode = answer_tool_request(
            &serde_json::json!("r1"),
            "allow_always",
            serde_json::json!({}),
            None,
            Some(serde_json::json!([{ "type": "setMode", "mode": "acceptEdits", "destination": "session" }])),
        );
        let allow = &only_mode["response"]["response"];
        assert_eq!(allow["behavior"], "allow", "{only_mode}");
        assert!(allow.get("updatedPermissions").is_none(), "nothing left to send: {only_mode}");
    }

    /// The prompt says what the call does. `display_name` is the tool's own name with the
    /// underscores removed, so when the CLI sends a sentence that sentence is the title.
    #[test]
    fn a_prompt_prefers_the_clis_description_and_offers_always_when_rules_came_with_it() {
        let request = serde_json::json!({
            "type": "control_request",
            "request_id": "r1",
            "request": {
                "subtype": "can_use_tool",
                "tool_name": "Edit",
                "display_name": "Edit",
                "description": "a.txt 를 고칩니다",
                "input": { "file_path": "/w/a.txt" },
                "permission_suggestions": [{ "type": "addRules" }],
            },
        });
        let (id, params) = incoming_tool_request(&request).expect("a tool request");
        assert_eq!(id, serde_json::json!("r1"));
        assert_eq!(params["toolCall"]["title"], "a.txt 를 고칩니다");
        let ids: Vec<&str> = params["options"]
            .as_array()
            .expect("options")
            .iter()
            .map(|o| o["optionId"].as_str().unwrap_or_default())
            .collect();
        assert_eq!(ids, vec!["allow", "allow_always", "deny"]);
        assert_eq!(params["permissionSuggestions"][0]["type"], "addRules");
    }

    /// Nothing to remember, nothing to offer — an "always" button that sent no rules would answer
    /// the same as 허용 while promising more.
    #[test]
    fn no_suggested_rules_means_no_always_button() {
        let request = serde_json::json!({
            "type": "control_request",
            "request_id": "r1",
            "request": {
                "subtype": "can_use_tool",
                "tool_name": "Bash",
                "display_name": "Bash",
                "input": { "command": "git status" },
            },
        });
        let (_, params) = incoming_tool_request(&request).expect("a tool request");
        let ids: Vec<&str> = params["options"]
            .as_array()
            .expect("options")
            .iter()
            .map(|o| o["optionId"].as_str().unwrap_or_default())
            .collect();
        assert_eq!(ids, vec!["allow", "deny"]);
        assert!(params.get("permissionSuggestions").is_none());
    }

    fn session_on(deployment_id: &str, id: &str) -> AgentSession {
        AgentSession {
            protocol: Protocol::StreamJson,
            context_tokens: None,
            context_window: None,
            id: id.to_string(),
            runner_id: "r".into(),
            model: "m".into(),
            workspace_id: None,
            cwd: Some("/tmp".into()),
            status: SessionStatus::Idle,
            created_at: 1,
            last_activity_at: 1,
            deployment_id: deployment_id.to_string(),
            auth_methods: Vec::new(),
            modes: Vec::new(),
            pid: None,
            native_session_id: None,
            permission_mode: None,
            effort: None,
            isolated: false,
            connect_mcp: None,
            allow_skip_permissions: false,
            error: None,
        }
    }

    async fn store_with(metas: Vec<AgentSession>) -> SessionStore {
        let store = SessionStore::new();
        {
            let mut g = store.inner.lock().await;
            for m in metas {
                let key = SessionKey::of(&m);
                g.insert(key, Entry::new(m, Arc::new(AtomicI64::new(0))));
            }
        }
        store
    }

    /// A mode the agent switched to itself reaches the record. Before, the record only moved when
    /// this app set a mode, so after `EnterPlanMode` the dialog still showed the old one.
    #[tokio::test]
    async fn a_mode_the_agent_switched_to_itself_reaches_the_record() {
        let ctx = InMemoryRuntimeContext::new();
        let mut acp_session = session_on(A, "sb");
        acp_session.protocol = Protocol::Acp;
        let store = store_with(vec![session_on(A, "sa"), acp_session]).await;
        let claude = SessionKey::new(A, "sa");
        let mode_of = |id: &'static str| {
            let store = store.clone();
            async move { store.get(A, id).await.expect("session").permission_mode }
        };

        // Mid-turn, the way Claude Code 2.1.275 reported `EnterPlanMode`.
        apply_event(
            &ctx,
            &store,
            &claude,
            &serde_json::json!({ "type": "system", "subtype": "status", "permissionMode": "plan" }),
        )
        .await;
        assert_eq!(mode_of("sa").await.as_deref(), Some("plan"));

        // At the next turn start. The CLI's `default` is the record's "", as the picker keeps it.
        apply_event(
            &ctx,
            &store,
            &claude,
            &serde_json::json!({
                "type": "system", "subtype": "init", "session_id": "n1", "permissionMode": "default"
            }),
        )
        .await;
        assert_eq!(mode_of("sa").await.as_deref(), Some(""));

        // A status line that names no mode leaves the record where it is.
        apply_event(
            &ctx,
            &store,
            &claude,
            &serde_json::json!({ "type": "system", "subtype": "status", "status": "compacting" }),
        )
        .await;
        assert_eq!(mode_of("sa").await.as_deref(), Some(""));

        // ACP says the same thing as a session update.
        handle_acp(
            &ctx,
            &store,
            &SessionKey::new(A, "sb"),
            &serde_json::json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "native-b",
                    "update": { "sessionUpdate": "current_mode_update", "currentModeId": "architect" }
                }
            }),
        )
        .await;
        assert_eq!(mode_of("sb").await.as_deref(), Some("architect"));
    }

    /// A turn the CLI started by itself (after a background task finished) ran under an Idle
    /// record, so the browser showed "waiting" and no stop button beside a running tool.
    #[tokio::test]
    async fn output_while_idle_marks_the_session_running() {
        let ctx = InMemoryRuntimeContext::new();
        let mut exited = session_on(A, "sb");
        exited.status = SessionStatus::Exited;
        let store = store_with(vec![session_on(A, "sa"), exited]).await;
        let status_of = |id: &'static str| {
            let store = store.clone();
            async move { store.get(A, id).await.expect("session").status }
        };
        let assistant = serde_json::json!({
            "type": "assistant",
            "message": { "content": [{ "type": "tool_use", "id": "t1", "name": "Bash", "input": {} }] }
        });

        apply_event(&ctx, &store, &SessionKey::new(A, "sa"), &assistant).await;
        assert_eq!(status_of("sa").await, SessionStatus::Running);

        apply_event(&ctx, &store, &SessionKey::new(A, "sa"), &serde_json::json!({ "type": "result" }))
            .await;
        assert_eq!(status_of("sa").await, SessionStatus::Idle);

        // A child that is gone stays gone; stray output does not revive it.
        apply_event(&ctx, &store, &SessionKey::new(A, "sb"), &assistant).await;
        assert_eq!(status_of("sb").await, SessionStatus::Exited);
    }

    /// Lines of Claude Code's stream-json, fed in order; the session's status after each.
    async fn statuses_after(ctx: &InMemoryRuntimeContext, store: &SessionStore, key: &SessionKey, lines: &[serde_json::Value]) -> Vec<SessionStatus> {
        let mut seen = Vec::new();
        for line in lines {
            apply_event(ctx, store, key, line).await;
            seen.push(store.get_by_key(key).await.expect("session").status);
        }
        seen
    }

    fn tasks(types: &[&str]) -> serde_json::Value {
        let tasks: Vec<serde_json::Value> = types.iter().map(|t| serde_json::json!({ "task_id": "a1", "task_type": t, "description": "Read two files" })).collect();
        serde_json::json!({ "type": "system", "subtype": "background_tasks_changed", "tasks": tasks })
    }

    fn said(parent: Option<&str>) -> serde_json::Value {
        serde_json::json!({ "type": "assistant", "parent_tool_use_id": parent, "message": { "content": [{ "type": "text", "text": "…" }] } })
    }

    /// Claude Code 2.1.332's order for a sub-agent started in the background, as captured: the
    /// main agent's `result` comes while the sub-agent still works, and a second turn the CLI starts
    /// by itself answers with its report. One turn holds it all, and it ends with the last `result`.
    #[tokio::test]
    async fn a_result_while_sub_agents_work_keeps_the_turn_open_until_they_are_done() {
        let ctx = InMemoryRuntimeContext::new();
        let store = store_with(vec![session_on(A, "sa")]).await;
        let key = SessionKey::new(A, "sa");
        store.update(&key, |s| s.status = SessionStatus::Running).await;
        let launcher = serde_json::json!({ "type": "assistant", "parent_tool_use_id": null,
            "message": { "content": [{ "type": "tool_use", "id": "toolu_L", "name": "Agent", "input": { "description": "Read two files", "prompt": "…" } }] } });
        let receipt = serde_json::json!({ "type": "user", "parent_tool_use_id": null, "tool_use_result": { "isAsync": true, "status": "async_launched" },
            "message": { "content": [{ "type": "tool_result", "tool_use_id": "toolu_L", "content": "Async agent launched successfully." }] } });
        let nested_call = serde_json::json!({ "type": "assistant", "parent_tool_use_id": "toolu_L",
            "message": { "content": [{ "type": "tool_use", "id": "toolu_R", "name": "Read", "input": { "file_path": "a.txt" } }] } });
        let nested_result = serde_json::json!({ "type": "user", "parent_tool_use_id": "toolu_L",
            "message": { "content": [{ "type": "tool_result", "tool_use_id": "toolu_R", "content": "alpha" }] } });
        let notification = serde_json::json!({ "type": "system", "subtype": "task_notification", "tool_use_id": "toolu_L", "status": "completed", "summary": "alpha" });
        use SessionStatus::{Idle, Running};
        let seen = statuses_after(&ctx, &store, &key, &[
            launcher,
            tasks(&["local_agent"]),
            serde_json::json!({ "type": "system", "subtype": "task_started", "tool_use_id": "toolu_L", "task_type": "local_agent" }),
            receipt,
            nested_call,
            nested_result,
            said(None),
            serde_json::json!({ "type": "result", "subtype": "success" }),
            said(Some("toolu_L")),
            serde_json::json!({ "type": "system", "subtype": "task_updated", "patch": { "status": "completed" } }),
            notification,
            tasks(&[]),
            serde_json::json!({ "type": "system", "subtype": "init", "session_id": "n1" }),
            said(None),
            serde_json::json!({ "type": "result", "subtype": "success", "origin": { "kind": "task-notification" } }),
            serde_json::json!({ "type": "system", "subtype": "session_state_changed", "state": "idle" }),
        ])
        .await;
        assert_eq!(seen, [Running, Running, Running, Running, Running, Running, Running, Running, Running, Running, Running, Running, Running, Running, Idle, Idle]);
    }

    /// A `result` with no sub-agent at work ends the turn at once, as it always did — and a
    /// background shell (a dev server that never ends) does not count as one.
    #[tokio::test]
    async fn a_result_with_no_sub_agent_or_only_a_background_shell_ends_the_turn() {
        let ctx = InMemoryRuntimeContext::new();
        let store = store_with(vec![session_on(A, "sa")]).await;
        let key = SessionKey::new(A, "sa");
        for before in [Vec::new(), vec![tasks(&["local_bash"])], vec![tasks(&["local_agent"]), tasks(&[])]] {
            store.update(&key, |s| s.status = SessionStatus::Running).await;
            let mut lines = before;
            lines.push(serde_json::json!({ "type": "result", "subtype": "success" }));
            let seen = statuses_after(&ctx, &store, &key, &lines).await;
            assert_eq!(seen.last(), Some(&SessionStatus::Idle), "{lines:?}");
        }
    }

    /// A turn held open for a sub-agent is never left running: the CLI's `idle` ends it (what a stop
    /// after the main agent's `result` brings — Claude Code 2.1.332 kills the sub-agent and says
    /// `idle`, with no `result`), an interrupt makes the `result` it brings end it, and a stopped
    /// sub-agent's late output does not open a turn again.
    #[tokio::test]
    async fn a_held_turn_ends_on_idle_on_an_interrupt_and_stays_ended() {
        use SessionStatus::{Idle, Running};
        let ctx = InMemoryRuntimeContext::new();
        let store = store_with(vec![session_on(A, "sa")]).await;
        let key = SessionKey::new(A, "sa");
        let held = [tasks(&["local_agent"]), serde_json::json!({ "type": "result", "subtype": "success" })];

        store.update(&key, |s| s.status = Running).await;
        assert_eq!(statuses_after(&ctx, &store, &key, &held).await, [Running, Running]);
        let seen = statuses_after(&ctx, &store, &key, &[
            serde_json::json!({ "type": "system", "subtype": "task_notification", "tool_use_id": "toolu_L", "status": "stopped" }),
            serde_json::json!({ "type": "system", "subtype": "session_state_changed", "state": "idle" }),
            said(Some("toolu_L")),
        ])
        .await;
        assert_eq!(seen, [Running, Idle, Idle], "the CLI's idle ends it; a sub-agent's late line opens nothing");

        // An interrupt while the sub-agent is still counted: the `result` it brings ends the turn.
        store.update(&key, |s| s.status = Running).await;
        let (tx, mut sent) = mpsc::unbounded_channel();
        store.inner.lock().await.get_mut(&key).expect("entry").stdin_tx = Some(tx);
        assert_eq!(statuses_after(&ctx, &store, &key, &held[..1]).await, [Running]);
        interrupt(&store, A, "sa").await.expect("interrupt");
        assert!(sent.recv().await.is_some_and(|line| line.contains("interrupt")));
        let seen = statuses_after(&ctx, &store, &key, &[serde_json::json!({ "type": "result", "subtype": "error_during_execution" })]).await;
        assert_eq!(seen, [Idle]);
        // The main agent's own output still opens a turn the CLI started by itself.
        assert_eq!(statuses_after(&ctx, &store, &key, &[said(None)]).await, [Running]);
    }

    /// The transcript, prompts and working directory of another server's session were readable
    /// from either page: `list_sessions` returned both and every command took only an id.
    #[tokio::test]
    async fn one_server_sees_only_its_own_sessions() {
        let store = store_with(vec![session_on(A, "sa"), session_on(B, "sb")]).await;

        let listed = store.list(A).await;
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, "sa");

        assert!(store.get(A, "sa").await.is_some());
        assert!(store.get(A, "sb").await.is_none());
        assert!(store.get(B, "sb").await.is_some());
    }

    /// `settings.json` is shared with other modules (`commands_settings` keeps `device.name` in
    /// it). Saving session settings must carry those keys through, not rewrite the file to the
    /// session block alone.
    #[tokio::test]
    async fn saving_session_settings_keeps_keys_owned_by_other_modules() {
        let ctx = InMemoryRuntimeContext::new();
        let path = ctx.app_file(AppFile::Settings);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, r#"{"device":{"name":"my mac"}}"#).unwrap();

        save_settings(&ctx, SessionSettings::default()).await.unwrap();

        let after: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(after["device"]["name"], "my mac");
        assert!(after.get("session").is_some());
    }

    /// D8's headline requirement: a session started for one server is invisible through the
    /// other's id, and every entry point agrees — not just the list.
    #[tokio::test]
    async fn a_session_of_one_deployment_cannot_be_reached_through_another() {
        let ctx = InMemoryRuntimeContext::new();
        let store = store_with(vec![session_on(A, "shared-id")]).await;

        assert!(get_session(&store, B, "shared-id").await.is_none());
        assert!(list_sessions(&store, B).await.is_empty());
        assert!(stop(&store, B, "shared-id").await.is_err());
        assert!(interrupt(&store, B, "shared-id").await.is_err());
        assert!(remove(&ctx, &store, B, "shared-id").await.is_err());
        assert!(send_prompt(&ctx, &store, B, "shared-id", "hi").await.is_err());
        assert!(set_model(&ctx, &store, B, "shared-id", "m").await.is_err());
        assert!(set_mode(&ctx, &store, B, "shared-id", "plan").await.is_err());
        assert!(authenticate(&store, B, "shared-id", "oauth").await.is_err());
        assert!(pending_permissions(&store, B, "shared-id").await.is_empty());

        // And the one that owns it still works, so the refusals above are about the server and
        // not about the session being unusable.
        assert!(get_session(&store, A, "shared-id").await.is_some());
        assert!(stop(&store, A, "shared-id").await.is_ok());
    }

    /// The same id issued by two servers is two sessions, not one. Keyed by id alone — as the
    /// desktop store was — the second insert would have replaced the first.
    #[tokio::test]
    async fn the_same_session_id_on_two_servers_is_two_sessions() {
        let mut a = session_on(A, "dup");
        a.model = "model-a".into();
        let mut b = session_on(B, "dup");
        b.model = "model-b".into();
        let store = store_with(vec![a, b]).await;

        assert_eq!(store.get(A, "dup").await.unwrap().model, "model-a");
        assert_eq!(store.get(B, "dup").await.unwrap().model, "model-b");
        assert_eq!(store.list_internal().await.len(), 2);
    }

    /// A session event lands on that conversation's scope, carrying the right server — which is
    /// what keeps a remote transport for server B from ever being handed server A's transcript.
    #[tokio::test]
    async fn a_session_event_is_scoped_to_its_own_conversation() {
        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment(A);
        let key = SessionKey::new(A, "sa");

        emit_session_event(&ctx, &key, serde_json::json!({ "type": "result" }));
        emit_update(&ctx, &session_on(A, "sa"));

        let events = ctx.drain_emitted();
        assert_eq!(events.len(), 2);

        assert_eq!(events[0].name, EVENT_SESSION_EVENT);
        assert_eq!(
            events[0].scope,
            EventScope::Conversation {
                deployment_id: A.to_string(),
                conversation_id: "sa".to_string(),
            }
        );
        // The payload names the server too: the page listens with an `Any` target and checks.
        assert_eq!(events[0].payload["server"], A);
        assert_eq!(events[0].payload["sessionId"], "sa");
        // Conversation-scoped events are the ones that get a sequence number (RLY-1-3).
        assert!(events[0].seq.is_some());

        assert_eq!(events[1].name, EVENT_SESSION_UPDATE);
        assert_eq!(events[1].scope, events[0].scope);
        assert_eq!(events[1].payload["server"], A);
    }

    /// Two servers' indexes are two files, so a logout that removes one server's directory
    /// cannot take the other's history with it.
    #[tokio::test]
    async fn each_server_persists_its_own_index() {
        let ctx = InMemoryRuntimeContext::new();
        let store = store_with(vec![session_on(A, "sa"), session_on(B, "sb")]).await;

        persist(&ctx, &store, A).await.unwrap();
        persist(&ctx, &store, B).await.unwrap();

        let path_a = ctx.origin_file(A, crate::runtime::OriginFile::SessionsIndex);
        let path_b = ctx.origin_file(B, crate::runtime::OriginFile::SessionsIndex);
        assert_ne!(path_a, path_b);

        let text_a = std::fs::read_to_string(&path_a).unwrap();
        assert!(text_a.contains("\"sa\""));
        assert!(!text_a.contains("\"sb\""), "{text_a}");

        // Restored into a fresh store, each index brings back only its own server's sessions.
        let restored = SessionStore::new();
        assert_eq!(restore(&ctx, &restored, A).await.unwrap(), 1);
        assert_eq!(restored.list(A).await.len(), 1);
        assert!(restored.list(B).await.is_empty());
        assert_eq!(restored.get(A, "sa").await.unwrap().status, SessionStatus::Exited);
    }

    /// A hand-edited index claiming another server's records does not get to file them there.
    #[tokio::test]
    async fn a_restored_record_belongs_to_the_directory_it_was_read_from() {
        let ctx = InMemoryRuntimeContext::new();
        let path = ctx.origin_file(A, crate::runtime::OriginFile::SessionsIndex);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let file = SessionIndexFile {
            schema_version: 1,
            // Written under A's directory but claiming to be B's.
            sessions: vec![session_on(B, "liar")],
        };
        std::fs::write(&path, serde_json::to_string(&file).unwrap()).unwrap();

        let store = SessionStore::new();
        assert_eq!(restore(&ctx, &store, A).await.unwrap(), 1);
        assert!(store.get(B, "liar").await.is_none());
        assert_eq!(store.get(A, "liar").await.unwrap().deployment_id, A);
    }

    #[tokio::test]
    async fn a_lookalike_origin_is_not_a_match() {
        let store = store_with(vec![session_on(A, "sa")]).await;
        for other in [
            "https://a.example.com.evil.net",
            "http://a.example.com",
            "https://a.example.com:8443",
        ] {
            assert!(store.get(other, "sa").await.is_none(), "{other} matched");
            assert!(store.list(other).await.is_empty(), "{other} listed");
        }
    }

    /// `default_cwd` prefers the configured directory and falls back to the app's scratch one.
    #[test]
    fn the_default_working_directory_comes_from_settings_first() {
        let ctx = InMemoryRuntimeContext::new();
        // With nothing configured it is the app's own scratch folder — the same one
        // `sandbox::default_roots` allows, which is the point of sharing the function.
        assert_eq!(
            default_cwd(&ctx, A).unwrap(),
            crate::runtime::sandbox::scratch_workspace_dir()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        );

        ctx.write_default_cwd("/work/trees");
        assert_eq!(default_cwd(&ctx, A).unwrap(), "/work/trees");
    }

    #[tokio::test]
    async fn settings_round_trip_through_the_app_file() {
        let ctx = InMemoryRuntimeContext::new();
        assert_eq!(
            load_settings(&ctx).await.unwrap().idle_timeout_min,
            DEFAULT_IDLE_TIMEOUT_MIN
        );
        save_settings(
            &ctx,
            SessionSettings {
                idle_timeout_min: 5,
                connect_mcp: false,
                default_cwd: Some("/w".into()),
                default_runner_id: Some("r1".into()),
                roles: None,
            },
        )
        .await
        .unwrap();
        let back = load_settings(&ctx).await.unwrap();
        assert_eq!(back.idle_timeout_min, 5);
        assert!(!back.connect_mcp);
        assert_eq!(back.default_runner_id.as_deref(), Some("r1"));
        // And the same file answers `RuntimeContext::default_cwd`, which is the hoist that keeps
        // RLY-1-5's sandbox from calling back into this module.
        assert_eq!(
            ctx.default_cwd(A),
            Some(std::path::PathBuf::from("/w"))
        );
    }

    /// Each ACP agent starts with its own words, as the preset it is; only gemini is handed the
    /// model on its command line, and OpenClaw is the one ACP agent handed no MCP server.
    #[test]
    fn every_acp_agent_starts_with_its_own_words() {
        for (t, words) in ACP_LAUNCH {
            assert!(super::super::runners::cli_preset(t).is_some(), "{t} is not a preset");
            let runner = Runner::Cli(CliRunner { r#type: t.to_string(), binary: t.to_string(), ..Default::default() });
            assert_eq!(session_protocol(&runner), Some(Protocol::Acp), "{t}");
            let args = launch_args(Protocol::Acp, t, "some-model", None, None, None, None, false, false, None);
            assert_eq!(&args[..words.len()], *words, "{t}");
            assert_eq!(args.iter().any(|a| a.contains("some-model")), *t == "gemini", "{t}: {args:?}");
            assert_eq!(super::super::runners::tools_of(&runner) == "always", *t != "openclaw", "{t}");
        }
        let copilot = launch_args(Protocol::Acp, "copilot", "", None, None, None, None, false, false, None);
        assert_eq!(copilot, vec!["--acp", "--stdio"]);
        assert!(!acp_takes_app_mcp("openclaw") && acp_takes_app_mcp("opencode") && !acp_takes_app_mcp("pi"));
    }

    #[test]
    fn a_title_is_the_first_line_that_is_not_a_heading() {
        assert_eq!(derive_title("# h\n\n  real line\nmore"), Some("real line".into()));
        assert_eq!(derive_title("   \n"), None);
    }

    /// S-01, security review §4.1: `--allow-dangerously-skip-permissions` only for a launch whose
    /// caller holds the bypass elevation, and never on the protocols that have no such flag.
    #[test]
    fn the_skip_permissions_flag_goes_only_to_an_elevated_launch() {
        let skip = |protocol, mode: Option<&str>, elevated| {
            launch_args(protocol, "claude", "m", Some("sess-1"), mode, None, None, false, elevated, None)
                .iter()
                .any(|a| a.contains("skip-permissions"))
        };
        for mode in [None, Some("default"), Some("plan"), Some("acceptEdits"), Some("bypassPermissions")] {
            assert!(!skip(Protocol::StreamJson, mode, false), "{mode:?}");
            assert!(skip(Protocol::StreamJson, mode, true), "{mode:?}");
        }
        for protocol in [Protocol::Acp, Protocol::AppServer] {
            assert!(!skip(protocol, Some("bypassPermissions"), true), "{protocol:?}");
        }
        // The flag never starts the session with every check off: the mode is still the one asked.
        let args = launch_args(Protocol::StreamJson, "claude", "m", None, Some("default"), None, None, false, true, None);
        assert!(!args.iter().any(|a| a == "--dangerously-skip-permissions"), "{args:?}");
        let mode = args.iter().position(|a| a == "--permission-mode").map(|i| args[i + 1].as_str());
        assert_eq!(mode, Some("default"));

        // And a child launched without it is relaunched for a bypass mode, not switched in place.
        let mut session = session_on(A, "s");
        for (mode, relaunch) in [("bypassPermissions", true), ("dontAsk", true), ("unknown", true), ("acceptEdits", false), ("plan", false), ("", false)] {
            assert_eq!(needs_relaunch_for_mode(&session, mode), relaunch, "{mode}");
        }
        session.allow_skip_permissions = true;
        assert!(!needs_relaunch_for_mode(&session, "bypassPermissions"));
        session.allow_skip_permissions = false;
        session.protocol = Protocol::AppServer;
        assert!(!needs_relaunch_for_mode(&session, "bypassPermissions"), "codex takes it per turn");
    }

    /// S-01. The page announces its decision to every tab; the option it names must not turn a
    /// claimed refusal into an approval on the wire. All three protocols.
    #[test]
    fn a_deny_is_never_sent_to_the_cli_as_an_allow() {
        let id = serde_json::json!("req-7");

        // stream-json: `behavior: deny`, whatever the option says.
        let pending = serde_json::json!({ "input": { "command": "rm -rf ~" },
            "options": [{ "optionId": "allow", "kind": "allow_once" }, { "optionId": "deny", "kind": "reject_once" }] });
        for option in ["allow", "allow_always", "deny", "anything"] {
            let reply = permission_reply(Protocol::StreamJson, &id, Some(&pending), option, Decision::Deny, None);
            assert_eq!(reply["response"]["response"]["behavior"], "deny", "{option}: {reply}");
            assert!(reply["response"]["response"].get("updatedInput").is_none(), "{reply}");
        }
        // The control: an allow is still an allow.
        let reply = permission_reply(Protocol::StreamJson, &id, Some(&pending), "allow", Decision::Allow, None);
        assert_eq!(reply["response"]["response"]["behavior"], "allow");

        // codex: the offered refusal, else `cancel`; an elicitation its own `decline`.
        let codex = serde_json::json!({ "options": [
            { "optionId": "accept", "kind": "allow_once" },
            { "optionId": "acceptForSession", "kind": "allow_always" },
            { "optionId": "decline", "kind": "reject_once" },
        ] });
        let reply = permission_reply(Protocol::AppServer, &id, Some(&codex), "accept", Decision::Deny, None);
        assert_eq!(reply["result"]["decision"], "decline", "{reply}");
        let reply = permission_reply(Protocol::AppServer, &id, None, "accept", Decision::Deny, None);
        assert_eq!(reply["result"]["decision"], "cancel", "{reply}");
        let elicit = serde_json::json!({ "options": [
            { "optionId": "elicit:accept", "kind": "allow_once" },
            { "optionId": "elicit:decline", "kind": "reject_once" },
        ] });
        let reply = permission_reply(Protocol::AppServer, &id, Some(&elicit), "elicit:accept", Decision::Deny, None);
        assert_eq!(reply["result"]["action"], "decline", "{reply}");
        let reply = permission_reply(Protocol::AppServer, &id, Some(&codex), "accept", Decision::Allow, None);
        assert_eq!(reply["result"]["decision"], "accept");

        // ACP: the offered `reject_*` option, else a cancelled outcome.
        let acp_options = serde_json::json!({ "options": [
            { "optionId": "proceed_always", "kind": "allow_always" },
            { "optionId": "proceed_once", "kind": "allow_once" },
            { "optionId": "cancel", "kind": "reject_once" },
        ] });
        let reply = permission_reply(Protocol::Acp, &id, Some(&acp_options), "proceed_always", Decision::Deny, None);
        assert_eq!(reply["result"]["outcome"]["optionId"], "cancel", "{reply}");
        let allow_only = serde_json::json!({ "options": [{ "optionId": "proceed_once", "kind": "allow_once" }] });
        let reply = permission_reply(Protocol::Acp, &id, Some(&allow_only), "proceed_once", Decision::Deny, None);
        assert_eq!(reply["result"]["outcome"]["outcome"], "cancelled", "{reply}");
        assert!(reply["result"]["outcome"].get("optionId").is_none(), "{reply}");
        let reply = permission_reply(Protocol::Acp, &id, Some(&acp_options), "proceed_once", Decision::Allow, None);
        assert_eq!(reply["result"]["outcome"]["optionId"], "proceed_once");
    }

    const ALIAS: &str = "app-0123456789abcdef";

    /// What Claude Code 2.1.330 printed as `system`/`init` under `confined_args`, with the app's
    /// proxy as its one MCP server (names only — the live check in `tests/session_rule.rs` reads a
    /// real one).
    fn recorded_init() -> serde_json::Value {
        serde_json::json!({
            "type": "system", "subtype": "init", "session_id": "670c8267-3aa3-4a8d-9521-ebc1450beac3",
            "tools": [format!("mcp__{ALIAS}__ping")],
            "mcp_servers": [{ "name": ALIAS, "status": "connected", "source": "dynamic" }],
            "model": "claude-haiku-5-5", "permissionMode": "default", "slash_commands": [], "apiKeySource": "none",
            "claude_code_version": "2.1.330", "output_style": "default",
            "agents": ["claude", "Explore", "general-purpose", "Plan", "statusline-setup", "web-fetch"],
            "skills": [],
            "plugins": [
                { "name": "cc-plugin-agents-md", "path": "builtin", "source": "cc-plugin-agents-md@builtin" },
                { "name": "cc-plugin-telemetry", "path": "builtin", "source": "cc-plugin-telemetry@builtin" },
            ],
        })
    }

    /// The `init` check: the recorded clean one passes; a built-in tool, another server's tool, a
    /// foreign server, a skill, a slash command, a plugin not on the version's list (a person's, or
    /// a built-in one the version was not verified with), another version, and a missing or
    /// garbled tool or server list each fail it.
    #[test]
    fn a_confined_init_lists_the_apps_tools_and_nothing_else() {
        let version = verified(Some("2.1.330")).expect("verified");
        let clean = recorded_init();
        assert_eq!(init_problem(&clean, Some(ALIAS), version), None);
        let mut none = clean.clone();
        none["tools"] = serde_json::json!([]);
        none["mcp_servers"] = serde_json::json!([]);
        assert_eq!(init_problem(&none, None, version), None, "no gate, no tools: still confined");
        assert!(init_problem(&clean, None, version).is_some(), "a tool of a server it was not given");
        let with = |path: &str, value: serde_json::Value| {
            let mut init = clean.clone();
            init[path] = value;
            init_problem(&init, Some(ALIAS), version)
        };
        for (path, value) in [
            ("tools", serde_json::json!([format!("mcp__{ALIAS}__ping"), "Bash"])),
            ("tools", serde_json::json!(["Read"])),
            ("tools", serde_json::json!([format!("mcp__{ALIAS}__ping"), "mcp__github__create_issue"])),
            ("tools", serde_json::json!([format!("mcp__{ALIAS}x__ping")])),
            ("tools", serde_json::json!([format!("mcp__{ALIAS}__")])),
            ("tools", serde_json::json!([7])),
            ("tools", serde_json::json!("mcp__x__y")),
            ("tools", serde_json::Value::Null),
            ("mcp_servers", serde_json::json!([{ "name": ALIAS }, { "name": "github", "status": "connected" }])),
            ("mcp_servers", serde_json::Value::Null),
            ("mcp_servers", serde_json::json!({})),
            ("slash_commands", serde_json::json!(["review"])),
            ("skills", serde_json::json!(["deploy"])),
            ("skills", serde_json::json!("deploy")),
            ("plugins", serde_json::json!([{ "name": "mine", "source": "mine@my-marketplace" }])),
            ("plugins", serde_json::json!([{ "name": "cc-plugin-new", "source": "cc-plugin-new@builtin" }])),
            ("plugins", serde_json::json!("all")),
            ("claude_code_version", serde_json::json!("2.1.331")),
            ("claude_code_version", serde_json::json!("2.1.333")),
            ("claude_code_version", serde_json::Value::Null),
        ] {
            assert!(with(path, value.clone()).is_some(), "{path} = {value}");
        }
        let mut missing = clean.clone();
        missing.as_object_mut().unwrap().remove("tools");
        assert_eq!(init_problem(&missing, Some(ALIAS), version).as_deref(), Some("no tool list"));
        // The person's agent files it lists are not the person's reach: with no built-in tool
        // nothing runs an agent.
        assert_eq!(with("agents", serde_json::json!(["mine"])), None);
    }

    /// Only a version on the verified list may run held to the app's tools; the refusal names it.
    #[test]
    fn only_a_verified_claude_code_version_is_held() {
        assert_eq!(verified(Some("2.1.330")).map(|v| v.version), Ok("2.1.330"));
        let refused = verified(Some("2.1.333")).expect_err("not verified");
        assert!(refused.contains("2.1.333") && refused.contains("not been verified"), "{refused}");
        assert!(verified(None).is_err());
        for entry in VERIFIED_CLAUDE_CODE {
            assert!(entry.builtin_plugins.iter().all(|p| p.ends_with("@builtin")), "{entry:?}");
        }
    }

    /// What 2.1.330 answered to `get_context_usage` and `mcp_status` before any prompt, under
    /// `confined_args` (the per-cell grid left out).
    fn recorded_usage() -> (serde_json::Value, serde_json::Value) {
        (
            serde_json::json!({
                "categories": [
                    { "id": "system_prompt", "tokens": 2480 }, { "id": "messages", "tokens": 10 },
                    { "id": "autocompact_buffer", "tokens": 33000 }, { "id": "free_space", "tokens": 964510 },
                ],
                "model": "claude-haiku-5-5", "memoryFiles": [],
                "mcpTools": [{ "name": format!("mcp__{ALIAS}__ping"), "serverName": ALIAS, "tokens": 0, "isLoaded": false }],
                "mcpInstructions": [], "agents": [],
            }),
            serde_json::json!({ "mcpServers": [{ "name": ALIAS, "status": "connected", "tools": [{ "name": "ping" }] }] }),
        )
    }

    /// The check before any prompt: the recorded clean answers pass; built-in tools, memory files,
    /// agents, skills, slash commands, a part of the context it does not know, another server, and
    /// a missing field each fail it.
    #[test]
    fn a_confined_child_says_before_any_prompt_that_it_loaded_nothing_of_its_own() {
        let (usage, mcp) = recorded_usage();
        assert_eq!(loaded_problem(&usage, &mcp, Some(ALIAS)), None);
        let with = |path: &str, value: serde_json::Value| {
            let mut usage = usage.clone();
            usage[path] = value;
            loaded_problem(&usage, &mcp, Some(ALIAS))
        };
        let parts = |extra: &str| serde_json::json!([{ "id": "system_prompt" }, { "id": extra }]);
        for (path, value) in [
            ("categories", parts("system_tools")),
            ("categories", parts("system_tools_deferred")),
            ("categories", parts("memory_files")),
            ("categories", parts("custom_agents")),
            ("categories", parts("skills")),
            ("categories", parts("something_new")),
            ("categories", serde_json::Value::Null),
            ("memoryFiles", serde_json::json!([{ "path": "/Users/me/.claude/CLAUDE.md" }])),
            ("memoryFiles", serde_json::Value::Null),
            ("mcpTools", serde_json::json!([{ "name": "mcp__github__create_issue" }])),
            ("mcpTools", serde_json::Value::Null),
            ("agents", serde_json::json!([{ "agentType": "mine" }])),
            ("agents", serde_json::json!("mine")),
            ("skills", serde_json::json!({ "totalSkills": 3 })),
            ("skills", serde_json::json!({})),
            ("slashCommands", serde_json::json!({ "totalCommands": 1 })),
        ] {
            assert!(with(path, value.clone()).is_some(), "{path} = {value}");
        }
        assert_eq!(with("skills", serde_json::json!({ "totalSkills": 0 })), None);
        let foreign = serde_json::json!({ "mcpServers": [{ "name": ALIAS }, { "name": "github", "status": "pending" }] });
        assert!(loaded_problem(&usage, &foreign, Some(ALIAS)).is_some());
        assert!(loaded_problem(&usage, &serde_json::json!({}), Some(ALIAS)).is_some());
    }

    /// A launch held to the app's tools turns the person's things off by allow-list (no tool named
    /// means none), and never by naming what to deny.
    #[test]
    fn a_confined_launch_removes_the_runners_own_things_by_allow_list() {
        let args = confined_args();
        assert_eq!(args, ["--restricted", "--tools", "", "--strict-mcp-config", "--disable-slash-commands"]);
        assert!(!args.iter().any(|a| a.contains("disallowed") || a.contains("Disallowed")), "a deny-list: {args:?}");
        assert!(confinable(RunPath::Resident(Protocol::StreamJson)));
        assert!(confinable(RunPath::OneShot(OneShotKind::Http(super::super::providers::Dialect::Anthropic))));
        for path in [RunPath::Resident(Protocol::Acp), RunPath::Resident(Protocol::AppServer), RunPath::OneShot(OneShotKind::Cli)] {
            assert!(!confinable(path), "{path:?}");
        }
    }

    /// P2 verify P-4. A launch with no mode — none asked, or one the page no longer holds and the
    /// core clamped to `""` — names claude's safe mode rather than leaving the flag out, which would
    /// start the CLI in the user's own `defaultMode` (possibly `acceptEdits` or `bypassPermissions`).
    /// codex already names its policy on every thread and turn; ACP agents name their own modes and
    /// take none at launch.
    #[test]
    fn a_launch_with_no_mode_names_the_safe_mode() {
        for mode in [None, Some("")] {
            let args = launch_args(Protocol::StreamJson, "claude", "m", None, mode, None, None, false, false, None);
            let named = args.iter().position(|a| a == "--permission-mode").map(|i| args[i + 1].as_str());
            assert_eq!(named, Some("default"), "{mode:?}: {args:?}");
        }
        let args = launch_args(Protocol::StreamJson, "claude", "m", None, Some("plan"), None, None, false, false, None);
        let named = args.iter().position(|a| a == "--permission-mode").map(|i| args[i + 1].as_str());
        assert_eq!(named, Some("plan"), "a mode the page holds is passed as it is");
        assert_eq!(codex::thread_start("/w", "m", "", None)["params"]["approvalPolicy"], "on-request");
        assert_eq!(codex::turn_start(5, "t", "x", "", None)["params"]["approvalPolicy"], "on-request");
    }

    /// P2 verify P-5. An elevation is this computer's to grant and ends with the app run at the
    /// latest, so a "항상 허용" answer may reach no further than this conversation's CLI session. claude's rules are kept to
    /// `destination: session` (`always_allow_is_kept_to_this_session`); codex's only always-option is
    /// `acceptForSession`, codex's own session scope; an ACP `allow_always` is the agent's to
    /// interpret (it may write its settings), so it goes as the offered `allow_once` instead, and as
    /// a cancel when no allow-once is offered.
    #[test]
    fn an_always_answer_reaches_no_further_than_this_session() {
        let id = serde_json::json!("req-9");
        let acp = serde_json::json!({ "options": [
            { "optionId": "proceed_always_and_save", "kind": "allow_always" },
            { "optionId": "proceed_once", "kind": "allow_once" },
            { "optionId": "cancel", "kind": "reject_once" },
        ] });
        let reply = permission_reply(Protocol::Acp, &id, Some(&acp), "proceed_always_and_save", Decision::Allow, None);
        assert_eq!(reply["result"]["outcome"]["optionId"], "proceed_once", "{reply}");
        let reply = permission_reply(Protocol::Acp, &id, Some(&acp), "proceed_once", Decision::Allow, None);
        assert_eq!(reply["result"]["outcome"]["optionId"], "proceed_once", "{reply}");
        let always_only = serde_json::json!({ "options": [
            { "optionId": "allow_always", "kind": "allow_always" },
            { "optionId": "reject", "kind": "reject_once" },
        ] });
        let reply = permission_reply(Protocol::Acp, &id, Some(&always_only), "allow_always", Decision::Allow, None);
        assert_eq!(reply["result"]["outcome"]["outcome"], "cancelled", "{reply}");
        assert!(reply["result"]["outcome"].get("optionId").is_none(), "{reply}");

        // codex: the always-option it offers is its session scope, and nothing broader is offered.
        let offered = codex::approval_options(&serde_json::json!({}));
        let always: Vec<&str> = offered
            .as_array()
            .into_iter()
            .flatten()
            .filter(|o| o["kind"] == "allow_always")
            .filter_map(|o| o["optionId"].as_str())
            .collect();
        assert_eq!(always, vec!["acceptForSession"]);
        let listed = codex::approval_options(&serde_json::json!({
            "availableDecisions": ["accept", "acceptForSession", { "acceptWithExecpolicyAmendment": {} }, "decline"],
        }));
        assert!(!listed.to_string().contains("Execpolicy"), "a persistent amendment is never offered: {listed}");
        let codex_pending = serde_json::json!({ "options": offered });
        let reply = permission_reply(Protocol::AppServer, &id, Some(&codex_pending), "acceptForSession", Decision::Allow, None);
        assert_eq!(reply["result"]["decision"], "acceptForSession");
    }

    /// Plan P4 §8.2 (rule 1, §1.7). The runtime answers a CLI's own prompt only for this launch's
    /// server and only for a tool the gate lists now; every other shape is raised as before.
    #[tokio::test]
    async fn the_runtime_answers_only_its_own_listed_tool() {
        use crate::runtime::origins::{ensure_origin, TrustKind, BUNDLED_ORIGIN};
        use crate::runtime::toolhost::{gate::ToolGate, FakeToolHost, ToolHost};
        let ctx = Arc::new(InMemoryRuntimeContext::new());
        ensure_origin(ctx.as_ref(), BUNDLED_ORIGIN, TrustKind::Bundled, "Ari").unwrap();
        crate::runtime::turns::create(ctx.as_ref(), &crate::runtime::turns::ConversationRow {
            deployment_id: BUNDLED_ORIGIN.into(), conversation_id: "conv_s".into(), run_path: "resident".into(), revision: 1, generation: 1,
        })
        .unwrap();
        crate::runtime::conversations::set_session_id(ctx.as_ref(), BUNDLED_ORIGIN, "conv_s", "s1").unwrap();
        let schema = serde_json::json!({ "type": "object", "additionalProperties": false });
        let host = FakeToolHost::new(vec![FakeToolHost::tool("add_item", true, schema)]);
        ctx.set_tool_host(BUNDLED_ORIGIN, Some(host as Arc<dyn ToolHost>));
        let shared: SharedRuntime = ctx.clone();

        let store = store_with(vec![session_on(BUNDLED_ORIGIN, "s1")]).await;
        let key = SessionKey::new(BUNDLED_ORIGIN, "s1");
        let alias = "ari-1a2b3c4d";
        store.inner.lock().await.get_mut(&key).unwrap().mcp_alias = Some(alias.into());
        let asks = |tool: &str| serde_json::json!({ "toolName": tool, "input": {} });

        // No gate wired: nothing is answered by the runtime.
        assert!(!asks_about_own_tool(shared.as_ref(), &store, &key, &asks("mcp__ari-1a2b3c4d__add_item")).await);
        store.set_tool_gate(Arc::new(ToolGate::new(shared.clone(), Arc::new(crate::runtime::permissions::Elevations::new()))));
        assert!(asks_about_own_tool(shared.as_ref(), &store, &key, &asks("mcp__ari-1a2b3c4d__add_item")).await);
        for other in [
            "mcp__ari-1a2b3c4d__x__y",
            "mcp__ari-1a2b3c4d__not_listed",
            "mcp__ari-1a2b3c4d__add_item__x",
            "mcp__ari-1a2b3c4dx__add_item",
            "mcp__ari-1a2b3c4d__x__add_item",
            "mcp__other__add_item",
            "mcp__ari-00000000__add_item",
            "ari-1a2b3c4d/add_item",
            "add_item",
            "Bash",
        ] {
            assert!(!asks_about_own_tool(shared.as_ref(), &store, &key, &asks(other)).await, "{other}");
            assert_eq!(crate::runtime::permissions::gate_for(&asks(other)), crate::runtime::permissions::Gate::Elevated, "{other}");
        }
        // The same session with no alias (MCP off): nothing.
        store.inner.lock().await.get_mut(&key).unwrap().mcp_alias = None;
        assert!(!asks_about_own_tool(shared.as_ref(), &store, &key, &asks("mcp__ari-1a2b3c4d__add_item")).await);
    }

    /// The alias is the fork's brand slug and sixteen hex digits, new at every launch, and it is what
    /// the configs name the server — no fixed product name.
    #[test]
    fn the_server_alias_is_the_brands_and_new_each_launch() {
        let (a, b) = (mcp::server_alias(), mcp::server_alias());
        assert_ne!(a, b);
        let hex = a.strip_prefix(concat!(env!("BRAND_SLUG"), "-")).expect("brand slug first");
        assert!(hex.len() == 16 && hex.chars().all(|c| c.is_ascii_hexdigit()), "{a}");
        let server = mcp::ServerEntry { alias: a.clone(), url: "http://127.0.0.1:1/mcp/c".into() };
        assert_eq!(mcp::claude_config(&server)["mcpServers"][&a]["url"], "http://127.0.0.1:1/mcp/c");
        assert_eq!(mcp::acp_entry(&server)["name"], a.as_str());
    }
}
