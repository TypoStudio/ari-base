//! `runners.ask` — one question to a runner, one answer back (RLY-5-106).
//!
//! The runner runs once, in a directory of its own that holds nothing but copies of the files the
//! question came with, so a CLI reads them by relative name and reads nothing else of this
//! machine's by accident. The directory is removed when the answer is in.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use super::context::OriginFile;
use super::runners::Runner;
use super::RuntimeContext;

/// Long enough for a model to read a few screenshots and write a page; a draft that takes longer
/// than this is a runner that is stuck.
pub const ASK_TIMEOUT: Duration = Duration::from_secs(240);

pub async fn ask(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    runner: &Runner,
    model: &str,
    effort: Option<&str>,
    prompt: &str,
    attachments: &[PathBuf],
) -> Result<String, String> {
    // Named here, never after the page's `commandId`: the folder is removed below, and a caller's
    // id that was an absolute path or `..` named a folder anywhere (security review S-02).
    let dir = ctx
        .origin_file(deployment_id, OriginFile::Scratch)
        .join("ask")
        .join(uuid::Uuid::new_v4().simple().to_string());
    std::fs::create_dir_all(&dir).map_err(|e| format!("작업 폴더를 만들 수 없습니다: {e}"))?;
    let (tuned, model) = plan_for_one_question(runner, model, effort).await;
    let answer = ask_in(&dir, &tuned, &model, prompt, attachments, ASK_TIMEOUT).await;
    let _ = std::fs::remove_dir_all(&dir);
    answer
}

/// The runner, with the flags that make one text question fast (RLY-5-112). Measured, not assumed:
///
/// - **agy**: the draft prompt took **57.9 s** at its default effort (17,295 thinking tokens) and
///   **11.8 s** with `--effort low` (none) — the whole of the wait was thinking.
/// - **claude**: effort made no difference on a short draft, but the session it starts with did: no
///   MCP servers, no skills, `Read` as the only tool and no saved session took one call from 10.4 s
///   to 7.9 s and its context from 31k tokens to 9k (cost $0.45 → $0.18, $0.02 once cached). `Read`
///   stays because the attachments are files it opens; it read a test PNG with only that tool.
///
/// Prepended, never appended: agy's prompt is the value of `-p`, and a flag between the two is the
/// failure RLY-5-110 fixed. Other runner types are left exactly as registered — nothing verified.
///
/// **agy carries its effort in the model id** (RLY-5-113): `gemini-3.8-flash-high|medium|low`, and
/// `--effort` beside a model is refused — "conflicts with --effort=low" for a suffixed id, "--effort
/// is not supported" for `claude-sonnet-4-6`. So for agy the effort is spent one of three ways, each
/// probed against agy 1.2.5: no model → `--effort`; a suffixed model → the same model at the asked
/// effort, *if agy lists that variant* (`gemini-3.1-pro` has no `-medium`); any other model → left
/// alone. The list costs one `agy models` (≈3 s) per install per app run.
async fn plan_for_one_question(runner: &Runner, model: &str, effort: Option<&str>) -> (Runner, String) {
    let Runner::Cli(cli) = runner else {
        return (runner.clone(), model.to_string());
    };
    let effort = effort.filter(|e| matches!(*e, "low" | "medium" | "high"));
    let mut model = model.to_string();
    let mut extra: Vec<String> = Vec::new();
    match cli.r#type.as_str() {
        "claude" => {
            if let Some(e) = effort {
                extra.extend(["--effort".into(), e.into()]);
            }
            extra.extend(
                ["--strict-mcp-config", "--disable-slash-commands", "--no-session-persistence", "--tools", "Read"]
                    .map(String::from),
            );
        }
        "antigravity" => {
            let listed = if effort.is_some() && effort_suffix(&model).is_some() {
                agy_models_cached(cli).await
            } else {
                Vec::new()
            };
            let (flag, chosen) = agy_effort(&model, effort, &listed);
            model = chosen;
            if let Some(e) = flag {
                extra.extend(["--effort".into(), e]);
            }
        }
        _ => {}
    }
    let mut tuned = cli.clone();
    tuned.args_template = extra.into_iter().chain(cli.args_template.iter().cloned()).collect();
    (Runner::Cli(tuned), model)
}

/// The effort a model id ends in, and the id without it.
fn effort_suffix(model: &str) -> Option<(&str, &str)> {
    ["low", "medium", "high"].into_iter().find_map(|level| {
        model.strip_suffix(level)?.strip_suffix('-').map(|base| (base, level))
    })
}

/// agy's answer to "this model, at this effort": `(--effort value, model id)`. Pure, so every case
/// is testable without the binary.
fn agy_effort(model: &str, effort: Option<&str>, listed: &[String]) -> (Option<String>, String) {
    let Some(effort) = effort else {
        return (None, model.to_string());
    };
    if model.is_empty() {
        return (Some(effort.to_string()), String::new());
    }
    match effort_suffix(model) {
        Some((base, _)) => {
            let candidate = format!("{base}-{effort}");
            if listed.iter().any(|m| m == &candidate) {
                (None, candidate)
            } else {
                (None, model.to_string())
            }
        }
        None => (None, model.to_string()),
    }
}

/// `agy models`, once per install per app run. A failed read is not cached, so the next ask tries
/// again.
async fn agy_models_cached(cli: &super::runners::CliRunner) -> Vec<String> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static CACHE: OnceLock<Mutex<HashMap<String, Vec<String>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(hit) = cache.lock().expect("agy models cache").get(&cli.binary) {
        return hit.clone();
    }
    let listed = tokio::time::timeout(Duration::from_secs(20), super::runners::ask_agy_models(cli))
        .await
        .unwrap_or_default();
    if !listed.is_empty() {
        cache.lock().expect("agy models cache").insert(cli.binary.clone(), listed.clone());
    }
    listed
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
    let (progress, _rx) = tokio::sync::mpsc::unbounded_channel();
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
        result = &mut run => result?,
        _ = tokio::time::sleep(timeout) => {
            // The child is ended through the transport's own cancel path rather than by dropping
            // the future, which would leave it running.
            cancel.store(true, Ordering::SeqCst);
            let _ = run.await;
            return Err("러너가 제한 시간 안에 답하지 않았습니다.".to_string());
        }
    };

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

    fn typed(r#type: &str, args: &[&str]) -> Runner {
        Runner::Cli(CliRunner {
            id: "rnr".into(),
            r#type: r#type.into(),
            name: "n".into(),
            binary: "/bin/true".into(),
            args_template: args.iter().map(|s| s.to_string()).collect(),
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

    fn args_of(runner: &Runner) -> Vec<String> {
        match runner {
            Runner::Cli(c) => c.args_template.clone(),
            _ => vec![],
        }
    }

    /// RLY-5-112. With no model named, agy's effort is a flag — in front of `-p`, never between it
    /// and the prompt it owns.
    #[tokio::test]
    async fn agy_with_no_model_is_told_its_effort_ahead_of_the_prompt_flag() {
        let (tuned, model) = plan_for_one_question(&typed("antigravity", &["-p", "{{prompt}}"]), "", Some("low")).await;
        assert_eq!(args_of(&tuned), vec!["--effort", "low", "-p", "{{prompt}}"]);
        assert_eq!(model, "");
    }

    /// RLY-5-113. With a model named, the effort is in the id and `--effort` is refused beside it.
    #[test]
    fn agy_with_a_model_carries_the_effort_in_the_id() {
        let listed: Vec<String> = ["gemini-3.8-flash-high", "gemini-3.8-flash-medium", "gemini-3.8-flash-low", "gemini-3.1-pro-high", "gemini-3.1-pro-low", "claude-sonnet-4-6"]
            .map(String::from)
            .to_vec();
        // The user's case: flash-high asked for low → flash-low, and no flag.
        assert_eq!(agy_effort("gemini-3.8-flash-high", Some("low"), &listed), (None, "gemini-3.8-flash-low".into()));
        // A variant agy does not list is not invented: pro has no -medium.
        assert_eq!(agy_effort("gemini-3.1-pro-high", Some("medium"), &listed), (None, "gemini-3.1-pro-high".into()));
        // A model with no effort in its id takes none (agy: "--effort is not supported").
        assert_eq!(agy_effort("claude-sonnet-4-6", Some("low"), &listed), (None, "claude-sonnet-4-6".into()));
        // No list (the read failed): the model as chosen, never a flag beside it.
        assert_eq!(agy_effort("gemini-3.8-flash-high", Some("low"), &[]), (None, "gemini-3.8-flash-high".into()));
        // No effort asked: nothing changes.
        assert_eq!(agy_effort("gemini-3.8-flash-high", None, &listed), (None, "gemini-3.8-flash-high".into()));
    }

    #[test]
    fn a_suffix_is_only_a_whole_word_at_the_end() {
        assert_eq!(effort_suffix("gemini-3.8-flash-low"), Some(("gemini-3.8-flash", "low")));
        assert_eq!(effort_suffix("gpt-oss-120b-medium"), Some(("gpt-oss-120b", "medium")));
        assert_eq!(effort_suffix("claude-opus-4-6-thinking"), None);
        assert_eq!(effort_suffix("fellow"), None, "`low` inside a word is not a suffix");
    }

    /// Claude gets the lean session whatever the effort, and the effort when there is one.
    #[tokio::test]
    async fn claude_is_asked_with_no_mcp_no_skills_and_only_the_read_tool() {
        let (tuned, model) = plan_for_one_question(&typed("claude", &["-p"]), "sonnet", Some("medium")).await;
        assert_eq!(model, "sonnet", "claude takes --effort beside any model");
        let args = args_of(&tuned);
        assert_eq!(&args[..2], &["--effort", "medium"]);
        for flag in ["--strict-mcp-config", "--disable-slash-commands", "--no-session-persistence"] {
            assert!(args.contains(&flag.to_string()), "{flag}: {args:?}");
        }
        let tools = args.iter().position(|a| a == "--tools").expect("--tools");
        assert_eq!(args[tools + 1], "Read");
        assert_eq!(args.last().map(String::as_str), Some("-p"), "the preset's own arguments come last");
    }

    /// The negative controls: an effort nobody defined is dropped, and a runner type this was not
    /// measured on is left exactly as registered.
    #[tokio::test]
    async fn an_unknown_effort_and_an_unmeasured_runner_change_nothing() {
        let (agy, _) = plan_for_one_question(&typed("antigravity", &["-p", "{{prompt}}"]), "", Some("ludicrous")).await;
        assert_eq!(args_of(&agy), vec!["-p", "{{prompt}}"]);
        let (codex, model) = plan_for_one_question(&typed("codex", &["exec", "{{prompt}}"]), "gpt-6-astra", Some("low")).await;
        assert_eq!(args_of(&codex), vec!["exec", "{{prompt}}"]);
        assert_eq!(model, "gpt-6-astra");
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
