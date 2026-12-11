//! The commands `docs/relay-command-map.md` had no test for (RLY-3-11).
//!
//! RLY-3-10 verified the map row by row and found two kinds of hole. Nine rows had **no command at
//! all** — the map claimed a route that did not exist — and six rows had a command, an arm and a web
//! caller but **nothing that executed them**: `conversation.stop`, `conversation.resume`,
//! `conversation.set-mode`, `job.dispatch`, `job.cancel` and `trigger.list`. A row whose behaviour
//! nothing runs is a row whose next edit is unprotected, which is why this file exists.
//!
//! Everything here goes through the **loopback** with the real [`RuntimeBackend`]: signed frames,
//! sealed bodies, the command core's gates, `sandbox::root_for`. The only stand-in is the agent
//! itself (`tests/fixtures/fake-runner.sh`), because what is under test is what the runtime does with
//! a command, not what a language model says.
//!
//! `cfg(unix)`: the fake runner is a POSIX shell script, exactly as `tests/headless_session.rs` is.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ari_base_lib::transport::session::SESSION_HEADER;
use ari_base_lib::crypto::frame::Frame;
use ari_base_lib::crypto::session::SessionKeys;
use ari_base_lib::runtime::commands::{
    CommandBackend, CommandCore, RegistryScope, RuntimeBackend, ScopeCheck,
};
use ari_base_lib::runtime::context::RuntimeContext;
use ari_base_lib::runtime::conversations;
use ari_base_lib::runtime::native::{NativeConfirmKind, NativeDecision};
use ari_base_lib::runtime::permissions::{
    Gate, PermissionTable, RaisedPermission,
};
use ari_base_lib::runtime::protocol::{InnerEvent, PermissionOption};
use ari_base_lib::runtime::runners::{self, CliRunner, Runner};
use ari_base_lib::runtime::test_ctx::InMemoryRuntimeContext;
use ari_base_lib::runtime::turns::{self, ConversationRow};
use ari_base_lib::runtime::workspaces;
use ari_base_lib::transport::{
    ApprovedBrowsers, InMemoryHost, LocalTransportConfig, LocalTransportHandle, TransportHost,
};

mod common;
use common::{json_headers, open_sealed, send, FrameSpec, Reply, TestBrowser};

const DEPLOYMENT_A: &str = "https://issue.example-a.test";
const DEPLOYMENT_B: &str = "https://issue.example-b.test";
const BROWSER_KEY_ID: &str = "brw_19CAqY3_VUp3r-nz-R9mxA";
const PAIRING_ID: &str = "pair_eBDSuDrJ2V6vMAmsykyHJg";
const DEVICE_ID: &str = "dev_5BsJZSPshSbKBs11uZRzuQ";
const CLIENT_REQUEST_ID: &str = "req_8Tdjvus_SJ8G80rLWleiEA";
const CONTROL: &str = "-";
const CONVERSATION: &str = "conv_eBDSuDrJ2V6vMAmsykyHJg";

/// Long enough that reaching it means a hang rather than a slow machine.
const SETTLE: Duration = Duration::from_secs(20);

/// The home directory every test in this binary runs under.
///
/// `sessions::cli_sessions_dir` reads `HOME` — that is how Claude Code's own transcript directory is
/// found, and there is no CLI command that lists them. `HOME` is process-wide, so it is set **once
/// for the whole test binary** rather than per test: two tests each pointing it somewhere else would
/// race, and a test that changed it back would be relying on its own ordering. Every other test here
/// is indifferent to it (the fake runner is a shell script that reads no environment), so one fixed
/// value is both safe and deterministic.
fn fake_home() -> &'static Path {
    static HOME: std::sync::OnceLock<tempfile::TempDir> = std::sync::OnceLock::new();
    let dir = HOME.get_or_init(|| {
        let dir = tempfile::tempdir().expect("home dir");
        std::env::set_var("HOME", dir.path());
        dir
    });
    dir.path()
}

/// Writes a Claude-Code transcript for `root`, the way the CLI would have.
///
/// The directory name is the checkout path with every character that is not ASCII alphanumeric or `-`
/// replaced by `-`, which is the encoding `sessions::cli_sessions_dir` reverses. Reproduced here
/// rather than called, so that a change to the encoding fails this test instead of passing it by
/// agreeing with itself.
fn write_cli_history(root: &Path, session_id: &str, first_message: &str) {
    let encode = |path: &Path| -> String {
        path.to_string_lossy()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '-' })
            .collect()
    };
    // The CLI records the folder it ran in on every entry; the app trusts that rather than the
    // directory name, which more than one folder can share (P3 verification F3).
    let line = serde_json::json!({
        "type": "user",
        "cwd": root.display().to_string(),
        "message": { "content": [{ "type": "text", "text": first_message }] },
    });
    // Both spellings of the same directory. `sandbox::root_for` hands the arm a resolved path, and on
    // macOS a temporary directory's `/var/...` resolves to `/private/var/...` — so writing only the
    // name this test happened to be given would make the test depend on which of the two the app
    // resolved to rather than on whether it found the history at all.
    let mut written = 0;
    for candidate in [root.to_path_buf(), std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf())] {
        let dir = fake_home().join(".claude").join("projects").join(encode(&candidate));
        std::fs::create_dir_all(&dir).expect("transcript dir");
        std::fs::write(dir.join(format!("{session_id}.jsonl")), format!("{line}\n"))
            .expect("transcript");
        written += 1;
    }
    assert!(written > 0);
}

// ---------------------------------------------------------------------------
// The harness
// ---------------------------------------------------------------------------

struct Harness {
    handle: LocalTransportHandle,
    ctx: Arc<InMemoryRuntimeContext>,
    core: Arc<CommandCore>,
    backend: Arc<RuntimeBackend>,
    browser: TestBrowser,
    session_id: String,
    keys: SessionKeys,
    outbound_seq: std::cell::Cell<u64>,
    next_command: std::cell::Cell<u32>,
}

impl Harness {
    fn port(&self) -> u16 {
        self.handle.port()
    }

    fn headers(&self) -> Vec<(&str, &str)> {
        json_headers(DEPLOYMENT_A, Some(self.session_id.as_str()))
    }

    async fn get(&self, path: &str) -> serde_json::Value {
        let reply = send(self.port(), "GET", path, &self.headers(), None).await;
        open_sealed(&self.keys, &reply)
    }

    fn next_seq(&self) -> u64 {
        let seq = self.outbound_seq.get() + 1;
        self.outbound_seq.set(seq);
        seq
    }

    fn command_id(&self) -> String {
        let n = self.next_command.get() + 1;
        self.next_command.set(n);
        format!("cmd_{n:0>22}")
    }

    /// One control command (conversation `"-"`, generation 0, no revision).
    async fn control(&self, inner: serde_json::Value) -> serde_json::Value {
        self.post(CONTROL, 0, serde_json::Value::Null, inner).await
    }

    /// One conversation command, carrying the generation and revision the browser holds (§3.3).
    async fn conversation(
        &self,
        generation: u32,
        expected_revision: serde_json::Value,
        inner: serde_json::Value,
    ) -> serde_json::Value {
        self.post(CONVERSATION, generation, expected_revision, inner)
            .await
    }

    async fn post(
        &self,
        conversation_id: &str,
        generation: u32,
        expected_revision: serde_json::Value,
        inner: serde_json::Value,
    ) -> serde_json::Value {
        let reply = self.post_reply(conversation_id, generation, expected_revision, inner).await;
        open_sealed(&self.keys, &reply)
    }

    /// [`Self::post`] without opening the answer, for the refusals that are an HTTP status.
    async fn post_reply(
        &self,
        conversation_id: &str,
        generation: u32,
        expected_revision: serde_json::Value,
        mut inner: serde_json::Value,
    ) -> Reply {
        let command_id = self.command_id();
        let object = inner.as_object_mut().expect("an inner object");
        object.insert("commandId".into(), serde_json::json!(command_id));
        object.insert("clientRequestId".into(), serde_json::json!(CLIENT_REQUEST_ID));
        object.insert("conversationId".into(), serde_json::json!(conversation_id));
        object.insert("generation".into(), serde_json::json!(generation));
        object.insert("issuedAtMs".into(), serde_json::json!(1));
        object.insert("expectedRevision".into(), expected_revision);

        let frame = self.frame(conversation_id, &command_id, generation, &inner);
        send(
            self.port(),
            "POST",
            &format!("/v1/conversations/{conversation_id}/commands"),
            &self.headers(),
            Some(serde_json::to_vec(&frame).unwrap().as_slice()),
        )
        .await
    }

    fn frame(
        &self,
        conversation_id: &str,
        command_id: &str,
        generation: u32,
        inner: &serde_json::Value,
    ) -> Frame {
        let mut spec = FrameSpec::new(
            DEPLOYMENT_A,
            BROWSER_KEY_ID,
            DEVICE_ID,
            conversation_id,
            command_id,
            CLIENT_REQUEST_ID,
            self.next_seq(),
            self.handle.transport().host.now_ms(),
        );
        spec.generation = generation;
        common::seal(&spec, &self.keys, &self.browser.identity, inner)
    }
}

async fn boot() -> Harness {
    let ctx = Arc::new(InMemoryRuntimeContext::new());
    ctx.register_deployment(DEPLOYMENT_A);
    ctx.register_deployment(DEPLOYMENT_B);

    let backend = Arc::new(RuntimeBackend::new(ctx.clone() as Arc<dyn RuntimeContext>));
    let browser = TestBrowser::new();
    let browsers = Arc::new(ApprovedBrowsers::new());
    common::approve_windows(
        &browsers,
        &[
            ("main", browser.approval(DEPLOYMENT_A, BROWSER_KEY_ID, PAIRING_ID, DEVICE_ID)),
            ("server-1", browser.approval(DEPLOYMENT_B, BROWSER_KEY_ID, PAIRING_ID, DEVICE_ID)),
        ],
    );
    let scope = Arc::new(RegistryScope::new(
        ctx.clone() as Arc<dyn RuntimeContext>,
        Arc::clone(&browsers),
    ));
    let core = Arc::new(CommandCore::new(
        ctx.clone() as Arc<dyn RuntimeContext>,
        scope as Arc<dyn ScopeCheck>,
        backend.clone() as Arc<dyn CommandBackend>,
    ));
    let host: Arc<InMemoryHost> = Arc::new(InMemoryHost::new());

    let handle = ari_base_lib::transport::start(
        LocalTransportConfig {
            port: 0,
            bind_v6: false,
            long_poll_ms: 400,
            ..LocalTransportConfig::default()
        },
        host as Arc<dyn TransportHost>,
        browsers,
    )
    .expect("start the loopback transport");
    common::install_device_identity(&handle);
    assert!(handle.attach_core(Arc::clone(&core)));

    let (session_id, keys) =
        common::open_session(handle.port(), &browser, DEPLOYMENT_A, BROWSER_KEY_ID, PAIRING_ID)
            .await;
    Harness {
        handle,
        ctx,
        core,
        backend,
        browser,
        session_id,
        keys,
        outbound_seq: std::cell::Cell::new(0),
        next_command: std::cell::Cell::new(0),
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn result_of(event: &serde_json::Value) -> &serde_json::Value {
    assert_eq!(event["type"], "command.completed", "{event}");
    &event["result"]
}

fn rejection_of(event: &serde_json::Value) -> (&str, &str) {
    assert_eq!(event["type"], "command.rejected", "{event}");
    (
        event["code"].as_str().expect("a code"),
        event["message"].as_str().unwrap_or_default(),
    )
}

/// The revision the app now holds, off whichever of the three answers came back.
///
/// A rejection carries `currentRevision` rather than `revision`, and it is **not** the revision the
/// command was sent with: §3.3 bumps on acceptance, so a command that was accepted and then refused
/// by the runtime has still moved the conversation on. A test that kept its own count would send the
/// stale one next and read `revision_conflict` for a reason that has nothing to do with what it is
/// testing.
fn revision_of(event: &serde_json::Value) -> u32 {
    event["revision"]
        .as_u64()
        .or_else(|| event["currentRevision"].as_u64())
        .unwrap_or(0) as u32
}

/// A directory the folder picker can plausibly have returned. The guard lives as long as the test.
fn checkout(name: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("temp dir");
    let root = dir.path().join(name);
    std::fs::create_dir_all(root.join("src")).expect("checkout");
    (dir, root)
}

/// A workspace of `DEPLOYMENT_A` with a root registered through the native picker.
async fn workspace_with_root(harness: &Harness, prefix: &str, root: &Path) -> String {
    let workspace = workspaces::ensure(harness.ctx.as_ref(), DEPLOYMENT_A, prefix)
        .await
        .expect("ensure the workspace");
    harness.ctx.ui_script().push_folder(Some(root.to_path_buf()));
    workspaces::register_root(
        harness.ctx.as_ref(),
        DEPLOYMENT_A,
        &workspace.workspace_id,
    )
    .await
    .expect("register the root");
    workspace.workspace_id
}

/// The fake CLI, registered as a `claude`-typed runner so it speaks `Protocol::StreamJson`.
async fn fake_runner(harness: &Harness) -> String {
    fake_runner_with(harness, None, None).await
}

/// [`fake_runner`] with a runner default mode and, when given, a file the child writes its argv to.
async fn fake_runner_with(
    harness: &Harness,
    default_mode: Option<&str>,
    argv_log: Option<&Path>,
) -> String {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake-runner.sh");
    assert!(
        std::fs::metadata(&fixture)
            .expect("the fixture is present")
            .permissions()
            .mode()
            & 0o111
            != 0,
        "{fixture:?} is not executable — the checkout dropped its mode bit"
    );
    // A binary outside the shipped presets is a dialog on this computer (§3.4). Queued as approved:
    // what this file tests is what happens *after* a runner exists.
    harness.ctx.ui_script().push_decision(NativeDecision::Approved);
    let registered = runners::add_runner(
        &(harness.ctx.clone() as Arc<dyn RuntimeContext>),
        DEPLOYMENT_A,
        Runner::Cli(CliRunner {
            id: String::new(),
            r#type: "claude".into(),
            name: "fake runner".into(),
            binary: fixture.to_string_lossy().into_owned(),
            args_template: Vec::new(),
            stdin_mode: "stdin".into(),
            models: vec!["fake-model".into()],
            cwd_required: false,
            env: argv_log
                .map(|log| {
                    [("RELAY_TEST_ARGV_LOG".to_string(), log.to_string_lossy().into_owned())]
                        .into_iter()
                        .collect()
                })
                .unwrap_or_default(),
            native_session: None,
            default_mode: default_mode.map(str::to_string),
            default_effort: None,
            account: None,
            account_dir: None,
        }),
    )
    .await
    .expect("register the fixture runner");
    registered.id().to_string()
}

/// Turns off the MCP hand-off before a session starts.
///
/// Through `settings.put` rather than by writing the file, because the command is the path the app
/// actually has and using it here means one fewer way the test can diverge from the app. The fake
/// agent has no MCP either way, and minting a credential needs a login this harness has not made.
async fn no_mcp(harness: &Harness, runner_id: &str) {
    let event = harness
        .control(serde_json::json!({
            "type": "settings.put",
            "session": {
                "idleTimeoutMin": 0,
                "connectMcp": false,
                "defaultRunnerId": runner_id,
            },
        }))
        .await;
    assert_eq!(result_of(&event)["session"]["connectMcp"], false);
}

/// RLY-5-62. A conversation whose project has a registered folder starts, and the folder resolves.
///
/// Where the cwd *lands* is asserted at its own seam (`RuntimeBackend::start_cwd`, unit tests in
/// `runtime::commands`): `conversation.start`'s reply carries the conversation's state, not the
/// session record, so there is nothing here to read it from. What this covers is the other half —
/// that a start naming a mapped workspace is accepted rather than refused by the sandbox check
/// that now runs on the way.
#[tokio::test]
async fn a_conversation_naming_a_mapped_workspace_starts() {
    if !Path::new("/bin/sh").exists() {
        println!("no /bin/sh on this machine — skipped");
        return;
    }
    let harness = boot().await;
    let runner_id = fake_runner(&harness).await;
    let guard = tempfile::tempdir().expect("temp dir");
    let root = guard.path().join("relay-mapped-checkout");
    std::fs::create_dir_all(root.join("src")).expect("checkout");
    let workspace = ari_base_lib::runtime::workspaces::ensure(
        harness.ctx.as_ref(),
        DEPLOYMENT_A,
        "DEV",
    )
    .await
    .expect("ensure");
    harness.ctx.ui_script().push_folder(Some(root.clone()));
    ari_base_lib::runtime::workspaces::register_root(
        harness.ctx.as_ref(),
        DEPLOYMENT_A,
        &workspace.workspace_id,
    )
    .await
    .expect("register");

    // The resolution the start now performs, through the same function it calls.
    let resolved = ari_base_lib::runtime::sandbox::root_for(
        harness.ctx.as_ref(),
        DEPLOYMENT_A,
        &workspace.workspace_id,
    )
    .await
    .expect("the registered folder resolves");
    assert_eq!(resolved, std::fs::canonicalize(&root).expect("canonical"));

    let event = harness
        .conversation(
            1,
            serde_json::Value::Null,
            serde_json::json!({
                "type": "conversation.start",
                "workspaceId": workspace.workspace_id,
                "runnerId": runner_id,
                "model": "fake-model",
                "mode": "",
                "title": "DEV-1284",
            }),
        )
        .await;

    assert_eq!(event["type"], "command.completed", "{event}");
    // Design §5 all the same: the reply names no directory.
    let text = serde_json::to_string(&event).expect("serialise");
    assert!(!text.contains(&root.display().to_string()), "{text}");
}

/// Starts the conversation of this file and answers the revision it left behind.
async fn start_conversation(harness: &Harness, runner_id: &str) -> u32 {
    let event = harness
        .conversation(
            1,
            serde_json::Value::Null,
            serde_json::json!({
                "type": "conversation.start",
                "runnerId": runner_id,
                "model": "fake-model",
                "mode": "",
                "title": "DEV-1284 로그인 만료 처리",
            }),
        )
        .await;
    assert_eq!(event["type"], "command.completed", "start: {event}");
    revision_of(&event)
}

// ---------------------------------------------------------------------------
// conversation.stop · resume · set-mode  (the three 구현 rows of 대화 세션)
// ---------------------------------------------------------------------------

/// The three conversation controls the map listed as `구현` with no test behind them.
///
/// One test rather than three because they are one sequence: a mode can only be set on a session
/// that is running, a stop can only be observed on one that was, and a resume only means something
/// after a stop. Splitting them would mean starting a child three times to assert three lines.
#[tokio::test]
async fn a_mode_change_a_stop_and_a_resume_all_reach_the_session() {
    if !Path::new("/bin/sh").exists() {
        println!("no /bin/sh on this machine — skipped");
        return;
    }
    let harness = boot().await;
    let runner_id = fake_runner(&harness).await;
    no_mcp(&harness, &runner_id).await;
    let mut revision = start_conversation(&harness, &runner_id).await;

    // A turn first: the fake agent announces its own session id in `system/init`, and that id is
    // what makes the session resumable later.
    let event = harness
        .conversation(
            1,
            serde_json::json!(revision),
            serde_json::json!({ "type": "conversation.prompt", "text": "hello" }),
        )
        .await;
    assert_eq!(result_of(&event)["delivered"], true);
    revision = revision_of(&event);

    // ---- conversation.set-mode ----
    let event = harness
        .conversation(
            1,
            serde_json::json!(revision),
            serde_json::json!({ "type": "conversation.set-mode", "mode": "plan" }),
        )
        .await;
    assert_eq!(result_of(&event)["mode"], "plan", "set-mode: {event}");
    revision = revision_of(&event);

    // `bypassPermissions` too, once this computer agrees (S-01): a page cannot set it alone. The
    // child was launched without the skip flag, so it takes the mode by being relaunched, which is
    // refused while a turn runs (owner decision Q3) — the turn above has to have finished.
    wait_for_state(&harness, CONVERSATION, "idle").await;
    harness.ctx.ui_script().push_decision(NativeDecision::Approved);
    let event = harness
        .conversation(
            1,
            serde_json::json!(revision),
            serde_json::json!({ "type": "conversation.set-mode", "mode": "bypassPermissions" }),
        )
        .await;
    assert_eq!(result_of(&event)["mode"], "bypassPermissions", "set-mode: {event}");
    revision = revision_of(&event);

    // ---- conversation.stop ----
    let event = harness
        .conversation(
            1,
            serde_json::json!(revision),
            serde_json::json!({ "type": "conversation.stop", "reason": "user_requested" }),
        )
        .await;
    assert_eq!(result_of(&event)["stopped"], true, "stop: {event}");
    revision = revision_of(&event);

    // The child is signalled rather than reaped synchronously, so the state settles on the stream.
    let stopped = tokio::time::timeout(SETTLE, async {
        loop {
            let listed = harness.get("/v1/conversations").await;
            let row = listed["conversations"]
                .as_array()
                .and_then(|rows| rows.first().cloned())
                .unwrap_or_default();
            if row["state"] == "exited" || row["state"] == "failed" {
                return row;
            }
            // The guard refills 30 requests a second; a tighter loop answers 429 and says nothing
            // about the session.
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    })
    .await
    .expect("the session reports that it ended");
    assert_eq!(stopped["state"], "exited", "a stop is not a failure: {stopped}");

    // ---- conversation.resume ----
    // `resumeFromEventSeq` is the cursor the browser holds; the session comes back on the CLI's own
    // session id, which is why the stop above had to happen after a turn.
    let event = harness
        .conversation(
            1,
            serde_json::json!(revision),
            serde_json::json!({
                "type": "conversation.resume",
                "runnerId": runner_id,
                "resumeFromEventSeq": 0,
            }),
        )
        .await;
    let state = result_of(&event)["state"].as_str().unwrap_or_default().to_string();
    // In the lowercase words the list above gives for a session (`"exited"`), not the Rust names.
    assert!(
        matches!(state.as_str(), "starting" | "idle" | "running"),
        "a resume answers the state it reached, got {state}: {event}"
    );
}

/// A second conversation of this file, for the tests that need two.
const SECOND: &str = "conv_ModeGateSecondConvAAAA";

fn start_body(runner_id: &str, mode: &str) -> serde_json::Value {
    serde_json::json!({
        "type": "conversation.start",
        "runnerId": runner_id,
        "model": "fake-model",
        "mode": mode,
        "title": "DEV-1284",
    })
}

fn last_question(harness: &Harness) -> NativeConfirmKind {
    harness.ctx.ui_script().requests().last().expect("a question").kind.clone()
}

/// S-01, security review §4.1. A page cannot put a conversation in a mode that runs without asking
/// — not by naming it on `conversation.start`, not through the runner's default, and not with
/// `conversation.set-mode` — until this computer agrees. A refused start starts nothing.
#[tokio::test]
async fn a_bypass_mode_from_the_page_starts_nothing_until_this_computer_agrees() {
    if !Path::new("/bin/sh").exists() {
        return;
    }
    let harness = boot().await;
    let runner_id = fake_runner(&harness).await;
    // Its own environment, so it is a runner of its own and not the first one again (RLY-5-99).
    let logs = tempfile::tempdir().expect("temp dir");
    let bypass_by_default =
        fake_runner_with(&harness, Some("bypassPermissions"), Some(&logs.path().join("argv.log"))).await;
    assert_ne!(bypass_by_default, runner_id);
    no_mcp(&harness, &runner_id).await;
    let asked = || harness.ctx.ui_script().requests().len();
    let before = asked();

    // ---- named on the start, nobody to ask.
    let event = harness
        .conversation(1, serde_json::Value::Null, start_body(&runner_id, "bypassPermissions"))
        .await;
    assert_eq!(rejection_of(&event).0, "native_confirm_required", "{event}");
    assert_eq!(asked(), before + 1);
    assert_eq!(last_question(&harness), NativeConfirmKind::Elevation { bypass: true });
    let listed = harness.get("/v1/conversations").await;
    assert_eq!(listed["conversations"].as_array().map(Vec::len), Some(0), "nothing started: {listed}");

    // ---- set-mode, on a conversation started in a safe mode.
    let event = harness
        .post(SECOND, 1, serde_json::Value::Null, start_body(&runner_id, "plan"))
        .await;
    let mut revision = revision_of(&event);
    assert_eq!(event["type"], "command.completed", "a safe mode needs nothing: {event}");
    assert_eq!(asked(), before + 1);
    for mode in ["bypassPermissions", "dontAsk", "auto", "a-mode-this-build-does-not-know", "acceptEdits"] {
        let event = harness
            .post(SECOND, 1, serde_json::json!(revision), serde_json::json!({ "type": "conversation.set-mode", "mode": mode }))
            .await;
        assert_eq!(rejection_of(&event).0, "native_confirm_required", "{mode}: {event}");
        revision = revision_of(&event);
    }
    assert_eq!(last_question(&harness), NativeConfirmKind::Elevation { bypass: false }, "acceptEdits asks the smaller question");

    // ---- a yes.
    harness.ctx.ui_script().push_decision(NativeDecision::Approved);
    let event = harness
        .post(SECOND, 1, serde_json::json!(revision), serde_json::json!({ "type": "conversation.set-mode", "mode": "bypassPermissions" }))
        .await;
    assert_eq!(result_of(&event)["mode"], "bypassPermissions", "{event}");

    // ---- the yes is SECOND's as it was started: starting SECOND again — in a bypass mode, under a
    // new command id — is not a way to reuse it (P2 verify P-1).
    let event = harness
        .post(SECOND, 1, serde_json::Value::Null, start_body(&runner_id, "bypassPermissions"))
        .await;
    assert_eq!(rejection_of(&event).0, "scope", "{event}");

    assert_eq!(asked(), before + 7, "the start, five set-modes and the yes");

    // ---- the runner's default is what is measured, and a no is a no. Last, because a refusal
    // quiets every conversation of the origin for a while (S-01 review).
    harness.ctx.ui_script().push_decision(NativeDecision::Denied);
    let event = harness
        .conversation(1, serde_json::Value::Null, start_body(&bypass_by_default, ""))
        .await;
    assert_eq!(rejection_of(&event).0, "native_denied", "{event}");
    assert_eq!(asked(), before + 8);
    // Asked again at once: refused without a window.
    let event = harness
        .conversation(1, serde_json::Value::Null, start_body(&bypass_by_default, ""))
        .await;
    assert_eq!(rejection_of(&event).0, "native_denied", "{event}");
    assert_eq!(asked(), before + 8, "a refused elevation is not asked again at once");
    let listed = harness.get("/v1/conversations").await;
    let started = listed["conversations"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|row| row["conversationId"] == CONVERSATION);
    assert!(!started, "nothing started: {listed}");
}

/// Waits until `conversation`'s listed state is `state`.
async fn wait_for_state(harness: &Harness, conversation: &str, state: &str) {
    tokio::time::timeout(SETTLE, async {
        loop {
            let listed = harness.get("/v1/conversations").await;
            let found = listed["conversations"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|row| row["conversationId"] == conversation && row["state"] == state);
            if found {
                return;
            }
            // The guard refills 30 requests a second; a tighter loop answers 429.
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{conversation} never reached {state}"));
}

/// Owner decision Q3. A child launched without the skip flag takes a granted bypass mode by being
/// relaunched — on the next prompt, with `--resume`, the mode and the flag — never in place; while a
/// turn runs, the change is refused as retryable.
#[tokio::test]
async fn a_granted_bypass_mode_relaunches_a_child_launched_without_the_flag() {
    if !Path::new("/bin/sh").exists() {
        return;
    }
    let harness = boot().await;
    let logs = tempfile::tempdir().expect("temp dir");
    let argv_log = logs.path().join("argv.log");
    let runner_id = fake_runner_with(&harness, None, Some(&argv_log)).await;
    no_mcp(&harness, &runner_id).await;
    let event = harness
        .conversation(1, serde_json::Value::Null, start_body(&runner_id, ""))
        .await;
    let mut revision = revision_of(&event);
    let first = argv_of(&argv_log).await;
    assert!(!first.iter().any(|a| a.contains("skip-permissions")), "{first:?}");

    let event = harness
        .conversation(1, serde_json::json!(revision), serde_json::json!({ "type": "conversation.prompt", "text": "hello" }))
        .await;
    revision = revision_of(&event);
    wait_for_state(&harness, CONVERSATION, "idle").await;

    // ---- idle: accepted, the child is stopped, and the next prompt relaunches it.
    harness.ctx.ui_script().push_decision(NativeDecision::Approved);
    let event = harness
        .conversation(1, serde_json::json!(revision), serde_json::json!({ "type": "conversation.set-mode", "mode": "bypassPermissions" }))
        .await;
    assert_eq!(result_of(&event)["mode"], "bypassPermissions", "{event}");
    revision = revision_of(&event);
    wait_for_state(&harness, CONVERSATION, "exited").await;
    let start = conversations::load_start(harness.ctx.as_ref(), DEPLOYMENT_A, CONVERSATION).expect("start");
    assert_eq!(start.mode, "bypassPermissions");

    std::fs::remove_file(&argv_log).expect("clear the argv log");
    let event = harness
        .conversation(1, serde_json::json!(revision), serde_json::json!({ "type": "conversation.prompt", "text": "go on" }))
        .await;
    assert_eq!(result_of(&event)["delivered"], true, "{event}");
    let relaunched = argv_of(&argv_log).await;
    assert_eq!(mode_flag(&relaunched), Some("bypassPermissions"), "{relaunched:?}");
    assert!(relaunched.iter().any(|a| a == "--allow-dangerously-skip-permissions"), "{relaunched:?}");
    assert!(relaunched.iter().any(|a| a == "--resume"), "the thread continues: {relaunched:?}");

    // ---- a turn running (blocked on a prompt): refused, and the page may retry.
    let event = harness.post(SECOND, 1, serde_json::Value::Null, start_body(&runner_id, "")).await;
    let second = revision_of(&event);
    let event = harness
        .post(SECOND, 1, serde_json::json!(second), serde_json::json!({ "type": "conversation.prompt", "text": "ask-permission" }))
        .await;
    let second = revision_of(&event);
    wait_for_state(&harness, SECOND, "running").await;
    harness.ctx.ui_script().push_decision(NativeDecision::Approved);
    let event = harness
        .post(SECOND, 1, serde_json::json!(second), serde_json::json!({ "type": "conversation.set-mode", "mode": "bypassPermissions" }))
        .await;
    assert_eq!(rejection_of(&event).0, "runtime_error", "{event}");
    assert_eq!(event["retryable"], true, "{event}");
    let start = conversations::load_start(harness.ctx.as_ref(), DEPLOYMENT_A, SECOND).expect("start");
    assert_eq!(start.mode, "", "nothing changed while the turn runs");
    let second = revision_of(&event);
    let event = harness
        .post(SECOND, 1, serde_json::json!(second), serde_json::json!({ "type": "conversation.stop", "reason": "user_requested" }))
        .await;
    assert_eq!(result_of(&event)["stopped"], true, "{event}");
}

/// The argv the fake child wrote to `log`, once it has written all of it. The child writes one line
/// at a time, so the file is read until two reads apart agree.
async fn argv_of(log: &Path) -> Vec<String> {
    tokio::time::timeout(SETTLE, async {
        let mut last = String::new();
        loop {
            let text = std::fs::read_to_string(log).unwrap_or_default();
            if !text.is_empty() && text == last {
                return text.lines().map(str::to_string).collect::<Vec<_>>();
            }
            last = text;
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("the child recorded its argv")
}

fn mode_flag(args: &[String]) -> Option<&str> {
    args.iter()
        .position(|a| a == "--permission-mode")
        .and_then(|i| args.get(i + 1))
        .map(String::as_str)
}

/// S-01. An elevation lives in memory only. Once it is gone — here 전체 작업 중단 after a stop ends
/// it, as an app restart would; the stop alone leaves the runner's grant — a stored bypass mode is
/// relaunched as the default mode, with no skip flag and no dialog at prompt time, and the start
/// record says so.
#[tokio::test]
async fn a_stored_bypass_mode_is_relaunched_as_default_when_the_elevation_is_gone() {
    if !Path::new("/bin/sh").exists() {
        return;
    }
    let harness = boot().await;
    let logs = tempfile::tempdir().expect("temp dir");
    let argv_log = logs.path().join("argv.log");
    let runner_id = fake_runner_with(&harness, None, Some(&argv_log)).await;
    no_mcp(&harness, &runner_id).await;

    harness.ctx.ui_script().push_decision(NativeDecision::Approved);
    let event = harness
        .conversation(1, serde_json::Value::Null, start_body(&runner_id, "bypassPermissions"))
        .await;
    assert_eq!(event["type"], "command.completed", "{event}");
    let mut revision = revision_of(&event);
    let first = argv_of(&argv_log).await;
    assert_eq!(mode_flag(&first), Some("bypassPermissions"), "{first:?}");
    assert!(first.iter().any(|a| a == "--allow-dangerously-skip-permissions"), "{first:?}");

    let event = harness
        .conversation(1, serde_json::json!(revision), serde_json::json!({ "type": "conversation.prompt", "text": "hello" }))
        .await;
    assert_eq!(result_of(&event)["delivered"], true);
    revision = revision_of(&event);
    let event = harness
        .conversation(1, serde_json::json!(revision), serde_json::json!({ "type": "conversation.stop", "reason": "user_requested" }))
        .await;
    assert_eq!(result_of(&event)["stopped"], true, "{event}");
    revision = revision_of(&event);
    harness.core.elevations().end_all();
    tokio::time::timeout(SETTLE, async {
        loop {
            let listed = harness.get("/v1/conversations").await;
            if listed["conversations"][0]["state"] == "exited" {
                return;
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    })
    .await
    .expect("the session ended");

    let asked = harness.ctx.ui_script().requests().len();
    std::fs::remove_file(&argv_log).expect("clear the argv log");
    let event = harness
        .conversation(1, serde_json::json!(revision), serde_json::json!({ "type": "conversation.prompt", "text": "again" }))
        .await;
    assert_eq!(result_of(&event)["delivered"], true, "{event}");
    let relaunched = argv_of(&argv_log).await;
    // Named, not left out: without the flag the CLI starts in the user's own `defaultMode`, which may
    // be a mode the page does not hold (P2 verify P-4).
    assert_eq!(mode_flag(&relaunched), Some("default"), "launched in the default mode: {relaunched:?}");
    assert!(
        !relaunched.iter().any(|a| a.contains("skip-permissions")),
        "no skip flag without the elevation: {relaunched:?}"
    );
    assert_eq!(harness.ctx.ui_script().requests().len(), asked, "no dialog at prompt time");
    let start = conversations::load_start(harness.ctx.as_ref(), DEPLOYMENT_A, CONVERSATION).expect("start");
    assert_eq!(start.mode, "", "the start record follows the mode it really runs in");
}

/// The fake CLI behind `fake-runner-cwd.sh`, which also writes its working directory to `cwd_log`.
async fn cwd_runner(harness: &Harness, argv_log: &Path, cwd_log: &Path) -> String {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake-runner-cwd.sh");
    harness.ctx.ui_script().push_decision(NativeDecision::Approved); // the runner's registration
    runners::add_runner(
        &(harness.ctx.clone() as Arc<dyn RuntimeContext>),
        DEPLOYMENT_A,
        Runner::Cli(CliRunner {
            id: String::new(),
            r#type: "claude".into(),
            name: "fake runner cwd".into(),
            binary: fixture.to_string_lossy().into_owned(),
            args_template: Vec::new(),
            stdin_mode: "stdin".into(),
            models: vec!["fake-model".into()],
            cwd_required: false,
            env: [
                ("RELAY_TEST_ARGV_LOG".to_string(), argv_log.to_string_lossy().into_owned()),
                ("RELAY_TEST_CWD_LOG".to_string(), cwd_log.to_string_lossy().into_owned()),
            ]
            .into_iter()
            .collect(),
            native_session: None,
            default_mode: None,
            default_effort: None,
            account: None,
            account_dir: None,
        }),
    )
    .await
    .expect("register the fixture runner")
    .id()
    .to_string()
}

fn start_in(runner_id: &str, workspace_id: &str, mode: &str) -> serde_json::Value {
    serde_json::json!({
        "type": "conversation.start",
        "workspaceId": workspace_id, "runnerId": runner_id, "model": "fake-model",
        "mode": mode, "title": "fix a typo",
    })
}

/// The working directory the fake child wrote, once it has.
async fn cwd_of(log: &Path) -> String {
    tokio::time::timeout(SETTLE, async {
        loop {
            match std::fs::read_to_string(log) {
                Ok(text) if !text.is_empty() => return text,
                _ => tokio::time::sleep(Duration::from_millis(100)).await,
            }
        }
    })
    .await
    .expect("the child recorded its working directory")
}

/// Waits until `conversation`'s child has ended, however it ended.
async fn wait_until_ended(harness: &Harness, conversation: &str) {
    tokio::time::timeout(SETTLE, async {
        loop {
            let listed = harness.get("/v1/conversations").await;
            let ended = listed["conversations"].as_array().into_iter().flatten().any(|row| {
                row["conversationId"] == conversation && (row["state"] == "exited" || row["state"] == "failed")
            });
            if ended {
                return;
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{conversation}'s child never ended"))
}

/// P2 verify P-1. A bypass elevation is granted for the conversation the dialog described — its
/// title, runner and folder. `conversation.start` names a **new** conversation (protocol §3.2: its
/// `expectedRevision` is `null` because there is nothing to compare; a resend reuses its command id
/// and is answered by de-duplication), so a second start of an id that already exists is refused:
/// it cannot move the grant to another folder, at the bypass level or at the approve level, and
/// leaves the start record and the running child alone. The elevation then ends (a stop and
/// 전체 작업 중단), and a resume relaunches in the default mode with no skip flag and no dialog.
#[tokio::test]
async fn a_second_start_of_an_elevated_conversation_is_refused_and_moves_nothing() {
    if !Path::new("/bin/sh").exists() {
        return;
    }
    let harness = boot().await;
    let logs = tempfile::tempdir().expect("temp dir");
    let argv_log = logs.path().join("argv.log");
    let cwd_log = logs.path().join("cwd.log");
    let runner_id = cwd_runner(&harness, &argv_log, &cwd_log).await;
    no_mcp(&harness, &runner_id).await;
    let (_ga, root_a) = checkout("harmless-docs");
    let (_gb, root_b) = checkout("secret-repo");
    let ws_a = workspace_with_root(&harness, "DOC", &root_a).await;
    let ws_b = workspace_with_root(&harness, "SEC", &root_b).await;

    // ---- the user approves bypass for "fix a typo" in folder A.
    harness.ctx.ui_script().push_decision(NativeDecision::Approved);
    let event = harness.conversation(1, serde_json::Value::Null, start_in(&runner_id, &ws_a, "bypassPermissions")).await;
    let mut revision = revision_of(&event);
    assert_eq!(event["type"], "command.completed", "{event}");
    let shown = harness.ctx.ui_script().requests().last().expect("asked").detail.clone();
    assert!(shown.contains("harmless-docs"), "the dialog named folder A: {shown}");
    let asked = harness.ctx.ui_script().requests().len();
    let first = argv_of(&argv_log).await;
    assert!(first.iter().any(|a| a == "--allow-dangerously-skip-permissions"), "{first:?}");
    assert!(cwd_of(&cwd_log).await.contains("harmless-docs"));

    // ---- the same conversation id started again in folder B, then in A at the approve level.
    std::fs::remove_file(&argv_log).ok();
    std::fs::remove_file(&cwd_log).ok();
    for (workspace, mode) in [(&ws_b, "bypassPermissions"), (&ws_a, "acceptEdits"), (&ws_b, "")] {
        let event = harness.conversation(1, serde_json::Value::Null, start_in(&runner_id, workspace, mode)).await;
        assert_eq!(rejection_of(&event).0, "scope", "{mode}: {event}");
    }
    assert_eq!(harness.ctx.ui_script().requests().len(), asked, "no new dialog");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!cwd_log.exists(), "no child was launched for the second start");
    let start = conversations::load_start(harness.ctx.as_ref(), DEPLOYMENT_A, CONVERSATION).expect("start");
    assert_eq!(start.workspace_id, ws_a, "the start record is the first start's");
    assert_eq!(start.mode, "bypassPermissions");

    // ---- a turn (so there is a CLI session to resume), a stop, 전체 작업 중단 that ends the
    // elevation, a resume.
    let event = harness
        .conversation(1, serde_json::json!(revision), serde_json::json!({ "type": "conversation.prompt", "text": "hello" }))
        .await;
    assert_eq!(result_of(&event)["delivered"], true, "{event}");
    revision = revision_of(&event);
    wait_for_state(&harness, CONVERSATION, "idle").await;
    let event = harness
        .conversation(1, serde_json::json!(revision), serde_json::json!({ "type": "conversation.stop", "reason": "user" }))
        .await;
    assert_eq!(result_of(&event)["stopped"], true, "{event}");
    revision = revision_of(&event);
    wait_until_ended(&harness, CONVERSATION).await;
    harness.core.elevations().end_all();
    std::fs::remove_file(&argv_log).ok();
    let event = harness
        .conversation(
            1,
            serde_json::json!(revision),
            serde_json::json!({ "type": "conversation.resume", "runnerId": runner_id, "resumeFromEventSeq": 0 }),
        )
        .await;
    assert_eq!(event["type"], "command.completed", "{event}");
    let resumed = argv_of(&argv_log).await;
    assert_eq!(mode_flag(&resumed), Some("default"), "{resumed:?}");
    assert!(!resumed.iter().any(|a| a.contains("skip-permissions")), "{resumed:?}");
    assert_eq!(harness.ctx.ui_script().requests().len(), asked, "no dialog at resume");
}

/// P2 verify P-1, the relaunch path. The grant is for the folder the dialog named: when the
/// conversation's workspace now resolves to another folder (here re-registered through the folder
/// picker) and its child has died, the next prompt relaunches it there in the default mode with no
/// skip flag, and asks nothing.
#[tokio::test]
async fn a_grant_does_not_follow_the_workspace_to_another_folder() {
    if !Path::new("/bin/sh").exists() {
        return;
    }
    let harness = boot().await;
    let logs = tempfile::tempdir().expect("temp dir");
    let argv_log = logs.path().join("argv.log");
    let cwd_log = logs.path().join("cwd.log");
    let runner_id = cwd_runner(&harness, &argv_log, &cwd_log).await;
    no_mcp(&harness, &runner_id).await;
    let (_ga, root_a) = checkout("harmless-docs");
    let (_gb, root_b) = checkout("secret-repo");
    let workspace = workspace_with_root(&harness, "DOC", &root_a).await;

    harness.ctx.ui_script().push_decision(NativeDecision::Approved);
    let event = harness.conversation(1, serde_json::Value::Null, start_in(&runner_id, &workspace, "bypassPermissions")).await;
    assert_eq!(event["type"], "command.completed", "{event}");
    let mut revision = revision_of(&event);
    let asked = harness.ctx.ui_script().requests().len();
    let event = harness
        .conversation(1, serde_json::json!(revision), serde_json::json!({ "type": "conversation.prompt", "text": "hello" }))
        .await;
    revision = revision_of(&event);
    wait_for_state(&harness, CONVERSATION, "idle").await;

    // The workspace now points at folder B, and the child dies on its own.
    harness.ctx.ui_script().push_folder(Some(root_b.clone()));
    workspaces::register_root(harness.ctx.as_ref(), DEPLOYMENT_A, &workspace).await.expect("re-register");
    let session = harness.backend.session_for(DEPLOYMENT_A, CONVERSATION).expect("a session");
    let pid = harness.backend.sessions().get(DEPLOYMENT_A, &session).await.and_then(|s| s.pid).expect("a pid");
    std::process::Command::new("kill").arg("-9").arg(pid.to_string()).status().expect("kill");
    wait_until_ended(&harness, CONVERSATION).await;

    std::fs::remove_file(&argv_log).ok();
    std::fs::remove_file(&cwd_log).ok();
    let event = harness
        .conversation(1, serde_json::json!(revision), serde_json::json!({ "type": "conversation.prompt", "text": "again" }))
        .await;
    assert_eq!(result_of(&event)["delivered"], true, "{event}");
    let relaunched = argv_of(&argv_log).await;
    assert!(cwd_of(&cwd_log).await.contains("secret-repo"), "relaunched in the workspace's folder now");
    assert!(!relaunched.iter().any(|a| a.contains("skip-permissions")), "{relaunched:?}");
    assert_eq!(mode_flag(&relaunched), Some("default"), "{relaunched:?}");
    assert_eq!(harness.ctx.ui_script().requests().len(), asked, "no dialog at prompt time");
}

/// P2 verify P-3, ported to protocol v2. A conversation's resident CLI child was launched in the
/// mode the page held then; a stop ends it, so nothing launched under the elevation the stop ended
/// keeps running — its mode, and any 항상 허용 rule it was given for its session. The next prompt
/// relaunches it, on the same thread, in the mode the start record now says.
///
/// v1 asserted this for a quick chat's child, which the coordinator launched itself. In v2 a runner
/// that holds a session is always on the resident path (plan P3 §1.7), so the same child is the
/// conversation's own and the stop arm that ends it is the resident one.
#[tokio::test]
async fn stopping_a_conversation_ends_its_resident_child() {
    use ari_base_lib::runtime::sessions::SessionStatus;
    if !Path::new("/bin/sh").exists() {
        return;
    }
    let harness = boot().await;
    let logs = tempfile::tempdir().expect("temp dir");
    let argv_log = logs.path().join("argv.log");
    let runner_id = fake_runner_with(&harness, None, Some(&argv_log)).await;
    no_mcp(&harness, &runner_id).await;

    harness.ctx.ui_script().push_decision(NativeDecision::Approved);
    let event = harness.conversation(1, serde_json::Value::Null, start_body(&runner_id, "acceptEdits")).await;
    assert_eq!(result_of(&event)["state"], "running", "{event}");
    let mut revision = revision_of(&event);
    assert_eq!(mode_flag(&argv_of(&argv_log).await), Some("acceptEdits"));
    let event = harness
        .conversation(1, serde_json::json!(revision), serde_json::json!({ "type": "conversation.prompt", "text": "hello" }))
        .await;
    assert_eq!(result_of(&event)["delivered"], true, "{event}");
    revision = revision_of(&event);
    wait_for_state(&harness, CONVERSATION, "idle").await;
    let session = harness.backend.session_for(DEPLOYMENT_A, CONVERSATION).expect("the resident session");

    let event = harness
        .conversation(1, serde_json::json!(revision), serde_json::json!({ "type": "conversation.stop", "reason": "user" }))
        .await;
    assert_eq!(result_of(&event)["stopped"], true, "{event}");
    revision = revision_of(&event);
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let status = harness.backend.sessions().get(DEPLOYMENT_A, &session).await.map(|s| s.status);
            if matches!(status, Some(SessionStatus::Exited | SessionStatus::Failed)) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("the stop ended the resident child");
    // A stop leaves the runner's grant; 전체 작업 중단 ends it.
    harness.core.elevations().end_all();

    // The next prompt — its mode clamped now that the elevation is gone — relaunches it on the
    // same thread.
    std::fs::remove_file(&argv_log).ok();
    let event = harness
        .conversation(1, serde_json::json!(revision), serde_json::json!({ "type": "conversation.prompt", "text": "again" }))
        .await;
    assert_eq!(result_of(&event)["delivered"], true, "{event}");
    let relaunched = argv_of(&argv_log).await;
    assert_eq!(mode_flag(&relaunched), Some("default"), "{relaunched:?}");
    assert!(relaunched.iter().any(|a| a == "--resume"), "{relaunched:?}");
}

/// The permission box end to end (P2 verify, over-claiming tests): a `Bash` call the CLI itself
/// raises reaches the bridge, is classified from what the CLI sent — not from a gate a test chose —
/// and stored as needing this computer, so the page's approval is refused while nobody can be
/// asked, and the prompt keeps waiting. A refusal is still the page's to give.
#[tokio::test]
async fn a_tool_call_the_cli_raises_cannot_be_approved_by_the_page_alone() {
    use ari_base_lib::runtime::bridge::Bridge;
    if !Path::new("/bin/sh").exists() {
        return;
    }
    let harness = boot().await;
    tokio::spawn(Arc::new(Bridge::new(harness.ctx.clone() as Arc<dyn RuntimeContext>)).run());
    let runner_id = fake_runner(&harness).await;
    no_mcp(&harness, &runner_id).await;
    let mut revision = start_conversation(&harness, &runner_id).await;
    let event = harness
        .conversation(1, serde_json::json!(revision), serde_json::json!({ "type": "conversation.prompt", "text": "ask-permission" }))
        .await;
    assert_eq!(result_of(&event)["delivered"], true, "{event}");
    revision = revision_of(&event);

    let record = tokio::time::timeout(SETTLE, async {
        loop {
            let body = harness.get(&format!("/v1/conversations/{CONVERSATION}")).await;
            if let Some(record) = body["snapshot"]["pendingPermissions"].as_array().and_then(|r| r.first().cloned()) {
                return record;
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    })
    .await
    .expect("the CLI's request reached the conversation");
    assert_eq!(record["toolName"], "Bash", "{record}");
    assert_ne!(record["native"], true, "not a native-only prompt: {record}");
    // Stored as `Gate::Elevated` (2): classified by `gate_for` from the CLI's own request.
    let gate: i64 = harness
        .ctx
        .storage()
        .expect("storage")
        .conn()
        .query_row(
            "SELECT native FROM permissions WHERE origin = ?1 AND conversation_id = ?2",
            [DEPLOYMENT_A, CONVERSATION],
            |row| row.get(0),
        )
        .expect("the stored prompt");
    assert_eq!(gate, Gate::Elevated as i64);

    let respond = |decision: &str, option: &str| {
        serde_json::json!({
            "type": "permission.respond",
            "permissionId": record["permissionId"],
            "turnId": record["turnId"],
            "requestHash": record["requestHash"],
            "decision": decision,
            "optionId": option,
        })
    };
    let asked = harness.ctx.ui_script().requests().len();
    let event = harness.conversation(1, serde_json::json!(revision), respond("allow", "allow")).await;
    assert_eq!(rejection_of(&event).0, "native_confirm_required", "{event}");
    assert_eq!(harness.ctx.ui_script().requests().len(), asked + 1, "this computer was asked");
    assert_eq!(
        harness.ctx.ui_script().requests().last().map(|r| r.kind.clone()),
        Some(NativeConfirmKind::Elevation { bypass: false })
    );
    let body = harness.get(&format!("/v1/conversations/{CONVERSATION}")).await;
    assert_eq!(body["snapshot"]["pendingPermissions"].as_array().map(Vec::len), Some(1), "still waiting");

    let event = harness.conversation(1, serde_json::json!(revision), respond("deny", "deny")).await;
    assert_eq!(event["type"], "command.completed", "{event}");
    wait_for_state(&harness, CONVERSATION, "idle").await;
}

/// A resume of a session that never ran cannot invent a CLI session to resume into, and says so.
///
/// The negative half of the same row: the map says the only existing evidence for
/// `conversation.resume` was a lease refusal, so the *runtime's* own refusal had nothing behind it
/// either. A rejection that reaches the browser as `runtime_error` with the app's own sentence is
/// what stops a resume button from looking as though it worked.
#[tokio::test]
async fn a_resume_with_nothing_to_resume_into_is_refused_rather_than_reported_as_started() {
    if !Path::new("/bin/sh").exists() {
        return;
    }
    let harness = boot().await;
    let runner_id = fake_runner(&harness).await;
    no_mcp(&harness, &runner_id).await;
    let revision = start_conversation(&harness, &runner_id).await;

    let event = harness
        .conversation(
            1,
            serde_json::json!(revision),
            serde_json::json!({
                "type": "conversation.resume",
                "runnerId": runner_id,
                "resumeFromEventSeq": 0,
            }),
        )
        .await;
    let (code, message) = rejection_of(&event);
    assert_eq!(code, "runtime_error");
    assert!(
        message.contains("이미 실행 중인 세션") || message.contains("CLI 세션 ID"),
        "the refusal has to name which of the two it is, got {message:?}"
    );
}

// ---------------------------------------------------------------------------
// conversation.remove  (미착수 → 구현)
// ---------------------------------------------------------------------------

/// `conversation.remove` takes the record with it, and a second attempt is not a second removal.
///
/// The row the 에이전트 관리 screen had greyed out: `capabilities.sessionDelete` was answered by
/// nothing, so the browser read `unsupported` and locked the button. What replaces the lock is this —
/// the conversation stops being listed, stops being readable, and stops being *ownable*, which is
/// what makes the second command a scope refusal rather than a delete of something that is gone.
#[tokio::test]
async fn a_removed_conversation_is_gone_from_the_list_the_reads_and_the_scope() {
    if !Path::new("/bin/sh").exists() {
        return;
    }
    let harness = boot().await;
    let runner_id = fake_runner(&harness).await;
    no_mcp(&harness, &runner_id).await;
    let mut revision = start_conversation(&harness, &runner_id).await;

    let event = harness
        .conversation(
            1,
            serde_json::json!(revision),
            serde_json::json!({ "type": "conversation.prompt", "text": "hello" }),
        )
        .await;
    revision = revision_of(&event);
    let listed = harness.get("/v1/conversations").await;
    assert_eq!(listed["conversations"].as_array().map(|rows| rows.len()), Some(1));

    let event = harness
        .conversation(
            1,
            serde_json::Value::Null,
            serde_json::json!({ "type": "conversation.remove" }),
        )
        .await;
    assert_eq!(result_of(&event)["removed"], true, "remove: {event}");
    let _ = revision;

    // Gone from the list…
    let listed = harness.get("/v1/conversations").await;
    assert_eq!(
        listed["conversations"].as_array().map(|rows| rows.len()),
        Some(0),
        "a removed conversation must not be listed"
    );
    // …and from the snapshot, which is a 404 rather than an empty snapshot: an empty snapshot is a
    // statement about a conversation that exists.
    let reply = send(
        harness.port(),
        "GET",
        &format!("/v1/conversations/{CONVERSATION}"),
        &harness.headers(),
        None,
    )
    .await;
    assert_eq!(reply.status, 404, "{}", reply.body);

    // A second command for it is refused by the ownership check, before the arm is reached. Same
    // code another server's conversation gets, for the same reason (D8): telling them apart is a
    // probe.
    let event = harness
        .conversation(
            1,
            serde_json::Value::Null,
            serde_json::json!({ "type": "conversation.remove" }),
        )
        .await;
    assert_eq!(rejection_of(&event).0, "scope");
}

/// There is no tombstone: a `conversation.start` naming the id of a removed conversation starts a
/// fresh one under it. A chat that keeps one id per thing it is about may be asked for again after
/// the conversation was removed in the agent window.
#[tokio::test]
async fn a_removed_conversations_id_can_be_started_again_as_a_fresh_conversation() {
    if !Path::new("/bin/sh").exists() {
        return;
    }
    let harness = boot().await;
    let runner_id = fake_runner(&harness).await;
    no_mcp(&harness, &runner_id).await;
    let revision = start_conversation(&harness, &runner_id).await;
    let event = harness
        .conversation(1, serde_json::json!(revision), serde_json::json!({ "type": "conversation.prompt", "text": "hello" }))
        .await;
    assert_eq!(event["type"], "command.completed", "prompt: {event}");
    let event = harness
        .conversation(1, serde_json::Value::Null, serde_json::json!({ "type": "conversation.remove" }))
        .await;
    assert_eq!(result_of(&event)["removed"], true, "remove: {event}");
    let listed = harness.get("/v1/conversations").await;
    assert_eq!(listed["conversations"].as_array().map(|rows| rows.len()), Some(0));

    // The same id, started again.
    let again = start_conversation(&harness, &runner_id).await;
    let listed = harness.get("/v1/conversations").await;
    let rows = listed["conversations"].as_array().expect("rows");
    assert_eq!(rows.len(), 1, "{listed}");
    assert_eq!(rows[0]["conversationId"], CONVERSATION);
    let reply = send(harness.port(), "GET", &format!("/v1/conversations/{CONVERSATION}"), &harness.headers(), None).await;
    assert_eq!(reply.status, 200, "{}", reply.body);
    // Fresh: none of the first conversation's turns are in it, and it takes a prompt of its own.
    assert!(!reply.body.contains("hello"), "{}", reply.body);
    let event = harness
        .conversation(1, serde_json::json!(again), serde_json::json!({ "type": "conversation.prompt", "text": "second" }))
        .await;
    assert_eq!(event["type"], "command.completed", "prompt after the restart: {event}");
}

// ---------------------------------------------------------------------------
// conversation.snapshot's pendingPermissions  (D-8)
// ---------------------------------------------------------------------------

/// A prompt raised before anyone was listening is still in the snapshot, whole.
///
/// D-8: the browser intersected `pendingPermissionIds` with what **its own** event stream had
/// delivered, and a poll loop starts at the snapshot's cursor — so a tab opened after the agent asked
/// saw an empty list and an agent that appeared to have stopped for no reason. The fix is that the
/// snapshot carries the records, so what a fresh read answers does not depend on who was connected
/// when — which is exactly what this asserts: the prompt is raised with **no** browser listening, and
/// then read.
///
/// The prompt is raised through `PermissionTable::raise`, which is what the CLI bridge calls. The
/// bridge's own half (a `can_use_tool` control request becoming a raised prompt) is covered by
/// `tests/transport_routes.rs`; what is new here is the snapshot field, and a spawned child would put
/// a CLI between the test and the thing being tested.
#[tokio::test]
async fn a_snapshot_carries_the_waiting_prompts_whole_and_not_only_their_ids() {
    let harness = boot().await;
    // A conversation with no session: the record is what a snapshot reads, and a permission prompt
    // belongs to the conversation rather than to the process.
    turns::create(
        harness.ctx.as_ref(),
        &ConversationRow {
            deployment_id: DEPLOYMENT_A.into(),
            conversation_id: CONVERSATION.into(),
            run_path: "resident".into(),
            revision: 3,
            generation: 1,
        },
    )
    .expect("create the conversation");
    conversations::save_start(
        harness.ctx.as_ref(),
        DEPLOYMENT_A,
        CONVERSATION,
        &conversations::StartMeta {
            workspace_id: "wks_1".into(),
            runner_id: "rnr_claude".into(),
            model: "fake-model".into(),
            mode: "plan".into(),
            effort: None,
            title: Some("DEV-1284 로그인 만료 처리".into()),
            context: None,
            instructions: None,
            principal: None,
            run_by_feature: false,
        },
    )
    .expect("save the start");

    let raised = PermissionTable::new(harness.ctx.clone() as Arc<dyn RuntimeContext>)
        .raise(
            DEPLOYMENT_A,
            CONVERSATION,
            RaisedPermission {
                turn_id: "turn_qfZyml9VRL9QpLdoQ0P5cQ".into(),
                tool_name: "Bash".into(),
                summary: "yarn build 를 실행합니다".into(),
                options: vec![
                    PermissionOption {
                        option_id: "allow-once".into(),
                        label: "이번만 허용".into(),
                    },
                    PermissionOption {
                        option_id: "deny".into(),
                        label: "거부".into(),
                    },
                ],
                // Sealed and never sent (§4.2). The assertion at the bottom is that it did not travel.
                internal_ref: serde_json::json!({ "cliRequestId": "perm-42" }),
                request: serde_json::json!({ "toolName": "Bash", "command": "yarn build" }),
                change: None,
                gate: Gate::Page,
            },
        )
        .expect("raise the prompt");
    let InnerEvent::PermissionRequested(requested) = &raised else {
        panic!("permission.requested, got {raised:?}");
    };

    // Read cold: this session has seen no events at all, which is the state of a tab that was opened
    // after the agent asked.
    let body = harness.get(&format!("/v1/conversations/{CONVERSATION}")).await;
    let snapshot = &body["snapshot"];

    let ids = snapshot["pendingPermissionIds"].as_array().expect("ids");
    let records = snapshot["pendingPermissions"].as_array().expect("records");
    // The two halves describe the same list — the ids stayed, for a browser that only reads them (§7).
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(ids.len(), 1, "{ids:?}");
    assert_eq!(records[0]["permissionId"], ids[0]);
    assert_eq!(records[0]["permissionId"], requested.permission_id.as_str());

    let record = &records[0];
    // Everything the dialog needs in order to *draw* the question…
    assert_eq!(record["toolName"], "Bash");
    assert_eq!(record["summary"], "yarn build 를 실행합니다");
    assert_eq!(
        record["options"],
        serde_json::json!([
            { "optionId": "allow-once", "label": "이번만 허용" },
            { "optionId": "deny", "label": "거부" },
        ]),
    );
    // …and everything the answer has to echo back, which is what design §8 re-verifies.
    assert_eq!(record["turnId"], "turn_qfZyml9VRL9QpLdoQ0P5cQ");
    assert_eq!(record["requestHash"], requested.request_hash.as_str());
    // IST-22: no expiry. `0` is what the browser reads as "waits until answered".
    assert_eq!(record["expiresAtMs"], 0);
    assert!(
        record["permissionId"].as_str().is_some_and(|id| id.starts_with("perm_")),
        "the opaque id, never the CLI's own: {record}"
    );

    // §4.2 — the CLI's own request id stays inside the app, and so does the original request.
    let text = serde_json::to_string(snapshot).expect("serialise");
    for secret in ["perm-42", "cliRequestId", "internalRef", "\"command\""] {
        assert!(!text.contains(secret), "`{secret}` reached the browser: {text}");
    }

    // An answered prompt leaves the list — "still waiting" is the whole meaning of the field.
    let event = harness
        .conversation(
            1,
            serde_json::Value::Null,
            serde_json::json!({
                "type": "permission.respond",
                "permissionId": requested.permission_id,
                "turnId": "turn_qfZyml9VRL9QpLdoQ0P5cQ",
                "requestHash": requested.request_hash,
                "decision": "allow",
                "optionId": "allow-once",
            }),
        )
        .await;
    // No session is attached, so the answer cannot reach a CLI — but the claim happened before the
    // arm ran (§3.3's first-answer-wins), which is what takes the prompt out of the pending list.
    assert!(
        matches!(event["type"].as_str(), Some("command.completed") | Some("command.rejected")),
        "{event}"
    );
    let body = harness.get(&format!("/v1/conversations/{CONVERSATION}")).await;
    assert_eq!(body["snapshot"]["pendingPermissions"], serde_json::json!([]));
    assert_eq!(body["snapshot"]["pendingPermissionIds"], serde_json::json!([]));
}

// ---------------------------------------------------------------------------
// GET /v1/commands/:commandId  (moved from `tests/path_switch.rs` when P1 removed the relayed path)
// ---------------------------------------------------------------------------

/// `GET /v1/commands/:commandId` — what the browser asks before it resends. A probe answers
/// `unknown` and reserves nothing; after the command ran it answers `done` with the recorded event.
#[tokio::test]
async fn the_command_status_route_answers_unknown_done_and_never_reserves() {
    let harness = boot().await;
    // The id `control` will mint for the next command.
    let command_id = format!("cmd_{:0>22}", harness.next_command.get() + 1);

    let before = harness.get(&format!("/v1/commands/{command_id}")).await;
    assert_eq!(before["state"], "unknown", "{before}");
    assert!(before["event"].is_null());

    // The probe must not have created a row: if it had, the real delivery below would be answered
    // `unverified_after_restart` by a reservation this read left behind.
    let direct = harness.control(serde_json::json!({ "type": "capabilities.get" })).await;
    assert_eq!(direct["type"], "command.completed", "{direct}");

    let after = harness.get(&format!("/v1/commands/{command_id}")).await;
    assert_eq!(after["state"], "done", "{after}");
    assert_eq!(after["event"]["type"], "command.completed");
    // The same record the resend would get, numbers and all.
    let stamp = |event: &serde_json::Value| {
        (event["generation"].clone(), event["seq"].clone(), event["emittedAtMs"].clone())
    };
    assert_eq!(stamp(&after["event"]), stamp(&direct));
}

/// A command id that is not this deployment's is simply absent (D8), and one with a `/` in it is a
/// 404 rather than a match on a truncated key.
#[tokio::test]
async fn the_command_status_route_is_session_bound_and_unforgiving_about_the_id() {
    let harness = boot().await;

    let no_session = send(
        harness.port(),
        "GET",
        "/v1/commands/cmd_anything________",
        &[("Origin", DEPLOYMENT_A)],
        None,
    )
    .await;
    assert_eq!(no_session.status, 401, "{}", no_session.body);

    let sliced = send(
        harness.port(),
        "GET",
        "/v1/commands/cmd_a/cmd_b",
        &[("Origin", DEPLOYMENT_A), (SESSION_HEADER, harness.session_id.as_str())],
        None,
    )
    .await;
    assert_eq!(sliced.status, 404, "{}", sliced.body);
}

// ---------------------------------------------------------------------------
// Removed features (design §4.3)
// ---------------------------------------------------------------------------

/// A command type protocol v2 removed is an unknown variant: the frame is refused at decode with
/// the uniform 403, and the de-duplication row reserved for it is released, so the command status
/// route still answers `unknown` — nothing about it was stored. (Replaces P1's
/// `a_removed_feature_is_refused_as_not_routed_yet`: v1 kept the wire types and answered
/// `not_routed_yet`; v2 has no such type to answer for.)
#[tokio::test]
async fn a_type_v2_removed_is_refused_at_decode_and_leaves_no_row() {
    let harness = boot().await;

    for name in [
        "job.dispatch",
        "job.cancel",
        "job.list",
        "job.get",
        "job.log",
        "trigger.list",
        "trigger.poll-now",
        "browser.register-agreement",
        "workspace.run-task",
        "workspace.create-branch",
        "workspace.propose-file-change",
        "workspace.git-status",
        "workspace.git-diff",
        "workspace.git-stages",
        "workspace.git-changes",
        "workspace.git-file-diff",
        "workspace.git-commit-files",
        "workspace.git-log",
        "templates.list",
        "templates.get",
        "templates.put",
        "draft.take",
        "conversation.share",
        "attachment.put-remote",
    ] {
        let command_id = format!("cmd_{:0>22}", harness.next_command.get() + 1);
        let reply = harness
            .post_reply(CONTROL, 0, serde_json::Value::Null, serde_json::json!({ "type": name }))
            .await;
        assert_eq!(reply.status, 403, "{name}: {}", reply.body);
        let status = harness.get(&format!("/v1/commands/{command_id}")).await;
        assert_eq!(status["state"], "unknown", "{name}: {status}");
    }
}

// ---------------------------------------------------------------------------
// workspace.cli-sessions  (미착수 → 구현, and the RLY-0-1 finding)
// ---------------------------------------------------------------------------

/// The CLI's own conversations, scoped by a workspace rather than by a `cwd` the caller named.
///
/// This is the row RLY-0-1 flagged and RLY-3-10 found missing altogether. The desktop command took a
/// `cwd` **string and checked nothing** — `cli_sessions_dir` encoded it into
/// `~/.claude/projects/<encoded>` and opened whatever was there — so the titles and opening messages
/// of any directory's CLI history could be read by whoever asked. Design §3 allows only "승인된 작업
/// 범위의 CLI 기록", so the argument is a `wks_` id and the directory comes from `sandbox::root_for`.
/// The three assertions below are that check, in the three states it has.
#[tokio::test]
async fn cli_sessions_are_scoped_by_workspace_and_never_by_a_path_the_caller_named() {
    let harness = boot().await;
    let (_guard, root) = checkout("relay-cli-history-tree");
    write_cli_history(&root, "sess-fake-1", "토큰 만료 시 재로그인 흐름을 정리해줘.");

    let ask = |workspace: String, limit: serde_json::Value| {
        let harness = &harness;
        async move {
            let mut inner = serde_json::json!({
                "type": "workspace.cli-sessions",
                "workspaceId": workspace,
            });
            if !limit.is_null() {
                inner["limit"] = limit;
            }
            harness.control(inner).await
        }
    };

    // 1. An id this server does not have. One code for "never existed" and "another server's" (D8).
    let event = ask("wks_00000000000000000000AA".into(), serde_json::Value::Null).await;
    assert_eq!(rejection_of(&event).0, "workspace_not_found");

    // 2. A workspace nobody has chosen a folder for. Not an empty list — an empty list reads as
    //    "there is nothing to continue", and the truth is that nobody can look yet.
    let rootless = workspaces::ensure(harness.ctx.as_ref(), DEPLOYMENT_A, "OPS")
        .await
        .expect("ensure");
    let event = ask(rootless.workspace_id.clone(), serde_json::Value::Null).await;
    assert_eq!(rejection_of(&event).0, "native_confirm_required");

    // 3. The approved checkout, which is the only one that answers.
    let workspace_id = workspace_with_root(&harness, "DEV", &root).await;
    let event = ask(workspace_id.clone(), serde_json::json!(10)).await;
    let sessions = result_of(&event)["sessions"].as_array().expect("a list").clone();
    assert_eq!(sessions.len(), 1, "{sessions:?}");
    assert_eq!(sessions[0]["sessionId"], "sess-fake-1");
    assert_eq!(sessions[0]["title"], "토큰 만료 시 재로그인 흐름을 정리해줘.");
    assert!(sessions[0]["modifiedAt"].as_i64().is_some());

    // Design §5 — the answer names a conversation, never where it is stored.
    let text = serde_json::to_string(&sessions).expect("serialise");
    for secret in [
        root.display().to_string().as_str(),
        fake_home().display().to_string().as_str(),
        ".claude",
    ] {
        assert!(!text.contains(secret), "`{secret}` reached the browser: {text}");
    }

    // A second workspace of the same server has its own history — the id is what decides which, and
    // there is no argument that could have named the other one.
    let (_other_guard, other_root) = checkout("relay-other-tree");
    let other_id = workspace_with_root(&harness, "OTHER", &other_root).await;
    let event = ask(other_id, serde_json::json!(10)).await;
    assert_eq!(
        result_of(&event)["sessions"],
        serde_json::json!([]),
        "a checkout with no CLI history answers an empty list, which is the honest one"
    );
}

// ---------------------------------------------------------------------------
// conversation.start's context and instructions (protocol v2, README §3.2)
// ---------------------------------------------------------------------------

/// `context` and `instructions` are bounded at decode: an unknown context key, an oversize `meta`,
/// a control character in the id or 33 KiB of instructions is refused with the uniform 403 before
/// anything is stored — no conversation row, no command row.
#[tokio::test]
async fn an_oversize_or_unknown_context_or_instructions_is_refused_and_stores_nothing() {
    let harness = boot().await;
    let runner_id = fake_runner_with(&harness, None, None).await;
    let start = |extra: serde_json::Value| {
        let mut body = serde_json::json!({
            "type": "conversation.start",
            "runnerId": runner_id,
            "model": "fake-model",
            "mode": "",
        });
        for (k, v) in extra.as_object().unwrap() {
            body[k] = v.clone();
        }
        body
    };
    let big_meta: serde_json::Map<String, serde_json::Value> =
        (0..200).map(|i| (format!("k{i:03}"), serde_json::json!("x".repeat(40)))).collect();
    for (what, extra) in [
        ("unknown key", serde_json::json!({ "context": { "kind": "issue", "id": "A-1", "url": "https://x" } })),
        ("oversize meta", serde_json::json!({ "context": { "kind": "issue", "id": "A-1", "meta": big_meta } })),
        ("control character", serde_json::json!({ "context": { "kind": "issue", "id": "A\n1" } })),
        ("bad kind", serde_json::json!({ "context": { "kind": "a b", "id": "A-1" } })),
        ("33 KiB instructions", serde_json::json!({ "instructions": "가".repeat(11 * 1024) })),
    ] {
        let command_id = format!("cmd_{:0>22}", harness.next_command.get() + 1);
        let reply = harness.post_reply(CONVERSATION, 1, serde_json::Value::Null, start(extra)).await;
        assert_eq!(reply.status, 403, "{what}: {}", reply.body);
        let status = harness.get(&format!("/v1/commands/{command_id}")).await;
        assert_eq!(status["state"], "unknown", "{what}: {status}");
    }
    assert!(
        !conversations::exists(harness.ctx.as_ref(), DEPLOYMENT_A, CONVERSATION).expect("read"),
        "no conversation row was created"
    );

    // At the limits, the same start is accepted.
    let at_limit = start(serde_json::json!({
        "context": { "kind": "issue", "id": "A-1", "title": "제목", "meta": { "priority": "high" } },
        "instructions": "x".repeat(32 * 1024),
    }));
    let event = harness.conversation(1, serde_json::Value::Null, at_limit).await;
    assert_eq!(event["type"], "command.completed", "{event}");
}

// ---------------------------------------------------------------------------
// The working folder is derived at every spawn (plan P3 §3.4, S-29)
// ---------------------------------------------------------------------------

/// S-29. A workspace root swapped for a symlink to another folder after the conversation started:
/// the next spawn — the replacement session a prompt starts, and an explicit resume — derives the
/// folder again, finds it is no longer the registered one, and starts nothing.
#[cfg(unix)]
#[tokio::test]
async fn a_root_swapped_for_a_symlink_after_start_is_refused_at_the_next_spawn() {
    if !Path::new("/bin/sh").exists() {
        return;
    }
    let harness = boot().await;
    let logs = tempfile::tempdir().expect("temp dir");
    let argv_log = logs.path().join("argv.log");
    let cwd_log = logs.path().join("cwd.log");
    let runner_id = cwd_runner(&harness, &argv_log, &cwd_log).await;
    no_mcp(&harness, &runner_id).await;
    let (_ga, root) = checkout("registered");
    let (_gb, elsewhere) = checkout("not-registered");
    let workspace = workspace_with_root(&harness, "DOC", &root).await;

    let event = harness.conversation(1, serde_json::Value::Null, start_in(&runner_id, &workspace, "")).await;
    assert_eq!(event["type"], "command.completed", "{event}");
    let mut revision = revision_of(&event);
    assert!(cwd_of(&cwd_log).await.contains("registered"));
    let event = harness
        .conversation(1, serde_json::json!(revision), serde_json::json!({ "type": "conversation.prompt", "text": "hello" }))
        .await;
    revision = revision_of(&event);
    wait_for_state(&harness, CONVERSATION, "idle").await;
    let event = harness
        .conversation(1, serde_json::json!(revision), serde_json::json!({ "type": "conversation.stop", "reason": "user" }))
        .await;
    revision = revision_of(&event);
    wait_until_ended(&harness, CONVERSATION).await;

    // The registered folder becomes a link to one that never was.
    std::fs::remove_dir_all(&root).expect("remove the registered folder");
    std::os::unix::fs::symlink(&elsewhere, &root).expect("swap in a symlink");
    std::fs::remove_file(&argv_log).ok();
    std::fs::remove_file(&cwd_log).ok();

    let event = harness
        .conversation(1, serde_json::json!(revision), serde_json::json!({ "type": "conversation.prompt", "text": "again" }))
        .await;
    assert_eq!(event["type"], "command.rejected", "the replacement session is refused: {event}");
    revision = revision_of(&event);
    let event = harness
        .conversation(
            1,
            serde_json::json!(revision),
            serde_json::json!({ "type": "conversation.resume", "runnerId": runner_id, "resumeFromEventSeq": 0 }),
        )
        .await;
    assert_eq!(event["type"], "command.rejected", "the resume is refused: {event}");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!argv_log.exists() && !cwd_log.exists(), "nothing was spawned");
}

/// Plan P3 §3.2/§3.4. `conversation.start` naming a workspace that is another origin's is refused
/// as `workspace_not_found` — v1 quietly started it in the default folder — and one with no folder
/// yet as `native_confirm_required`.
#[tokio::test]
async fn a_start_in_a_foreign_or_rootless_workspace_is_refused_not_defaulted() {
    let harness = boot().await;
    let runner_id = fake_runner(&harness).await;
    let theirs = workspaces::ensure(harness.ctx.as_ref(), DEPLOYMENT_B, "DOC").await.expect("B's");
    let event = harness
        .conversation(1, serde_json::Value::Null, start_in(&runner_id, &theirs.workspace_id, ""))
        .await;
    assert_eq!(rejection_of(&event).0, "workspace_not_found", "{event}");

    let rootless = workspaces::ensure(harness.ctx.as_ref(), DEPLOYMENT_A, "OPS").await.expect("A's");
    let event = harness
        .post(SECOND, 1, serde_json::Value::Null, start_in(&runner_id, &rootless.workspace_id, ""))
        .await;
    assert_eq!(rejection_of(&event).0, "native_confirm_required", "{event}");
}

// ---------------------------------------------------------------------------
// P3 verification F2: what conversation.remove leaves in the store
// ---------------------------------------------------------------------------

/// S-18: a removed conversation takes its content with it — including the de-duplication records
/// of its commands, whose `result_blob` holds each command's full `result` (an `attachment.preview`
/// answer is file text). The remove's own record stays: a resend of it is answered from the record.
#[tokio::test]
async fn a_removed_conversation_takes_its_command_records_with_it() {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use base64::Engine;
    use sha2::Digest;
    if !Path::new("/bin/sh").exists() {
        return;
    }
    const CANARY: &[u8] = b"SECRET-ATTACHMENT-CANARY-5d1e";
    let harness = boot().await;
    let runner_id = fake_runner(&harness).await;
    no_mcp(&harness, &runner_id).await;
    let revision = start_conversation(&harness, &runner_id).await;

    let put = harness
        .conversation(1, serde_json::json!(revision), serde_json::json!({
            "type": "attachment.put",
            "attachmentId": "att_p3vCanaryAttachmentAA",
            "filename": "secret.txt",
            "mimeType": "text/plain",
            "byteLength": CANARY.len(),
            "sha256": URL_SAFE_NO_PAD.encode(sha2::Sha256::digest(CANARY)),
            "chunkIndex": 0,
            "chunkCount": 1,
            "data": URL_SAFE_NO_PAD.encode(CANARY),
        }))
        .await;
    assert_eq!(put["type"], "command.completed", "{put}");
    let preview = harness
        .conversation(1, serde_json::Value::Null, serde_json::json!({
            "type": "attachment.preview", "attachmentId": "att_p3vCanaryAttachmentAA",
        }))
        .await;
    assert_eq!(preview["type"], "command.completed", "{preview}");
    let preview_command = harness.next_command.get();
    let removed = harness
        .conversation(1, serde_json::Value::Null, serde_json::json!({ "type": "conversation.remove" }))
        .await;
    assert_eq!(result_of(&removed)["removed"], true, "{removed}");
    let remove_command = harness.next_command.get();
    assert!(!conversations::exists(harness.ctx.as_ref(), DEPLOYMENT_A, CONVERSATION).unwrap());

    // What is still in the store for the removed conversation.
    let mut leaked = Vec::new();
    let mut kept = Vec::new();
    {
        let storage = harness.ctx.storage().unwrap();
        let rows: Vec<(String, Option<Vec<u8>>)> = storage
            .conn()
            .prepare("SELECT command_id, result_blob FROM commands WHERE origin = ?1 AND conversation_id = ?2")
            .unwrap()
            .query_map([DEPLOYMENT_A, CONVERSATION], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        for (command_id, blob) in &rows {
            kept.push(command_id.clone());
            if let Some(blob) = blob {
                let plain = storage
                    .decrypt_blob("commands", "result_blob", &[DEPLOYMENT_A, command_id], blob)
                    .unwrap();
                if plain.windows(CANARY.len()).any(|w| w == CANARY) {
                    leaked.push(command_id.clone());
                }
            }
        }
    }
    assert!(leaked.is_empty(), "after conversation.remove, {leaked:?} still hold the attachment text");
    assert_eq!(kept, vec![format!("cmd_{remove_command:0>22}")], "only the remove's own record is kept");

    // A resend of the remove is answered from its record, not refused as a second removal.
    harness.next_command.set(remove_command - 1);
    let again = harness
        .conversation(1, serde_json::Value::Null, serde_json::json!({ "type": "conversation.remove" }))
        .await;
    assert_eq!(result_of(&again)["removed"], true, "{again}");
    // A resend of the preview replays nothing.
    harness.next_command.set(preview_command - 1);
    let again = harness
        .conversation(1, serde_json::Value::Null, serde_json::json!({
            "type": "attachment.preview", "attachmentId": "att_p3vCanaryAttachmentAA",
        }))
        .await;
    assert_ne!(again["type"], "command.completed", "{again}");
    assert!(!again.to_string().contains("SECRET-ATTACHMENT-CANARY"), "{again}");
}

// ---------------------------------------------------------------------------
// P3 verification F3: a folder whose name encodes to the same CLI history directory
// ---------------------------------------------------------------------------

/// The CLI's directory name for a folder is lossy — every character outside `[A-Za-z0-9-]`, Hangul
/// included, becomes `-` — so `…/고객A` and `…/회사A` share one. A workspace at the first must not
/// list the second's history (here unregistered); its own still answers.
#[tokio::test]
async fn cli_sessions_of_a_folder_sharing_the_directory_name_are_not_listed() {
    let harness = boot().await;
    let tmp = tempfile::tempdir().expect("temp dir");
    let registered = tmp.path().join("고객A");
    let unregistered = tmp.path().join("회사A");
    std::fs::create_dir_all(&registered).unwrap();
    std::fs::create_dir_all(&unregistered).unwrap();
    write_cli_history(&unregistered, "sess-other-folder", "OTHER-FOLDER-SECRET-CANARY");
    write_cli_history(&registered, "sess-own-folder", "이 폴더의 기록");

    let workspace_id = workspace_with_root(&harness, "P3V", &registered).await;
    let event = harness
        .control(serde_json::json!({ "type": "workspace.cli-sessions", "workspaceId": workspace_id }))
        .await;
    let sessions = result_of(&event)["sessions"].as_array().expect("a list").clone();
    let ids: Vec<&str> = sessions.iter().filter_map(|s| s["sessionId"].as_str()).collect();
    assert_eq!(ids, ["sess-own-folder"], "{sessions:?}");
}

/// Every file under the data directory holding `canary` in clear.
fn files_holding(dir: &Path, canary: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for entry in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if std::fs::read(&path)
                .unwrap_or_default()
                .windows(canary.len())
                .any(|w| w == canary.as_bytes())
            {
                found.push(path);
            }
        }
    }
    found
}

/// What the P3 verification said `headless_session` (c) could not see: that test starts a session
/// directly and looks for a prompt and an answer only. This one goes through `conversation.start`
/// on the wire, with a title, a context, instructions, a prompt and an attachment, and reads every
/// file under the data directory — the database and its journal included — while the conversation
/// lives and after it is removed.
///
/// While it lives, only the two plaintext copies the design keeps are allowed: the claude CLI's
/// instructions file (S-36: a file rather than argv) and the copy of the attachment made for the
/// turn that names it (S-18: the runner opens a path; the stored file is sealed). After
/// `conversation.remove`, nothing.
///
/// The prompt also makes the CLI ask to `Edit` a file: the change it would make travels on the
/// permission request (`permission.requested.change`) and is sealed like the rest of the row.
#[tokio::test]
async fn a_conversation_s_words_are_sealed_while_it_lives_and_gone_when_it_is_removed() {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use base64::Engine;
    use sha2::Digest;
    if !Path::new("/bin/sh").exists() {
        return;
    }
    const TITLE: &str = "CANARY-TITLE-0b7e";
    const CONTEXT: &str = "CANARY-CONTEXT-91c2";
    const INSTRUCTIONS: &str = "CANARY-INSTRUCTIONS-4d18";
    const PROMPT: &str = "CANARY-PROMPT-e3a5";
    const ATTACHMENT: &str = "CANARY-ATTACHMENT-77f0";
    // What `tests/fixtures/fake-runner.sh` asks to change on an `ask-edit` prompt.
    const EDIT_OLD: &str = "EDIT-OLD-CANARY-2b9c";
    const EDIT_NEW: &str = "EDIT-NEW-CANARY-7d41";
    let harness = boot().await;
    tokio::spawn(Arc::new(ari_base_lib::runtime::bridge::Bridge::new(harness.ctx.clone() as Arc<dyn RuntimeContext>)).run());
    let runner_id = fake_runner(&harness).await;
    no_mcp(&harness, &runner_id).await;
    let started = harness
        .conversation(1, serde_json::Value::Null, serde_json::json!({
            "type": "conversation.start",
            "runnerId": runner_id,
            "model": "fake-model",
            "mode": "",
            "title": TITLE,
            "context": { "kind": "issue", "id": "DEV-1", "title": CONTEXT, "meta": { "remark": CONTEXT } },
            "instructions": INSTRUCTIONS,
        }))
        .await;
    assert_eq!(started["type"], "command.completed", "start: {started}");
    let revision = revision_of(&started);
    let put = harness
        .conversation(1, serde_json::json!(revision), serde_json::json!({
            "type": "attachment.put",
            "attachmentId": "att_p3vSealedWordsAttachAA",
            "filename": "todo.txt",
            "mimeType": "text/plain",
            "byteLength": ATTACHMENT.len(),
            "sha256": URL_SAFE_NO_PAD.encode(sha2::Sha256::digest(ATTACHMENT.as_bytes())),
            "chunkIndex": 0,
            "chunkCount": 1,
            "data": URL_SAFE_NO_PAD.encode(ATTACHMENT),
        }))
        .await;
    assert_eq!(put["type"], "command.completed", "{put}");
    let prompted = harness
        .conversation(1, serde_json::json!(revision_of(&put).max(revision)), serde_json::json!({
            "type": "conversation.prompt", "text": format!("{PROMPT} ask-edit"),
            "attachmentIds": ["att_p3vSealedWordsAttachAA"],
        }))
        .await;
    assert_eq!(prompted["type"], "command.completed", "{prompted}");
    let record = tokio::time::timeout(SETTLE, async {
        loop {
            let body = harness.get(&format!("/v1/conversations/{CONVERSATION}")).await;
            if let Some(record) = body["snapshot"]["pendingPermissions"].as_array().and_then(|r| r.first().cloned()) {
                return record;
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    })
    .await
    .expect("the CLI's edit request reached the conversation");
    assert_eq!(
        record["change"],
        serde_json::json!({ "tool": "edit", "path": "todo.md", "oldText": EDIT_OLD, "newText": EDIT_NEW }),
        "{record}"
    );
    tokio::time::sleep(Duration::from_millis(300)).await;

    let data = harness.ctx.dir().to_path_buf();
    for canary in [TITLE, CONTEXT, PROMPT, EDIT_OLD, EDIT_NEW] {
        assert_eq!(files_holding(&data, canary), Vec::<PathBuf>::new(), "{canary} in clear");
    }
    for path in files_holding(&data, INSTRUCTIONS) {
        assert_eq!(path.file_name().and_then(|n| n.to_str()), Some("instructions.md"), "{path:?}");
    }
    // S-18: the stored attachment is sealed; the one copy in clear is the turn's own, owner-only, in
    // a folder of its own under the origin's `scratch/`.
    let copies = files_holding(&data, ATTACHMENT);
    assert_eq!(copies.len(), 1, "the turn's copy and nothing else: {copies:?}");
    assert_eq!(copies[0].file_name().and_then(|n| n.to_str()), Some("1-todo.txt"), "{copies:?}");
    assert_eq!(
        copies[0].parent().and_then(Path::parent).and_then(Path::file_name).and_then(|n| n.to_str()),
        Some("scratch"),
        "{copies:?}"
    );
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&copies[0]), 0o600);
        assert_eq!(mode(copies[0].parent().unwrap()), 0o700);
    }

    let removed = harness
        .conversation(1, serde_json::Value::Null, serde_json::json!({ "type": "conversation.remove" }))
        .await;
    assert_eq!(result_of(&removed)["removed"], true, "{removed}");
    tokio::time::sleep(Duration::from_millis(500)).await;
    for canary in [TITLE, CONTEXT, INSTRUCTIONS, PROMPT, ATTACHMENT, EDIT_OLD, EDIT_NEW] {
        assert_eq!(files_holding(&data, canary), Vec::<PathBuf>::new(), "{canary} outlived the conversation");
    }
}
