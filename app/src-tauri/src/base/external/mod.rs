//! Agents on this computer that the app did not launch — Claude Code, Codex CLI, Gemini CLI,
//! Claude Desktop — use the feature's tools (the in-app tool host, `feature::AppFeature::tools`)
//! over MCP.
//!
//! **Off by default.** One app preference (`settings.json` `externalAgents.enabled`, plain: it is a
//! choice, not a secret) turns it on from the settings window. While it is on, each run of the app:
//!
//! 1. opens an **external grant** on the MCP proxy (`runtime::mcp_proxy`) — loopback only, with the
//!    proxy's Origin and Host checks, a fresh random capability per run, bound to no session — and
//!    writes its URL and the app's pid to `endpoint.json` ([`endpoint`]);
//! 2. gives the origin [`EXTERNAL_ORIGIN`] the in-app host (`runtime::tauri_ctx::host_for`) — the
//!    feature's tools and nothing else: no standalone tools, no conversations, no folders, no
//!    runners;
//! 3. asks once in this computer's confirmation window, at the first `tools/list` or `tools/call`,
//!    whether agents on this computer may use the tools until the app quits (`mcp_proxy`), and
//!    approves **every write** there too — inside the one gate (`toolhost::gate`, `approve_here`),
//!    since there is no conversation to hold a permission box.
//!
//! An agent is pointed at the app's own binary in stdio mode ([`shim_invocation`], `--mcp`), which
//! carries its messages to that URL ([`shim`]). Registering the server in each agent's config is
//! the settings window's ([`register`]); a start of the app only brings an entry that points at
//! another copy up to date ([`start`]), and says so with a notice when it cannot.
//!
//! The base never names the feature here: the tools are whatever `AppFeature::tools` lists.

pub mod endpoint;
pub mod shim;
/// The settings window's commands.
pub mod commands;
/// Each agent's MCP config: find, read, add, remove.
pub mod register;

use std::path::PathBuf;

use tauri::{AppHandle, Manager};

use crate::runtime::context::AppFile;
use crate::runtime::{RuntimeContext, SharedRuntime};

/// The origin external agents' calls are filed under. Not T1 or T2: an `app://` origin no page can
/// have (`origins::canonical_origin` refuses the scheme), given the in-app host only while the
/// preference is on.
pub const EXTERNAL_ORIGIN: &str = "app://external-agents";

/// The argument that makes the app's binary the shim instead of the app (`lib.rs` `run`, before
/// Tauri starts).
pub const SHIM_ARG: &str = "--mcp";

/// The preference's place in `settings.json`: a top-level key of its own, beside `startup`,
/// `device` and `session`, which other modules own.
const SETTINGS_KEY: &str = "externalAgents";
const ENABLED_KEY: &str = "enabled";

/// Whether the preference is on. Read from the settings file at every call — the tool host asks at
/// every `tools/list` and `tools/call` — so turning it off takes the tools away from the next
/// request even before the endpoint closes. A missing or unreadable file is off.
///
/// Takes the runtime context rather than an `AppHandle` because its caller is the context itself
/// (`TauriRuntimeContext::tool_host`), and so a test context answers the same way.
pub fn enabled(ctx: &dyn RuntimeContext) -> bool {
    std::fs::read_to_string(ctx.app_file(AppFile::Settings))
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|v| v.get(SETTINGS_KEY)?.get(ENABLED_KEY)?.as_bool())
        .unwrap_or(false)
}

/// Saves the preference, keeping every other key of `settings.json` as it was. Write-then-rename,
/// as every writer of that file does.
pub(crate) fn store_enabled(ctx: &dyn RuntimeContext, on: bool) -> Result<(), String> {
    let path = ctx.app_file(AppFile::Settings);
    let fail = |e: &dyn std::fmt::Display| format!("설정을 저장하지 못했습니다: {e}");
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| fail(&e))?;
    }
    let mut root = std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .filter(serde_json::Value::is_object)
        .unwrap_or_else(|| serde_json::json!({}));
    root[SETTINGS_KEY] = serde_json::json!({ ENABLED_KEY: on });
    let text = serde_json::to_string_pretty(&root).map_err(|e| fail(&e))?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, text.as_bytes())
        .and_then(|()| std::fs::rename(&tmp, &path))
        .map_err(|e| fail(&e))
}

/// Turns the preference on or off and opens or closes the endpoint to match: on registers the
/// external grant and writes `endpoint.json`; off releases the grant — a pending call or question
/// on it ends unanswered — and removes the file, so the shim says the feature is off.
///
/// Turning it on when the endpoint could not open leaves the preference off and says why.
pub fn set_enabled(app: &AppHandle, on: bool) -> Result<(), String> {
    let ctx = runtime(app)?;
    store_enabled(ctx.as_ref(), on)?;
    if !on {
        return close(app);
    }
    open(app, &ctx).inspect_err(|_| {
        let _ = store_enabled(ctx.as_ref(), false);
    })
}

/// At app setup, after the command core is attached: opens the endpoint when the preference is on.
/// When it is off, a file a crashed run left is removed, so the shim never offers a dead URL as
/// though the feature were on.
///
/// With the preference on, the agents' registrations are also brought up to date in the background
/// ([`update_registrations`]). What the app cannot fix by itself — the endpoint did not open, an
/// update failed — becomes a notice (`shell::notice`): the person is told to look at the settings.
pub fn start(app: &AppHandle) {
    let Ok(ctx) = runtime(app) else { return };
    let on = enabled(ctx.as_ref());
    let opened = if on { open(app, &ctx) } else { close(app) };
    if let Err(e) = opened {
        eprintln!("[relay] external agents endpoint: {e}");
        if on {
            notice(
                app,
                "endpoint",
                (
                    "이 컴퓨터의 에이전트에 앱의 기능을 열지 못했습니다.",
                    "Could not open the app's features to the agents on this computer.",
                ),
            );
        }
    }
    if on {
        let app = app.clone();
        tauri::async_runtime::spawn(async move { update_registrations(&app).await });
    }
}

/// Each agent whose entry points at another copy of the app is registered again with this one, as
/// `register::at_start` decides: always when that copy is gone, and in a release build also when
/// it is still there (the running copy wins). One at a time with the settings window's presses.
async fn update_registrations(app: &AppHandle) {
    let (Some(computer), Ok(shim)) = (register::ThisComputer::new(), register::Shim::of_this_app()) else { return };
    let updated = {
        let _one = commands::changing().lock().await;
        register::update_at_start(&computer, &server_name(), &shim, cfg!(debug_assertions)).await
    };
    for register::Updated { agent, result } in updated {
        if result.is_err() {
            let name = agent.display_name();
            notice(
                app,
                agent.key(),
                (
                    &format!("{name}에 등록된 앱의 연결을 수정하지 못했습니다."),
                    &format!("Could not update the app's entry in {name}."),
                ),
            );
        }
    }
}

/// A notice that the settings' "AI 에이전트" section needs the person, once per `key` per run.
fn notice(app: &AppHandle, key: &str, what: (&str, &str)) {
    crate::shell::notice::settings_need_you(app, &format!("external-agents/{key}"), what, crate::shell::notice::Section::Agents);
}

/// The MCP server's name in each agent's config: `brand.json` `slug`.
pub fn server_name() -> String {
    env!("BRAND_SLUG").to_string()
}

/// What an agent's config runs: this binary, by its canonical path, with [`SHIM_ARG`].
pub fn shim_invocation() -> Result<(PathBuf, Vec<String>), String> {
    let exe = std::env::current_exe()
        .and_then(|exe| exe.canonicalize())
        .map_err(|e| format!("앱의 실행 파일을 찾지 못했습니다: {e}"))?;
    Ok((exe, vec![SHIM_ARG.to_string()]))
}

fn runtime(app: &AppHandle) -> Result<SharedRuntime, String> {
    app.try_state::<SharedRuntime>()
        .map(|state| state.inner().clone())
        .ok_or_else(|| "앱이 아직 준비되지 않았습니다".to_string())
}

fn endpoint_file(app: &AppHandle) -> Result<PathBuf, String> {
    app.path()
        .app_data_dir()
        .map(|dir| endpoint::file_in(&dir))
        .map_err(|e| format!("앱 데이터 폴더를 찾지 못했습니다: {e}"))
}

/// The external grant, kept if one is open (a shim holding its URL keeps working), and the file.
fn open(app: &AppHandle, ctx: &SharedRuntime) -> Result<(), String> {
    let url = match crate::runtime::mcp_proxy::external_url() {
        Some(url) => url,
        None => {
            // The command core's gate: the one every conversation's tools go through.
            let gate = app
                .try_state::<std::sync::Arc<crate::runtime::commands::RuntimeBackend>>()
                .and_then(|backend| backend.sessions().tool_gate())
                .ok_or_else(|| "도구 관문이 준비되지 않았습니다".to_string())?;
            crate::runtime::mcp_proxy::register_external(ctx, gate)?
        }
    };
    let file = endpoint_file(app)?;
    endpoint::write(&file, &endpoint::Endpoint { url, pid: std::process::id() }).map_err(|e| {
        crate::runtime::mcp_proxy::release_external();
        format!("{}: {e}", file.display())
    })
}

fn close(app: &AppHandle) -> Result<(), String> {
    crate::runtime::mcp_proxy::release_external();
    let file = endpoint_file(app)?;
    endpoint::remove(&file).map_err(|e| format!("{}: {e}", file.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::test_ctx::InMemoryRuntimeContext;

    /// Off until turned on; a plain key of `settings.json` that keeps every other key; an unreadable
    /// file is off.
    #[test]
    fn the_preference_is_off_until_turned_on_and_keeps_the_other_settings() {
        let ctx = InMemoryRuntimeContext::new();
        assert!(!enabled(&ctx), "no file");
        let path = ctx.app_file(AppFile::Settings);
        std::fs::write(&path, r#"{"session":{"idleTimeoutMin":30},"device":{"name":"x"}}"#).unwrap();
        assert!(!enabled(&ctx), "no key");
        store_enabled(&ctx, true).unwrap();
        assert!(enabled(&ctx));
        let file: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(file["externalAgents"], serde_json::json!({ "enabled": true }));
        assert_eq!(file["session"]["idleTimeoutMin"], 30);
        assert_eq!(file["device"]["name"], "x");
        store_enabled(&ctx, false).unwrap();
        assert!(!enabled(&ctx));
        std::fs::write(&path, "{ not json").unwrap();
        assert!(!enabled(&ctx), "unreadable is off");
    }

    #[test]
    fn the_shim_is_this_binary_with_the_flag_and_the_server_is_the_slug() {
        let (exe, args) = shim_invocation().unwrap();
        assert!(exe.is_absolute());
        assert_eq!(exe, std::env::current_exe().unwrap().canonicalize().unwrap());
        assert_eq!(args, vec!["--mcp".to_string()]);
        assert_eq!(server_name(), env!("BRAND_SLUG"));
        assert!(!EXTERNAL_ORIGIN.starts_with("http"), "no page can have it");
        assert!(crate::runtime::origins::canonical_origin(EXTERNAL_ORIGIN).is_none());
    }
}
