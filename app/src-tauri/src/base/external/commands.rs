//! The settings window's commands for agents on this computer (`command_names::EXTERNAL_AGENTS`,
//! that window's alone): whether the app lets them use its tools, and putting the app into each of
//! them or taking it out again (`register`). `window_login::passes_gate` answers them only while the
//! settings window's committed document is the bundled `settings.html` and the caller is local: they
//! run another program's CLI and edit another program's settings, and the press in that window is
//! the person's consent to it.
//!
//! Each answers the whole view after it, so the page never keeps a status of its own.

use std::sync::Arc;

use serde::Serialize;
use tauri::{AppHandle, Manager};

use super::register::{self, Agent, Refusal, Shim, Status, ThisComputer};
use crate::commands_settings::IpcError;
use crate::runtime::SharedRuntime;

/// The codes these commands fail with (`IpcError::code`). The window words each; `message` goes to
/// the log.
pub mod codes {
    /// The page named an agent this build does not know.
    pub const UNKNOWN_AGENT: &str = "UNKNOWN_AGENT";
    /// Registering while the setting is off: turn it on first.
    pub const EXTERNAL_OFF: &str = "EXTERNAL_OFF";
    /// The agent is not on this computer (any more).
    pub const AGENT_NOT_INSTALLED: &str = "AGENT_NOT_INSTALLED";
    /// Claude Desktop's settings file is not valid JSON, so it was left as it is.
    pub const AGENT_CONFIG_INVALID: &str = "AGENT_CONFIG_INVALID";
    /// The agent's CLI took too long.
    pub const AGENT_TIMED_OUT: &str = "AGENT_TIMED_OUT";
    /// The agent's CLI failed, or its settings do not show the change.
    pub const AGENT_FAILED: &str = "AGENT_FAILED";
    /// Anything else; the log has the detail.
    pub const FAILED: &str = "FAILED";
}

/// One agent's row.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentView {
    /// `claude-code`, `codex`, `gemini` or `claude-desktop` — what `register` and `unregister` take.
    pub agent: &'static str,
    /// The vendor's product name.
    pub name: &'static str,
    pub status: Status,
}

/// What the settings window's card shows. No path.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalAgentsView {
    /// The setting: agents on this computer may use the app's tools.
    pub enabled: bool,
    /// Every agent the app knows, in the window's order; the page hides the ones not installed.
    pub agents: Vec<AgentView>,
}

fn failed(detail: impl std::fmt::Display) -> IpcError {
    IpcError::new(codes::FAILED, detail.to_string())
}

fn runtime_of(app: &AppHandle) -> Result<SharedRuntime, IpcError> {
    app.try_state::<SharedRuntime>()
        .map(|s| Arc::clone(s.inner()))
        .ok_or_else(|| failed("runtime unavailable"))
}

fn computer() -> Result<ThisComputer, IpcError> {
    ThisComputer::new().ok_or_else(|| failed("no home folder"))
}

fn agent_of(key: &str) -> Result<Agent, IpcError> {
    Agent::from_key(key).ok_or_else(|| IpcError::new(codes::UNKNOWN_AGENT, key.to_string()))
}

impl From<Refusal> for IpcError {
    fn from(refusal: Refusal) -> Self {
        match refusal {
            Refusal::NotInstalled => IpcError::new(codes::AGENT_NOT_INSTALLED, String::new()),
            Refusal::ConfigInvalid(detail) => IpcError::new(codes::AGENT_CONFIG_INVALID, detail),
            Refusal::TimedOut => IpcError::new(codes::AGENT_TIMED_OUT, String::new()),
            Refusal::Failed(detail) => IpcError::new(codes::AGENT_FAILED, detail),
        }
    }
}

/// One change at a time, app-wide: two presses (or a press and the update at start) must not run
/// two CLIs on the same settings file, or edit Claude Desktop's file twice from the same old copy.
pub(super) fn changing() -> &'static tokio::sync::Mutex<()> {
    static LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

async fn view(app: &AppHandle) -> Result<ExternalAgentsView, IpcError> {
    let ctx = runtime_of(app)?;
    let computer = computer()?;
    let shim = Shim::of_this_app().map_err(failed)?;
    let agents = register::statuses(&computer, &super::server_name(), &shim)
        .await
        .into_iter()
        .map(|(agent, status)| AgentView { agent: agent.key(), name: agent.display_name(), status })
        .collect();
    Ok(ExternalAgentsView { enabled: super::enabled(ctx.as_ref()), agents })
}

/// The card: the setting and every agent's status.
#[tauri::command]
pub async fn external_agents_status(app: AppHandle) -> Result<ExternalAgentsView, IpcError> {
    view(&app).await
}

/// The switch. Turning it off leaves every registration in place: an agent that asks is then told,
/// in its own window, to turn it on again here.
#[tauri::command]
pub async fn external_agents_set_enabled(app: AppHandle, on: bool) -> Result<ExternalAgentsView, IpcError> {
    super::set_enabled(&app, on).map_err(failed)?;
    eprintln!("[external] 이 컴퓨터의 에이전트가 앱의 도구를 {}", if on { "쓸 수 있게 했습니다" } else { "쓰지 못하게 했습니다" });
    view(&app).await
}

/// "Register" and "Update": puts this executable into `agent`'s settings under the app's name. Only
/// while the setting is on.
#[tauri::command]
pub async fn external_agents_register(app: AppHandle, agent: String) -> Result<ExternalAgentsView, IpcError> {
    let agent = agent_of(&agent)?;
    if !super::enabled(runtime_of(&app)?.as_ref()) {
        return Err(IpcError::new(codes::EXTERNAL_OFF, String::new()));
    }
    {
        let _one = changing().lock().await;
        let shim = Shim::of_this_app().map_err(failed)?;
        register::register(&computer()?, agent, &super::server_name(), &shim).await?;
        eprintln!("[external] {} 에 등록했습니다", agent.display_name());
    }
    view(&app).await
}

/// "Remove": takes the app's entry out of `agent`'s settings, whatever command it has. Also while
/// the setting is off, so a registration can always be taken back.
#[tauri::command]
pub async fn external_agents_unregister(app: AppHandle, agent: String) -> Result<ExternalAgentsView, IpcError> {
    let agent = agent_of(&agent)?;
    {
        let _one = changing().lock().await;
        let shim = Shim::of_this_app().map_err(failed)?;
        register::unregister(&computer()?, agent, &super::server_name(), &shim).await?;
        eprintln!("[external] {} 에서 뺐습니다", agent.display_name());
    }
    view(&app).await
}
