//! `runners.ask` — one question to a runner, one answer back (RLY-5-106, plan P4 §4.1).
//!
//! An ask spends the user's own account on a page's prompt, so its limits are the feature
//! (security review §4.4 rule 6, S-11):
//!
//! - **No tools and no MCP.** Only runners for which that is established can be asked
//!   ([`eligible`]): every HTTP runner, and claude launched with the app's own argv
//!   ([`claude_argv`]). Every other CLI is refused with `ask_runner_unsupported` before anything is
//!   spawned.
//! - **The app's folder.** The runner runs once, in an owner-only directory the app names under
//!   the origin's scratch area ([`Scratch`]), holding nothing but copies of the files the question
//!   came with. It is removed when the ask ends — answered, failed, or dropped mid-run.
//! - **Never the page's mode.** The launch names its own mode; the runner's stored mode, effort and
//!   argument template are not read.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use super::context::OriginFile;
use super::runners::{CliRunner, HttpRunner, Runner};
use super::RuntimeContext;

/// Long enough for a model to read a few screenshots and write a page; a draft that takes longer
/// than this is a runner that is stuck.
pub const ASK_TIMEOUT: Duration = Duration::from_secs(240);

/// The mode a claude ask is launched in: the CLI's asking mode, which claude 2.1.325 calls `manual`
/// (`default` is no longer among `--permission-mode`'s choices, plan §1.9). With
/// `--permission-prompts none` nothing that would ask can run.
pub const CLAUDE_ASKING_MODE: &str = "manual";

/// A runner an ask may use — one for which "no tools" is established (plan §4.1).
#[derive(Debug, Clone, Copy)]
pub enum AskRunner<'a> {
    /// One request through the runner's dialect with no tools: there is no code path that attaches
    /// any.
    Http(&'a HttpRunner),
    /// Launched with [`claude_argv`], never with the runner's own template.
    Claude(&'a CliRunner),
}

/// Which runners can be asked. An allow-list: claude and HTTP. Everything else — the presets that
/// act without asking (aider `--yes`, goose, cursor-agent, q, plandex, openhands, gptme, continue,
/// custom; see `runners::oneshot_policy`), and codex, gemini, antigravity and aider's restricted
/// form, whose read tools were not shown to be removable — is `None` until a no-tools launch is
/// verified for it.
pub fn eligible(runner: &Runner) -> Option<AskRunner<'_>> {
    match runner {
        Runner::Http(http) => Some(AskRunner::Http(http)),
        Runner::Cli(cli) if cli.r#type == "claude" => Some(AskRunner::Claude(cli)),
        Runner::Cli(_) => None,
    }
}

/// claude's whole argv for one question, from claude 2.1.325's `--help`. `--restricted` removes the
/// tools that run commands and confines the file tools to the working directory;
/// `--tools ""` removes the rest — or leaves `Read` alone when the question came with files, which
/// reach the model only as paths in its folder (the plan's one stated exception to "no tools");
/// `--strict-mcp-config` with a config that names no server loads none of the user's. The prompt
/// goes on stdin. Nothing here comes from the runner record.
pub(crate) fn claude_argv(effort: Option<&str>, read_files: bool) -> Vec<String> {
    let tools = if read_files { "Read" } else { "" };
    let mut argv: Vec<String> = [
        "-p",
        "--restricted",
        "--tools",
        tools,
        "--permission-mode",
        CLAUDE_ASKING_MODE,
        "--permission-prompts",
        "none",
        "--strict-mcp-config",
        "--mcp-config",
        r#"{"mcpServers":{}}"#,
        "--disable-slash-commands",
        "--no-session-persistence",
    ]
    .map(String::from)
    .to_vec();
    if let Some(level) = effort.filter(|e| matches!(*e, "low" | "medium" | "high")) {
        argv.extend(["--effort".to_string(), level.to_string()]);
    }
    argv
}

/// The runner as an ask launches it: its binary and environment, the app's argv, the prompt on
/// stdin, no session to resume, and none of its stored defaults.
fn claude_for_one_question(cli: &CliRunner, effort: Option<&str>, read_files: bool) -> CliRunner {
    CliRunner {
        args_template: claude_argv(effort, read_files),
        stdin_mode: "stdin".into(),
        cwd_required: true,
        native_session: None,
        default_mode: None,
        default_effort: None,
        ..cli.clone()
    }
}

/// An ask's folder: `<origin scratch>/ask/<uuid v4>`, owner-only, named by the app (never after
/// anything the page sent — security review S-02), removed when this is dropped.
pub(crate) struct Scratch(PathBuf);

/// A folder under `ask/` older than this belongs to no live ask (the time cap is 240 s), so it is
/// what a crashed app left behind.
const STALE: Duration = Duration::from_secs(600);

impl Scratch {
    pub(crate) fn make(ctx: &dyn RuntimeContext, deployment_id: &str) -> Result<Scratch, String> {
        let root = ctx.origin_file(deployment_id, OriginFile::Scratch).join("ask");
        sweep(&root);
        let dir = root.join(uuid::Uuid::new_v4().simple().to_string());
        crate::storage::create_private_dir(&dir).map_err(|e| format!("작업 폴더를 만들 수 없습니다: {e}"))?;
        // The mode is the leaf's own even where the parents already existed with another.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
                .map_err(|e| format!("작업 폴더를 만들 수 없습니다: {e}"))?;
        }
        Ok(Scratch(dir))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Removes what earlier asks left under `root` when the app did not get to: entries older than
/// [`STALE`].
fn sweep(root: &Path) {
    let Ok(entries) = std::fs::read_dir(root) else { return };
    for entry in entries.flatten() {
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age > STALE);
        if old {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

pub async fn ask(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    runner: AskRunner<'_>,
    model: &str,
    effort: Option<&str>,
    prompt: &str,
    attachments: &[PathBuf],
) -> Result<String, String> {
    let scratch = Scratch::make(ctx, deployment_id)?;
    let runner = match runner {
        AskRunner::Claude(cli) => Runner::Cli(claude_for_one_question(cli, effort, !attachments.is_empty())),
        AskRunner::Http(http) => Runner::Http(http.clone()),
    };
    ask_in(scratch.path(), &runner, model, prompt, attachments, ASK_TIMEOUT).await
}

/// Kills the child's process group if the ask is dropped while it runs — the command future going
/// away must not leave an agent spending the user's account with no time cap. Disarmed once the
/// transport has returned (it reaps its own child).
struct KillOnDrop {
    progress: tokio::sync::mpsc::UnboundedReceiver<super::transports::RunProgress>,
    pid: Option<u32>,
    armed: bool,
}

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        while let Ok(event) = self.progress.try_recv() {
            if let super::transports::RunProgress::Started { pid } = event {
                self.pid = Some(pid);
            }
        }
        #[cfg(unix)]
        if let Some(pid) = self.pid.and_then(|p| i32::try_from(p).ok()).filter(|p| *p > 0) {
            // The transport puts the child in a group of its own (`process_group(0)`).
            unsafe {
                libc::killpg(pid, libc::SIGKILL);
            }
        }
    }
}

async fn ask_in(
    dir: &Path,
    runner: &Runner,
    model: &str,
    prompt: &str,
    attachments: &[PathBuf],
    timeout: Duration,
) -> Result<String, String> {
    let mut names = Vec::with_capacity(attachments.len());
    for (index, source) in attachments.iter().enumerate() {
        let file = source.file_name().and_then(|n| n.to_str()).unwrap_or("file");
        let name = format!("{}-{}", index + 1, file);
        std::fs::copy(source, dir.join(&name)).map_err(|e| format!("첨부 파일을 준비할 수 없습니다: {e}"))?;
        names.push(format!("./{name}"));
    }
    let text = if names.is_empty() {
        prompt.to_string()
    } else {
        format!(
            "[첨부 파일 — 작업 폴더에 있는 아래 파일을 직접 열어 보고 참고하세요]\n{}\n\n{prompt}",
            names.join("\n")
        )
    };

    let cancel = Arc::new(AtomicBool::new(false));
    let (progress, rx) = tokio::sync::mpsc::unbounded_channel();
    let mut guard = KillOnDrop { progress: rx, pid: None, armed: true };
    let cwd = dir.display().to_string();
    let run = super::transports::run(
        runner,
        model,
        &text,
        Some(&cwd),
        cancel.clone(),
        &[],
        None,
        super::transports::LogPaths {
            stdout: dir.join("stdout.log"),
            stderr: dir.join("stderr.log"),
        },
        progress,
    );
    tokio::pin!(run);
    let result = tokio::select! {
        result = &mut run => {
            guard.armed = false;
            result?
        }
        _ = tokio::time::sleep(timeout) => {
            // The child is ended through the transport's own cancel path rather than by dropping
            // the future, which would leave it running.
            cancel.store(true, Ordering::SeqCst);
            let _ = run.await;
            guard.armed = false;
            return Err("러너가 제한 시간 안에 답하지 않았습니다.".to_string());
        }
    };
    guard.armed = false;

    if result.text.trim().is_empty() {
        return Err(super::transports::no_answer_reason(&dir.join("stderr.log")));
    }
    Ok(result.text)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::runtime::runners::CliRunner;
    use std::os::unix::fs::PermissionsExt;

    /// A CLI that reports where it ran and what it was told, and lists that directory.
    fn script(dir: &Path, body: &str) -> Runner {
        let path = dir.join("fake-cli.sh");
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        Runner::Cli(CliRunner {
            id: "rnr_fake".into(),
            r#type: "custom".into(),
            name: "fake".into(),
            binary: path.display().to_string(),
            args_template: vec!["{{prompt}}".into()],
            stdin_mode: "arg".into(),
            models: vec![],
            cwd_required: true,
            env: Default::default(),
            native_session: None,
            default_mode: None,
            default_effort: None,
            account: None,
            account_dir: None,
        })
    }

    #[tokio::test]
    async fn the_runner_reads_the_attachments_from_its_own_folder() {
        let home = tempfile::tempdir().unwrap();
        let run = home.path().join("run");
        std::fs::create_dir_all(&run).unwrap();
        let shot = home.path().join("shot.png");
        std::fs::write(&shot, b"png-bytes").unwrap();
        let runner = script(home.path(), "echo \"cwd=$(pwd)\"; ls; printf '%s' \"$1\" | head -3");

        let answer = ask_in(&run, &runner, "", "제목을 다듬어 주세요", &[shot], Duration::from_secs(30))
            .await
            .expect("an answer");

        let canonical = std::fs::canonicalize(&run).unwrap();
        assert!(answer.contains(&format!("cwd={}", canonical.display())), "{answer}");
        assert!(answer.contains("1-shot.png"), "the copy is in the folder: {answer}");
        assert!(answer.contains("./1-shot.png"), "and named in the prompt: {answer}");
    }

    /// The negative control first: the allow-list is claude and HTTP, so every other CLI preset —
    /// including the ones a new build adds — is refused, as are `custom` and an unknown type.
    #[test]
    fn only_claude_and_http_runners_can_be_asked() {
        use crate::runtime::runners::{CLI_PRESETS, HTTP_PRESETS, ONESHOT_POLICIES};
        let cli = |t: &str| Runner::Cli(CliRunner { r#type: t.into(), ..Default::default() });
        for preset in CLI_PRESETS {
            let askable = eligible(&cli(preset.r#type)).is_some();
            assert_eq!(askable, preset.r#type == "claude", "{}", preset.r#type);
        }
        for (t, _) in ONESHOT_POLICIES {
            assert!(eligible(&cli(t)).is_none(), "{t} acts without asking");
        }
        for t in ["custom", "something-new"] {
            assert!(eligible(&cli(t)).is_none(), "{t}");
        }
        for preset in HTTP_PRESETS {
            let http = Runner::Http(HttpRunner { r#type: preset.r#type.into(), ..Default::default() });
            assert!(matches!(eligible(&http), Some(AskRunner::Http(_))), "{}", preset.r#type);
        }
    }

    /// Rule 6: no tool at all, no MCP server, the asking mode named — and `Read` alone only when
    /// files came with the question. An effort nobody defined is dropped.
    #[test]
    fn claude_is_asked_with_no_tools_unless_files_came_with_the_question() {
        let bare = claude_argv(None, false);
        let at = |argv: &[String], flag: &str| argv[argv.iter().position(|a| a == flag).expect(flag) + 1].clone();
        assert_eq!(bare[0], "-p");
        assert_eq!(at(&bare, "--tools"), "");
        assert_eq!(at(&bare, "--permission-mode"), "manual");
        assert_eq!(at(&bare, "--permission-prompts"), "none");
        assert_eq!(at(&bare, "--mcp-config"), r#"{"mcpServers":{}}"#);
        for flag in ["--restricted", "--strict-mcp-config", "--disable-slash-commands", "--no-session-persistence"] {
            assert!(bare.iter().any(|a| a == flag), "{flag}: {bare:?}");
        }
        assert!(!bare.iter().any(|a| a == "--effort"));

        let with_files = claude_argv(Some("medium"), true);
        assert_eq!(at(&with_files, "--tools"), "Read");
        assert_eq!(at(&with_files, "--effort"), "medium");
        assert!(!claude_argv(Some("ludicrous"), false).iter().any(|a| a == "--effort"));
    }

    /// The runner record contributes its binary and environment, nothing else.
    #[test]
    fn a_claude_ask_reads_none_of_the_runners_own_defaults() {
        let stored = CliRunner {
            r#type: "claude".into(),
            binary: "/opt/x/claude".into(),
            args_template: vec!["--dangerously-skip-permissions".into(), "{{prompt}}".into()],
            stdin_mode: "arg".into(),
            default_mode: Some("bypassPermissions".into()),
            default_effort: Some("high".into()),
            native_session: Some(Default::default()),
            ..Default::default()
        };
        let tuned = claude_for_one_question(&stored, None, false);
        assert_eq!(tuned.args_template, claude_argv(None, false));
        assert_eq!(tuned.stdin_mode, "stdin", "the prompt is not an argument");
        assert_eq!(tuned.binary, "/opt/x/claude");
        assert!(tuned.default_mode.is_none() && tuned.default_effort.is_none() && tuned.native_session.is_none());
    }

    /// Rule 6, S-02. The folder is the app's, under app data, owner-only — and gone after an
    /// answer, after a failure, and after the command future was dropped mid-run (whose child is
    /// killed, not left running).
    #[tokio::test]
    async fn the_scratch_folder_is_the_apps_owner_only_and_gone_afterwards() {
        use crate::runtime::test_ctx::InMemoryRuntimeContext;
        let ctx = InMemoryRuntimeContext::new();
        let origin = "app://bundled";
        ctx.register_deployment(origin);
        let home = tempfile::tempdir().unwrap();
        let seen = home.path().join("seen");
        let root = ctx.origin_file(origin, OriginFile::Scratch).join("ask");
        let claude = |body: &str| {
            let Runner::Cli(mut cli) = script(home.path(), body) else { unreachable!() };
            cli.r#type = "claude".into();
            cli
        };
        let record = format!("pwd > '{0}'; stat -f %Lp . >> '{0}'; echo $$ >> '{0}'", seen.display());
        let read_seen = || {
            let text = std::fs::read_to_string(&seen).expect("the fake ran");
            let mut lines = text.lines().map(str::to_string);
            (PathBuf::from(lines.next().unwrap()), lines.next().unwrap(), lines.next().unwrap())
        };

        // Answered.
        let cli = claude(&format!("{record}; echo answer"));
        let answer = ask(&ctx, origin, AskRunner::Claude(&cli), "", None, "q", &[]).await.expect("answer");
        assert_eq!(answer.trim(), "answer");
        let (dir, mode, _) = read_seen();
        assert!(dir.starts_with(std::fs::canonicalize(&root).unwrap()), "{dir:?} is not under {root:?}");
        assert_eq!(mode, "700", "owner-only");
        assert!(!dir.exists(), "removed after the answer");

        // Failed.
        let cli = claude(&format!("{record}; exit 3"));
        ask(&ctx, origin, AskRunner::Claude(&cli), "", None, "q", &[]).await.expect_err("no answer");
        let (dir, _, _) = read_seen();
        assert!(!dir.exists(), "removed after a failure");

        // Dropped mid-run.
        std::fs::remove_file(&seen).unwrap();
        let cli = claude(&format!("{record}; sleep 30; echo late"));
        let running = ask(&ctx, origin, AskRunner::Claude(&cli), "", None, "q", &[]);
        tokio::select! {
            _ = running => panic!("the fake answered"),
            _ = async { while std::fs::read_to_string(&seen).map(|t| t.lines().count() < 3).unwrap_or(true) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            } } => {}
        }
        let (dir, _, pid) = read_seen();
        assert!(!dir.exists(), "removed after the future was dropped");
        let pid: i32 = pid.trim().parse().unwrap();
        let mut alive = true;
        for _ in 0..100 {
            // Reaped or not, a killed child no longer answers signal 0 once it is gone; a zombie
            // still would, so check its state rather than its existence.
            let state = std::process::Command::new("ps").args(["-o", "stat=", "-p", &pid.to_string()]).output().unwrap();
            let state = String::from_utf8_lossy(&state.stdout).trim().to_string();
            if state.is_empty() || state.starts_with('Z') {
                alive = false;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(!alive, "the child of a dropped ask is still running");
    }

    /// A folder a crashed app left behind is swept by the next ask; a fresh one is not.
    #[test]
    fn leftovers_are_swept_and_live_folders_are_not() {
        let root = tempfile::tempdir().unwrap();
        let old = root.path().join("old");
        let live = root.path().join("live");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::create_dir_all(&live).unwrap();
        let then = std::time::SystemTime::now() - STALE - Duration::from_secs(5);
        std::fs::File::open(&old).unwrap().set_modified(then).unwrap();
        sweep(root.path());
        assert!(!old.exists());
        assert!(live.exists());
    }

    #[tokio::test]
    async fn an_empty_answer_is_refused_with_the_runner_s_last_words() {
        let home = tempfile::tempdir().unwrap();
        let run = home.path().join("run");
        std::fs::create_dir_all(&run).unwrap();
        let runner = script(home.path(), "echo 'credit balance is too low' >&2");

        let err = ask_in(&run, &runner, "", "질문", &[], Duration::from_secs(30)).await.expect_err("no answer");

        assert!(err.contains("credit balance is too low"), "{err}");
    }

    #[tokio::test]
    async fn a_runner_that_does_not_answer_in_time_is_stopped() {
        let home = tempfile::tempdir().unwrap();
        let run = home.path().join("run");
        std::fs::create_dir_all(&run).unwrap();
        let runner = script(home.path(), "sleep 30; echo late");

        let started = std::time::Instant::now();
        let err = ask_in(&run, &runner, "", "질문", &[], Duration::from_millis(300)).await.expect_err("timed out");

        assert!(err.contains("제한 시간"), "{err}");
        assert!(started.elapsed() < Duration::from_secs(10), "the child was not left to finish");
    }
}
