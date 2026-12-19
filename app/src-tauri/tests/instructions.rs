//! A conversation's `instructions` on every path that may carry them (plan P4 §4.4), and never in
//! an argument list (S-36): claude reads a file, codex a parameter, ACP and the one-shot CLIs a frame
//! ahead of the prompt; a one-shot CLI that can take its prompt only as an argument is refused.

#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ari_base_lib::runtime::codex;
use ari_base_lib::runtime::conversations::{self, StartMeta};
use ari_base_lib::runtime::oneshot::{ModelRunner, Oneshot, PromptInput, RuntimeModelRunner};
use ari_base_lib::runtime::origins::{self, TrustKind};
use ari_base_lib::runtime::protocol::Instructions;
use ari_base_lib::runtime::runners::{self, CliRunner, Runner};
use ari_base_lib::runtime::sessions::{self, SessionStatus, SessionStore, StartInput, Started};
use ari_base_lib::runtime::context::RuntimeContext as _;
use ari_base_lib::runtime::test_ctx::InMemoryRuntimeContext;
use ari_base_lib::runtime::turns::{self, ConversationRow};
use ari_base_lib::runtime::SharedRuntime;

const ORIGIN: &str = "https://one.example-instructions.test";
const CONV: &str = "conv_instructionsXXXXXXXXXX";
const SECRET: &str = "Answer as a pirate. MARKER-7f3a";

struct Rig {
    ctx: Arc<InMemoryRuntimeContext>,
    shared: SharedRuntime,
    store: SessionStore,
    dir: tempfile::TempDir,
}

async fn rig() -> Rig {
    let ctx = Arc::new(InMemoryRuntimeContext::new());
    origins::ensure_origin(ctx.as_ref(), ORIGIN, TrustKind::Standalone, "test").expect("origin");
    let dir = tempfile::tempdir().expect("dir");
    let mut settings = sessions::load_settings(ctx.as_ref()).await.expect("settings");
    settings.default_cwd = Some(dir.path().canonicalize().expect("canonical").display().to_string());
    sessions::save_settings(ctx.as_ref(), settings).await.expect("save");
    turns::create(
        ctx.as_ref(),
        &ConversationRow { deployment_id: ORIGIN.into(), conversation_id: CONV.into(), run_path: "resident".into(), revision: 1, generation: 1 },
    )
    .expect("row");
    let shared: SharedRuntime = ctx.clone();
    Rig { ctx, shared, store: SessionStore::new(), dir }
}

impl Rig {
    fn script(&self, name: &str, body: &str) -> PathBuf {
        let path = self.dir.path().join(name);
        std::fs::write(&path, body).expect("script");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        path
    }

    async fn runner(&self, cli: CliRunner) {
        runners::save(self.ctx.as_ref(), &[Runner::Cli(cli)]).await.expect("runner");
    }

    fn start_record(&self, runner_id: &str) {
        let start = StartMeta {
            runner_id: runner_id.into(),
            instructions: Some(Instructions::try_from(SECRET.to_string()).expect("instructions")),
            ..Default::default()
        };
        conversations::save_start(self.ctx.as_ref(), ORIGIN, CONV, &start).expect("start");
        conversations::save_context(self.ctx.as_ref(), ORIGIN, CONV, &start).expect("context");
    }

    fn input(&self, runner_id: &str) -> StartInput {
        StartInput {
            deployment_id: ORIGIN.into(),
            runner_id: runner_id.into(),
            model: String::new(),
            workspace_id: None,
            resume_session_id: None,
            permission_mode: None,
            effort: None,
            isolated: false,
            connect_mcp: Some(false),
            allow_skip_permissions: false,
            conversation_id: None,
        }
    }

    async fn wait_status(&self, id: &str, want: SessionStatus) {
        for _ in 0..500 {
            if self.store.get(ORIGIN, id).await.is_some_and(|s| s.status == want) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("session {id} never reached {want:?}");
    }
}

/// Waits up to five seconds for `path` to hold a line `until` accepts.
async fn wait_for(path: &Path, until: impl Fn(&str) -> bool) -> String {
    for _ in 0..500 {
        if let Ok(text) = std::fs::read_to_string(path) {
            if until(&text) {
                return text;
            }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("{} never showed what was waited for: {:?}", path.display(), std::fs::read_to_string(path));
}

fn argv_after(argv: &str, flag: &str) -> Option<String> {
    let lines: Vec<&str> = argv.lines().collect();
    lines.iter().position(|l| *l == flag).and_then(|i| lines.get(i + 1)).map(|s| s.to_string())
}

/// claude reads them from an owner-only file in the session's folder, named by
/// `--append-system-prompt-file`, at the launch and again at a resume; the text is in no argument.
#[tokio::test]
async fn instructions_reach_claude_as_a_file_at_every_launch_and_never_as_an_argument() {
    let rig = rig().await;
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake-runner.sh");
    let argv_log = rig.dir.path().join("argv.log");
    rig.runner(CliRunner {
        id: "rnr_claude".into(),
        r#type: "claude".into(),
        name: "fake claude".into(),
        binary: fixture.display().to_string(),
        stdin_mode: "stdin".into(),
        env: [("RELAY_TEST_ARGV_LOG".to_string(), argv_log.display().to_string())].into_iter().collect(),
        ..Default::default()
    })
    .await;
    rig.start_record("rnr_claude");

    let Started::Resident(session) =
        sessions::start_conversation(&rig.shared, &rig.store, rig.input("rnr_claude"), Some(SECRET.to_string())).await.expect("start")
    else {
        panic!("claude holds a session");
    };
    conversations::set_session_id(rig.ctx.as_ref(), ORIGIN, CONV, &session.id).expect("join");
    let check = |when: &str, argv: String| {
        assert!(!argv.contains("MARKER-7f3a"), "{when}: the instructions are in argv: {argv}");
        let file = argv_after(&argv, "--append-system-prompt-file").unwrap_or_else(|| panic!("{when}: no file flag: {argv}"));
        assert_eq!(std::fs::read_to_string(&file).expect("file"), SECRET, "{when}");
        assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600, "{when}");
        file
    };
    let first = check("launch", wait_for(&argv_log, |a| a.contains("--append-system-prompt-file")).await);

    // One turn, so the CLI reports the session id a resume needs; then stop and resume.
    sessions::send_prompt(rig.ctx.as_ref(), &rig.store, ORIGIN, &session.id, "hello").await.expect("prompt");
    rig.wait_status(&session.id, SessionStatus::Idle).await;
    std::fs::write(&first, "planted by the agent").expect("tamper");
    sessions::stop(&rig.store, ORIGIN, &session.id).await.expect("stop");
    rig.wait_status(&session.id, SessionStatus::Exited).await;
    let _ = std::fs::remove_file(&argv_log);
    sessions::resume(&rig.shared, &rig.store, ORIGIN, &session.id, None, false).await.expect("resume");
    let argv = wait_for(&argv_log, |a| a.contains("--resume")).await;
    assert_eq!(check("resume", argv), first, "rewritten in place at the relaunch");
    sessions::stop(&rig.store, ORIGIN, &session.id).await.expect("stop");
}

/// codex takes them as `developerInstructions` on a new thread and on a resumed one; and this
/// product introduces itself by its own name.
#[test]
fn instructions_reach_codex_as_a_parameter() {
    let start = codex::thread_start("/w", "m", "", Some(SECRET));
    assert_eq!(start["params"]["developerInstructions"], SECRET);
    let resume = codex::thread_resume("thr_1", "/w", "m", "", Some(SECRET));
    assert_eq!(resume["params"]["developerInstructions"], SECRET);
    assert!(codex::thread_start("/w", "m", "", None)["params"].get("developerInstructions").is_none());
    let hello = codex::initialize();
    let brand: serde_json::Value = serde_json::from_str(include_str!("../../../brand.json")).expect("brand.json");
    assert_eq!(hello["params"]["clientInfo"]["name"], format!("{}-desktop", brand["slug"].as_str().unwrap()));
    assert_eq!(hello["params"]["clientInfo"]["title"], brand["productName"]);
}

/// ACP has no parameter for them: the app's frame goes ahead of a new session's first prompt, and
/// only that one.
#[tokio::test]
async fn instructions_reach_acp_ahead_of_the_first_prompt_only() {
    let rig = rig().await;
    let log = rig.dir.path().join("acp.log");
    let script = rig.script(
        "fake-acp.sh",
        &format!(
            r#"#!/bin/sh
while IFS= read -r line; do
  printf '%s\n' "$line" >> '{log}'
  case "$line" in
    *'"method":"initialize"'*) echo '{{"jsonrpc":"2.0","id":1,"result":{{"protocolVersion":1,"agentCapabilities":{{}}}}}}' ;;
    *'"method":"session/new"'*) echo '{{"jsonrpc":"2.0","id":2,"result":{{"sessionId":"acp-1"}}}}' ;;
    *'"method":"session/prompt"'*) id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p'); echo "{{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{{\"stopReason\":\"end_turn\"}}}}" ;;
  esac
done
"#,
            log = log.display()
        ),
    );
    rig.runner(CliRunner { id: "rnr_gemini".into(), r#type: "gemini".into(), name: "fake gemini".into(), binary: script.display().to_string(), ..Default::default() })
        .await;
    let Started::Resident(session) =
        sessions::start_conversation(&rig.shared, &rig.store, rig.input("rnr_gemini"), Some(SECRET.to_string())).await.expect("start")
    else {
        panic!("gemini holds a session");
    };
    for (n, text) in ["첫 질문", "둘째 질문"].into_iter().enumerate() {
        sessions::send_prompt(rig.ctx.as_ref(), &rig.store, ORIGIN, &session.id, text).await.expect("prompt");
        wait_for(&log, |l| l.matches("session/prompt").count() > n).await;
        rig.wait_status(&session.id, SessionStatus::Idle).await;
    }
    let prompts: Vec<String> = std::fs::read_to_string(&log)
        .expect("log")
        .lines()
        .filter(|l| l.contains("session/prompt"))
        .map(str::to_string)
        .collect();
    assert_eq!(prompts.len(), 2, "{prompts:?}");
    assert!(prompts[0].contains("MARKER-7f3a") && prompts[0].contains("첫 질문"), "{}", prompts[0]);
    assert!(!prompts[1].contains("MARKER-7f3a"), "framed twice: {}", prompts[1]);
    sessions::stop(&rig.store, ORIGIN, &session.id).await.expect("stop");
}

/// A one-shot CLI that reads its prompt on stdin gets the frame on stdin, in every replay; the text
/// is in no argument.
#[tokio::test]
async fn a_one_shot_cli_gets_the_frame_on_stdin_and_never_in_argv() {
    let rig = rig().await;
    let argv = rig.dir.path().join("argv.log");
    let stdin = rig.dir.path().join("stdin.log");
    let script = rig.script(
        "fake-cli.sh",
        &format!("#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\ncat >> '{}'\nprintf '\\n--\\n' >> '{}'\necho answered\n", argv.display(), stdin.display(), stdin.display()),
    );
    rig.runner(CliRunner {
        id: "rnr_stdin".into(),
        r#type: "custom".into(),
        name: "stdin cli".into(),
        binary: script.display().to_string(),
        args_template: vec!["--print".into()],
        stdin_mode: "stdin".into(),
        cwd_required: true,
        ..Default::default()
    })
    .await;
    rig.start_record("rnr_stdin");
    let started = sessions::start_conversation(&rig.shared, &rig.store, rig.input("rnr_stdin"), Some(SECRET.to_string())).await;
    assert!(matches!(started, Ok(Started::OneShot(_))), "{started:?}");

    let oneshot = Arc::new(Oneshot::new(
        rig.shared.clone(),
        Arc::new(RuntimeModelRunner::new(rig.shared.clone(), rig.store.clone())) as Arc<dyn ModelRunner>,
    ));
    for (n, text) in ["첫", "둘"].into_iter().enumerate() {
        oneshot
            .prompt(ORIGIN, CONV, PromptInput { command_id: format!("cmd_{n}"), text: text.into(), unrestricted_allowed: true, stop_epoch: 0, pictures: Vec::new() })
            .expect("accepted");
        assert!(oneshot.wait_for_idle(ORIGIN, CONV, Duration::from_secs(10)).await);
    }
    let argv = std::fs::read_to_string(&argv).expect("argv");
    assert_eq!(argv.lines().count(), 2, "{argv}");
    assert!(!argv.contains("MARKER-7f3a"), "{argv}");
    let stdin = std::fs::read_to_string(&stdin).expect("stdin");
    let turns: Vec<&str> = stdin.split("\n--\n").filter(|t| !t.trim().is_empty()).collect();
    assert_eq!(turns.len(), 2);
    assert!(turns.iter().all(|t| t.contains("MARKER-7f3a")), "every replay carries the frame: {turns:?}");
}

/// A one-shot CLI whose prompt can only be an argument is refused with `instructions_unsupported`,
/// not started without them; with no instructions it starts.
#[tokio::test]
async fn instructions_on_an_argv_only_runner_are_refused_not_dropped() {
    let rig = rig().await;
    rig.runner(CliRunner {
        id: "rnr_argv".into(),
        r#type: "custom".into(),
        name: "argv cli".into(),
        binary: "/bin/echo".into(),
        args_template: vec!["{{prompt}}".into()],
        stdin_mode: "arg".into(),
        ..Default::default()
    })
    .await;
    let refused = sessions::start_conversation(&rig.shared, &rig.store, rig.input("rnr_argv"), Some(SECRET.to_string()))
        .await
        .expect_err("refused");
    assert!(refused.contains("instructions_unsupported"), "{refused}");
    let plain = sessions::start_conversation(&rig.shared, &rig.store, rig.input("rnr_argv"), None).await;
    assert!(matches!(plain, Ok(Started::OneShot(_))), "{plain:?}");
}

/// The conversation's sealed instructions made unreadable, as a store that errors on that read.
fn break_instructions(ctx: &InMemoryRuntimeContext) {
    let storage = ctx.storage().expect("storage");
    let n = storage
        .conn()
        .execute("UPDATE conversations SET context_blob = x'00' WHERE origin = ?1 AND conversation_id = ?2", [ORIGIN, CONV])
        .expect("break the blob");
    assert_eq!(n, 1);
}

/// A resume of a conversation whose instructions cannot be read is refused, with an error the page
/// sees, and spawns nothing — it does not carry on without the role it was started with.
#[tokio::test]
async fn a_resume_whose_instructions_cannot_be_read_is_refused_and_spawns_nothing() {
    let rig = rig().await;
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake-runner.sh");
    let argv_log = rig.dir.path().join("argv.log");
    rig.runner(CliRunner {
        id: "rnr_claude".into(),
        r#type: "claude".into(),
        name: "fake claude".into(),
        binary: fixture.display().to_string(),
        stdin_mode: "stdin".into(),
        env: [("RELAY_TEST_ARGV_LOG".to_string(), argv_log.display().to_string())].into_iter().collect(),
        ..Default::default()
    })
    .await;
    rig.start_record("rnr_claude");
    let Started::Resident(session) =
        sessions::start_conversation(&rig.shared, &rig.store, rig.input("rnr_claude"), Some(SECRET.to_string())).await.expect("start")
    else {
        panic!("claude holds a session");
    };
    conversations::set_session_id(rig.ctx.as_ref(), ORIGIN, CONV, &session.id).expect("join");
    wait_for(&argv_log, |a| a.contains("--append-system-prompt-file")).await;
    sessions::send_prompt(rig.ctx.as_ref(), &rig.store, ORIGIN, &session.id, "hello").await.expect("prompt");
    rig.wait_status(&session.id, SessionStatus::Idle).await;
    sessions::stop(&rig.store, ORIGIN, &session.id).await.expect("stop");
    rig.wait_status(&session.id, SessionStatus::Exited).await;
    std::fs::remove_file(&argv_log).expect("clear the argv log");

    break_instructions(rig.ctx.as_ref());
    let refused = sessions::resume(&rig.shared, &rig.store, ORIGIN, &session.id, None, false).await;
    let error = refused.expect_err("refused");
    assert!(error.contains("지시"), "{error}");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!argv_log.exists(), "nothing was spawned");
}

/// The one-shot CLI path: a turn whose instructions cannot be read fails before anything is spawned.
#[tokio::test]
async fn a_one_shot_turn_whose_instructions_cannot_be_read_spawns_nothing() {
    let rig = rig().await;
    let argv = rig.dir.path().join("argv.log");
    let script = rig.script("fake-cli.sh", &format!("#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\ncat > /dev/null\necho answered\n", argv.display()));
    rig.runner(CliRunner {
        id: "rnr_stdin".into(),
        r#type: "custom".into(),
        name: "stdin cli".into(),
        binary: script.display().to_string(),
        args_template: vec!["--print".into()],
        stdin_mode: "stdin".into(),
        cwd_required: true,
        ..Default::default()
    })
    .await;
    rig.start_record("rnr_stdin");
    let started = sessions::start_conversation(&rig.shared, &rig.store, rig.input("rnr_stdin"), Some(SECRET.to_string())).await;
    assert!(matches!(started, Ok(Started::OneShot(_))), "{started:?}");
    break_instructions(rig.ctx.as_ref());
    let oneshot = Arc::new(Oneshot::new(
        rig.shared.clone(),
        Arc::new(RuntimeModelRunner::new(rig.shared.clone(), rig.store.clone())) as Arc<dyn ModelRunner>,
    ));
    oneshot
        .prompt(ORIGIN, CONV, PromptInput { command_id: "cmd_0".into(), text: "첫".into(), unrestricted_allowed: true, stop_epoch: 0, pictures: Vec::new() })
        .expect("accepted");
    assert!(oneshot.wait_for_idle(ORIGIN, CONV, Duration::from_secs(10)).await);
    assert!(!argv.exists(), "the CLI was spawned without its instructions");
}
