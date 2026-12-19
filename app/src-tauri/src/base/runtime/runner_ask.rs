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
//! - **A validated model** ([`model_for`]): one the runner lists, or a [`ModelName`] when it lists
//!   none.
//! - **Size and time.** A prompt over 48 KiB is refused; an answer over 1 MiB is cut and says so;
//!   240 s.
//! - **The app chooses the runner** when the page names none ([`runner_for`]): the `work` role,
//!   then `chat`, then `defaultRunnerId`.
//! - **Spend** (owner decision Q6): two asks at once and thirty a minute per origin ([`AskLimits`]),
//!   and every ask that reached a runner is a row of the usage ledger.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::future::BoxFuture;

use super::cancel::Cancel;
use super::commands::{coded_rejection, retryable_rejection};
use super::context::OriginFile;
use super::ids::{ModelName, RunnerId};
use super::protocol::{reject, AskAnswer, TurnUsage};
use super::providers::{Message, ModelError, ModelReply, ModelRequest, ToolChoice};
use super::runners::{CliRunner, HttpRunner, Runner};
use super::usage::{UsageKind, UsageRow};
use super::RuntimeContext;

/// Long enough for a model to read a few screenshots and write a page; a draft that takes longer
/// than this is a runner that is stuck.
pub const ASK_TIMEOUT: Duration = Duration::from_secs(240);

/// The largest prompt an ask takes (plan §4.1). Refused, not cut: a cut question is another question.
pub const MAX_PROMPT_BYTES: usize = 48 * 1024;
/// The largest answer an ask returns; past it the text is cut and `truncated` is set.
pub const MAX_ANSWER_BYTES: usize = 1024 * 1024;
/// Asks of one origin running at once (owner decision Q6).
pub const MAX_IN_FLIGHT: usize = 2;
/// Asks of one origin admitted in any [`RATE_WINDOW`] (owner decision Q6).
pub const MAX_PER_WINDOW: usize = 30;
pub const RATE_WINDOW: Duration = Duration::from_secs(60);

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

/// `ask_too_large` for a prompt over [`MAX_PROMPT_BYTES`].
pub fn prompt_fits(prompt: &str) -> Result<(), String> {
    if prompt.len() > MAX_PROMPT_BYTES {
        return Err(coded_rejection(reject::ASK_TOO_LARGE, "질문이 너무 깁니다(48 KiB 까지)."));
    }
    Ok(())
}

/// The runner an ask uses, and the model its role names: the page's `runnerId`; else the `work`
/// role, then `chat`, then `settings.session.defaultRunnerId` (plan §4.1, §5.1); none is
/// `runner_required`. The page never chooses the default — the settings on this computer do.
pub async fn runner_for(
    ctx: &dyn RuntimeContext,
    named: Option<&RunnerId>,
) -> Result<(RunnerId, Option<String>), String> {
    if let Some(id) = named {
        return Ok((id.clone(), None));
    }
    let settings = super::sessions::get_session_settings(ctx).await?;
    let roles = settings.roles.unwrap_or_default();
    if let Some(choice) = roles.work.or(roles.chat) {
        return Ok((choice.runner_id, choice.model));
    }
    settings
        .default_runner_id
        .as_deref()
        .and_then(|id| RunnerId::parse(id).ok())
        .map(|id| (id, None))
        .ok_or_else(|| coded_rejection(reject::RUNNER_REQUIRED, "물어볼 에이전트를 선택하세요."))
}

/// The model an ask names, checked (plan §4.1): a member of the runner's `models` when that list
/// is non-empty, else a [`ModelName`]. None named is the runner's own default (`""`).
pub fn model_for(runner: AskRunner<'_>, asked: Option<&str>) -> Result<String, String> {
    let refused = || coded_rejection(reject::MODEL_NOT_ALLOWED, "이 에이전트가 쓸 수 없는 모델입니다.");
    let Some(asked) = asked.filter(|m| !m.is_empty()) else {
        return match runner {
            AskRunner::Claude(_) => Ok(String::new()),
            // A request names its model; with none named, the first the runner lists.
            AskRunner::Http(http) => http
                .account.as_ref().and_then(|account| account.default_model.as_ref())
                .or_else(|| http.models.first())
                .filter(|m| ModelName::parse(m).is_ok())
                .cloned()
                .ok_or_else(|| coded_rejection(reject::MODEL_NOT_ALLOWED, "물어볼 모델을 선택하세요.")),
        };
    };
    let name = ModelName::parse(asked).map_err(|_| refused())?;
    let listed = match runner {
        AskRunner::Claude(cli) => &cli.models,
        AskRunner::Http(http) => &http.models,
    };
    if !listed.is_empty() && !listed.iter().any(|m| m == name.as_str()) {
        return Err(refused());
    }
    Ok(name.as_str().to_string())
}

/// Files reach a claude ask as copies in its folder, read with its one tool. An HTTP ask has no
/// folder and no tool, so it takes none (`attachment_unsupported`) rather than silently dropping
/// them.
pub fn attachments_fit(runner: AskRunner<'_>, count: usize) -> Result<(), String> {
    match runner {
        AskRunner::Http(_) if count > 0 => Err(coded_rejection(
            reject::ATTACHMENT_UNSUPPORTED,
            "이 에이전트에게는 파일을 붙여 물어볼 수 없습니다.",
        )),
        _ => Ok(()),
    }
}

/// The per-origin spend limit of owner decision Q6, held by the command backend. A refused ask is
/// not counted.
#[derive(Default)]
pub struct AskLimits {
    by_origin: Mutex<HashMap<String, OriginAsks>>,
}

#[derive(Default)]
struct OriginAsks {
    in_flight: usize,
    admitted: VecDeque<Instant>,
}

/// One admitted ask. Dropping it — answered, failed, or the command future dropped — frees its
/// slot; the minute's count keeps it.
pub struct AskPermit<'a> {
    limits: &'a AskLimits,
    origin: String,
}

impl AskLimits {
    /// `ask_busy` (retryable) when this origin already has [`MAX_IN_FLIGHT`] asks running or was
    /// admitted [`MAX_PER_WINDOW`] times in the last [`RATE_WINDOW`].
    pub fn admit(&self, origin: &str) -> Result<AskPermit<'_>, String> {
        self.admit_at(origin, Instant::now()).ok_or_else(|| {
            retryable_rejection(reject::ASK_BUSY, "질문이 너무 잦습니다. 잠시 뒤 다시 물어보세요.")
        })
    }

    fn admit_at(&self, origin: &str, now: Instant) -> Option<AskPermit<'_>> {
        let mut map = self.by_origin.lock().expect("ask limits");
        let entry = map.entry(origin.to_string()).or_default();
        while entry.admitted.front().is_some_and(|t| now.saturating_duration_since(*t) >= RATE_WINDOW) {
            entry.admitted.pop_front();
        }
        if entry.in_flight >= MAX_IN_FLIGHT || entry.admitted.len() >= MAX_PER_WINDOW {
            return None;
        }
        entry.in_flight += 1;
        entry.admitted.push_back(now);
        Some(AskPermit { limits: self, origin: origin.to_string() })
    }
}

impl Drop for AskPermit<'_> {
    fn drop(&mut self) {
        let mut map = self.limits.by_origin.lock().expect("ask limits");
        if let Some(entry) = map.get_mut(&self.origin) {
            entry.in_flight = entry.in_flight.saturating_sub(1);
        }
    }
}

/// `text` cut to at most [`MAX_ANSWER_BYTES`] on a character boundary, and whether it was.
fn cut_answer(mut text: String) -> (String, bool) {
    if text.len() <= MAX_ANSWER_BYTES {
        return (text, false);
    }
    let mut at = MAX_ANSWER_BYTES;
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    text.truncate(at);
    (text, true)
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

/// Asks once and records the ask in the usage ledger, answered or not — the runner was reached, so
/// the account may have been spent. The checks above ([`prompt_fits`], [`eligible`], [`model_for`],
/// [`attachments_fit`], [`AskLimits::admit`]) are the caller's, before this.
pub async fn ask(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    runner: AskRunner<'_>,
    model: &str,
    effort: Option<&str>,
    prompt: &str,
    attachments: &[PathBuf],
) -> Result<AskAnswer, String> {
    match runner {
        AskRunner::Claude(cli) => ask_claude(ctx, deployment_id, cli, model, effort, prompt, attachments).await,
        AskRunner::Http(http) => {
            ask_http_with(ctx, deployment_id, http, model, prompt, ASK_TIMEOUT, &over_http).await
        }
    }
}

async fn ask_claude(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    cli: &CliRunner,
    model: &str,
    effort: Option<&str>,
    prompt: &str,
    attachments: &[PathBuf],
) -> Result<AskAnswer, String> {
    let scratch = Scratch::make(ctx, deployment_id)?;
    let launched = Runner::Cli(claude_for_one_question(cli, effort, !attachments.is_empty()));
    let answer = ask_in(scratch.path(), &launched, model, prompt, attachments, ASK_TIMEOUT).await;
    drop(scratch);
    // A CLI ask reports no token counts here; the row still records that an ask was made.
    record(ctx, deployment_id, &cli.id, model, None);
    let (text, truncated) = cut_answer(answer?);
    Ok(AskAnswer { text, truncated, usage: None })
}

/// How an HTTP ask reaches its runner: `providers::complete` in the app, a stub in the tests.
type Complete = dyn for<'a> Fn(&'a HttpRunner, &'a ModelRequest, &'a Cancel) -> BoxFuture<'a, Result<ModelReply, ModelError>>
    + Sync;

fn over_http<'a>(
    runner: &'a HttpRunner,
    req: &'a ModelRequest,
    cancel: &'a Cancel,
) -> BoxFuture<'a, Result<ModelReply, ModelError>> {
    Box::pin(super::providers::complete(runner, req, cancel))
}

/// The one request of an HTTP ask (plan §4.1): the prompt as the only user message, no system
/// text, and **no tools** — `tools` is empty and nothing below can fill it, so no dialect writes a
/// `tools` field. The account's output cap, the 240 s cap raced with the request.
async fn ask_http_with(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    http: &HttpRunner,
    model: &str,
    prompt: &str,
    timeout: Duration,
    complete: &Complete,
) -> Result<AskAnswer, String> {
    let req = ModelRequest {
        model: model.to_string(),
        system: None,
        messages: vec![Message::User(prompt.to_string())],
        tools: Vec::new(),
        choice: ToolChoice::None,
        max_output_tokens: http
            .account
            .as_ref()
            .and_then(|a| a.max_output_tokens)
            .unwrap_or(super::toolhost::limits::DEFAULT_MAX_OUTPUT_TOKENS),
        pictures: Vec::new(),
        result_pictures: Vec::new(),
    };
    let cancel = Cancel::new();
    let reply = tokio::time::timeout(timeout, complete(http, &req, &cancel)).await;
    if reply.is_err() {
        // The request future is gone, which closes the connection; the flag is for anything the
        // dialect handed it to.
        cancel.cancel();
    }
    let usage = match &reply {
        Ok(Ok(r)) => Some(TurnUsage {
            input_tokens: Some(r.usage.input),
            output_tokens: Some(r.usage.output),
            cache_read_tokens: Some(r.usage.cache_read),
            cache_write_tokens: Some(r.usage.cache_write),
            ..TurnUsage::default()
        }),
        _ => None,
    };
    record(ctx, deployment_id, &http.id, model, usage.as_ref());
    let reply = match reply {
        Err(_) => return Err("에이전트가 제한 시간 안에 답하지 않았습니다.".to_string()),
        Ok(Err(e)) => return Err(model_error_text(&e)),
        Ok(Ok(reply)) => reply,
    };
    let text = if reply.text.trim().is_empty() { reply.refusal.unwrap_or_default() } else { reply.text };
    if text.trim().is_empty() {
        return Err("에이전트가 아무 답도 하지 않았습니다.".to_string());
    }
    let (text, truncated) = cut_answer(text);
    Ok(AskAnswer { text, truncated, usage })
}

fn model_error_text(error: &ModelError) -> String {
    match error {
        // Already cut to 400 characters by the dialect.
        ModelError::Vendor(message) => format!("에이전트가 답하지 못했습니다: {message}"),
        ModelError::Framing(_) => "에이전트의 답을 읽을 수 없습니다.".to_string(),
        ModelError::Incomplete => "에이전트의 답이 중간에 끊겼습니다.".to_string(),
        ModelError::Status { .. } | ModelError::Transport(_) | ModelError::Silent | ModelError::Cut | ModelError::Empty | ModelError::Repeated | ModelError::Cancelled => {
            error.message()
        }
    }
}

/// One ledger row for one ask. A ledger that cannot be written does not take back an answer that
/// was already paid for; it is logged.
fn record(ctx: &dyn RuntimeContext, origin: &str, runner_id: &str, model: &str, usage: Option<&TurnUsage>) {
    let n = |v: Option<u64>| v.unwrap_or(0);
    let at_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0);
    let row = UsageRow {
        origin,
        conversation_id: None,
        turn_id: None,
        runner_id,
        model,
        kind: UsageKind::Ask,
        input: n(usage.and_then(|u| u.input_tokens)),
        output: n(usage.and_then(|u| u.output_tokens)),
        cache_read: n(usage.and_then(|u| u.cache_read_tokens)),
        cache_write: n(usage.and_then(|u| u.cache_write_tokens)),
        cost_reported_micros: None,
        at_ms,
    };
    if let Err(e) = super::usage::record(ctx, &row) {
        eprintln!("[relay] runners.ask: usage not recorded: {e}");
    }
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
            return Err("에이전트가 제한 시간 안에 답하지 않았습니다.".to_string());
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

    /// Lane A's projection says `ask` from the same function the ask path admits by: a page is never
    /// told a runner can be asked that the ask refuses, or the reverse.
    #[test]
    fn the_projection_says_ask_exactly_when_an_ask_admits_the_runner() {
        use crate::runtime::runners::{masked, CLI_PRESETS, HTTP_PRESETS};
        let cli = |t: &str| Runner::Cli(CliRunner { r#type: t.into(), ..Default::default() });
        let http = |t: &str| Runner::Http(HttpRunner { r#type: t.into(), ..Default::default() });
        let runners: Vec<Runner> = CLI_PRESETS
            .iter()
            .map(|p| cli(p.r#type))
            .chain(["custom", "something-new"].map(cli))
            .chain(HTTP_PRESETS.iter().map(|p| http(p.r#type)))
            .collect();
        for runner in &runners {
            assert_eq!(masked(runner)["ask"], serde_json::json!(eligible(runner).is_some()), "{}", masked(runner)["type"]);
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
        assert_eq!(answer.text.trim(), "answer");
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

    /// Q6: two at once and thirty a minute, per origin. A slot comes back when a permit is dropped;
    /// the minute's count does not until the minute has passed. Another origin is not affected.
    #[test]
    fn two_at_once_and_thirty_a_minute_per_origin() {
        let limits = AskLimits::default();
        let t0 = Instant::now();
        let a = limits.admit_at("o", t0).expect("first");
        let b = limits.admit_at("o", t0).expect("second");
        assert!(limits.admit_at("o", t0).is_none(), "a third at once");
        assert!(limits.admit_at("p", t0).is_some(), "another origin has its own");
        drop(a);
        drop(limits.admit_at("o", t0).expect("a freed slot is reused"));
        drop(b);
        for n in 3..MAX_PER_WINDOW {
            drop(limits.admit_at("o", t0 + Duration::from_secs(1)).unwrap_or_else(|| panic!("ask {n}")));
        }
        assert!(limits.admit_at("o", t0 + Duration::from_secs(59)).is_none(), "the thirty-first in the minute");
        assert!(limits.admit_at("o", t0 + RATE_WINDOW).is_some(), "the first three have left the window");
    }

    #[test]
    fn an_answer_is_cut_on_a_character_boundary() {
        assert_eq!(cut_answer("short".into()), ("short".into(), false));
        let exact = "a".repeat(MAX_ANSWER_BYTES);
        assert_eq!(cut_answer(exact.clone()), (exact, false));
        let long = format!("{}가", "a".repeat(MAX_ANSWER_BYTES - 1));
        let (text, truncated) = cut_answer(long);
        assert!(truncated);
        assert_eq!(text.len(), MAX_ANSWER_BYTES - 1, "the three-byte character is not split");
    }

    #[test]
    fn a_model_is_the_runners_own_or_a_model_name() {
        let listed = CliRunner { r#type: "claude".into(), models: vec!["sonnet".into()], ..Default::default() };
        let open = CliRunner { r#type: "claude".into(), ..Default::default() };
        assert_eq!(model_for(AskRunner::Claude(&listed), Some("sonnet")).unwrap(), "sonnet");
        assert!(model_for(AskRunner::Claude(&listed), Some("opus")).is_err());
        assert_eq!(model_for(AskRunner::Claude(&open), Some("opus")).unwrap(), "opus");
        assert_eq!(model_for(AskRunner::Claude(&open), None).unwrap(), "", "the runner's own default");
        for bad in ["-m", "a b", &"m".repeat(129)] {
            let refusal = model_for(AskRunner::Claude(&open), Some(bad)).unwrap_err();
            assert!(refusal.contains(reject::MODEL_NOT_ALLOWED), "{bad:?}: {refusal}");
        }
    }

    fn http(models: &[&str]) -> HttpRunner {
        HttpRunner {
            id: "rnr_http".into(),
            r#type: "ollama".into(),
            base_url: "http://127.0.0.1:9".into(),
            models: models.iter().map(|m| m.to_string()).collect(),
            ..Default::default()
        }
    }

    /// Gives a test closure the stub's higher-ranked signature.
    fn as_complete<F>(f: F) -> F
    where
        F: for<'a> Fn(&'a HttpRunner, &'a ModelRequest, &'a Cancel) -> BoxFuture<'a, Result<ModelReply, ModelError>> + Sync,
    {
        f
    }

    fn reply(text: &str) -> ModelReply {
        ModelReply {
            text: text.into(),
            calls: vec![],
            stop: crate::runtime::providers::Stop::Done,
            refusal: None,
            usage: crate::runtime::providers::Usage { input: 11, output: 7, cache_read: 2, cache_write: 1 },
        }
    }

    /// Rule 6 for HTTP runners (plan §8.2 `an_http_ask_declares_no_tools`, against a stub of
    /// `providers::complete` until lane L's lands). The request carries no tool and no system text,
    /// so no dialect writes `tools` or `tool_choice`; the answer carries the usage, and the ledger
    /// has the same numbers.
    #[tokio::test]
    async fn an_http_ask_declares_no_tools() {
        use crate::runtime::providers::Dialect;
        use crate::runtime::test_ctx::InMemoryRuntimeContext;
        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment("app://bundled");
        let seen: Arc<Mutex<Vec<ModelRequest>>> = Arc::default();
        let stub = {
            let seen = Arc::clone(&seen);
            as_complete(move |_: &HttpRunner, req: &ModelRequest, _: &Cancel| {
                seen.lock().unwrap().push(req.clone());
                Box::pin(async { Ok(reply("answer")) })
            })
        };
        let mut runner = http(&["qwen3"]);
        runner.account = Some(crate::runtime::accounts::model::AccountOptions { max_output_tokens: Some(512), ..Default::default() });

        let answer = ask_http_with(&ctx, "app://bundled", &runner, "qwen3", "hello", ASK_TIMEOUT, &stub).await.expect("answer");

        assert_eq!(answer.text, "answer");
        assert_eq!(answer.usage.as_ref().and_then(|u| u.input_tokens), Some(11));
        let req = seen.lock().unwrap().pop().expect("one request");
        assert!(req.tools.is_empty(), "{req:?}");
        assert_eq!(req.choice, ToolChoice::None);
        assert_eq!(req.system, None);
        assert_eq!(req.messages, vec![Message::User("hello".into())]);
        assert_eq!(req.max_output_tokens, 512, "the account's cap");
        for dialect in [Dialect::Anthropic, Dialect::OpenAiChat { include_usage: true }, Dialect::Ollama] {
            let body = dialect.body(&req);
            assert!(body.get("tools").is_none() && body.get("tool_choice").is_none(), "{dialect:?}: {body}");
        }
        let storage = ctx.storage().unwrap();
        let row: (String, String, String, i64, i64) = storage
            .conn()
            .query_row("SELECT kind, runner_id, model, input, output FROM usage", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })
            .unwrap();
        assert_eq!(row, ("ask".into(), "rnr_http".into(), "qwen3".into(), 11, 7));
    }

    /// The time cap holds for an HTTP ask too: a runner that never answers is given up on and its
    /// request cancelled; the ask is still in the ledger.
    #[tokio::test]
    async fn an_http_ask_that_does_not_answer_in_time_is_given_up() {
        use crate::runtime::test_ctx::InMemoryRuntimeContext;
        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment("app://bundled");
        let hang = as_complete(|_: &HttpRunner, _: &ModelRequest, _: &Cancel| {
            Box::pin(std::future::pending())
        });
        let started = Instant::now();
        let err = ask_http_with(&ctx, "app://bundled", &http(&["m"]), "m", "q", Duration::from_millis(200), &hang)
            .await
            .expect_err("timed out");
        assert!(err.contains("제한 시간"), "{err}");
        assert!(started.elapsed() < Duration::from_secs(5));
        let rows: i64 = ctx.storage().unwrap().conn().query_row("SELECT COUNT(*) FROM usage", [], |r| r.get(0)).unwrap();
        assert_eq!(rows, 1);
    }

    /// The vendor's own words come back (already bounded by the dialect); an over-long answer is
    /// cut like a CLI's; an empty one is an error, not an empty answer.
    #[tokio::test]
    async fn an_http_ask_answers_errors_and_cuts_like_a_cli_ask() {
        use crate::runtime::test_ctx::InMemoryRuntimeContext;
        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment("app://bundled");
        let vendor = as_complete(|_: &HttpRunner, _: &ModelRequest, _: &Cancel| {
            Box::pin(async { Err(ModelError::Vendor("model not found".into())) })
        });
        let err = ask_http_with(&ctx, "app://bundled", &http(&["m"]), "m", "q", ASK_TIMEOUT, &vendor).await.unwrap_err();
        assert!(err.contains("model not found"), "{err}");

        let long = as_complete(|_: &HttpRunner, _: &ModelRequest, _: &Cancel| {
            Box::pin(async { Ok(reply(&"a".repeat(MAX_ANSWER_BYTES + 10))) })
        });
        let answer = ask_http_with(&ctx, "app://bundled", &http(&["m"]), "m", "q", ASK_TIMEOUT, &long).await.unwrap();
        assert!(answer.truncated);
        assert_eq!(answer.text.len(), MAX_ANSWER_BYTES);

        let empty = as_complete(|_: &HttpRunner, _: &ModelRequest, _: &Cancel| {
            Box::pin(async { Ok(reply("  ")) })
        });
        assert!(ask_http_with(&ctx, "app://bundled", &http(&["m"]), "m", "q", ASK_TIMEOUT, &empty).await.is_err());
    }

    /// An HTTP ask names a model — the first listed when the page names none, refused when there is
    /// none to name — and takes no files.
    #[test]
    fn an_http_ask_names_a_model_and_takes_no_files() {
        let listed = http(&["qwen3", "llama"]);
        assert_eq!(model_for(AskRunner::Http(&listed), None).unwrap(), "qwen3");
        assert_eq!(model_for(AskRunner::Http(&listed), Some("llama")).unwrap(), "llama");
        assert!(model_for(AskRunner::Http(&listed), Some("other")).is_err());
        let refusal = model_for(AskRunner::Http(&http(&[])), None).unwrap_err();
        assert!(refusal.contains(reject::MODEL_NOT_ALLOWED), "{refusal}");

        let refusal = attachments_fit(AskRunner::Http(&listed), 1).unwrap_err();
        assert!(refusal.contains(reject::ATTACHMENT_UNSUPPORTED), "{refusal}");
        assert!(attachments_fit(AskRunner::Http(&listed), 0).is_ok());
        let mut preferred = listed.clone();
        preferred.account = Some(crate::runtime::accounts::model::AccountOptions {
            default_model: Some("llama".into()), ..Default::default()
        });
        assert_eq!(model_for(AskRunner::Http(&preferred), None).unwrap(), "llama");
        assert_eq!(model_for(AskRunner::Http(&preferred), Some("qwen3")).unwrap(), "qwen3");
        let claude = CliRunner { r#type: "claude".into(), ..Default::default() };
        assert!(attachments_fit(AskRunner::Claude(&claude), 3).is_ok());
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
