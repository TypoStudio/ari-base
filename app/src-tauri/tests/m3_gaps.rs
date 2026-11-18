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

use simple_issue_tracker_relay_lib::crypto::frame::Frame;
use simple_issue_tracker_relay_lib::crypto::session::SessionKeys;
use simple_issue_tracker_relay_lib::runtime::commands::{
    CommandBackend, CommandCore, RegistryScope, RuntimeBackend, ScopeCheck,
};
use simple_issue_tracker_relay_lib::runtime::context::RuntimeContext;
use simple_issue_tracker_relay_lib::runtime::conversations;
use simple_issue_tracker_relay_lib::runtime::native::NativeDecision;
use simple_issue_tracker_relay_lib::runtime::permissions::{
    PermissionTable, RaisedPermission,
};
use simple_issue_tracker_relay_lib::runtime::protocol::{InnerEvent, PermissionOption};
use simple_issue_tracker_relay_lib::runtime::runners::{self, CliRunner, Runner};
use simple_issue_tracker_relay_lib::runtime::test_ctx::InMemoryRuntimeContext;
use simple_issue_tracker_relay_lib::runtime::turns::{self, ConversationRow};
use simple_issue_tracker_relay_lib::runtime::workspaces;
use simple_issue_tracker_relay_lib::transport::{
    ApprovedBrowsers, InMemoryHost, LocalTransportConfig, LocalTransportHandle, TransportHost,
};

mod common;
use common::{json_headers, open_sealed, send, FrameSpec, TestBrowser};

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
    let line = serde_json::json!({
        "type": "user",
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
        mut inner: serde_json::Value,
    ) -> serde_json::Value {
        let command_id = self.command_id();
        let object = inner.as_object_mut().expect("an inner object");
        object.insert("commandId".into(), serde_json::json!(command_id));
        object.insert("clientRequestId".into(), serde_json::json!(CLIENT_REQUEST_ID));
        object.insert("conversationId".into(), serde_json::json!(conversation_id));
        object.insert("generation".into(), serde_json::json!(generation));
        object.insert("issuedAtMs".into(), serde_json::json!(1));
        object.insert("expectedRevision".into(), expected_revision);

        let frame = self.frame(conversation_id, &command_id, generation, &inner);
        let reply = send(
            self.port(),
            "POST",
            &format!("/v1/conversations/{conversation_id}/commands"),
            &self.headers(),
            Some(serde_json::to_vec(&frame).unwrap().as_slice()),
        )
        .await;
        open_sealed(&self.keys, &reply)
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
    let browsers = Arc::new(ApprovedBrowsers::with_entries(vec![
        browser.approval(DEPLOYMENT_A, BROWSER_KEY_ID, PAIRING_ID, DEVICE_ID),
        browser.approval(DEPLOYMENT_B, BROWSER_KEY_ID, PAIRING_ID, DEVICE_ID),
    ]));
    let scope = Arc::new(RegistryScope::new(
        ctx.clone() as Arc<dyn RuntimeContext>,
        Arc::clone(&browsers),
    ));
    let core = Arc::new(CommandCore::new(
        ctx.clone() as Arc<dyn RuntimeContext>,
        scope as Arc<dyn ScopeCheck>,
        backend as Arc<dyn CommandBackend>,
    ));
    let host: Arc<InMemoryHost> = Arc::new(InMemoryHost::new());

    let handle = simple_issue_tracker_relay_lib::transport::start(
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
    assert!(handle.attach_core(core));

    let (session_id, keys) =
        common::open_session(handle.port(), &browser, DEPLOYMENT_A, BROWSER_KEY_ID, PAIRING_ID)
            .await;
    Harness {
        handle,
        ctx,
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
    let workspace = workspaces::ensure(harness.ctx.as_ref(), DEPLOYMENT_A, Some("org_9f3c21"), prefix)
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
            env: Default::default(),
            native_session: None,
            default_mode: None,
            default_effort: None,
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
    let workspace = simple_issue_tracker_relay_lib::runtime::workspaces::ensure(
        harness.ctx.as_ref(),
        DEPLOYMENT_A,
        Some("org_9f3c21"),
        "DEV",
    )
    .await
    .expect("ensure");
    harness.ctx.ui_script().push_folder(Some(root.clone()));
    simple_issue_tracker_relay_lib::runtime::workspaces::register_root(
        harness.ctx.as_ref(),
        DEPLOYMENT_A,
        &workspace.workspace_id,
    )
    .await
    .expect("register");

    // The resolution the start now performs, through the same function it calls.
    let resolved = simple_issue_tracker_relay_lib::runtime::sandbox::root_for(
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
                "kind": "issue",
                "orgId": "org_9f3c21",
                "workspaceId": workspace.workspace_id,
                "runnerId": runner_id,
                "model": "fake-model",
                "mode": "",
                "issueCode": "DEV-1284",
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
                "kind": "issue",
                "orgId": "org_9f3c21",
                "workspaceId": "",
                "runnerId": runner_id,
                "model": "fake-model",
                "mode": "",
                "issueCode": "DEV-1284",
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

    // `bypassPermissions` too, in place. It used to be refused — the CLI will not take it out of
    // band unless launched with `--allow-dangerously-skip-permissions` — and the refusal sent the
    // browser to stop the child and relaunch it, ending whatever turn was running. The launch now
    // carries that flag, so this is a mode change like any other.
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
    assert!(
        matches!(state.as_str(), "Starting" | "Idle" | "Running"),
        "a resume answers the state it reached, got {state}: {event}"
    );
}

/// A resume of a session that never ran cannot invent a CLI session to resume into, and says so.
///
/// The negative half of the same row: the map's note is that the only existing evidence for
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
            kind: "issue".into(),
            project_id: Some("proj_dev".into()),
            issue_id: Some("DEV-1284".into()),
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
            org_id: "org_9f3c21".into(),
            workspace_id: "wks_1".into(),
            runner_id: "rnr_claude".into(),
            model: "fake-model".into(),
            mode: "plan".into(),
            effort: None,
            title: Some("DEV-1284 로그인 만료 처리".into()),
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
                native: false,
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
// job.dispatch · job.cancel  (the two 구현 rows of 작업)
// ---------------------------------------------------------------------------

/// `job.dispatch` reaches the runtime through `sandbox::root_for`, and `job.cancel` reaches the job.
///
/// The map's note on these two rows is exact: the only test that touched `job.dispatch` replaced the
/// dispatcher with a fake, so neither the `InnerCommand::JobDispatch` arm nor the `sandbox::root_for`
/// step was ever executed. That step is the whole reason the command has no `cwd` field, so it is
/// what this asserts first.
#[tokio::test]
async fn a_dispatch_resolves_its_workspace_before_anything_runs_and_a_cancel_reaches_the_job() {
    if !Path::new("/bin/sh").exists() {
        return;
    }
    let harness = boot().await;
    let runner_id = fake_runner(&harness).await;
    let (_guard, root) = checkout("relay-job-tree");
    let workspace_id = workspace_with_root(&harness, "DEV", &root).await;

    let dispatch = |workspace: String, runner: String| {
        let harness = &harness;
        async move {
            harness
                .control(serde_json::json!({
                    "type": "job.dispatch",
                    "jobId": "job_kT2sRvXmQ1pLbZnYgWoHdA",
                    "jobKind": "execute",
                    "workspaceId": workspace,
                    "runnerId": runner,
                    "issueCode": "DEV-1284",
                    "prompt": "hello",
                }))
                .await
        }
    };

    // An id this server does not have never reaches a runner. One code for "never existed" and
    // "another server's", as everywhere else (D8).
    let event = dispatch("wks_00000000000000000000AA".into(), runner_id.clone()).await;
    assert_eq!(rejection_of(&event).0, "workspace_not_found");

    // A workspace nobody has chosen a folder for is the native confirmation, not a failure — the
    // answer tells the browser to go to that computer.
    let rootless = workspaces::ensure(harness.ctx.as_ref(), DEPLOYMENT_A, Some("org_9f3c21"), "OPS")
        .await
        .expect("ensure");
    let event = dispatch(rootless.workspace_id.clone(), runner_id.clone()).await;
    assert_eq!(rejection_of(&event).0, "native_confirm_required");

    // A runner that is not registered is refused *after* the root resolved, which is what proves the
    // resolve happens first: a rejection naming the runner could not have come from the workspace.
    let event = dispatch(workspace_id.clone(), "rnr_00000000000000000000AA".into()).await;
    let (code, message) = rejection_of(&event);
    assert_eq!(code, "runtime_error");
    assert!(message.contains("runner not found"), "{message:?}");

    // ---- the real thing ----
    let event = dispatch(workspace_id.clone(), runner_id.clone()).await;
    let job_id = result_of(&event)["jobId"].as_str().expect("a job id").to_string();
    // **The app's own id, not the one the command carried.** `dispatch::dispatch` mints it
    // (`Job::new`), so the answer is what the browser has to key on — asserted here because it is
    // surprising: the command has a `jobId` field and the app does not use it as the job's identity.
    // Noted rather than changed: the browser reads the answer, and renumbering jobs is a change to
    // the desktop port's behaviour that belongs to whichever ticket owns `job.dispatch`.
    assert!(!job_id.is_empty(), "{job_id}");

    // `job.list` is masked: the directory is named by its workspace and the log paths are absent.
    let event = harness.control(serde_json::json!({ "type": "job.list" })).await;
    let jobs = result_of(&event)["jobs"].as_array().expect("a list").clone();
    let row = jobs.iter().find(|row| row["id"] == job_id.as_str()).expect("the job");
    assert_eq!(row["workspaceId"], workspace_id);
    assert!(row.get("stdoutLog").is_none(), "a log path reached the browser: {row}");
    let text = serde_json::to_string(&jobs).expect("serialise");
    assert!(!text.contains(&root.display().to_string()), "the checkout leaked: {text}");

    // ---- job.cancel ----
    let event = harness
        .control(serde_json::json!({
            "type": "job.cancel",
            "jobId": job_id,
            "reason": "user_requested",
        }))
        .await;
    assert_eq!(result_of(&event)["cancelled"], true, "cancel: {event}");

    // And a job id this server does not have is `job_not_found` rather than a silent success — a
    // cancel that reports success for a job it never found is the worst of the three answers.
    let event = harness
        .control(serde_json::json!({
            "type": "job.cancel",
            "jobId": "job_00000000000000000000AA",
            "reason": "user_requested",
        }))
        .await;
    assert_eq!(rejection_of(&event).0, "job_not_found");
}

// ---------------------------------------------------------------------------
// trigger.list  (the 구현 row of 개인 트리거, and D-9)
// ---------------------------------------------------------------------------

/// `trigger.list` answers even with no worker, and says which case that is.
///
/// This is the `agent_job_active` row — the browser's only read of what a trigger is doing over
/// there — and D-9. The arm used to answer `not_routed_yet` when no worker was installed, the worker
/// is built only once the app holds a lease for the server, and the web swallowed the refusal into an
/// empty state. So a signed-out app and an app with nothing held up drew the same screen.
/// `workerActive` is the difference, and a read that always succeeds is what lets the screen say so.
#[tokio::test]
async fn a_trigger_read_succeeds_with_no_worker_and_reports_that_there_is_none() {
    let harness = boot().await;

    let event = harness.control(serde_json::json!({ "type": "trigger.list" })).await;
    let state = result_of(&event);
    assert_eq!(state["workerActive"], false, "no worker is built in this harness");
    assert_eq!(state["running"], serde_json::json!([]));
    assert_eq!(state["skipped"], serde_json::json!([]));
    // The old answer, which is what made the empty lists unreadable.
    assert_eq!(event["type"], "command.completed", "a read must not be a refusal: {event}");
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
    let rootless = workspaces::ensure(harness.ctx.as_ref(), DEPLOYMENT_A, Some("org_9f3c21"), "OPS")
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
