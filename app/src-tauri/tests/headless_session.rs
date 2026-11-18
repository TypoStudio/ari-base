//! The M1 gate (RLY-1-7): a whole session with no window, no tray and no browser.
//!
//! Everything a real conversation touches is real here — `runners::add_runner` with its native
//! approval, `sessions::start` spawning a child, the stdout reader, the permission round trip, the
//! encrypted `events` rows (and no transcript on disk). The only fake is the agent itself
//! (`tests/fixtures/fake-runner.sh`), because what is being proved is that the runtime reaches one
//! and records what comes back, not what a language model says.
//!
//! No `AppHandle`, no `tauri::App`, no window label and no display: the context below is the same
//! shape `tests/command_core.rs` builds, which is what `RuntimeContext` exists to make possible.
//!
//! `cfg(unix)`: the fixture is a POSIX shell script. The Windows twin is not written, so this
//! gate is **unverified on Windows**.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use simple_issue_tracker_relay_lib::runtime::context::{
    app_file_path, origin_file_path, lock_storage, AppFile, OriginFile, RuntimeContext,
    RuntimeError, SharedStorageSlot, StorageRef,
};
use simple_issue_tracker_relay_lib::runtime::events::{EventFilter, EventSink, RuntimeEvent};
use simple_issue_tracker_relay_lib::runtime::native::{
    NativeConfirm, NativeConfirmKind, NativeDecision, NativeUi,
};
use simple_issue_tracker_relay_lib::runtime::permissions::Elevations;
use simple_issue_tracker_relay_lib::runtime::protocol::Decision;
use simple_issue_tracker_relay_lib::runtime::toolhost::gate::ToolGate;
use simple_issue_tracker_relay_lib::runtime::runners::{self, CliRunner, Runner};
use simple_issue_tracker_relay_lib::runtime::sessions::{
    self, SessionStore, StartInput, EVENT_SESSION_EVENT, EVENT_SESSION_PERMISSION,
    EVENT_SESSION_PERMISSION_DONE, EVENT_SESSION_UPDATE,
};
use simple_issue_tracker_relay_lib::runtime::SharedRuntime;
use simple_issue_tracker_relay_lib::storage::secrets::{InMemorySecretStore, SecretStore};
use simple_issue_tracker_relay_lib::storage::{Storage, EVENTS_TABLE};

const DEPLOYMENT: &str = "https://issue.example-headless.test";
/// Generous: this waits on a spawned child, not on a sleep, so the only way to reach it is a real
/// hang. Every wait below is on the event stream.
const WAIT: Duration = Duration::from_secs(30);

// ---------------------------------------------------------------------------
// The context: everything the app has except the app
// ---------------------------------------------------------------------------

/// The same arrangement as `runtime::test_ctx::InMemoryRuntimeContext`, rebuilt here because that
/// one is `#[cfg(test)]` and so invisible to an integration test (see the report in RLY-1-7).
struct HeadlessContext {
    dir: tempfile::TempDir,
    /// The default folder the sessions work in — its own directory, outside the data directory
    /// (which is never a working folder, S-14).
    work: tempfile::TempDir,
    secrets: Arc<InMemorySecretStore>,
    storage: SharedStorageSlot,
    events: EventSink,
    ui: ApprovingUi,
}

impl HeadlessContext {
    fn open() -> Arc<HeadlessContext> {
        let dir = tempfile::tempdir().expect("temp dir");
        let secrets = Arc::new(InMemorySecretStore::new());
        let storage = Storage::open_in(dir.path(), secrets.as_ref()).expect("open storage");
        Arc::new(HeadlessContext {
            dir,
            work: tempfile::tempdir().expect("work dir"),
            secrets,
            storage: Arc::new(Mutex::new(Some(storage))),
            events: EventSink::new(),
            ui: ApprovingUi::default(),
        })
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    /// The folder the sessions here work in: the app's default folder.
    fn work(&self) -> PathBuf {
        self.work.path().canonicalize().expect("canonical work folder")
    }

    /// Events hang off an origin row, and the sessions here run in the default folder — which is
    /// for the app's own screens (Q2), so the origin is registered as one: `standalone`.
    fn register(&self, deployment_id: &str) {
        let storage = self.storage().expect("storage");
        storage
            .conn()
            .execute(
                "INSERT INTO origins (origin, label, trust_kind, added_at)
                 VALUES (?1, ?1, 'standalone', '2026-09-12T00:00:00.000Z')",
                rusqlite::params![deployment_id],
            )
            .expect("register deployment");
        std::fs::write(
            self.app_file(AppFile::Settings),
            serde_json::json!({ "session": { "defaultCwd": self.work().to_string_lossy() } }).to_string(),
        )
        .expect("write settings");
    }
}

impl RuntimeContext for HeadlessContext {
    fn events(&self) -> &EventSink {
        &self.events
    }

    fn app_file(&self, f: AppFile) -> PathBuf {
        app_file_path(self.dir.path(), &f)
    }

    fn origin_file(&self, deployment_id: &str, f: OriginFile) -> PathBuf {
        origin_file_path(self.dir.path(), deployment_id, &f)
    }

    fn secrets(&self) -> &dyn SecretStore {
        self.secrets.as_ref()
    }

    fn storage(&self) -> Result<StorageRef<'_>, RuntimeError> {
        lock_storage(&self.storage)
    }

    fn ui(&self) -> &dyn NativeUi {
        &self.ui
    }
}

/// Stands in for the person at the machine. The fixture is not a shipped preset, so the runner
/// only gets stored if this says yes — the approval path is part of what the smoke exercises.
#[derive(Default)]
struct ApprovingUi {
    asked: Mutex<Vec<NativeConfirm>>,
}

impl ApprovingUi {
    fn asked(&self) -> Vec<NativeConfirm> {
        self.asked.lock().expect("ui lock").clone()
    }
}

impl NativeUi for ApprovingUi {
    fn confirm(&self, req: NativeConfirm) -> NativeDecision {
        self.asked.lock().expect("ui lock").push(req);
        NativeDecision::Approved
    }

    fn pick_folder(&self, _title: &str) -> Option<PathBuf> {
        None
    }

    fn pick_files(&self, _title: &str) -> Vec<PathBuf> {
        Vec::new()
    }
}

// ---------------------------------------------------------------------------
// Waiting, reading back
// ---------------------------------------------------------------------------

/// Waits for the first event matching `pred`. No sleeps: the stream is the clock.
async fn wait_for<F>(
    rx: &mut tokio::sync::mpsc::UnboundedReceiver<RuntimeEvent>,
    what: &str,
    mut pred: F,
) -> RuntimeEvent
where
    F: FnMut(&RuntimeEvent) -> bool,
{
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        match tokio::time::timeout_at(deadline, rx.recv()).await {
            Ok(Some(event)) => {
                if pred(&event) {
                    return event;
                }
            }
            Ok(None) => panic!("event stream closed while waiting for {what}"),
            Err(_) => panic!("timed out waiting for {what}"),
        }
    }
}

fn is_session_event(event: &RuntimeEvent, event_type: &str) -> bool {
    event.name == EVENT_SESSION_EVENT
        && event.payload["event"]["type"].as_str() == Some(event_type)
}

/// One recorded row, opened with the same AAD `append_event` sealed it under.
struct Recorded {
    seq: i64,
    kind: String,
    payload: serde_json::Value,
}

fn recorded(
    ctx: &HeadlessContext,
    deployment_id: &str,
    conversation_id: &str,
) -> Vec<Recorded> {
    let storage = ctx.storage().expect("storage");
    let mut stmt = storage
        .conn()
        .prepare(
            "SELECT generation, seq, kind, payload_blob FROM events
             WHERE origin = ?1 AND conversation_id = ?2
             ORDER BY generation, seq",
        )
        .expect("prepare events read");
    let rows = stmt
        .query_map(
            rusqlite::params![deployment_id, conversation_id],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Vec<u8>>(3)?,
                ))
            },
        )
        .expect("read events")
        .collect::<Result<Vec<_>, _>>()
        .expect("read events");

    rows.into_iter()
        .map(|(generation, seq, kind, blob)| {
            let plain = storage
                .decrypt_blob(
                    EVENTS_TABLE, "payload_blob",
                    &[
                        deployment_id,
                        conversation_id,
                        &generation.to_string(),
                        &seq.to_string(),
                    ],
                    &blob,
                )
                .expect("open event blob");
            Recorded {
                seq,
                kind,
                payload: serde_json::from_slice(&plain).expect("event payload json"),
            }
        })
        .collect()
}

/// The event kinds the gate is stated in, derived from what each row actually carries.
fn label(row: &Recorded, first: bool) -> Option<&'static str> {
    match row.kind.as_str() {
        EVENT_SESSION_PERMISSION => Some("permission-request"),
        EVENT_SESSION_PERMISSION_DONE => Some("permission-decided"),
        EVENT_SESSION_EVENT => match row.payload["event"]["type"].as_str() {
            Some("system") => Some("init"),
            Some("assistant") => Some("delta"),
            Some("result") => Some("result"),
            _ => None,
        },
        EVENT_SESSION_UPDATE => match row.payload["status"].as_str() {
            // The session record's first appearance is the conversation starting.
            Some("idle") if first => Some("start"),
            Some("exited") => Some("stop"),
            _ => None,
        },
        _ => None,
    }
}

/// `needle` appears in `haystack` in that relative order.
fn is_subsequence(haystack: &[&str], needle: &[&str]) -> bool {
    let mut it = haystack.iter();
    needle.iter().all(|want| it.any(|got| got == want))
}

// ---------------------------------------------------------------------------
// The gate
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_whole_session_runs_with_no_window_and_no_browser() {
    if !Path::new("/bin/sh").exists() {
        println!("no /bin/sh on this machine — headless smoke skipped");
        return;
    }
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake-runner.sh");
    let mode = std::fs::metadata(&fixture)
        .expect("fixture present")
        .permissions()
        .mode();
    assert!(
        mode & 0o111 != 0,
        "{fixture:?} is not executable — the checkout dropped its mode bit"
    );

    let ctx = HeadlessContext::open();
    ctx.register(DEPLOYMENT);
    // Subscribed before anything starts: the first update is emitted inside `start`, and a
    // subscription taken afterwards would have missed it.
    let mut rx = ctx.events().subscribe(EventFilter::All);
    let shared: SharedRuntime = ctx.clone();
    let store = SessionStore::new();

    // ---- the runner: a local script, which no allow-list covers ----
    let registered = runners::add_runner(
        &shared,
        DEPLOYMENT,
        Runner::Cli(CliRunner {
            id: String::new(),
            r#type: "claude".into(), // the only type that speaks `Protocol::StreamJson`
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
            account: None,
            account_dir: None,
        }),
    )
    .await
    .expect("register the fixture runner");
    let asked = ctx.ui.asked();
    assert_eq!(
        asked.len(),
        1,
        "a binary outside the presets has to be approved at the machine"
    );
    assert_eq!(asked[0].kind, NativeConfirmKind::RunnerExecCommand);
    assert!(asked[0].detail.contains("fake-runner.sh"));

    // ---- start ----
    let session = sessions::start(
        &shared,
        &store,
        StartInput {
            deployment_id: DEPLOYMENT.into(),
            runner_id: registered.id().to_string(),
            model: "fake-model".into(),
            workspace_id: None,
            resume_session_id: None,
            permission_mode: None,
            effort: None,
            isolated: false,
            // No tracker to reach and no token to mint: the fake agent has no MCP either way.
            connect_mcp: Some(false),
            allow_skip_permissions: false,
        },
    )
    .await
    .expect("start the session");
    let sid = session.id.clone();

    // ---- turn 1 ----
    sessions::send_prompt(ctx.as_ref(), &store, DEPLOYMENT, &sid, "hello")
        .await
        .expect("send hello");
    wait_for(&mut rx, "the first result", |e| is_session_event(e, "result")).await;

    // ---- turn 2: the agent asks, the user answers ----
    sessions::send_prompt(ctx.as_ref(), &store, DEPLOYMENT, &sid, "ask-permission")
        .await
        .expect("send ask-permission");
    let ask = wait_for(&mut rx, "a permission request", |e| {
        e.name == EVENT_SESSION_PERMISSION
    })
    .await;
    assert_eq!(ask.payload["params"]["toolName"], "Bash");
    let request_id = ask.payload["requestId"].clone();
    sessions::respond_permission(
        ctx.as_ref(),
        &store,
        DEPLOYMENT,
        &sid,
        request_id.clone(),
        "allow",
        Decision::Allow,
        None,
    )
    .await
    .expect("answer the permission");
    wait_for(&mut rx, "the second result", |e| {
        is_session_event(e, "result") && e.payload["event"]["result"] == "turn 2 complete"
    })
    .await;
    assert!(
        sessions::pending_permissions(&store, DEPLOYMENT, &sid)
            .await
            .is_empty(),
        "an answered request must not stay open"
    );

    // ---- stop ----
    sessions::stop(&store, DEPLOYMENT, &sid)
        .await
        .expect("stop the session");
    wait_for(&mut rx, "the session to exit", |e| {
        e.name == EVENT_SESSION_UPDATE && e.payload["status"] == "exited"
    })
    .await;

    // ---- (a)(b) what reached the store ----
    let rows = recorded(&ctx, DEPLOYMENT, &sid);
    assert!(!rows.is_empty(), "the conversation recorded nothing");
    for (i, row) in rows.iter().enumerate() {
        assert_eq!(
            row.seq,
            i as i64 + 1,
            "events must be numbered 1..n with no gap and no repeat: {:?}",
            rows.iter().map(|r| r.seq).collect::<Vec<_>>()
        );
    }
    let labels: Vec<&str> = rows
        .iter()
        .enumerate()
        .filter_map(|(i, row)| label(row, i == 0))
        .collect();
    assert!(
        is_subsequence(
            &labels,
            &[
                "start",
                "delta",
                "result",
                "permission-request",
                "permission-decided",
                "stop",
            ],
        ),
        "event kinds out of order: {labels:?}"
    );
    // The native session id the CLI reported is what a `--resume` would need.
    let finished = store.get(DEPLOYMENT, &sid).await.expect("session record");
    assert_eq!(finished.native_session_id.as_deref(), Some("sess-fake-runner-1"));
    assert_eq!(finished.context_window, Some(200_000));

    // ---- (c) no plaintext copy (S-18, Q5) ----
    // v1 appended the raw CLI stream and every prompt to `sessions/<id>/stream.jsonl`. Nothing reads
    // it; the parsed stream is the sealed `events` table. So neither a prompt nor the agent's text
    // is anywhere in clear under the data directory, `index.json` included.
    let mut stack = vec![ctx.path().to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).expect("read dir").flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            assert_ne!(path.file_name().and_then(|n| n.to_str()), Some("stream.jsonl"), "{path:?}");
            let bytes = std::fs::read(&path).unwrap_or_default();
            for canary in ["ask-permission", "turn 2 complete"] {
                assert!(
                    !bytes.windows(canary.len()).any(|w| w == canary.as_bytes()),
                    "{canary:?} is in clear in {path:?}"
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Permission modes: every one reachable without a restart
// ---------------------------------------------------------------------------

/// S-01, security review §4.1: only an elevated launch carries the skip flag.
///
/// The CLI takes `bypassPermissions` out of band only from a child launched with
/// `--allow-dangerously-skip-permissions`, so that flag is what would let a page move a running
/// child to "ask nothing". A launch whose caller does not hold the bypass elevation goes without
/// it; one that does gets it. Either way the flag must not *start* the session in that mode:
/// `--permission-mode` still decides where it begins.
#[tokio::test]
async fn only_an_elevated_launch_carries_the_skip_flag() {
    if !Path::new("/bin/sh").exists() {
        println!("no /bin/sh on this machine — launch flags skipped");
        return;
    }
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake-runner.sh");

    let ctx = HeadlessContext::open();
    ctx.register(DEPLOYMENT);
    let shared: SharedRuntime = ctx.clone();
    let store = SessionStore::new();
    let argv_log = ctx.path().join("argv.log");

    let registered = runners::add_runner(
        &shared,
        DEPLOYMENT,
        Runner::Cli(CliRunner {
            id: String::new(),
            r#type: "claude".into(), // the only type that speaks `Protocol::StreamJson`
            name: "fake runner".into(),
            binary: fixture.to_string_lossy().into_owned(),
            args_template: Vec::new(),
            stdin_mode: "stdin".into(),
            models: vec!["fake-model".into()],
            cwd_required: false,
            env: [(
                "RELAY_TEST_ARGV_LOG".to_string(),
                argv_log.to_string_lossy().into_owned(),
            )]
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
    .expect("register the fixture runner");

    for elevated in [false, true] {
        let _ = std::fs::remove_file(&argv_log);
        sessions::start(
            &shared,
            &store,
            StartInput {
                deployment_id: DEPLOYMENT.into(),
                runner_id: registered.id().to_string(),
                model: "fake-model".into(),
                workspace_id: None,
                resume_session_id: None,
                permission_mode: Some("default".into()),
                effort: None,
                isolated: false,
                connect_mcp: Some(false),
                allow_skip_permissions: elevated,
            },
        )
        .await
        .expect("start the session");

        // The child writes its argv before reading stdin, one line at a time; wait for the file
        // and read it until two reads apart agree, so a half-written list is never judged.
        let deadline = tokio::time::Instant::now() + WAIT;
        let mut last = String::new();
        let args = loop {
            let text = std::fs::read_to_string(&argv_log).unwrap_or_default();
            if !text.is_empty() && text == last {
                break text.lines().map(str::to_string).collect::<Vec<_>>();
            }
            last = text;
            assert!(tokio::time::Instant::now() < deadline, "the child never recorded its argv");
            tokio::time::sleep(Duration::from_millis(100)).await;
        };

        assert_eq!(
            args.iter().any(|a| a == "--allow-dangerously-skip-permissions"),
            elevated,
            "the skip flag goes with the elevation and only with it: {args:?}"
        );
        assert!(
            !args.iter().any(|a| a == "--dangerously-skip-permissions"),
            "the session must not start with every check off: {args:?}"
        );
        let mode = args
            .iter()
            .position(|a| a == "--permission-mode")
            .and_then(|i| args.get(i + 1))
            .map(String::as_str);
        assert_eq!(mode, Some("default"), "the starting mode is still the one asked for: {args:?}");

        sessions::stop_deployment(&store, DEPLOYMENT).await;
    }
}

// ---------------------------------------------------------------------------
// Quick chat: the replacement child continues the thread
// ---------------------------------------------------------------------------

/// A quick-chat turn whose session died reattaches the CLI's own thread.
///
/// Nothing in a quick-chat prompt carries the conversation — `opening_prompt` sends the preamble,
/// the tool catalogue and the one current question, because the transcript lives inside the
/// resident CLI. So when the child goes and `ensure_session` starts a fresh one, the model reaches
/// the next turn with no history at all, while the browser goes on showing the thread because the
/// `conversations` row survives.
///
/// This starts from a restored index, which is what a restart leaves behind, and reads the
/// replacement child's argv: `--resume <id>` changes none of the wire shapes, so argv is the only
/// place reattaching is visible.
#[tokio::test]
async fn a_quick_chat_turn_reattaches_the_thread_of_a_dead_session() {
    use simple_issue_tracker_relay_lib::runtime::oneshot::{ModelRunner, ModelTurn, RuntimeModelRunner};

    const CONVERSATION: &str = "conv_quick_resume";

    if !Path::new("/bin/sh").exists() {
        println!("no /bin/sh on this machine — quick chat resume skipped");
        return;
    }
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake-runner.sh");

    let ctx = HeadlessContext::open();
    ctx.register(DEPLOYMENT);
    let shared: SharedRuntime = ctx.clone();
    let store = SessionStore::new();
    let argv_log = ctx.path().join("argv.log");

    let registered = runners::add_runner(
        &shared,
        DEPLOYMENT,
        Runner::Cli(CliRunner {
            id: String::new(),
            r#type: "claude".into(), // the only type that speaks `Protocol::StreamJson`
            name: "fake runner".into(),
            binary: fixture.to_string_lossy().into_owned(),
            args_template: Vec::new(),
            stdin_mode: "stdin".into(),
            models: vec!["fake-model".into()],
            cwd_required: false,
            env: [(
                "RELAY_TEST_ARGV_LOG".to_string(),
                argv_log.to_string_lossy().into_owned(),
            )]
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
    .expect("register the fixture runner");

    // ---- what a restart leaves behind: a thread id, and no process to reach it with ----
    let index = ctx.origin_file(DEPLOYMENT, OriginFile::SessionsIndex);
    std::fs::create_dir_all(index.parent().expect("index dir")).expect("index dir");
    std::fs::write(
        &index,
        serde_json::json!({
            "schemaVersion": 1,
            "sessions": [{
                "id": "sess-quick",
                "issueCode": "QUICK",
                "runnerId": registered.id(),
                "model": "fake-model",
                "cwd": ctx.path().to_string_lossy(),
                "status": "running",
                "createdAt": 1_789_000_000_000i64,
                "server": DEPLOYMENT,
                "pid": 999_999,
                "nativeSessionId": "sess-earlier-thread",
            }]
        })
        .to_string(),
    )
    .expect("write the session index");
    assert_eq!(
        sessions::restore(shared.as_ref(), &store, DEPLOYMENT)
            .await
            .expect("restore the index"),
        1
    );
    let restored = store.get(DEPLOYMENT, "sess-quick").await.expect("session");
    assert!(
        matches!(
            restored.status,
            sessions::SessionStatus::Exited | sessions::SessionStatus::Failed
        ),
        "the premise is a session that has to be replaced, not one still running"
    );

    // The conversation the browser still shows, pointing at that dead session.
    {
        let storage = ctx.storage().expect("storage");
        storage
            .conn()
            .execute(
                "INSERT INTO conversations
                   (origin, conversation_id, run_path, created_at, updated_at, session_id)
                 VALUES (?1, ?2, 'oneshot', '2026-09-20T00:00:00.000Z', '2026-09-20T00:00:00.000Z', 'sess-quick')",
                rusqlite::params![DEPLOYMENT, CONVERSATION],
            )
            .expect("join the conversation to the dead session");
    }

    // ---- the follow-up turn ----
    let model = RuntimeModelRunner::new(shared.clone(), store.clone());
    let reply = model
        .send(ModelTurn {
            deployment_id: DEPLOYMENT.into(),
            conversation_id: CONVERSATION.into(),
            runner_id: registered.id().to_string(),
            model: "fake-model".into(),
            mode: String::new(),
            prompt: "이어서 해줘".into(),
            workspace_id: None,
            cwd: Some(ctx.work().to_string_lossy().into_owned()),
            effort: None,
        })
        .await
        .expect("the follow-up turn runs");
    assert!(
        reply.contains("hello from turn 1"),
        "the replacement child answered: {reply}"
    );

    let argv = std::fs::read_to_string(&argv_log).expect("the replacement child recorded its argv");
    let args: Vec<&str> = argv.lines().collect();
    let resumed = args
        .iter()
        .position(|a| *a == "--resume")
        .and_then(|i| args.get(i + 1))
        .copied();
    assert_eq!(
        resumed,
        Some("sess-earlier-thread"),
        "the replacement child opened a blank thread instead of the conversation's own: {args:?}"
    );

    sessions::stop_deployment(&store, DEPLOYMENT).await;
}

/// IST-62, two things a session gets right about its MCP capability:
///
///  - started while its origin has no tool host, it still gets one, so a host that appears later
///    (a standalone that starts) reaches it: the proxy answers from the tool gate at every request
///    (plan P4 §1.6). It used to get no MCP at all, for its whole life;
///  - two resumes arriving together start one child, not two. The second used to retire the first
///    child's capability, which then got `404` on its first MCP call.
#[tokio::test]
async fn a_disconnected_session_gets_mcp_and_a_double_resume_starts_one_child() {
    if !Path::new("/bin/sh").exists() {
        println!("no /bin/sh on this machine — MCP capability checks skipped");
        return;
    }
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake-runner.sh");
    let ctx = HeadlessContext::open();
    ctx.register(DEPLOYMENT);
    let mut rx = ctx.events().subscribe(EventFilter::All);
    let shared: SharedRuntime = ctx.clone();
    let store = SessionStore::new();
    // As `lib.rs` wires it: the proxy answers from the core's gate.
    store.set_tool_gate(Arc::new(ToolGate::new(shared.clone(), Arc::new(Elevations::new()))));
    let argv_log = ctx.path().join("argv.log");
    let registered = runners::add_runner(
        &shared,
        DEPLOYMENT,
        Runner::Cli(CliRunner {
            id: String::new(),
            r#type: "claude".into(),
            name: "fake runner".into(),
            binary: fixture.to_string_lossy().into_owned(),
            args_template: Vec::new(),
            stdin_mode: "stdin".into(),
            models: vec!["fake-model".into()],
            cwd_required: false,
            env: [(
                "RELAY_TEST_ARGV_LOG".to_string(),
                argv_log.to_string_lossy().into_owned(),
            )]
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
    .expect("register the fixture runner");

    // No login on this server: the computer is not connected.
    assert!(shared.account_token(DEPLOYMENT, "u_alice").is_none());
    let session = sessions::start(
        &shared,
        &store,
        StartInput {
            deployment_id: DEPLOYMENT.into(),
            runner_id: registered.id().to_string(),
            model: "fake-model".into(),
            workspace_id: None,
            resume_session_id: None,
            permission_mode: None,
            effort: None,
            isolated: false,
            connect_mcp: Some(true),
            allow_skip_permissions: false,
        },
    )
    .await
    .expect("start the session");
    let sid = session.id.clone();

    // The child writes its argv as it starts; wait for it.
    let deadline = tokio::time::Instant::now() + WAIT;
    let argv = loop {
        // The fake runner appends one argument per line, so wait for the value, not the first byte.
        if let Ok(text) = std::fs::read_to_string(&argv_log) {
            if text.ends_with('\n') && text.lines().skip_while(|a| *a != "--mcp-config").nth(1).is_some() {
                break text;
            }
        }
        assert!(tokio::time::Instant::now() < deadline, "the child never started");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    let config_path = argv
        .lines()
        .skip_while(|a| *a != "--mcp-config")
        .nth(1)
        .expect("an --mcp-config path even while disconnected");
    let config = std::fs::read_to_string(config_path).expect("mcp.json");
    let url = serde_json::from_str::<serde_json::Value>(&config).expect("json")["mcpServers"]
        .as_object()
        .and_then(|servers| servers.values().next())
        .and_then(|server| server["url"].as_str())
        .expect("a url")
        .to_string();
    // Live, and listing nothing until there is a host for this origin.
    let res = reqwest::Client::new()
        .post(&url)
        .header("content-type", "application/json")
        .body(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#)
        .send()
        .await
        .expect("reach the proxy");
    assert_eq!(res.status(), 200);
    assert_eq!(res.json::<serde_json::Value>().await.expect("json")["result"]["tools"], serde_json::json!([]));

    // A turn, so the CLI reports the native id a resume needs; then let it exit.
    sessions::send_prompt(ctx.as_ref(), &store, DEPLOYMENT, &sid, "hello")
        .await
        .expect("send hello");
    wait_for(&mut rx, "the first result", |e| is_session_event(e, "result")).await;
    sessions::stop(&store, DEPLOYMENT, &sid).await.expect("stop");
    wait_for(&mut rx, "the session to exit", |e| {
        e.name == EVENT_SESSION_UPDATE && e.payload["status"] == "exited"
    })
    .await;

    let (a, b) = tokio::join!(
        sessions::resume(&shared, &store, DEPLOYMENT, &sid, None, false),
        sessions::resume(&shared, &store, DEPLOYMENT, &sid, None, false),
    );
    assert_eq!(
        [a.is_ok(), b.is_ok()].iter().filter(|ok| **ok).count(),
        1,
        "exactly one resume may launch: {a:?} / {b:?}"
    );
    let refused = if a.is_err() { a } else { b };
    assert_eq!(refused.unwrap_err(), "이미 실행 중인 세션입니다");

    sessions::stop_deployment(&store, DEPLOYMENT).await;
}
