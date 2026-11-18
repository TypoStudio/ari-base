use super::environment::Environment;
use super::identity::AccountId;
use super::private_fs::{check_denied, Directory};
use serde_json::{json, Value};
use std::io;
use std::path::{Path, PathBuf};

const CLAUDE_SETTINGS: &[u8] = b"{}\n";
pub const CODEX_CONFIG: &str = "cli_auth_credentials_store = \"file\"\n";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Provider {
    Claude,
    Codex,
    Gemini,
}

/// A preparation result is valid only immediately before a launch, while the caller holds its
/// per-account launch lock. P4 must re-prepare on every spawn, including probes and sign-in.
pub struct PreparedAccount {
    directory: PathBuf,
    provider: Provider,
}

impl PreparedAccount {
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// For Codex this is the account's LOGIN home. Conversation launches must use a fresh
    /// per-session home with CODEX_CONFIG and a link to this account's auth.json (P4 lane H).
    pub fn environment(&self) -> Environment {
        let key = match self.provider {
            Provider::Claude => "CLAUDE_CONFIG_DIR",
            Provider::Codex => "CODEX_HOME",
            Provider::Gemini => "GEMINI_CLI_HOME",
        };
        // Paths may be non-UTF-8 on Unix. prepare refuses those instead of changing the path.
        Environment::from([(
            key.to_owned(),
            self.directory.to_str().expect("validated path").to_owned(),
        )])
    }

    pub fn launch_flags(&self) -> &'static [&'static str] {
        match self.provider {
            Provider::Claude => &["--strict-mcp-config"],
            _ => &[],
        }
    }

    pub fn requires_session_home(&self) -> bool {
        self.provider == Provider::Codex
    }
}

/// Requires an existing, app-owned absolute app-data directory with no symlink ancestors.
/// deny must include every workspace, scratch root and OS temporary root (tests supply fixture
/// roots instead). No real home, configuration store, keychain, or process is accessed.
pub fn prepare(
    app_data: &Path,
    id: &AccountId,
    provider: Provider,
    deny: &[PathBuf],
) -> io::Result<PreparedAccount> {
    let path = id.directory(app_data);
    if path.to_str().is_none() {
        return Err(super::private_fs::refused());
    }
    check_denied(&path, deny)?;
    let data = Directory::open_absolute(app_data)?;
    let accounts = data.private_child("accounts")?;
    let account = accounts.private_child(&id.directory_name())?;
    check_denied(&path, deny)?;
    account.validate_tree(0)?;
    account.bind_identity(id.as_str())?;
    match provider {
        Provider::Claude => {
            // .claude.json is opaque CLI-owned state. Its MCP entries require the strict pin.
            account.retain(&[
                ".account-id",
                ".claude.json",
                ".credentials.json",
                "history.jsonl",
                "projects",
            ])?;
            account.write_atomic("settings.json", CLAUDE_SETTINGS)?;
            account.retain_transcripts("projects")?;
        }
        Provider::Codex => {
            account.retain(&[
                ".account-id",
                "auth.json",
                "history.jsonl",
                "sessions",
                "archived_sessions",
            ])?;
            account.write_atomic("config.toml", CODEX_CONFIG.as_bytes())?;
            account.retain_transcripts("sessions")?;
            account.retain_transcripts("archived_sessions")?;
        }
        Provider::Gemini => {
            account.retain(&[".account-id", ".gemini"])?;
            let config = account.private_child(".gemini")?;
            let settings = match config.read_bounded("settings.json", 64 * 1024) {
                Ok(bytes) => gemini_settings(&bytes),
                // Unreadable or oversized settings reset to the fixed template. Links and
                // special files have already failed preflight, and open_file never follows them.
                Err(_) => gemini_settings(&[]),
            };
            config.retain(&["oauth_creds.json", "google_accounts.json"])?;
            config.write_atomic("settings.json", &serde_json::to_vec(&settings)?)?;
        }
    }
    Ok(PreparedAccount {
        directory: path,
        provider,
    })
}

/// Deletes an account's directory (plan P4 §5.3, removing a managed account): re-derived from the
/// id, opened without following any link, and refused unless it is a real directory of this user
/// directly under `<data>/accounts/` whose identity marker names this id. `Ok(false)` when there
/// is nothing to delete.
pub fn remove(app_data: &Path, id: &AccountId) -> io::Result<bool> {
    let data = Directory::open_absolute(app_data)?;
    let accounts = match data.open_dir(std::ffi::OsStr::new("accounts")) {
        Ok(dir) => dir,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(_) => return Err(super::private_fs::refused()),
    };
    let name = id.directory_name();
    let account = match accounts.open_dir(std::ffi::OsStr::new(&name)) {
        Ok(dir) => dir,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        // A link in its place, or anything that is not a directory.
        Err(_) => return Err(super::private_fs::refused()),
    };
    match account.read_bounded(".account-id", 128) {
        Ok(marker) if marker != id.as_str().as_bytes() => return Err(super::private_fs::refused()),
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(_) => return Err(super::private_fs::refused()),
    }
    drop(account);
    accounts.remove_dir(&name)?;
    Ok(true)
}

/// The only retained leaf is the documented auth selector; no executable settings survive.
fn gemini_settings(bytes: &[u8]) -> Value {
    let old: Value = serde_json::from_slice(bytes).unwrap_or(Value::Null);
    let selected = old
        .pointer("/security/auth/selectedType")
        .and_then(Value::as_str)
        .filter(|s| {
            matches!(
                *s,
                "oauth-personal" | "gemini-api-key" | "vertex-ai" | "compute-default-credentials"
            )
        });
    let mut template = json!({"advanced": {"ignoreLocalEnv": true}});
    if let Some(kind) = selected {
        template["security"] = json!({"auth": {"selectedType": kind}});
    }
    template
}
