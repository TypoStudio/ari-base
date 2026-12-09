//! Putting the app's tools into the agents already on this computer: one press in the settings
//! window per agent (`commands`), and what each agent's own settings say about it now.
//!
//! The app is registered in each agent as an MCP server under one name, `brand.json` `slug`
//! ([`super::server_name`]), whose command is this executable in stdio mode
//! ([`super::shim_invocation`], [`Shim`]). Four agents, two ways:
//!
//! - **Claude Code, Codex, Gemini CLI** — the agent's own CLI writes its settings (`mcp add`,
//!   `mcp remove`): the app never edits a file a CLI owns. The CLI is the one detection finds
//!   (`probe::probe_preset`, the same the guide window offers: on the login shell's PATH, and for
//!   `claude` never Claude Desktop's program of the same name). It runs with the login shell's PATH
//!   (a CLI is usually a Node script that needs `node`), an argument vector and no shell, in the home
//!   folder, under a time limit ([`CLI_TIMEOUT`]).
//! - **Claude Desktop** has no CLI: its `claude_desktop_config.json` is edited here
//!   ([`desktop_config_with`]) — every other key kept, an invalid file refused rather than replaced,
//!   written through a temporary file and a rename ([`write_atomic`]). It is offered only where its
//!   folder exists.
//!
//! What each agent's settings say is read from its file, not by running it: `~/.claude.json`
//! (`mcpServers`, the user scope), Codex's `config.toml` (`[mcp_servers.<name>]`), Gemini's
//! `~/.gemini/settings.json` (`mcpServers`) and Claude Desktop's file. An entry whose command and
//! arguments are this executable's is [`Status::Registered`]; one under the same name pointing
//! elsewhere (an older copy of the app, the app moved) is [`Status::RegisteredElsewhere`], which the
//! window offers to update. After every change the file is read again, so the window never says a
//! registration happened that the agent did not record.
//!
//! The press in the app's own settings window is the person's consent to change that agent's
//! settings. The one change made without a press is keeping the app's own entry current: while the
//! setting is on, a start of the app registers this executable in place of an entry that points at
//! another copy ([`update_at_start`], [`at_start`]). Paths never go to the page: it gets the agent's
//! key, its name and the status.

use std::path::{Path, PathBuf};
use std::time::Duration;

use futures::future::BoxFuture;
use serde::Serialize;

/// How long one `mcp add` or `mcp remove` may take. They write one file; the rest is the CLI's own
/// start-up, which for a Node CLI through a version manager's shim is seconds on a slow machine.
pub const CLI_TIMEOUT: Duration = Duration::from_secs(30);

/// The agents the settings window offers, in its order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Agent {
    ClaudeCode,
    Codex,
    Gemini,
    ClaudeDesktop,
}

impl Agent {
    pub const ALL: [Agent; 4] = [Agent::ClaudeCode, Agent::Codex, Agent::Gemini, Agent::ClaudeDesktop];

    /// What the page names the agent by.
    pub fn key(self) -> &'static str {
        match self {
            Agent::ClaudeCode => "claude-code",
            Agent::Codex => "codex",
            Agent::Gemini => "gemini",
            Agent::ClaudeDesktop => "claude-desktop",
        }
    }

    pub fn from_key(key: &str) -> Option<Agent> {
        Agent::ALL.into_iter().find(|a| a.key() == key)
    }

    /// The vendor's product name, shown as it is in both languages.
    pub fn display_name(self) -> &'static str {
        match self {
            Agent::ClaudeCode => "Claude Code",
            Agent::Codex => "Codex",
            Agent::Gemini => "Gemini CLI",
            Agent::ClaudeDesktop => "Claude Desktop",
        }
    }

    /// The runner preset whose detection finds this agent's CLI (`runners::CLI_PRESETS`); `None` for
    /// Claude Desktop, which has no CLI.
    pub fn preset(self) -> Option<&'static str> {
        match self {
            Agent::ClaudeCode => Some("claude"),
            Agent::Codex => Some("codex"),
            Agent::Gemini => Some("gemini"),
            Agent::ClaudeDesktop => None,
        }
    }
}

/// What an agent's settings say about the app, as the window shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// The agent is not on this computer (for Claude Desktop: its folder is not).
    NotInstalled,
    NotRegistered,
    /// Registered with this executable and its arguments.
    Registered,
    /// Something is registered under the app's name, with another command: the window offers to
    /// update it.
    RegisteredElsewhere,
}

/// The command the app registers: this executable and its arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shim {
    pub command: String,
    pub args: Vec<String>,
}

impl Shim {
    /// This app's ([`super::shim_invocation`]). A path that is not UTF-8 cannot be written into the
    /// agents' JSON and TOML files faithfully, so it is refused rather than mangled.
    pub fn of_this_app() -> Result<Shim, String> {
        let (exe, args) = super::shim_invocation()?;
        let command = exe.to_str().ok_or("the app's path is not UTF-8")?.to_string();
        Ok(Shim { command, args })
    }
}

/// The server an agent's settings hold under the app's name: its command, if one is readable, and
/// its arguments.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Entry {
    pub command: Option<String>,
    pub args: Vec<String>,
}

/// [`Status`] from what the settings hold under the app's name.
pub fn classify(entry: Option<&Entry>, shim: &Shim) -> Status {
    match entry {
        None => Status::NotRegistered,
        Some(e) if e.command.as_deref() == Some(shim.command.as_str()) && e.args == shim.args => Status::Registered,
        Some(_) => Status::RegisteredElsewhere,
    }
}

// ---------- Where each agent keeps its settings ----------

/// The folders the agents' settings are under. Taken from the environment once
/// ([`Places::of_this_computer`]); tests make their own.
#[derive(Debug, Clone)]
pub struct Places {
    pub home: PathBuf,
    /// `$CLAUDE_CONFIG_DIR`: where Claude Code keeps `.claude.json` instead of the home folder.
    pub claude_config_dir: Option<PathBuf>,
    /// `$CODEX_HOME`: Codex's folder instead of `~/.codex`.
    pub codex_home: Option<PathBuf>,
    /// Claude Desktop's own folder on this OS (macOS `~/Library/Application Support/Claude`,
    /// Windows `%APPDATA%\Claude`); `None` where it has none.
    pub desktop_dir: Option<PathBuf>,
}

impl Places {
    /// The same environment the agents' CLIs are started in (the app's own), so the file read is
    /// the file the CLI wrote.
    pub fn of_this_computer() -> Option<Places> {
        let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from)?;
        let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
        #[cfg(target_os = "macos")]
        let desktop_dir = Some(home.join("Library/Application Support/Claude"));
        #[cfg(target_os = "windows")]
        let desktop_dir = var("APPDATA").map(|d| d.join("Claude"));
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        let desktop_dir = None;
        Some(Places { claude_config_dir: var("CLAUDE_CONFIG_DIR"), codex_home: var("CODEX_HOME"), desktop_dir, home })
    }

    pub fn claude_json(&self) -> PathBuf {
        self.claude_config_dir.as_deref().unwrap_or(&self.home).join(".claude.json")
    }

    pub fn codex_config(&self) -> PathBuf {
        self.codex_home.clone().unwrap_or_else(|| self.home.join(".codex")).join("config.toml")
    }

    pub fn gemini_settings(&self) -> PathBuf {
        self.home.join(".gemini").join("settings.json")
    }

    /// Claude Desktop's settings file, only while its folder exists: the app does not make the
    /// folder of an app that is not there.
    pub fn desktop_config(&self) -> Option<PathBuf> {
        self.desktop_dir.as_ref().filter(|d| d.is_dir()).map(|d| d.join("claude_desktop_config.json"))
    }
}

// ---------- The CLIs' command lines ----------

/// `mcp add` for a CLI agent; `None` for Claude Desktop. Claude Code and Codex take the server's
/// command after `--`; Gemini CLI takes it after the name and passes the options after the command
/// on to the server.
pub fn add_args(agent: Agent, name: &str, shim: &Shim) -> Option<Vec<String>> {
    let head: &[&str] = match agent {
        Agent::ClaudeCode => &["mcp", "add", "--scope", "user", name, "--"],
        Agent::Codex => &["mcp", "add", name, "--"],
        Agent::Gemini => &["mcp", "add", "--scope", "user", name],
        Agent::ClaudeDesktop => return None,
    };
    let mut args: Vec<String> = head.iter().map(|s| s.to_string()).collect();
    args.push(shim.command.clone());
    args.extend(shim.args.iter().cloned());
    Some(args)
}

/// `mcp remove` for a CLI agent; `None` for Claude Desktop.
pub fn remove_args(agent: Agent, name: &str) -> Option<Vec<String>> {
    let args: &[&str] = match agent {
        Agent::ClaudeCode => &["mcp", "remove", "--scope", "user", name],
        Agent::Codex => &["mcp", "remove", name],
        Agent::Gemini => &["mcp", "remove", "--scope", "user", name],
        Agent::ClaudeDesktop => return None,
    };
    Some(args.iter().map(|s| s.to_string()).collect())
}

// ---------- Reading the settings files ----------

/// The `mcpServers.<name>` entry of a JSON settings file (Claude Code, Gemini CLI, Claude Desktop):
/// `Ok(None)` when there is none, `Err` when the text is not a JSON object.
pub fn json_entry(text: &str, name: &str) -> Result<Option<Entry>, String> {
    let root: serde_json::Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    let root = root.as_object().ok_or("not a JSON object")?;
    let Some(server) = root.get("mcpServers").and_then(|s| s.get(name)) else { return Ok(None) };
    Ok(Some(Entry {
        command: server.get("command").and_then(|c| c.as_str()).map(str::to_string),
        args: server
            .get("args")
            .and_then(|a| a.as_array())
            .map(|a| a.iter().map(|v| v.as_str().map(str::to_string).unwrap_or_default()).collect())
            .unwrap_or_default(),
    }))
}

/// Gemini CLI's settings may carry `//` and `/* */` comments (it reads them as JSONC). Removed here,
/// outside strings only, before [`json_entry`]; a comment marker inside a string is text.
pub fn strip_json_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let (mut in_string, mut escaped) = (false, false);
    while let Some(c) = chars.next() {
        if in_string {
            out.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_string = false;
            }
            continue;
        }
        match (c, chars.peek()) {
            ('"', _) => {
                in_string = true;
                out.push(c);
            }
            ('/', Some('/')) => {
                for next in chars.by_ref() {
                    if next == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            ('/', Some('*')) => {
                chars.next();
                let mut last = '\0';
                for next in chars.by_ref() {
                    if last == '*' && next == '/' {
                        break;
                    }
                    last = next;
                }
                out.push(' ');
            }
            _ => out.push(c),
        }
    }
    out
}

/// The `[mcp_servers.<name>]` table of Codex's `config.toml`: `None` when there is none.
///
/// Not a TOML parser — the app has none in its build, and this answers one question about a file
/// Codex writes itself (`codex mcp add`, one table per server, `command = "…"` and `args = […]`).
/// The table header is matched bare or quoted; within it, `command` and `args` are read as TOML
/// basic or literal strings, an array over several lines included. A table found with a value this
/// cannot read is still an entry — it then reads as registered elsewhere, and the window offers to
/// update, which hands the work back to Codex. Misreading costs a label, never a write.
pub fn codex_entry(text: &str, name: &str) -> Option<Entry> {
    let headers = [format!("[mcp_servers.{name}]"), format!("[mcp_servers.\"{name}\"]"), format!("[mcp_servers.'{name}']")];
    let mut lines = text.lines();
    lines.by_ref().find(|l| {
        let l = strip_toml_comment(l);
        headers.iter().any(|h| l.trim() == h)
    })?;
    // The table's lines: up to the next table header.
    let body: Vec<&str> = lines.take_while(|l| !l.trim_start().starts_with('[')).collect();
    let body = body.join("\n");
    let mut entry = Entry::default();
    let mut start = 0;
    for line in body.split('\n') {
        let trimmed = line.trim_start();
        if let Some(value) = toml_key_value(trimmed, "command") {
            entry.command = toml_string(value.trim()).map(|(s, _)| s);
        } else if let Some(value) = toml_key_value(trimmed, "args") {
            // The array may run over several lines: read from here to the end of the table.
            let from = start + (line.len() - value.len());
            entry.args = toml_string_array(&body[from..]).unwrap_or_else(|| vec![String::new()]);
        }
        start += line.len() + 1;
    }
    Some(entry)
}

/// `key = value` → `value`, for a bare key at the start of a line.
fn toml_key_value<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let rest = line.strip_prefix(key)?.trim_start();
    rest.strip_prefix('=')
}

/// A line without a `#` comment that is outside any string (for a header line).
fn strip_toml_comment(line: &str) -> &str {
    let mut quote: Option<char> = None;
    for (i, c) in line.char_indices() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if c == '"' || c == '\'' => quote = Some(c),
            None if c == '#' => return &line[..i],
            None => {}
        }
    }
    line
}

/// A TOML basic (`"…"`, with escapes) or literal (`'…'`) string at the start of `text`, and what
/// follows it.
fn toml_string(text: &str) -> Option<(String, &str)> {
    let mut chars = text.char_indices();
    let (_, open) = chars.next()?;
    if open == '\'' {
        let end = text[1..].find('\'')? + 1;
        return Some((text[1..end].to_string(), &text[end + 1..]));
    }
    if open != '"' {
        return None;
    }
    let mut out = String::new();
    while let Some((i, c)) = chars.next() {
        match c {
            '"' => return Some((out, &text[i + 1..])),
            '\\' => {
                let (_, e) = chars.next()?;
                match e {
                    '"' => out.push('"'),
                    '\\' => out.push('\\'),
                    'n' => out.push('\n'),
                    't' => out.push('\t'),
                    'r' => out.push('\r'),
                    'b' => out.push('\u{8}'),
                    'f' => out.push('\u{c}'),
                    'u' | 'U' => {
                        let len = if e == 'u' { 4 } else { 8 };
                        let hex: String = (0..len).map(|_| chars.next().map(|(_, h)| h)).collect::<Option<String>>()?;
                        out.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
                    }
                    _ => return None,
                }
            }
            '\n' => return None,
            c => out.push(c),
        }
    }
    None
}

/// A TOML array of strings at the start of `text` (after `=`), over one or several lines.
fn toml_string_array(text: &str) -> Option<Vec<String>> {
    let mut rest = text.trim_start().strip_prefix('[')?;
    let mut out = Vec::new();
    loop {
        rest = skip_toml_space(rest);
        if rest.starts_with(']') {
            return Some(out);
        }
        let (value, after) = toml_string(rest)?;
        out.push(value);
        rest = skip_toml_space(after);
        if let Some(after) = rest.strip_prefix(',') {
            rest = after;
        } else if !rest.starts_with(']') {
            return None;
        }
    }
}

/// Whitespace, line breaks and `#` comments between array items.
fn skip_toml_space(mut text: &str) -> &str {
    loop {
        text = text.trim_start();
        match text.strip_prefix('#') {
            Some(comment) => text = comment.split_once('\n').map(|(_, r)| r).unwrap_or(""),
            None => return text,
        }
    }
}

/// What `agent`'s settings hold under `name`: `Ok(None)` for no entry or no file, `Err` for a file
/// that cannot be read or is not what it should be.
pub fn read_entry(places: &Places, agent: Agent, name: &str) -> Result<Option<Entry>, String> {
    let path = match agent {
        Agent::ClaudeCode => places.claude_json(),
        Agent::Codex => places.codex_config(),
        Agent::Gemini => places.gemini_settings(),
        Agent::ClaudeDesktop => match places.desktop_config() {
            Some(p) => p,
            None => return Ok(None),
        },
    };
    let Some(text) = read_optional(&path)? else { return Ok(None) };
    match agent {
        Agent::Codex => Ok(codex_entry(&text, name)),
        Agent::Gemini => json_entry(&strip_json_comments(&text), name),
        Agent::ClaudeCode | Agent::ClaudeDesktop => json_entry(&text, name),
    }
}

/// A file's text, `None` when there is no file.
fn read_optional(path: &Path) -> Result<Option<String>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

// ---------- Claude Desktop's file ----------

/// Claude Desktop's settings with `mcpServers.<name>` set to `shim` (`Some`) or removed (`None`).
/// No file, or an empty one, is `{}`. Every other key is kept with its value. `Ok(None)`: nothing to
/// change (removing what is not there). `Err`: the text is not JSON, its top level is not an object,
/// or its `mcpServers` is not one — the file is the person's and is not replaced.
///
/// The keys come back in sorted order (the app's JSON maps are ordered by key); Claude Desktop
/// reads them by name.
pub fn desktop_config_with(text: Option<&str>, name: &str, shim: Option<&Shim>) -> Result<Option<String>, String> {
    let text = text.filter(|t| !t.trim().is_empty()).unwrap_or("{}");
    let mut root: serde_json::Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    let root_map = root.as_object_mut().ok_or("the top level is not a JSON object")?;
    match shim {
        Some(shim) => {
            let servers = root_map.entry("mcpServers").or_insert_with(|| serde_json::json!({}));
            let servers = servers.as_object_mut().ok_or("mcpServers is not a JSON object")?;
            servers.insert(name.to_string(), serde_json::json!({ "command": shim.command, "args": shim.args }));
        }
        None => {
            let Some(servers) = root_map.get_mut("mcpServers") else { return Ok(None) };
            let servers = servers.as_object_mut().ok_or("mcpServers is not a JSON object")?;
            if servers.remove(name).is_none() {
                return Ok(None);
            }
        }
    }
    let mut out = serde_json::to_string_pretty(&root).map_err(|e| e.to_string())?;
    out.push('\n');
    Ok(Some(out))
}

/// Writes `bytes` to `path` through a temporary file beside it and a rename, so a reader sees the
/// old file or the new one and never half of one. A file that is a link is written where it points
/// (the link stays). An existing file's permissions are kept.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let target = match std::fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => std::fs::canonicalize(path)?,
        _ => path.to_path_buf(),
    };
    let dir = target.parent().ok_or_else(|| std::io::Error::other("no parent folder"))?;
    let file_name = target.file_name().and_then(|n| n.to_str()).unwrap_or("settings");
    let temp = dir.join(format!(".{file_name}.{}.tmp", uuid::Uuid::new_v4().simple()));
    let result = (|| {
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&temp)?;
        if let Ok(existing) = std::fs::metadata(&target) {
            file.set_permissions(existing.permissions())?;
        }
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temp, &target)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

// ---------- Registering ----------

/// Why a registration or removal did not happen. The settings window words each
/// (`commands::codes`); the detail goes to the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// The agent is not on this computer (any more).
    NotInstalled,
    /// Claude Desktop's settings file is not valid JSON (or not the shape it should be).
    ConfigInvalid(String),
    /// The agent's CLI did not finish in [`CLI_TIMEOUT`].
    TimedOut,
    /// The CLI failed, or its settings do not show the change afterwards.
    Failed(String),
}

/// One CLI run's failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunError {
    TimedOut,
    Failed(String),
}

impl From<RunError> for Refusal {
    fn from(e: RunError) -> Self {
        match e {
            RunError::TimedOut => Refusal::TimedOut,
            RunError::Failed(detail) => Refusal::Failed(detail),
        }
    }
}

/// This computer, as registration sees it: where the settings are, finding an agent's CLI, and
/// running one. [`ThisComputer`] is the real one; tests hand in their own.
pub trait Computer: Send + Sync {
    fn places(&self) -> &Places;
    /// The CLI of runner preset `preset`, as detection finds it.
    fn find_cli(&self, preset: &'static str) -> BoxFuture<'_, Option<PathBuf>>;
    /// Runs `program` with `args`: `Ok` when it exits with success.
    fn run<'a>(&'a self, program: &'a Path, args: &'a [String]) -> BoxFuture<'a, Result<(), RunError>>;
}

/// Where `agent` stands now.
pub async fn status(c: &dyn Computer, agent: Agent, name: &str, shim: &Shim) -> Status {
    let installed = match agent.preset() {
        Some(preset) => c.find_cli(preset).await.is_some(),
        None => c.places().desktop_config().is_some(),
    };
    if !installed {
        return Status::NotInstalled;
    }
    match read_entry(c.places(), agent, name) {
        Ok(entry) => classify(entry.as_ref(), shim),
        Err(e) => {
            // The window offers to register; the agent's own CLI, or the refusal of an invalid
            // Claude Desktop file, says what is wrong with the file.
            eprintln!("[external] {} 설정 파일을 읽지 못했습니다: {e}", agent.display_name());
            Status::NotRegistered
        }
    }
}

/// [`status`] of every agent, in the window's order.
pub async fn statuses(c: &dyn Computer, name: &str, shim: &Shim) -> Vec<(Agent, Status)> {
    let all = futures::future::join_all(Agent::ALL.into_iter().map(|a| status(c, a, name, shim))).await;
    Agent::ALL.into_iter().zip(all).collect()
}

/// Registers the app in `agent` under `name`, replacing an entry of the same name that points
/// elsewhere. Answers the status read back afterwards, which is [`Status::Registered`] or a refusal.
pub async fn register(c: &dyn Computer, agent: Agent, name: &str, shim: &Shim) -> Result<Status, Refusal> {
    match agent.preset() {
        None => {
            let path = c.places().desktop_config().ok_or(Refusal::NotInstalled)?;
            let text = read_optional(&path).map_err(Refusal::Failed)?;
            if let Some(new) = desktop_config_with(text.as_deref(), name, Some(shim)).map_err(Refusal::ConfigInvalid)? {
                write_atomic(&path, new.as_bytes()).map_err(|e| Refusal::Failed(format!("{}: {e}", path.display())))?;
            }
        }
        Some(preset) => {
            let program = c.find_cli(preset).await.ok_or(Refusal::NotInstalled)?;
            let before = read_entry(c.places(), agent, name).ok().flatten();
            match classify(before.as_ref(), shim) {
                Status::Registered => return Ok(Status::Registered),
                // `mcp add` refuses (or merges into) a name already taken: the old entry goes first.
                Status::RegisteredElsewhere => c.run(&program, &remove_args(agent, name).unwrap_or_default()).await?,
                Status::NotRegistered | Status::NotInstalled => {}
            }
            c.run(&program, &add_args(agent, name, shim).unwrap_or_default()).await?;
        }
    }
    let after = read_entry(c.places(), agent, name).map_err(Refusal::Failed)?;
    match classify(after.as_ref(), shim) {
        Status::Registered => Ok(Status::Registered),
        other => Err(Refusal::Failed(format!("after registering, its settings read {other:?}"))),
    }
}

/// Removes the app's entry from `agent` (whatever command it has). Answers the status read back
/// afterwards, which is [`Status::NotRegistered`] or a refusal.
pub async fn unregister(c: &dyn Computer, agent: Agent, name: &str, shim: &Shim) -> Result<Status, Refusal> {
    match agent.preset() {
        None => {
            let path = c.places().desktop_config().ok_or(Refusal::NotInstalled)?;
            let text = read_optional(&path).map_err(Refusal::Failed)?;
            if let Some(new) = desktop_config_with(text.as_deref(), name, None).map_err(Refusal::ConfigInvalid)? {
                write_atomic(&path, new.as_bytes()).map_err(|e| Refusal::Failed(format!("{}: {e}", path.display())))?;
            }
        }
        Some(preset) => {
            let program = c.find_cli(preset).await.ok_or(Refusal::NotInstalled)?;
            if read_entry(c.places(), agent, name).ok().flatten().is_none() {
                return Ok(Status::NotRegistered);
            }
            c.run(&program, &remove_args(agent, name).unwrap_or_default()).await?;
        }
    }
    let after = read_entry(c.places(), agent, name).map_err(Refusal::Failed)?;
    match classify(after.as_ref(), shim) {
        Status::NotRegistered => Ok(Status::NotRegistered),
        other => Err(Refusal::Failed(format!("after removing, its settings read {other:?}"))),
    }
}

// ---------- At start ----------

/// What a start of the app does with one agent's registration, while the setting is on
/// ([`at_start`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AtStart {
    /// Nothing to do: registered with this executable, not registered, or not installed.
    Keep,
    /// Register this executable in its place ([`register`], read back as a press is).
    Update,
    /// A development build leaves another copy's entry as it is: a debug run must not take over
    /// the installed app's registration. The settings window still offers to update it.
    LeaveForTheOtherCopy,
}

/// The decision, from the agent's status, whether the registered command no longer exists
/// ([`registered_gone`]) and whether this is a development build:
///
/// | status | registered command | release build | debug build |
/// |---|---|---|---|
/// | registered elsewhere | gone | update | update |
/// | registered elsewhere | still there | update — the running copy wins | leave it |
/// | anything else | — | keep | keep |
pub fn at_start(status: Status, registered_gone: bool, debug: bool) -> AtStart {
    match status {
        Status::RegisteredElsewhere if registered_gone || !debug => AtStart::Update,
        Status::RegisteredElsewhere => AtStart::LeaveForTheOtherCopy,
        Status::NotInstalled | Status::NotRegistered | Status::Registered => AtStart::Keep,
    }
}

/// Whether the entry's command is an absolute path where nothing is any more (the copy it pointed
/// at was moved or deleted). A bare name, or a command this could not read, is not known to be
/// gone.
pub fn registered_gone(entry: Option<&Entry>) -> bool {
    entry
        .and_then(|e| e.command.as_deref())
        .map(Path::new)
        .filter(|p| p.is_absolute())
        .is_some_and(|p| matches!(std::fs::symlink_metadata(p), Err(e) if e.kind() == std::io::ErrorKind::NotFound))
}

/// One agent the start of the app tried to update, and how it went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Updated {
    pub agent: Agent,
    pub result: Result<Status, Refusal>,
}

/// At start, with the setting on: every agent whose entry points at another copy is handled as
/// [`at_start`] says. Answers the ones it tried to update; each is logged.
pub async fn update_at_start(c: &dyn Computer, name: &str, shim: &Shim, debug: bool) -> Vec<Updated> {
    let mut updated = Vec::new();
    for (agent, status) in statuses(c, name, shim).await {
        if status != Status::RegisteredElsewhere {
            continue;
        }
        let entry = read_entry(c.places(), agent, name).ok().flatten();
        let gone = registered_gone(entry.as_ref());
        match at_start(status, gone, debug) {
            AtStart::Keep => {}
            AtStart::LeaveForTheOtherCopy => {
                eprintln!("[external] {} 에 다른 사본이 등록돼 있어 개발 빌드는 그대로 둡니다", agent.display_name());
            }
            AtStart::Update => {
                let why = if gone { "등록된 실행 파일이 없어져" } else { "다른 사본이 등록돼 있어" };
                let result = register(c, agent, name, shim).await;
                match &result {
                    Ok(_) => eprintln!("[external] {why} {} 에 이 앱을 다시 등록했습니다", agent.display_name()),
                    Err(e) => eprintln!("[external] {why} {} 에 다시 등록하려 했지만 하지 못했습니다: {e:?}", agent.display_name()),
                }
                updated.push(Updated { agent, result });
            }
        }
    }
    updated
}

// ---------- This computer ----------

/// The real [`Computer`]: detection's CLIs, run as the guide window's installer runs a program.
pub struct ThisComputer {
    places: Places,
}

impl ThisComputer {
    pub fn new() -> Option<ThisComputer> {
        Places::of_this_computer().map(|places| ThisComputer { places })
    }
}

/// The last lines of a CLI's output for the log: no control characters.
fn tail(output: &str) -> String {
    let lines: Vec<String> = output
        .lines()
        .map(crate::logbuf::strip_ansi)
        .map(|l| l.chars().filter(|c| !c.is_control() || *c == '\t').collect::<String>())
        .filter(|l| !l.trim().is_empty())
        .collect();
    lines[lines.len().saturating_sub(5)..].join(" | ")
}

impl Computer for ThisComputer {
    fn places(&self) -> &Places {
        &self.places
    }

    fn find_cli(&self, preset: &'static str) -> BoxFuture<'_, Option<PathBuf>> {
        Box::pin(async move { crate::runtime::probe::probe_preset(preset).await.map(|c| PathBuf::from(c.binary_path)) })
    }

    fn run<'a>(&'a self, program: &'a Path, args: &'a [String]) -> BoxFuture<'a, Result<(), RunError>> {
        Box::pin(async move {
            use std::process::Stdio;
            // `command_for`: an npm `.cmd` shim on Windows goes through `cmd.exe /C`. No shell
            // otherwise; the arguments are a vector, and the one this app puts in is its own path.
            let mut cmd = crate::runtime::shellenv::command_for(program);
            crate::runtime::shellenv::apply(&mut cmd, &Default::default());
            cmd.args(args)
                .current_dir(&self.places.home)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);
            #[cfg(target_os = "windows")]
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
            let line = format!("{} {}", program.display(), args.join(" "));
            let output = match tokio::time::timeout(CLI_TIMEOUT, cmd.output()).await {
                Err(_) => {
                    // Dropping the future dropped the child, which `kill_on_drop` stops.
                    eprintln!("[external] {}초 안에 끝나지 않아 멈췄습니다: {line}", CLI_TIMEOUT.as_secs());
                    return Err(RunError::TimedOut);
                }
                Ok(Err(e)) => {
                    eprintln!("[external] 실행하지 못했습니다: {line}: {e}");
                    return Err(RunError::Failed(e.to_string()));
                }
                Ok(Ok(output)) => output,
            };
            let text = format!("{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
            if output.status.success() {
                eprintln!("[external] {line}");
                Ok(())
            } else {
                let detail = format!("exit {:?}: {}", output.status.code(), tail(&text));
                eprintln!("[external] 실패했습니다: {line} ({detail})");
                Err(RunError::Failed(detail))
            }
        })
    }
}

#[cfg(test)]
mod tests;
