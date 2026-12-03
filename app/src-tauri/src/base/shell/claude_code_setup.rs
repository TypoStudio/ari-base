//! Claude Code, set up from the runner guide with two presses: the vendor's own installer, and a
//! terminal window for the vendor's own sign-in.
//!
//! Why the guide offers it: the AI apps people already have — Claude Desktop, Windows' Copilot — are
//! chat apps that take no conversation from another program, so detection (`runtime::probe`) has
//! nothing in them to use. (Claude Desktop's own copy of Claude Code is found when it has one; it
//! downloads one only after its Code tab is used.) Claude Code is the agent most people can sign in
//! to with the subscription they already have.
//!
//! What runs is fixed here, never given by a page: the installer named in Claude Code's setup
//! documentation (`code.claude.com/docs/en/setup`), from its fixed `https://claude.ai` address,
//! through the system's own shell by absolute path, with no window. The installer checks the
//! binary it downloads against the vendor's manifest; this app does not pin a hash of its own (the
//! vendor's script changes with every release). It needs no administrator rights and installs to
//! the user's own `~/.local/bin`, which detection already searches.
//!
//! Sign-in is the CLI's own `claude auth login` in a terminal window the person sees and answers.
//! Nothing here reads, automates or shows the sign-in; the window is theirs.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::Serialize;
use tokio::io::AsyncReadExt;

use crate::runtime::probe;

/// The installer scripts, from Claude Code's setup documentation.
pub const INSTALL_SH: &str = "https://claude.ai/install.sh";
pub const INSTALL_PS1: &str = "https://claude.ai/install.ps1";

/// How long the installer may take: it downloads one binary of some hundred megabytes.
const INSTALL_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// How much of the installer's output the log keeps when it fails.
const LOG_TAIL_LINES: usize = 20;

/// The codes a failure is told to the page by; the page words them.
pub mod codes {
    /// Another install is running.
    pub const BUSY: &str = "busy";
    /// Not on macOS or Windows.
    pub const UNSUPPORTED: &str = "unsupported";
    /// The installer did not finish (no connection, a refused download, …); the log has its output.
    pub const FAILED: &str = "failed";
    /// The installer ran past [`super::INSTALL_TIMEOUT`] and was stopped.
    pub const TIMED_OUT: &str = "timed_out";
    /// No Claude Code is found on this computer (sign-in before install, or an install detection
    /// cannot see).
    pub const NOT_FOUND: &str = "not_found";
}

/// What the guide shows about Claude Code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeCodeView {
    /// Detection found the Claude Code CLI on this computer.
    pub found: bool,
    /// The guide may offer the one-press install and the sign-in window here.
    pub installable: bool,
    /// The command a person would type in a terminal to install it themselves.
    pub command: &'static str,
}

/// The view for this computer, given whether detection found Claude Code.
pub fn view(found: bool) -> ClaudeCodeView {
    ClaudeCodeView { found, installable: supported(), command: manual_command() }
}

/// Where the one-press install and the sign-in window are offered: the platforms whose terminal
/// this app knows how to open.
pub fn supported() -> bool {
    cfg!(any(target_os = "macos", target_os = "windows"))
}

/// The documented command for this platform, for a person to type.
pub fn manual_command() -> &'static str {
    if cfg!(target_os = "windows") {
        "irm https://claude.ai/install.ps1 | iex"
    } else {
        "curl -fsSL https://claude.ai/install.sh | bash"
    }
}

/// Windows PowerShell by its absolute path, so no `powershell.exe` earlier on PATH is run instead.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn powershell() -> PathBuf {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
    Path::new(&root).join("System32").join("WindowsPowerShell").join("v1.0").join("powershell.exe")
}

/// The installer as one command: program and arguments.
fn installer() -> (PathBuf, Vec<String>) {
    if cfg!(target_os = "windows") {
        (
            powershell(),
            vec![
                "-NoProfile".into(),
                "-NonInteractive".into(),
                "-Command".into(),
                format!("irm {INSTALL_PS1} | iex"),
            ],
        )
    } else {
        // `pipefail`: a download that fails fails the command, rather than `bash` reading nothing
        // and exiting 0.
        (PathBuf::from("/bin/bash"), vec!["-c".into(), format!("set -o pipefail; curl -fsSL {INSTALL_SH} | bash")])
    }
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from)
}

/// The installer's output for the log: no control characters, the last lines only.
fn tail(output: &str) -> String {
    let lines: Vec<String> = output
        .lines()
        .map(crate::logbuf::strip_ansi)
        .map(|l| l.chars().filter(|c| !c.is_control() || *c == '\t').collect::<String>())
        .filter(|l| !l.trim().is_empty())
        .collect();
    lines[lines.len().saturating_sub(LOG_TAIL_LINES)..].join(" | ")
}

/// Claude Code as detection finds it now.
pub async fn find() -> Option<probe::CliCandidate> {
    probe::probe_claude_code().await
}

/// Runs the vendor's installer and answers whether detection finds Claude Code after it. One at a
/// time, app-wide.
pub async fn install() -> Result<ClaudeCodeView, &'static str> {
    static RUNNING: AtomicBool = AtomicBool::new(false);
    if !supported() {
        return Err(codes::UNSUPPORTED);
    }
    if RUNNING.swap(true, Ordering::SeqCst) {
        return Err(codes::BUSY);
    }
    struct Release;
    impl Drop for Release {
        fn drop(&mut self) {
            RUNNING.store(false, Ordering::SeqCst);
        }
    }
    let _release = Release;

    let (program, args) = installer();
    let mut cmd = tokio::process::Command::new(&program);
    cmd.args(&args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    if let Some(home) = home() {
        cmd.current_dir(home);
    }
    #[cfg(target_os = "windows")]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    eprintln!("[guide] Claude Code 를 설치합니다 ({})", manual_command());
    let mut child = cmd.spawn().map_err(|e| {
        eprintln!("[guide] Claude Code 설치 프로그램을 시작하지 못했습니다: {e}");
        codes::FAILED
    })?;
    let (mut out, mut err) = (child.stdout.take(), child.stderr.take());
    let read = async {
        let (mut o, mut e) = (Vec::new(), Vec::new());
        let read_out = async {
            if let Some(s) = out.as_mut() {
                let _ = s.read_to_end(&mut o).await;
            }
        };
        let read_err = async {
            if let Some(s) = err.as_mut() {
                let _ = s.read_to_end(&mut e).await;
            }
        };
        futures::join!(read_out, read_err);
        let status = child.wait().await;
        (status, o, e)
    };
    let (status, stdout, stderr) = match tokio::time::timeout(INSTALL_TIMEOUT, read).await {
        Ok(done) => done,
        Err(_) => {
            // Dropping the future dropped the child, which `kill_on_drop` stops.
            eprintln!("[guide] Claude Code 설치가 {}분 안에 끝나지 않아 멈췄습니다", INSTALL_TIMEOUT.as_secs() / 60);
            return Err(codes::TIMED_OUT);
        }
    };
    let output = format!("{}\n{}", String::from_utf8_lossy(&stdout), String::from_utf8_lossy(&stderr));
    match status {
        Ok(s) if s.success() => {}
        Ok(s) => {
            eprintln!("[guide] Claude Code 설치가 실패했습니다 (exit {:?}): {}", s.code(), tail(&output));
            return Err(codes::FAILED);
        }
        Err(e) => {
            eprintln!("[guide] Claude Code 설치를 기다리지 못했습니다: {e}");
            return Err(codes::FAILED);
        }
    }
    let found = find().await.is_some();
    if found {
        eprintln!("[guide] Claude Code 를 설치했습니다");
    } else {
        eprintln!("[guide] 설치 프로그램은 끝났지만 Claude Code 를 찾지 못했습니다: {}", tail(&output));
    }
    Ok(view(found))
}

/// `value` as a PowerShell single-quoted string. PowerShell takes the typographic single quotes as
/// quotes too, so each of them is doubled as well as `'`.
#[cfg_attr(not(any(test, target_os = "windows")), allow(dead_code))]
fn powershell_quoted(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('\'');
    for c in value.chars() {
        if matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}') {
            out.push(c);
        }
        out.push(c);
    }
    out.push('\'');
    out
}

/// `value` as a POSIX shell single-quoted word.
#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
fn sh_quoted(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Opens a terminal window running `<claude> auth login`, the CLI's own sign-in, for the person to
/// finish there. Answers once the window is asked for, not when the sign-in ends.
pub async fn open_sign_in() -> Result<(), &'static str> {
    if !supported() {
        return Err(codes::UNSUPPORTED);
    }
    let found = find().await.ok_or(codes::NOT_FOUND)?;
    open_terminal(&found.binary_path).map_err(|e| {
        eprintln!("[guide] Claude Code 로그인 창을 열지 못했습니다: {e}");
        codes::FAILED
    })?;
    eprintln!("[guide] Claude Code 로그인 창을 열었습니다");
    Ok(())
}

#[cfg(target_os = "windows")]
fn open_terminal(binary: &str) -> std::io::Result<()> {
    use std::os::windows::process::CommandExt;
    // A console of its own that stays after the sign-in ends, so its last line can be read.
    const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
    let mut cmd = std::process::Command::new(powershell());
    cmd.args(["-NoExit", "-NoProfile", "-Command", &format!("& {} auth login", powershell_quoted(binary))])
        .creation_flags(CREATE_NEW_CONSOLE);
    if let Some(home) = home() {
        cmd.current_dir(home);
    }
    cmd.spawn().map(|_| ())
}

#[cfg(target_os = "macos")]
fn open_terminal(binary: &str) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    // Terminal runs a `.command` file it is handed in a new window. The file is the app's own,
    // private, and removed a minute later (Terminal has read it by then).
    let file = std::env::temp_dir().join(format!("claude-sign-in-{}.command", uuid::Uuid::new_v4()));
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o700).open(&file)?;
    writeln!(f, "#!/bin/sh\ncd\n{} auth login", sh_quoted(binary))?;
    drop(f);
    std::process::Command::new("/usr/bin/open").args(["-a", "Terminal"]).arg(&file).spawn()?;
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_secs(60)).await;
        let _ = std::fs::remove_file(file);
    });
    Ok(())
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
fn open_terminal(_binary: &str) -> std::io::Result<()> {
    Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "no terminal to open"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_installer_is_the_documented_one_from_a_fixed_https_address() {
        let (program, args) = installer();
        assert!(program.is_absolute(), "the shell is run by its absolute path");
        let script = args.last().unwrap();
        if cfg!(target_os = "windows") {
            assert_eq!(script, "irm https://claude.ai/install.ps1 | iex");
            assert!(args.iter().any(|a| a == "-NonInteractive"));
        } else {
            assert_eq!(script, "set -o pipefail; curl -fsSL https://claude.ai/install.sh | bash");
        }
        assert!(script.contains(manual_command()), "what runs is what the guide shows a person");
    }

    #[test]
    fn a_path_is_quoted_whole_for_either_shell() {
        assert_eq!(powershell_quoted(r"C:\Users\a b\.local\bin\claude.exe"), r"'C:\Users\a b\.local\bin\claude.exe'");
        assert_eq!(powershell_quoted("C:\\Users\\o'n\\claude.exe"), "'C:\\Users\\o''n\\claude.exe'");
        assert_eq!(powershell_quoted("x\u{2019}; calc"), "'x\u{2019}\u{2019}; calc'");
        assert_eq!(sh_quoted("/Users/a b/.local/bin/claude"), "'/Users/a b/.local/bin/claude'");
        assert_eq!(sh_quoted("/Users/o'n/claude"), r"'/Users/o'\''n/claude'");
    }

    #[test]
    fn the_failure_log_keeps_the_last_lines_without_control_characters() {
        let output = (1..=30).map(|n| format!("\x1b[31mline {n}\x07\x1b[0m")).collect::<Vec<_>>().join("\n");
        let kept = tail(&output);
        assert!(kept.starts_with("line 11 |"), "{kept}");
        assert!(kept.ends_with("line 30"), "{kept}");
        assert!(!kept.chars().any(|c| c.is_control()));
    }

    #[test]
    fn the_view_is_camel_case() {
        let v = ClaudeCodeView { found: false, installable: true, command: "x" };
        assert_eq!(
            serde_json::to_value(&v).unwrap(),
            serde_json::json!({ "found": false, "installable": true, "command": "x" })
        );
    }
}
