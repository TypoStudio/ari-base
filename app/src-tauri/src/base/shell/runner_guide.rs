//! The runner guide, the setup window: a small window of its own that says what an AI agent is for
//! and sets one up — the app's built-in model (`crate::localmodel`, its card first), what this
//! computer already has with one press (`crate::agent_setup`), or Claude Code and its sign-in —
//! while this computer has no runner the app can hold a conversation through. The settings window
//! opens it again on request ("Set up an AI agent…").
//!
//! It is the template's, not the app's: the app's main window (the sample, or a fork's own screen)
//! carries nothing of it. It opens in front of the main window at a launch that finds no usable
//! runner, and when the agent window is asked for a conversation with none (`open_app_window`). One
//! at a time — it is one labelled window — and closing it closes it.
//!
//! Its page holds [`crate::command_names::RUNNER_GUIDE`], [`crate::command_names::LOCALMODEL_GUIDE`],
//! [`crate::command_names::APP_NAV`] and [`crate::command_names::UI_BOOT`] and nothing else: not the
//! agent connection. So "usable" is answered by the app (`agent_setup::commands::setup_status`), from
//! the stored runners and a probe of this computer, by the same rule the agent window applies to
//! `runners.list` and `runners.probe` (`useNoRunner` in the screens).
//!
//! It also sets up Claude Code for a person who has none ([`super::claude_code_setup`]): the AI
//! apps people already have (Claude Desktop, Windows' Copilot) are chat apps no other program can
//! hand a conversation to, so the guide offers the agent they can sign in to with the same account.

use tauri::{AppHandle, Manager};

use super::app_windows::{self, AppWindow};
use super::claude_code_setup::{self, ClaudeCodeView};
use crate::runtime::probe::{self, Candidate};
use crate::runtime::runners::{self, Runner};

/// The window, and the one page whose document may call `command_names::RUNNER_GUIDE`.
pub const LABEL: &str = "guide";
pub const PAGE: &str = "/guide.html";

/// Whether `runner` can be used without asking the probe: an HTTP runner (probing finds only the
/// presets on their usual ports, so one added by address and key is not something it could vouch
/// for or against) and a CLI runner with no session protocol, which runs one child per prompt and is
/// likewise taken on trust. A CLI runner with a session protocol needs its program found.
fn usable_unprobed(runner: &Runner) -> bool {
    match runner {
        Runner::Http(_) => true,
        Runner::Cli(_) => crate::runtime::sessions::session_protocol(runner).is_none(),
    }
}

/// Whether any of `runners` is usable, given what probing found.
pub fn any_usable(runners: &[Runner], found: &[Candidate]) -> bool {
    runners.iter().any(|runner| {
        usable_unprobed(runner)
            || matches!(runner, Runner::Cli(cli)
                if found.iter().any(|c| matches!(c, Candidate::Cli(f) if f.r#type == cli.r#type)))
    })
}

async fn stored_runners(app: &AppHandle) -> Result<Vec<Runner>, String> {
    let runtime = app
        .try_state::<crate::runtime::SharedRuntime>()
        .map(|state| std::sync::Arc::clone(state.inner()))
        .ok_or_else(|| "unavailable".to_string())?;
    runners::load(runtime.as_ref()).await
}

/// At a launch that shows the app's main window: opens the guide in front of it when no runner is
/// usable. Nothing when the runners cannot be read — the guide would be wrong as often as right.
pub fn at_launch(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let Ok(stored) = stored_runners(&app).await else { return };
        // Probing runs each found program's `--version`; most setups are decided without it.
        let usable = stored.iter().any(usable_unprobed) || {
            !stored.is_empty() && any_usable(&stored, &probe::probe_all().await)
        };
        if !usable {
            app_windows::open(&app, AppWindow::Guide, None);
        }
    });
}

/// Whether probing found the Claude Code CLI (what the setup window says of it).
pub fn has_claude_code(found: &[Candidate]) -> bool {
    found.iter().any(|c| matches!(c, Candidate::Cli(f) if f.r#type == "claude"))
}

/// Runs Claude Code's own installer (`claude_code_setup::install`) and answers what the guide shows
/// of it after. What runs is fixed in Rust; the page sends nothing. An error is a code the page
/// words (`claude_code_setup::codes`).
#[tauri::command]
pub async fn runner_guide_install_claude_code() -> Result<ClaudeCodeView, String> {
    claude_code_setup::install().await.map_err(String::from)
}

/// Opens a terminal window with Claude Code's own sign-in for the person to finish there.
#[tauri::command]
pub async fn runner_guide_sign_in_claude_code() -> Result<(), String> {
    claude_code_setup::open_sign_in().await.map_err(String::from)
}

/// Closes the guide: its 나중에 button, and once an agent is set up. Acts on the
/// guide window alone, whoever asks — and only its page may (`command_names::RUNNER_GUIDE`).
#[tauri::command]
pub fn runner_guide_close(app: AppHandle) {
    if let Some(window) = app.get_webview_window(LABEL) {
        let _ = window.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::probe::{CliCandidate, HttpCandidate};
    use crate::runtime::runners::{CliRunner, HttpRunner};

    fn cli(kind: &str) -> Runner {
        Runner::Cli(CliRunner { r#type: kind.into(), name: kind.into(), ..Default::default() })
    }
    fn http(kind: &str) -> Runner {
        Runner::Http(HttpRunner { r#type: kind.into(), name: kind.into(), base_url: "http://127.0.0.1:9/v1".into(), ..Default::default() })
    }
    fn found_cli(kind: &str) -> Candidate {
        Candidate::Cli(CliCandidate { r#type: kind.into(), display_name: kind.into(), binary_path: "/bin/x".into(), version_output: None })
    }
    fn found_http(name: &str, needs_key: bool) -> Candidate {
        Candidate::Http(HttpCandidate {
            r#type: "openai-compat".into(),
            display_name: name.into(),
            base_url: "http://127.0.0.1:8317/v1".into(),
            models: vec![],
            needs_key,
        })
    }

    /// The agent window's rule (`useNoRunner`): nothing stored is nothing usable, whatever is found;
    /// a resident CLI needs its program found; HTTP and one-shot CLI runners are taken on trust.
    #[test]
    fn a_runner_is_usable_by_the_agent_windows_rule() {
        assert!(!any_usable(&[], &[found_cli("claude"), found_http("Ollama", false)]));
        assert!(!any_usable(&[cli("claude")], &[]));
        assert!(!any_usable(&[cli("claude")], &[found_cli("codex")]));
        assert!(any_usable(&[cli("claude")], &[found_cli("claude")]));
        assert!(any_usable(&[cli("codex"), cli("claude")], &[found_cli("claude")]));
        assert!(any_usable(&[http("ollama")], &[]));
        assert!(any_usable(&[cli("aider")], &[]), "a one-shot CLI");
        assert!(!any_usable(&[cli("claude")], &[found_http("claude", false)]), "a CLI is found as a CLI");
    }

    #[test]
    fn claude_code_is_found_only_as_the_claude_cli() {
        assert!(has_claude_code(&[found_http("Ollama", false), found_cli("claude")]));
        assert!(!has_claude_code(&[found_cli("codex"), found_http("claude", false)]));
        assert!(!has_claude_code(&[]));
    }

    #[test]
    fn the_guide_is_an_app_window_on_its_own_bundled_page() {
        assert_eq!(AppWindow::from_label(LABEL), Some(AppWindow::Guide));
        assert!(!AppWindow::Guide.is_main(), "it does not keep the app in the Dock by itself");
        assert!(crate::ui_update::pages().iter().any(|p| p == PAGE));
    }
}
