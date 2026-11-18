//! The account model (plan P4 §5): an account is a runner record; a managed one gets an app-made,
//! owner-only configuration directory whose app-owned files are rewritten before every launch.
//!
//! The submodules were built ahead of P4 (README.md is their verification and integration
//! contract). The functions below are lane S's seams, placed at the spawn sites so that lane A
//! fills in rule 7's launch pins without editing lane H's or lane L's files; each has the trivial
//! body that changes nothing about a launch today.
#![doc = include_str!("README.md")]
// Remove this allowance when P4 wires the module into the runtime (lane A).
#![allow(dead_code)]

pub mod environment;
pub mod identity;
pub mod model;
#[cfg(unix)]
mod private_fs;
#[cfg(unix)]
pub mod templates;
pub mod usage;

#[cfg(all(test, unix))]
mod tests;

#[cfg(test)]
mod data_tests;

use std::path::PathBuf;

use super::runners::CliRunner;

/// What the account model does to a child's environment (plan §5.2). Applied **after** the
/// runner's own `env` at every spawn site, so the app's values win.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SpawnEnv {
    /// Start from an empty environment: `set` is then the whole of it.
    clear: bool,
    remove: Vec<String>,
    set: Vec<(String, String)>,
}

impl SpawnEnv {
    pub fn apply(&self, cmd: &mut tokio::process::Command) {
        if self.clear {
            cmd.env_clear();
        }
        for key in &self.remove {
            cmd.env_remove(key);
        }
        for (key, value) in &self.set {
            cmd.env(key, value);
        }
    }
}

/// The environment the account model sets for a spawn of `runner`: its configuration root for a
/// managed account, the removals of plan §5.2. Called at all five spawn sites — `sessions`
/// (resident sessions), `transports::cli` (one-shot runs and asks), the two model readers in
/// `runners` and `probe::test_runner` — immediately before the spawn. An `Err` is a coded rejection
/// (`account_dir_unavailable`) and nothing is spawned.
///
/// The account's directory comes from the runner as `runners::load` returned it, so no caller has
/// to hand over a context. **Seam (lane S):** nothing yet; lane A fills it.
pub fn spawn_env(runner: &CliRunner) -> Result<SpawnEnv, String> {
    let _ = runner;
    Ok(SpawnEnv::default())
}

/// Flags a launch of `runner` must carry, appended after the session's own (`--strict-mcp-config`
/// for a managed Claude account). Called by `sessions` for resident sessions and by
/// `transports::cli` for one-shot runs. **Seam (lane S):** none yet; lane A fills it.
pub fn launch_flags(runner: &CliRunner) -> Vec<String> {
    let _ = runner;
    Vec::new()
}

/// Whether a codex session of `runner` runs in a per-session `CODEX_HOME` even when it is not
/// `isolated` — every managed account does (plan §5.2). **Seam (lane S):** `false`; lane A fills it.
pub fn needs_session_home(runner: &CliRunner) -> bool {
    let _ = runner;
    false
}

/// The codex home whose `auth.json` a per-session home links to (`mcp::write_codex_home`): the
/// account's for a managed account, else the user's own — `CODEX_HOME`, or `~/.codex`.
/// **Seam (lane S):** today's answer, moved here from `mcp.rs`; lane A adds the managed case.
pub fn codex_home(runner: &CliRunner) -> Option<PathBuf> {
    let _ = runner;
    if let Ok(v) = std::env::var("CODEX_HOME") {
        if !v.trim().is_empty() {
            return Some(PathBuf::from(v));
        }
    }
    std::env::var("HOME").ok().map(|h| PathBuf::from(h).join(".codex"))
}

/// Whether the settings window offers "add account → sign in" for this runner type: `brand.json`'s
/// `accounts.managedLogin` (plan §5.7), empty in the template.
pub fn managed_login_offered(runner_type: &str) -> bool {
    env!("BRAND_MANAGED_LOGIN").split(',').any(|t| !t.is_empty() && t == runner_type)
}

/// What the app last learned about an account's login and limits (plan P4 §5.3, §5.6). In memory
/// only: a restart forgets it, and the projection then leaves `signedIn` out rather than guess.
#[derive(Debug, Clone, Copy, Default)]
struct Status {
    signed_in: Option<bool>,
    /// When a CLI said this account reached a limit; cleared by the next turn that succeeds.
    limited_at_ms: Option<u64>,
}

fn statuses() -> std::sync::MutexGuard<'static, std::collections::HashMap<String, Status>> {
    static STATUSES: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, Status>>> =
        std::sync::OnceLock::new();
    STATUSES.get_or_init(Default::default).lock().expect("account status lock")
}

/// Whether the account's login was confirmed (`accounts_status`), or `None` when not known.
pub fn signed_in(runner_id: &str) -> Option<bool> {
    statuses().get(runner_id).and_then(|s| s.signed_in)
}

pub(crate) fn set_signed_in(runner_id: &str, signed_in: Option<bool>) {
    statuses().entry(runner_id.to_string()).or_default().signed_in = signed_in;
}

/// Whether a CLI reported that this account reached a limit and no turn has succeeded since.
pub fn limited(runner_id: &str) -> bool {
    statuses().get(runner_id).is_some_and(|s| s.limited_at_ms.is_some())
}

/// A CLI said the account reached a limit. Which line each CLI emits is not verified (plan §5.6),
/// so no reader calls this yet; a turn path that recognises one does.
pub fn note_limit(runner_id: &str, at_ms: u64) {
    statuses().entry(runner_id.to_string()).or_default().limited_at_ms = Some(at_ms);
}

/// A turn on the account succeeded: whatever limit was reported is over.
pub fn note_turn_succeeded(runner_id: &str) {
    if let Some(status) = statuses().get_mut(runner_id) {
        status.limited_at_ms = None;
    }
}

#[cfg(test)]
mod seam_tests {
    use super::*;

    #[test]
    fn the_template_offers_no_managed_sign_in() {
        for t in ["claude", "codex", "gemini", "", ","] {
            assert!(!managed_login_offered(t), "{t:?}");
        }
    }
}
