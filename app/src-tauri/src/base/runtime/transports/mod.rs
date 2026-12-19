// Ported from desktop/src-tauri/src/transports/mod.rs @ 1b877a8
// Transport module — adapter dispatch per runner type.
//
//   - CLI: spawn binary, re-send transcript
//   - HTTP: one request through the runner's dialect (`runtime::providers`, plan P4 §2.2), with no
//     tools. The two text-only HTTP transports this file used to hold were replaced by the dialects.
//
// RunProgress events are pushed by the CLI transport immediately after spawn and on soft timeout expiry.
// HTTP transports have no child process and do not use progress (no-op).

mod cli;
mod agy_stream;
pub mod tail;
pub mod util;

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use tokio::sync::mpsc::UnboundedSender;

use crate::runtime::runners::Runner;

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ChatMessage {
    pub role: String, // "user" | "assistant" | "system"
    pub content: String,
}

#[derive(Default, Debug)]
pub struct RunResult {
    pub text: String,
    /// New session_id obtained from a CLI native session. None for HTTP/transcript mode.
    pub session_id: Option<String>,
}

/// File paths to redirect the CLI child process's stdout/stderr.
/// dispatch creates the directory upfront and passes these to the transport.
#[derive(Clone, Debug)]
pub struct LogPaths {
    pub stdout: PathBuf,
    pub stderr: PathBuf,
}

/// Progress events that the transport reports to dispatch.
#[derive(Clone, Debug)]
pub enum RunProgress {
    /// CLI child process has been spawned — for PID exposure.
    Started { pid: u32 },
    /// soft timeout elapsed and wait has transitioned to detached state.
    /// The child is still alive and output continues accumulating in the stdout_log file.
    Detached,
    /// Text appended to the child's stdout log since the previous chunk.
    /// Emitted while the child is running so the UI can show progress live.
    Chunk { text: String },
}

/// Why a one-shot run that exited without an answer did so, for the person reading it (RLY-5-114).
///
/// A CLI that is refused something headless still exits 0 — agy answers `response: ""` and says why
/// on stderr ("a tool required the \"read_file\" permission …"). That line is the reason; without it
/// the screen shows an empty answer and nothing else. Shared by every one-shot caller: the quick
/// chat, `runners.ask` and dispatched jobs.
pub fn no_answer_reason(stderr_log: &std::path::Path) -> String {
    let last = std::fs::read_to_string(stderr_log)
        .ok()
        .and_then(|text| text.lines().rev().find(|l| !l.trim().is_empty()).map(str::to_string))
        .unwrap_or_default();
    let last: String = last.chars().take(400).collect();
    if last.is_empty() {
        "에이전트가 답 없이 끝났습니다.".to_string()
    } else {
        format!("에이전트가 답 없이 끝났습니다. 에이전트의 마지막 출력: {last}")
    }
}

pub async fn run(
    runner: &Runner,
    model: &str,
    prompt: &str,
    cwd: Option<&str>,
    cancel: Arc<AtomicBool>,
    messages: &[ChatMessage],
    previous_session_id: Option<&str>,
    log_paths: LogPaths,
    progress: UnboundedSender<RunProgress>,
) -> Result<RunResult, String> {
    match runner {
        Runner::Cli(r) => {
            cli::run(
                r,
                model,
                prompt,
                cwd,
                cancel,
                messages,
                previous_session_id,
                log_paths,
                progress,
            )
            .await
        }
        Runner::Http(r) => {
            let text = http_once(r, model, prompt, cancel, messages).await?;
            Ok(RunResult { text, session_id: None })
        }
    }
}

/// One request to an HTTP runner with no tools: `messages` as the history (`system` entries become
/// the system text), then `prompt`. Streamed through the runner's dialect and read whole.
async fn http_once(
    runner: &crate::runtime::runners::HttpRunner,
    model: &str,
    prompt: &str,
    cancel: Arc<AtomicBool>,
    messages: &[ChatMessage],
) -> Result<String, String> {
    use crate::runtime::providers::{complete, Message, ModelRequest, ToolChoice};
    let mut system = Vec::new();
    let mut history = Vec::new();
    for m in messages {
        match m.role.as_str() {
            "system" => system.push(m.content.clone()),
            "assistant" => history.push(Message::Assistant { text: m.content.clone(), calls: Vec::new() }),
            _ => history.push(Message::User(m.content.clone())),
        }
    }
    history.push(Message::User(prompt.to_string()));
    let req = ModelRequest {
        model: model.to_string(),
        system: (!system.is_empty()).then(|| system.join("\n\n")),
        messages: history,
        tools: Vec::new(),
        choice: ToolChoice::Auto,
        max_output_tokens: crate::runtime::toolloop::max_output_tokens(runner),
        pictures: Vec::new(),
        result_pictures: Vec::new(),
    };
    // The flag this entry point is handed, as the turn's `Cancel`.
    let turn_cancel = crate::runtime::cancel::Cancel::new();
    let watcher = {
        let turn_cancel = turn_cancel.clone();
        tokio::spawn(async move {
            util::cancel_waiter(cancel).await;
            turn_cancel.cancel();
        })
    };
    let reply = complete(runner, &req, &turn_cancel).await;
    watcher.abort();
    let reply = reply.map_err(|e| e.message())?;
    Ok(match reply.refusal {
        Some(refusal) if reply.text.trim().is_empty() => refusal,
        _ => reply.text,
    })
}
