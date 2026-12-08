// Ported from desktop/src-tauri/src/shellenv.rs @ 1b877a8
// PATH as the user's login shell sees it.
//
// A GUI process on macOS is started by launchd, not by a shell, so it inherits a minimal
// PATH — roughly /usr/bin:/bin:/usr/sbin:/sbin. Anything installed by Homebrew, nvm, uv or
// asdf is missing. That is invisible for the agent binary itself, which is launched by an
// absolute path, but it breaks every stdio MCP server the agent then tries to start:
//
//   tracker: node …/mcp-tracker.js
//     ✘ ENOENT: Executable not found in $PATH: "node"
//
// So the agent runs in the right directory and reads the right config, yet comes up with no
// tools. Asking the login shell once and passing the result to child processes fixes it.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::OnceLock;

/// Cached because it costs a shell startup (profile scripts and all) to compute.
///
/// Only a success is cached. Caching a failure would be worse than not caching at all: the probe
/// competes with whatever else the machine is doing, so one busy moment — a release build
/// saturating the cores, say — is enough to time it out, and the app would then run every agent
/// under the minimal PATH until it was restarted. That is the failure this module exists to
/// prevent, made permanent by the cache meant to make it cheap.
static LOGIN_PATH: OnceLock<String> = OnceLock::new();

/// Failed probes so far. Retrying forever would put a shell startup in front of every spawn on a
/// machine where the probe genuinely cannot work; a few attempts covers a transient stall.
static FAILURES: AtomicU32 = AtomicU32::new(0);
const MAX_ATTEMPTS: u32 = 3;

/// PATH from an interactive login shell, or None when it cannot be determined.
pub fn login_path() -> Option<&'static str> {
    if let Some(cached) = LOGIN_PATH.get() {
        return Some(cached.as_str());
    }
    if FAILURES.load(Ordering::Relaxed) >= MAX_ATTEMPTS {
        return None;
    }
    match resolve() {
        // Two callers racing here both resolve; whichever lands first wins and the other's
        // answer is dropped. Same value either way, so the wasted shell startup is the whole cost.
        Some(path) => Some(LOGIN_PATH.get_or_init(|| path).as_str()),
        None => {
            FAILURES.fetch_add(1, Ordering::Relaxed);
            None
        }
    }
}

/// Markers around the value, so startup chatter from an rc file — version notices, greetings,
/// anything a plugin prints — is discarded instead of being parsed as part of PATH.
#[cfg(unix)]
const OPEN: &str = "<<IT_PATH:";
#[cfg(unix)]
const CLOSE: &str = ":IT_PATH>>";

/// Giving up beats freezing: an rc file that blocks would otherwise hang the first probe,
/// and with it the settings screen, forever.
///
/// Generous because the shell being probed is the user's real one, with every plugin and version
/// manager it loads — measured at ~1.5s idle on a normal setup, and several times that while the
/// machine is busy. The old 5s was close enough to that to lose the race under load.
#[cfg(unix)]
const RESOLVE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

#[cfg(unix)]
fn resolve() -> Option<String> {
    let shell = std::env::var("SHELL").ok().filter(|s| !s.is_empty())?;
    // `-i` as well as `-l`: with zsh — the macOS default — a login shell reads .zprofile
    // but only an interactive one reads .zshrc, and .zshrc is where PATH is actually
    // assembled on a normal setup (Homebrew's shellenv, nvm, ~/.local/bin). Without it this
    // returns whatever PATH the app was started with, which under launchd is the minimal
    // one this module exists to escape — the failure it was meant to fix, unfixed.
    // printf avoids the trailing newline that echo would add.
    let script = format!("printf %s%s%s '{OPEN}' \"$PATH\" '{CLOSE}'");
    extract(&run_login_shell(&shell, &script)?)
}

/// What `script` prints in the user's interactive login shell, or None when it did not finish in
/// time.
#[cfg(unix)]
fn run_login_shell(shell: &str, script: &str) -> Option<String> {
    let mut child = std::process::Command::new(shell)
        .args(["-l", "-i", "-c", script])
        // No terminal is attached, so an rc file that reads from stdin must see EOF rather
        // than wait. stderr is dropped: job-control warnings from `-i` are expected noise.
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;

    let (tx, rx) = std::sync::mpsc::channel();
    let mut stdout = child.stdout.take()?;
    std::thread::spawn(move || {
        let mut buf = String::new();
        use std::io::Read;
        let _ = stdout.read_to_string(&mut buf);
        let _ = tx.send(buf);
    });
    let out = match rx.recv_timeout(RESOLVE_TIMEOUT) {
        Ok(buf) => buf,
        Err(_) => {
            let _ = child.kill();
            return None;
        }
    };
    let _ = child.wait();
    Some(out)
}

/// Markers around each variable [`login_vars`] reads.
#[cfg(unix)]
const VAR_OPEN: &str = "<<IT_VAR:";
#[cfg(unix)]
const VAR_CLOSE: &str = ":IT_VAR>>";

/// The values the user's login shell gives `names` (each a plain variable name), leaving out the
/// unset and the empty. Not cached: a caller asks rarely (a click), and the answer may have changed.
#[cfg(unix)]
pub fn login_vars(names: &[&str]) -> std::collections::HashMap<String, String> {
    let names: Vec<&str> = names
        .iter()
        .copied()
        .filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
        .collect();
    let Some(shell) = std::env::var("SHELL").ok().filter(|s| !s.is_empty()) else { return Default::default() };
    if names.is_empty() {
        return Default::default();
    }
    // `NAME=value` between markers, one pair a name; printf's `%s` keeps the value as it is.
    let script: String = names
        .iter()
        .map(|n| format!("printf '%s%s=%s%s' '{VAR_OPEN}' '{n}' \"${{{n}-}}\" '{VAR_CLOSE}';"))
        .collect();
    run_login_shell(&shell, &script).map(|out| extract_vars(&out, &names)).unwrap_or_default()
}

#[cfg(not(unix))]
pub fn login_vars(_names: &[&str]) -> std::collections::HashMap<String, String> {
    Default::default()
}

/// The marked `NAME=value` pairs of `names` in a shell's output, empty values left out.
#[cfg(unix)]
fn extract_vars(out: &str, names: &[&str]) -> std::collections::HashMap<String, String> {
    let mut vars = std::collections::HashMap::new();
    let mut rest = out;
    while let Some(start) = rest.find(VAR_OPEN) {
        let after = &rest[start + VAR_OPEN.len()..];
        let Some(end) = after.find(VAR_CLOSE) else { break };
        if let Some((name, value)) = after[..end].split_once('=') {
            if names.contains(&name) && !value.trim().is_empty() {
                vars.entry(name.to_string()).or_insert_with(|| value.to_string());
            }
        }
        rest = &after[end + VAR_CLOSE.len()..];
    }
    vars
}

/// Pulls the marked value out of the shell's output.
#[cfg(unix)]
fn extract(out: &str) -> Option<String> {
    let start = out.find(OPEN)? + OPEN.len();
    let end = out[start..].find(CLOSE)? + start;
    let path = out[start..end].trim().to_string();
    (!path.is_empty()).then_some(path)
}

#[cfg(not(unix))]
fn resolve() -> Option<String> {
    // Windows hands a process whatever PATH its parent had. Installing a CLI writes the new PATH
    // to the registry, but explorer.exe — and therefore every app launched from it — keeps the old
    // copy until the user signs out. Reading the registry is what lets a freshly installed agent
    // be found without a reboot; `where.exe claude` succeeding in a new terminal while the app saw
    // nothing is exactly this.
    let mut parts: Vec<String> = Vec::new();
    for key in [
        r"HKCU\Environment",
        r"HKLM\SYSTEM\CurrentControlSet\Control\Session Manager\Environment",
    ] {
        if let Some(value) = read_registry_path(key) {
            parts.push(value);
        }
    }
    // The process PATH still matters: it carries anything set for this session only.
    if let Ok(current) = std::env::var("PATH") {
        parts.push(current);
    }
    if parts.is_empty() {
        return None;
    }

    // Duplicates are harmless but make the variable long enough to hit limits, so they are dropped.
    let mut seen = std::collections::HashSet::new();
    let merged: Vec<String> = parts
        .join(";")
        .split(';')
        .map(str::trim)
        .filter(|e| !e.is_empty())
        .map(expand_env)
        .filter(|e| seen.insert(e.to_ascii_lowercase()))
        .collect();
    (!merged.is_empty()).then(|| merged.join(";"))
}

/// The `Path` value of a registry key, via `reg query` so no extra crate is needed.
#[cfg(not(unix))]
fn read_registry_path(key: &str) -> Option<String> {
    let out = std::process::Command::new("reg")
        .args(["query", key, "/v", "Path"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    // `    Path    REG_EXPAND_SZ    C:\...;C:\...`
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .find_map(|line| {
            let mut parts = line.split_whitespace();
            parts.next().filter(|n| n.eq_ignore_ascii_case("Path"))?;
            parts.next()?; // the type column
            let rest = line.split_once("_SZ")?.1.trim();
            (!rest.is_empty()).then(|| rest.to_string())
        })
}

/// Expands `%NAME%` references, which REG_EXPAND_SZ entries are full of.
#[cfg(not(unix))]
fn expand_env(entry: &str) -> String {
    let mut out = String::with_capacity(entry.len());
    let mut rest = entry;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        match after.find('%') {
            Some(end) => {
                let name = &after[..end];
                match std::env::var(name) {
                    Ok(value) => out.push_str(&value),
                    // Leave an unknown variable as it was rather than dropping the whole entry.
                    Err(_) => {
                        out.push('%');
                        out.push_str(name);
                        out.push('%');
                    }
                }
                rest = &after[end + 1..];
            }
            None => {
                out.push('%');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// A command that can actually start `program`.
///
/// Windows cannot CreateProcess a `.cmd` or `.bat`, and npm/pnpm/yarn install their global CLIs as
/// exactly those shims — so `claude.cmd` resolved fine and then failed to launch. Those are run
/// through `cmd.exe /C` instead.
pub fn command_for(program: &std::path::Path) -> tokio::process::Command {
    #[cfg(target_os = "windows")]
    {
        let is_shim = program
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"));
        if is_shim {
            let mut cmd = tokio::process::Command::new("cmd.exe");
            cmd.arg("/C").arg(program);
            return cmd;
        }
    }
    tokio::process::Command::new(program)
}

/// Applies the login PATH to a command, unless the caller already set one explicitly.
pub fn apply(cmd: &mut tokio::process::Command, overrides: &std::collections::HashMap<String, String>) {
    if overrides.contains_key("PATH") {
        return;
    }
    if let Some(path) = login_path() {
        cmd.env("PATH", path);
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn wrap(path: &str) -> String {
        format!("{OPEN}{path}{CLOSE}")
    }

    #[test]
    fn reads_each_marked_variable_and_nothing_else() {
        let out = format!(
            "banner\n{VAR_OPEN}OLLAMA_MODELS=/Volumes/x/ollama{VAR_CLOSE}{VAR_OPEN}HF_HOME={VAR_CLOSE}{VAR_OPEN}OTHER=/x{VAR_CLOSE}{VAR_OPEN}LLAMA_CACHE=/a=b{VAR_CLOSE}"
        );
        let vars = extract_vars(&out, &["OLLAMA_MODELS", "HF_HOME", "LLAMA_CACHE"]);
        assert_eq!(vars.get("OLLAMA_MODELS").map(String::as_str), Some("/Volumes/x/ollama"));
        assert_eq!(vars.get("LLAMA_CACHE").map(String::as_str), Some("/a=b"));
        assert!(!vars.contains_key("HF_HOME"), "empty is unset");
        assert!(!vars.contains_key("OTHER"), "only what was asked for");
    }

    #[test]
    fn reads_the_marked_value() {
        assert_eq!(extract(&wrap("/opt/homebrew/bin:/usr/bin")).as_deref(), Some("/opt/homebrew/bin:/usr/bin"));
    }

    /// An rc file that greets, warns or prints a version banner must not end up in PATH —
    /// this is the reason the value is delimited rather than read as the whole of stdout.
    #[test]
    fn ignores_startup_chatter_around_it() {
        let noisy = format!("nvm: v20.11.0 loaded\n{}\nzsh: you have mail\n", wrap("/usr/bin:/bin"));
        assert_eq!(extract(&noisy).as_deref(), Some("/usr/bin:/bin"));
    }

    /// A shell that died before printing, or printed nothing usable, must resolve to None so
    /// the caller leaves the inherited PATH alone instead of clearing it.
    #[test]
    fn unusable_output_yields_nothing() {
        assert_eq!(extract("command not found"), None);
        assert_eq!(extract(&format!("{OPEN}no closing marker")), None);
        assert_eq!(extract(&wrap("   ")), None);
    }
}
