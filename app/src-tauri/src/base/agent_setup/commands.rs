//! The setup window's commands (`command_names::RUNNER_GUIDE`, the guide window's alone). The
//! built-in model's own state, download and pause are the module's commands, granted to the same
//! window (`command_names::LOCALMODEL_GUIDE`); progress is read by asking `localmodel_status` again.

use std::sync::Arc;

use serde::Serialize;
use tauri::{AppHandle, Manager};
use tauri_plugin_opener::OpenerExt;

use super::{codes, error, failed, Offer};
use crate::commands_settings::IpcError;
use crate::runtime::{probe, runners, SharedRuntime};
use crate::shell::claude_code_setup::{self, ClaudeCodeView};
use crate::shell::runner_guide;

/// The vendor's own page on installing Claude Code (its system requirements, the plans it needs).
pub const CLAUDE_CODE_INSTALL_PAGE: &str = "https://code.claude.com/docs/en/setup";

fn runtime_of(app: &AppHandle) -> Result<SharedRuntime, IpcError> {
    app.try_state::<SharedRuntime>()
        .map(|s| Arc::clone(s.inner()))
        .ok_or_else(|| failed("runtime unavailable"))
}

/// What the setup window shows. No path, no address.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupStatus {
    /// Some runner can hold a conversation now (`runner_guide::any_usable`) — the built-in model's
    /// record, once one is selected, among them.
    pub usable: bool,
    pub offers: Vec<Offer>,
    /// Claude Code is on this computer (then it is among `offers`).
    pub claude_code_found: bool,
    /// What the window shows of Claude Code's install and sign-in (`shell::claude_code_setup`).
    pub claude_code: ClaudeCodeView,
}

/// What the setup window shows: what is usable and what was found.
#[tauri::command]
pub async fn setup_status(app: AppHandle) -> Result<SetupStatus, IpcError> {
    let ctx = runtime_of(&app)?;
    let stored = runners::load(ctx.as_ref()).await.map_err(failed)?;
    let found = probe::probe_all().await;
    let claude_code_found = runner_guide::has_claude_code(&found);
    Ok(SetupStatus {
        usable: runner_guide::any_usable(&stored, &found),
        offers: super::offers(&found, &stored),
        claude_code_found,
        claude_code: claude_code_setup::view(claude_code_found),
    })
}

/// "Use this": what detection finds now under `key` — probed again here, never taken from the page.
#[tauri::command]
pub async fn setup_use_found(app: AppHandle, key: String) -> Result<(), IpcError> {
    let ctx = runtime_of(&app)?;
    let found = probe::probe_all().await;
    super::use_found(&ctx, &key, &found).await.map(|_| ())
}

/// The built-in model's card: its selected model becomes the default for conversations.
#[tauri::command]
pub async fn setup_use_built_in(app: AppHandle) -> Result<(), IpcError> {
    let ctx = runtime_of(&app)?;
    super::use_built_in(ctx.as_ref()).await.map(|_| ())
}

/// Opens a vendor's install page in the browser. The page names which; the address is this
/// build's.
#[tauri::command]
pub fn setup_open_install_page(app: AppHandle, page: String) -> Result<(), IpcError> {
    let url = match page.as_str() {
        "claude-code" => CLAUDE_CODE_INSTALL_PAGE,
        _ => return Err(error(codes::NOT_FOUND, page)),
    };
    app.opener().open_url(url, None::<&str>).map_err(failed)
}
