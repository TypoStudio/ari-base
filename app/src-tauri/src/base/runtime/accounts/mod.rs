//! The account model (plan P4 §5): an account is a runner record; a managed one gets an app-made,
//! owner-only configuration directory whose app-owned files are rewritten before every launch.
//!
//! The submodules were built ahead of P4 (README.md is their verification and integration
//! contract). The functions below are lane S's seams, placed at the spawn sites so that lane A
//! fills in rule 7's launch pins without editing lane H's or lane L's files; each has the trivial
//! body that changes nothing about a launch today.
#![doc = include_str!("README.md")]

pub mod environment;
pub mod identity;
pub mod manage;
pub mod model;
#[cfg(unix)]
mod private_fs;
pub mod quota;
#[cfg(unix)]
pub mod templates;
pub mod usage;

#[cfg(all(test, unix))]
mod tests;

#[cfg(test)]
mod data_tests;

#[cfg(all(test, unix))]
mod launch_tests;

#[cfg(all(test, unix))]
mod manage_tests;

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::sync::{Arc, Mutex, OnceLock};

use super::runners::CliRunner;
use model::BillingKind;

/// The CLI whose configuration a managed account of this runner type keeps, or `None` for a type
/// that has no managed accounts in P4 (plan §5.2: claude, codex, gemini).
#[cfg(unix)]
pub fn provider_of(runner_type: &str) -> Option<templates::Provider> {
    match runner_type {
        "claude" => Some(templates::Provider::Claude),
        "codex" => Some(templates::Provider::Codex),
        "gemini" => Some(templates::Provider::Gemini),
        _ => None,
    }
}

/// `<data>/accounts/<first 32 hex of SHA-256(id)>` for a managed runner (plan §5.2), or `None`
/// when the id is not one a path may be derived from. `app_data` is the canonical data directory.
pub fn directory_for(app_data: &Path, runner_id: &str) -> Option<PathBuf> {
    identity::AccountId::parse(runner_id)
        .ok()
        .map(|id| id.directory(app_data))
}

fn is_managed(runner: &CliRunner) -> bool {
    runner.account.as_ref().is_some_and(|a| a.managed)
}

/// The variable that names a CLI's configuration root, and its value for one spawn.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Pin {
    key: String,
    value: String,
    /// Codex's per-session home (`mcp::write_codex_home`), when the spawn site set one, wins over
    /// the account's login home: that home links back to this account's `auth.json`.
    keep_if_set: bool,
}

/// What the account model does to a child's environment (plan §5.2). Applied at every spawn site, with explicit user values applied last. It does not clear the
/// environment: a spawn site sets things this model must keep (`PATH`, a session's `CODEX_HOME`).
/// It removes what must not reach the child — from the app's own environment and from anything set
/// before it — and then sets the account's configuration root.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SpawnEnv {
    managed: bool,
    subscription: bool,
    /// The runner's own variable names (upper case): a managed account keeps its own credential.
    own: Vec<String>,
    user: HashMap<String, String>,
    pin: Option<Pin>,
}

impl SpawnEnv {
    /// Whether `key` is taken out of the child's environment.
    fn removes(&self, key: &str) -> bool {
        let upper = key.trim().to_ascii_uppercase();
        if self.pin.as_ref().is_some_and(|p| p.key == upper) {
            return false;
        }
        // A subscription login is not overridden by a stray key: in `-p` mode Claude Code uses a
        // key that is present, and the wrong account would be billed.
        // The runner's own variable is what the user chose for it (a `CLAUDE_CODE_OAUTH_TOKEN` is
        // a subscription login of its own) and stays.
        if self.own.contains(&upper) && !environment::refused_key(key, self.managed) {
            return false;
        }
        if self.subscription && environment::SUBSCRIPTION_KEYS.contains(&upper.as_str()) {
            return true;
        }
        if !self.managed {
            return false;
        }
        // A managed account's credentials and vendor switches are its own: none inherited from
        // the app — not a key, not a backend switch (`CLAUDE_CODE_USE_BEDROCK`), not a cloud
        // credential that would send its requests elsewhere.
        if environment::credential_key(&upper) || inherited_vendor_variable(&upper) {
            return true;
        }
        // The app user's home stays (a CLI needs one); every other root, endpoint, proxy and
        // certificate variable goes, so the login is neither relocated nor sent elsewhere.
        if matches!(
            upper.as_str(),
            "HOME" | "USERPROFILE" | "APPDATA" | "LOCALAPPDATA"
        ) {
            return false;
        }
        matches!(
            upper.as_str(),
            "HTTP_PROXY"
                | "HTTPS_PROXY"
                | "ALL_PROXY"
                | "NO_PROXY"
                | "NODE_EXTRA_CA_CERTS"
                | "SSL_CERT_FILE"
                | "SSL_CERT_DIR"
                | "XDG_CONFIG_HOME"
                | "XDG_DATA_HOME"
                | "XDG_CACHE_HOME"
        )
    }

    pub fn apply(&self, cmd: &mut tokio::process::Command) {
        let explicit: HashMap<OsString, bool> = cmd
            .as_std()
            .get_envs()
            .map(|(k, v)| (k.to_os_string(), v.is_some()))
            .collect();
        let mut names: Vec<OsString> = std::env::vars_os().map(|(k, _)| k).collect();
        names.extend(
            explicit
                .iter()
                .filter(|(_, set)| **set)
                .map(|(k, _)| k.clone()),
        );
        names.sort();
        names.dedup();
        for name in names {
            let remove = match name.to_str() {
                Some(key) => self.removes(key),
                // A name that is not text cannot be judged; a managed account does without it.
                None => self.managed,
            };
            if remove {
                cmd.env_remove(&name);
            }
        }
        if let Some(pin) = &self.pin {
            let already = explicit
                .get(&OsString::from(&pin.key))
                .copied()
                .unwrap_or(false);
            if !(pin.keep_if_set && already) {
                cmd.env(&pin.key, &pin.value);
            }
        } // Explicit environment choices are the final layer, including HOME/PATH/config roots.
        for (key, value) in &self.user {
            cmd.env(key, value);
        }
    }
}

/// Variables of the vendors and clouds an agent CLI can be pointed at. A managed account takes
/// none of them from the app's environment; its own record may still set its key.
pub(crate) fn inherited_vendor_variable(upper: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "ANTHROPIC_",
        "CLAUDE_",
        "CODEX_",
        "OPENAI_",
        "GEMINI_",
        "GOOGLE_",
        "VERTEX",
        "AWS_",
        "AZURE_",
    ];
    PREFIXES.iter().any(|p| upper.starts_with(p))
        || upper.ends_with("_TOKEN")
        || upper.ends_with("_SECRET")
}

/// The coded rejection a spawn of a managed account answers when its directory cannot be made or
/// checked: nothing is spawned.
fn dir_unavailable(why: &str) -> String {
    super::commands::coded_rejection(
        super::protocol::reject::ACCOUNT_DIR_UNAVAILABLE,
        format!("이 계정의 설정 폴더를 준비하지 못해 실행하지 않았습니다: {why}"),
    )
}

/// One preparation of an account directory at a time (two launches of one account would otherwise
/// remove each other's template files mid-write).
#[cfg(unix)]
fn prepare_lock(dir: &Path) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> = OnceLock::new();
    let mut locks = LOCKS
        .get_or_init(Default::default)
        .lock()
        .expect("account locks");
    Arc::clone(locks.entry(dir.to_path_buf()).or_default())
}

/// Recreates a managed account's directory from its template (plan §5.2): made by the app under
/// app data, owner-only, every app-owned file rewritten — whatever a session left there — and the
/// variable that points the CLI at it. Called immediately before every spawn.
#[cfg(unix)]
fn prepare_managed(runner: &CliRunner) -> Result<Pin, String> {
    let provider = provider_of(&runner.r#type).ok_or_else(|| {
        dir_unavailable("이 종류의 에이전트는 앱이 관리하는 계정을 지원하지 않습니다")
    })?;
    let dir = runner
        .account_dir
        .as_deref()
        .ok_or_else(|| dir_unavailable("폴더 경로가 없습니다"))?;
    let id = identity::AccountId::parse(&runner.id).map_err(|_| dir_unavailable("에이전트 id"))?;
    let app_data = dir
        .parent()
        .and_then(Path::parent)
        .filter(|data| id.directory(data) == dir)
        .ok_or_else(|| dir_unavailable("폴더 경로가 id 와 맞지 않습니다"))?;
    let lock = prepare_lock(dir);
    let _held = lock.lock().expect("account lock");
    let prepared = templates::prepare(app_data, &id, provider, &[]).map_err(|e| {
        eprintln!("[relay] 계정 폴더 준비 실패 ({}): {e}", runner.id);
        dir_unavailable("폴더를 만들거나 확인할 수 없습니다")
    })?;
    let (key, value) = prepared
        .environment()
        .into_iter()
        .next()
        .ok_or_else(|| dir_unavailable("설정 변수"))?;
    Ok(Pin {
        key,
        value,
        keep_if_set: prepared.requires_session_home(),
    })
}

#[cfg(not(unix))]
fn prepare_managed(_runner: &CliRunner) -> Result<Pin, String> {
    Err(dir_unavailable("이 플랫폼에서는 아직 지원하지 않습니다"))
}

pub fn has_config_override(runner: &CliRunner) -> bool {
    config_key(&runner.r#type).is_some_and(|key| runner.env.contains_key(key))
}
fn config_key(kind: &str) -> Option<&'static str> {
    match kind {
        "claude" => Some("CLAUDE_CONFIG_DIR"),
        "codex" => Some("CODEX_HOME"),
        "gemini" => Some("GEMINI_CLI_HOME"),
        _ => None,
    }
}
fn resolve_config(value: &str, runner: &CliRunner) -> PathBuf {
    let base = std::env::current_dir().unwrap_or_else(|_| std::env::temp_dir());
    let home = runner
        .env
        .get("HOME")
        .cloned()
        .or_else(|| std::env::var("HOME").ok());
    let path = if value == "~" {
        home.map(PathBuf::from).unwrap_or_else(|| base.clone())
    } else if let Some(tail) = value.strip_prefix("~/") {
        home.map(PathBuf::from)
            .unwrap_or_else(|| base.clone())
            .join(tail)
    } else {
        PathBuf::from(value)
    };
    if path.is_absolute() {
        path
    } else {
        base.join(path)
    }
}

/// One effective configuration directory for launches, auth, diagnostics and quota. Relative
/// explicit roots use the application's working directory, never a changing child-session cwd.
pub fn effective_config_dir(runner: &CliRunner) -> Option<PathBuf> {
    let key = config_key(&runner.r#type)?;
    if let Some(value) = runner.env.get(key) {
        return (!value.is_empty()).then(|| resolve_config(value, runner));
    }
    if is_managed(runner) && !has_config_override(runner) {
        return runner.account_dir.clone();
    }
    if let Ok(value) = std::env::var(key) {
        if !value.is_empty() {
            return Some(resolve_config(&value, runner));
        }
    }
    let home = runner
        .env
        .get("HOME")
        .cloned()
        .or_else(|| std::env::var("HOME").ok())
        .filter(|value| !value.is_empty())
        .map(|value| resolve_config(&value, runner))?;
    Some(match runner.r#type.as_str() {
        "claude" => home.join(".claude"),
        "codex" => home.join(".codex"),
        _ => home,
    })
}

/// The environment the account model sets for a spawn of `runner` (plan §5.2). Called at all five
/// spawn sites — `sessions` (resident sessions), `transports::cli` (one-shot runs and asks), the
/// two model readers in `runners` and `probe::test_runner` — immediately before the spawn, and by
/// the sign-in commands. An `Err` is a coded `account_dir_unavailable` rejection and nothing is
/// spawned. Context-free: the directory comes from the runner as `runners::load` derived it.
pub fn spawn_env(runner: &CliRunner) -> Result<SpawnEnv, String> {
    let keys: Vec<&str> = runner.env.keys().map(String::as_str).collect();
    let billing = model::billing_kind(model::BillingInput::Cli { env_keys: &keys })
        .unwrap_or(BillingKind::Subscription);
    let managed = is_managed(runner);
    let mut user = runner.env.clone();
    for key in [
        "HOME",
        "USERPROFILE",
        "CLAUDE_CONFIG_DIR",
        "CODEX_HOME",
        "GEMINI_CLI_HOME",
    ] {
        if let Some(value) = user.get(key).filter(|value| !value.is_empty()).cloned() {
            user.insert(
                key.into(),
                resolve_config(&value, runner)
                    .to_string_lossy()
                    .into_owned(),
            );
        }
    }
    Ok(SpawnEnv {
        managed,
        subscription: billing == BillingKind::Subscription,
        own: runner
            .env
            .keys()
            .map(|k| k.trim().to_ascii_uppercase())
            .collect(),
        user,
        // External configuration is user-owned: never rewrite templates or pin over it.
        pin: if managed && !has_config_override(runner) {
            Some(prepare_managed(runner)?)
        } else {
            None
        },
    })
}

/// Flags a launch of `runner` must carry, appended after the session's own: `--strict-mcp-config`
/// for a managed Claude account, so the MCP servers in the CLI-owned `.claude.json` of its
/// directory are never loaded (plan §5.2). Called by `sessions` and `transports::cli`.
pub fn launch_flags(runner: &CliRunner) -> Vec<String> {
    if is_managed(runner) && runner.r#type == "claude" {
        vec!["--strict-mcp-config".to_string()]
    } else {
        Vec::new()
    }
}

/// Whether a codex session of `runner` runs in a per-session `CODEX_HOME` even when it is not
/// `isolated` — every managed account does (plan §5.2), so the account's own home keeps only its
/// login and nothing a session wrote reaches the next one.
pub fn needs_session_home(runner: &CliRunner) -> bool {
    is_managed(runner) && runner.r#type == "codex"
}

/// The codex home whose `auth.json` a per-session home links to (`mcp::write_codex_home`): the
/// account's directory for a managed account, else the user's own — `CODEX_HOME`, or `~/.codex`.
pub fn codex_home(runner: &CliRunner) -> Option<PathBuf> {
    effective_config_dir(runner)
}

/// Whether the settings window offers "add account → sign in" for this runner type: `brand.json`'s
/// `accounts.managedLogin` (plan §5.7), empty in the template.
pub fn managed_login_offered(runner_type: &str) -> bool {
    env!("BRAND_MANAGED_LOGIN")
        .split(',')
        .any(|t| !t.is_empty() && t == runner_type)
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
    static STATUSES: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<String, Status>>,
    > = std::sync::OnceLock::new();
    STATUSES
        .get_or_init(Default::default)
        .lock()
        .expect("account status lock")
}

/// Whether the account's login was confirmed (`accounts_status`), or `None` when not known.
pub fn signed_in(runner_id: &str) -> Option<bool> {
    statuses().get(runner_id).and_then(|s| s.signed_in)
}

pub fn set_signed_in(runner_id: &str, signed_in: Option<bool>) {
    statuses()
        .entry(runner_id.to_string())
        .or_default()
        .signed_in = signed_in;
}

/// Whether a CLI reported that this account reached a limit and no turn has succeeded since.
pub fn limited(runner_id: &str) -> bool {
    statuses()
        .get(runner_id)
        .is_some_and(|s| s.limited_at_ms.is_some())
}

/// A CLI said the account reached a limit: `transports::cli` calls this when a failed run's stderr
/// carries a limit line. Which line each CLI really emits is not verified against a real limit
/// (plan §5.6); the recognition is the one the failure message already used.
pub fn record_limit(runner_id: &str, at_ms: u64) {
    statuses()
        .entry(runner_id.to_string())
        .or_default()
        .limited_at_ms = Some(at_ms);
}

/// A turn on the account succeeded: whatever limit was reported is over.
pub fn record_turn_succeeded(runner_id: &str) {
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
