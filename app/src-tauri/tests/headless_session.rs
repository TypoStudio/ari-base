//! The M1 gate (RLY-1-7): a whole session with no window, no tray and no browser.
//!
//! Everything a real conversation touches is real here — `runners::add_runner` with its native
//! approval, `sessions::start` spawning a child, the stdout reader, the permission round trip, the
//! transcript on disk and the encrypted `events` rows. The only fake is the agent itself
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
    app_file_path, deployment_file_path, lock_storage, AppFile, DeploymentFile, RuntimeContext,
    RuntimeError, SharedStorageSlot, StorageRef,
};
use simple_issue_tracker_relay_lib::runtime::events::{EventFilter, EventSink, RuntimeEvent};
use simple_issue_tracker_relay_lib::runtime::native::{
    NativeConfirm, NativeConfirmKind, NativeDecision, NativeUi,
};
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
            secrets,
            storage: Arc::new(Mutex::new(Some(storage))),
            events: EventSink::new(),
            ui: ApprovingUi::default(),
        })
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    /// Events hang off a deployment row, exactly as they do when a server is added.
    fn register(&self, deployment_id: &str) {
        let storage = self.storage().expect("storage");
        storage
            .conn()
            .execute(
                "INSERT INTO deployments (deployment_id, label, added_at)
                 VALUES (?1, ?1, '2026-09-12T00:00:00.000Z')",
                rusqlite::params![deployment_id],
            )
            .expect("register deployment");
    }
}

impl RuntimeContext for HeadlessContext {
    fn events(&self) -> &EventSink {
        &self.events
    }

    fn app_file(&self, f: AppFile) -> PathBuf {
        app_file_path(self.dir.path(), &f)
    }

    fn deployment_file(&self, deployment_id: &str, f: DeploymentFile) -> PathBuf {
        deployment_file_path(self.dir.path(), deployment_id, &f)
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
             WHERE deployment_id = ?1 AND conversation_id = ?2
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
                    EVENTS_TABLE,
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
            issue_code: "SMOKE-1".into(),
            issue_title: Some("headless smoke".into()),
            deployment_id: DEPLOYMENT.into(),
            title: None,
            runner_id: registered.id().to_string(),
            model: "fake-model".into(),
            cwd: Some(ctx.path().to_string_lossy().into_owned()),
            resume_session_id: None,
            permission_mode: None,
            effort: None,
            isolated: false,
            // No tracker to reach and no token to mint: the fake agent has no MCP either way.
            connect_mcp: Some(false),
            job_token: None,
            job_lease: None,
            account_user_id: "u_alice".into(),
        },
    )
    .await
    .expect("start the session");
    let sid = session.id.clone();
    let transcript = PathBuf::from(session.log.clone().expect("transcript path"));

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

    // ---- (c) the transcript ----
    let text = std::fs::read_to_string(&transcript).expect("read transcript");
    assert!(transcript.starts_with(ctx.path()), "transcript outside the app dir");
    assert!(
        text.contains("\"text\":\"hello\"") && text.contains("\"text\":\"ask-permission\""),
        "both user turns belong in the transcript"
    );
    assert!(text.contains("turn 2 complete"), "the agent's side is missing");
}

// ---------------------------------------------------------------------------
// Permission modes: every one reachable without a restart
// ---------------------------------------------------------------------------

/// A Claude session is launched so that any permission mode can be set on it later, in place.
///
/// The CLI takes `bypassPermissions` out of band only from a child launched with
/// `--allow-dangerously-skip-permissions`. Without that the only way to grant it was to stop the
/// child and relaunch it, which ended the turn that was running — changing a permission in the
/// issue-work dialog interrupted the work. The flag must not *start* the session in that mode:
/// `--permission-mode` still decides where it begins.
#[tokio::test]
async fn a_claude_session_is_launched_so_any_mode_can_be_set_in_place() {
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
        }),
    )
    .await
    .expect("register the fixture runner");

    sessions::start(
        &shared,
        &store,
        StartInput {
            issue_code: "SMOKE-2".into(),
            issue_title: None,
            deployment_id: DEPLOYMENT.into(),
            title: None,
            runner_id: registered.id().to_string(),
            model: "fake-model".into(),
            cwd: Some(ctx.path().to_string_lossy().into_owned()),
            resume_session_id: None,
            permission_mode: Some("default".into()),
            effort: None,
            isolated: false,
            connect_mcp: Some(false),
            job_token: None,
            job_lease: None,
            account_user_id: "u_alice".into(),
        },
    )
    .await
    .expect("start the session");

    // The child writes its argv before reading stdin; wait for the file rather than sleep blind.
    let deadline = tokio::time::Instant::now() + WAIT;
    let args = loop {
        if let Ok(text) = std::fs::read_to_string(&argv_log) {
            if !text.is_empty() {
                break text.lines().map(str::to_string).collect::<Vec<_>>();
            }
        }
        assert!(tokio::time::Instant::now() < deadline, "the child never recorded its argv");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };

    assert!(
        args.iter().any(|a| a == "--allow-dangerously-skip-permissions"),
        "bypassPermissions would have to be granted by restarting the child: {args:?}"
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
    use simple_issue_tracker_relay_lib::runtime::quickchat::{
        ModelRunner, ModelTurn, RuntimeModelRunner,
    };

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
        }),
    )
    .await
    .expect("register the fixture runner");

    // ---- what a restart leaves behind: a thread id, and no process to reach it with ----
    let index = ctx.deployment_file(DEPLOYMENT, DeploymentFile::SessionsIndex);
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
                   (deployment_id, conversation_id, kind, created_at, updated_at, session_id)
                 VALUES (?1, ?2, 'quick', '2026-09-20T00:00:00.000Z', '2026-09-20T00:00:00.000Z', 'sess-quick')",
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
            step: 1,
            cwd: Some(ctx.path().to_string_lossy().into_owned()),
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

/// IST-48. A trigger job for an issue that already has a conversation on this computer — one a
/// person opened from the issue, or one an earlier job opened — goes into it as its next turn,
/// relaunched on the CLI's own thread under the new job's token, and the issue keeps one
/// conversation however many times its trigger fires. With the option off, each job opens a
/// conversation of its own, as before.
#[tokio::test]
async fn a_continuing_trigger_job_is_the_next_turn_of_the_issues_conversation() {
    use simple_issue_tracker_relay_lib::runtime::conversations;
    use simple_issue_tracker_relay_lib::runtime::jobguard::JobLease;
    use simple_issue_tracker_relay_lib::runtime::triggers::{
        LaunchSpec, RuntimeSessionLauncher, SessionLauncher,
    };

    if !Path::new("/bin/sh").exists() {
        println!("no /bin/sh on this machine — trigger continuation skipped");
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
        }),
    )
    .await
    .expect("register the fixture runner");
    let launcher = RuntimeSessionLauncher::new(shared.clone(), store.clone());

    let spec = |job: &str, continue_session: bool| {
        let now = chrono::Utc::now();
        LaunchSpec {
            deployment_id: DEPLOYMENT.into(),
            account_user_id: "u_alice".into(),
            org_id: "org_a".into(),
            project_id: Some("p_1".into()),
            project_prefix: "FON".into(),
            issue_code: "FON-7".into(),
            title: "FON-7 작업".into(),
            runner_id: registered.id().to_string(),
            model: "fake-model".into(),
            cwd: ctx.path().to_string_lossy().into_owned(),
            permission_mode: Some("acceptEdits".into()),
            effort: None,
            prompt: format!("{job} 의 일을 해줘"),
            job_token: format!("itk_{job}_secret"),
            lease: JobLease {
                job_id: job.into(),
                claimed_by: "dev_a".into(),
                request_started_ms: now.timestamp_millis(),
                server_now: now.to_rfc3339(),
                lease_until: (now + chrono::Duration::minutes(5)).to_rfc3339(),
            },
            continue_session,
        }
    };
    let until_idle = |id: String| {
        let store = store.clone();
        async move {
            let deadline = tokio::time::Instant::now() + WAIT;
            loop {
                let session = store.get(DEPLOYMENT, &id).await.expect("session");
                if session.status == sessions::SessionStatus::Idle && session.native_session_id.is_some() {
                    return;
                }
                assert!(tokio::time::Instant::now() < deadline, "the turn never ended");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    };
    let issue_conversations =
        || conversations::of_issue(ctx.as_ref(), DEPLOYMENT, "FON-7").expect("issue conversations");
    let resumed_thread = || {
        let argv = std::fs::read_to_string(&argv_log).expect("argv");
        let args: Vec<String> = argv.lines().map(str::to_string).collect();
        args.iter()
            .position(|a| a == "--resume")
            .and_then(|i| args.get(i + 1).cloned())
    };

    // ---- a person opens a conversation on the issue and runs one turn, with no job token ----
    let conversation = "conv_by_hand".to_string();
    simple_issue_tracker_relay_lib::runtime::turns::create(
        ctx.as_ref(),
        &simple_issue_tracker_relay_lib::runtime::turns::ConversationRow {
            deployment_id: DEPLOYMENT.into(),
            conversation_id: conversation.clone(),
            kind: "issue".into(),
            project_id: Some("p_1".into()),
            issue_id: Some("FON-7".into()),
            revision: 0,
            generation: 1,
        },
    )
    .expect("conversation row");
    conversations::save_start(
        ctx.as_ref(),
        DEPLOYMENT,
        &conversation,
        &conversations::StartMeta {
            org_id: "org_a".into(),
            workspace_id: String::new(),
            runner_id: registered.id().to_string(),
            model: "fake-model".into(),
            mode: "default".into(),
            effort: None,
            title: Some("직접 연 대화".into()),
        },
    )
    .expect("start record");
    // As `conversation.start` records it: the account of the browser that opened it (IST-75).
    conversations::set_account(ctx.as_ref(), DEPLOYMENT, &conversation, "u_alice").expect("account");
    let by_hand = sessions::start(
        &shared,
        &store,
        StartInput {
            issue_code: "FON-7".into(),
            issue_title: None,
            deployment_id: DEPLOYMENT.into(),
            title: None,
            runner_id: registered.id().to_string(),
            model: "fake-model".into(),
            cwd: Some(ctx.path().to_string_lossy().into_owned()),
            resume_session_id: None,
            permission_mode: Some("default".into()),
            effort: None,
            isolated: false,
            connect_mcp: Some(false),
            job_token: None,
            job_lease: None,
            account_user_id: "u_alice".into(),
        },
    )
    .await
    .expect("start by hand");
    conversations::set_session_id(ctx.as_ref(), DEPLOYMENT, &conversation, &by_hand.id).expect("join");
    sessions::send_prompt(ctx.as_ref(), &store, DEPLOYMENT, &by_hand.id, "직접 물어봄")
        .await
        .expect("prompt by hand");
    until_idle(by_hand.id.clone()).await;

    // ---- the first job goes into that conversation rather than opening one ----
    let first = launcher.start(spec("job_1", true)).await.expect("first job");
    // IST-50: the server is told the job went into the existing conversation, by the browser's id.
    assert!(first.resumed);
    assert_eq!(first.conversation_id.as_deref(), Some(conversation.as_str()));
    let first = first.session_id;
    assert_ne!(first, by_hand.id, "relaunched under the job's token");
    until_idle(first.clone()).await;
    assert_eq!(issue_conversations(), vec![conversation.clone()]);
    assert_eq!(resumed_thread().as_deref(), Some("sess-fake-runner-1"));
    // Only the job's own MCP: a server from the runner's config would write as the owner.
    let argv = std::fs::read_to_string(&argv_log).expect("argv");
    assert!(argv.lines().any(|a| a == "--strict-mcp-config"), "not isolated: {argv}");
    // The job's MCP goes through the relay's loopback proxy: the config names a capability URL,
    // never the job token itself.
    let config_path = argv
        .lines()
        .skip_while(|a| *a != "--mcp-config")
        .nth(1)
        .expect("an --mcp-config path");
    let config = std::fs::read_to_string(config_path).expect("mcp.json");
    let url = serde_json::from_str::<serde_json::Value>(&config).expect("json")["mcpServers"]
        ["issue-tracker"]["url"]
        .as_str()
        .expect("a url")
        .to_string();
    assert!(url.starts_with("http://127.0.0.1:"), "{url}");
    assert!(!config.contains("itk_job_1_secret"), "{config}");

    // ---- the second job is that conversation's next turn, with the idle child relaunched ----
    let second = launcher.start(spec("job_2", true)).await.expect("second job");
    // IST-50: the server is told the job went into the existing conversation, by the browser's id.
    assert!(second.resumed);
    assert_eq!(second.conversation_id.as_deref(), Some(conversation.as_str()));
    let second = second.session_id;
    assert_ne!(second, first, "relaunched under the new job's token");
    until_idle(second.clone()).await;
    assert_eq!(issue_conversations(), vec![conversation.clone()], "still one conversation");
    assert_eq!(
        conversations::session_id(ctx.as_ref(), DEPLOYMENT, &conversation).expect("join"),
        Some(second.clone())
    );
    assert_eq!(resumed_thread().as_deref(), Some("sess-fake-runner-1"));

    // ---- an ended session is restarted the same way ----
    sessions::stop(&store, DEPLOYMENT, &second).await.expect("stop");
    let deadline = tokio::time::Instant::now() + WAIT;
    while store.get(DEPLOYMENT, &second).await.expect("session").status != sessions::SessionStatus::Exited {
        assert!(tokio::time::Instant::now() < deadline, "the child never exited");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let third = launcher.start(spec("job_3", true)).await.expect("third job");
    // IST-50: the server is told the job went into the existing conversation, by the browser's id.
    assert!(third.resumed);
    assert_eq!(third.conversation_id.as_deref(), Some(conversation.as_str()));
    let third = third.session_id;
    until_idle(third.clone()).await;
    assert_eq!(issue_conversations(), vec![conversation.clone()]);
    assert_eq!(resumed_thread().as_deref(), Some("sess-fake-runner-1"));

    // ---- a job of a session too narrow for it does not go in: a new conversation ----
    let mut narrower = spec("job_4", true);
    narrower.permission_mode = Some("plan".into());
    let fourth = launcher.start(narrower).await.expect("fourth job");
    assert!(!fourth.resumed);
    assert!(fourth.conversation_id.as_deref().is_some_and(|c| c != conversation));
    until_idle(fourth.session_id).await;
    assert_eq!(issue_conversations().len(), 2, "acceptEdits session is past a plan ceiling");

    // ---- with the option off, a job always opens its own ----
    let fifth = launcher.start(spec("job_5", false)).await.expect("fifth job");
    assert!(!fifth.resumed);
    until_idle(fifth.session_id).await;
    assert_eq!(issue_conversations().len(), 3);
    assert_eq!(resumed_thread(), None);

    sessions::stop_deployment(&store, DEPLOYMENT).await;
}

/// IST-62, two things a session gets right about its MCP capability:
///
///  - started while this computer is not connected to the server, it still gets one, so the
///    connection made later reaches it (it used to get no MCP at all, for its whole life);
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
            issue_code: "SMOKE-2".into(),
            issue_title: None,
            deployment_id: DEPLOYMENT.into(),
            title: None,
            runner_id: registered.id().to_string(),
            model: "fake-model".into(),
            cwd: Some(ctx.path().to_string_lossy().into_owned()),
            resume_session_id: None,
            permission_mode: None,
            effort: None,
            isolated: false,
            connect_mcp: Some(true),
            job_token: None,
            job_lease: None,
            account_user_id: "u_alice".into(),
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
        ["issue-tracker"]["url"]
        .as_str()
        .expect("a url")
        .to_string();
    // Live, and saying "reconnect" until there is a connection to forward under.
    let res = reqwest::Client::new()
        .post(&url)
        .header("content-type", "application/json")
        .body(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#)
        .send()
        .await
        .expect("reach the proxy");
    assert_eq!(res.status(), 401);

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
        sessions::resume(&shared, &store, DEPLOYMENT, &sid, None),
        sessions::resume(&shared, &store, DEPLOYMENT, &sid, None),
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
