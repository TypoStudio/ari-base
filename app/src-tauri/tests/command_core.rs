//! The command core end to end (RLY-2-6).
//!
//! The unit tests beside each module check one rule at a time. What is here is the behaviour that
//! only exists once de-duplication, the turn lanes, the revision gate, the event log and the outbox
//! are wired together — and, in two cases, only across a **restart**, which is why this file builds
//! its own `RuntimeContext` over a borrowed directory instead of using the crate's
//! `InMemoryRuntimeContext` (that one owns its `TempDir` and takes the files with it when it drops).
//!
//! Every test drives a fake [`CommandBackend`]. `runtime::sessions::start` spawns a CLI child, and
//! none of the properties below are about a CLI: they are about what reaches one, how often, and in
//! what order.
//!
//! Design §8 and `desktop/protocol/README.md` §3.4, §4.3 and §5 are what is being checked.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use simple_issue_tracker_relay_lib::runtime::commands::{
    BackendFuture, BackendRequest, CommandBackend, CommandCore, CommandMeta, InMemoryScope,
    ScopeCheck,
};
use simple_issue_tracker_relay_lib::runtime::context::{
    app_file_path, deployment_file_path, lock_storage, AppFile, DeploymentFile, RuntimeContext,
    RuntimeError, SharedStorageSlot, StorageRef,
};
use simple_issue_tracker_relay_lib::runtime::events::EventSink;
use simple_issue_tracker_relay_lib::runtime::native::{NativeConfirm, NativeDecision, NativeUi};
use simple_issue_tracker_relay_lib::runtime::outbox::{Outbox, CURSOR_START};
use simple_issue_tracker_relay_lib::runtime::protocol::{
    reject, ConversationInterrupt, ConversationPrompt, ConversationSetModel, ConversationStart,
    InnerCommand, InnerEvent,
};
use simple_issue_tracker_relay_lib::runtime::turns::{self, ConversationRow};
use simple_issue_tracker_relay_lib::storage::secrets::{InMemorySecretStore, SecretStore};
use simple_issue_tracker_relay_lib::storage::Storage;

const A: &str = "https://issue.example-a.test";
const B: &str = "http://localhost:5173";
const BROWSER: &str = "brw_19CAqY3_VUp3r-nz-R9mxA";
const DEVICE: &str = "dev_5BsJZSPshSbKBs11uZRzuQ";
const CONV: &str = "conv_eBDSuDrJ2V6vMAmsykyHJg";

// ---------------------------------------------------------------------------
// A runtime context that survives a restart
// ---------------------------------------------------------------------------

struct TestContext {
    dir: PathBuf,
    secrets: Arc<InMemorySecretStore>,
    storage: SharedStorageSlot,
    events: EventSink,
    ui: RefusingUi,
}

impl TestContext {
    fn open(dir: &Path, secrets: Arc<InMemorySecretStore>) -> Arc<TestContext> {
        let storage = Storage::open_in(dir, secrets.as_ref()).expect("open storage");
        Arc::new(TestContext {
            dir: dir.to_path_buf(),
            secrets,
            storage: Arc::new(Mutex::new(Some(storage))),
            events: EventSink::new(),
            ui: RefusingUi,
        })
    }

    fn register(&self, deployment_id: &str) {
        let storage = self.storage().expect("storage");
        storage
            .conn()
            .execute(
                "INSERT OR IGNORE INTO deployments (deployment_id, label, added_at)
                 VALUES (?1, ?1, '2026-09-12T00:00:00.000Z')",
                rusqlite::params![deployment_id],
            )
            .expect("register deployment");
    }
}

impl RuntimeContext for TestContext {
    fn events(&self) -> &EventSink {
        &self.events
    }

    fn app_file(&self, f: AppFile) -> PathBuf {
        app_file_path(&self.dir, &f)
    }

    fn deployment_file(&self, deployment_id: &str, f: DeploymentFile) -> PathBuf {
        deployment_file_path(&self.dir, deployment_id, &f)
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

/// Nobody is at the machine. No test here asks a native question, and a default approval would be
/// the wrong answer if one ever did (design §8).
struct RefusingUi;

impl NativeUi for RefusingUi {
    fn confirm(&self, _req: NativeConfirm) -> NativeDecision {
        NativeDecision::Unavailable
    }

    fn pick_folder(&self, _title: &str) -> Option<PathBuf> {
        None
    }

    fn pick_files(&self, _title: &str) -> Vec<PathBuf> {
        Vec::new()
    }
}

// ---------------------------------------------------------------------------
// A backend that counts, orders and can be held open
// ---------------------------------------------------------------------------

#[derive(Default)]
struct FakeBackend {
    /// Every command id that actually reached execution, in order.
    ran: Mutex<Vec<String>>,
    calls: AtomicUsize,
    /// Command ids whose execution should block until `release` is called.
    hold: Mutex<HashMap<String, Arc<tokio::sync::Notify>>>,
}

impl FakeBackend {
    fn ran(&self) -> Vec<String> {
        self.ran.lock().unwrap().clone()
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    /// Makes `command_id` block inside the backend until [`release`](FakeBackend::release).
    fn hold(&self, command_id: &str) {
        self.hold
            .lock()
            .unwrap()
            .insert(command_id.to_string(), Arc::new(tokio::sync::Notify::new()));
    }

    fn release(&self, command_id: &str) {
        if let Some(gate) = self.hold.lock().unwrap().get(command_id) {
            gate.notify_waiters();
        }
    }
}

impl CommandBackend for FakeBackend {
    fn run<'a>(
        &'a self,
        request: BackendRequest,
    ) -> BackendFuture<'a, Result<serde_json::Value, String>> {
        Box::pin(async move {
            let command_id = request.command.common().command_id.to_string();
            let gate = self.hold.lock().unwrap().get(&command_id).cloned();
            if let Some(gate) = gate {
                gate.notified().await;
            }
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.ran.lock().unwrap().push(command_id.clone());
            Ok(serde_json::json!({ "ran": command_id }))
        })
    }
}

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

struct Harness {
    _dir: tempfile::TempDir,
    ctx: Arc<TestContext>,
    core: CommandCore,
    scope: Arc<InMemoryScope>,
    backend: Arc<FakeBackend>,
}

fn harness() -> Harness {
    build(None)
}

/// A harness whose outbox has a small ceiling, for the storage-full case.
fn harness_with_outbox_cap(max_bytes: u64) -> Harness {
    build(Some(max_bytes))
}

fn build(outbox_cap: Option<u64>) -> Harness {
    let dir = tempfile::tempdir().expect("temp dir");
    let ctx = TestContext::open(dir.path(), Arc::new(InMemorySecretStore::new()));
    ctx.register(A);
    ctx.register(B);

    let scope = Arc::new(InMemoryScope::new());
    scope.approve_browser(A, BROWSER);
    scope.approve_browser(B, BROWSER);

    let backend = Arc::new(FakeBackend::default());
    let mut core = CommandCore::new(
        ctx.clone() as Arc<dyn RuntimeContext>,
        scope.clone() as Arc<dyn ScopeCheck>,
        backend.clone() as Arc<dyn CommandBackend>,
    );
    if let Some(max_bytes) = outbox_cap {
        core = core.with_outbox(Outbox::with_cap(
            ctx.clone() as Arc<dyn RuntimeContext>,
            max_bytes,
        ));
    }

    Harness {
        _dir: dir,
        ctx,
        core,
        scope,
        backend,
    }
}

impl Harness {
    /// Puts a conversation in the store and in the scope list, as `conversation.start` would.
    fn conversation(&self, deployment: &str, conversation: &str, revision: u32, generation: u32) {
        turns::create(
            self.ctx.as_ref(),
            &ConversationRow {
                deployment_id: deployment.into(),
                conversation_id: conversation.into(),
                kind: "issue".into(),
                project_id: Some("proj_dev".into()),
                issue_id: Some("DEV-1284".into()),
                revision,
                generation,
            },
        )
        .expect("create conversation");
        self.scope.remember_conversation(deployment, conversation);
    }
}

fn meta() -> CommandMeta {
    CommandMeta {
        browser_key_id: BROWSER.into(),
        device_id: DEVICE.into(),
        account_user_id: "u_alice".into(),
        local: false,
    }
}

fn prompt(
    command_id: &str,
    conversation: &str,
    generation: u32,
    expected_revision: Option<u32>,
) -> InnerCommand {
    InnerCommand::ConversationPrompt(ConversationPrompt {
        command_id: command_id.parse().unwrap(),
        client_request_id: format!("req_{command_id}").parse().unwrap(),
        conversation_id: conversation.parse().unwrap(),
        generation,
        issued_at_ms: 1_789_000_000_000,
        expected_revision,
        text: "토큰 만료 시 재로그인 흐름을 정리해줘.".into(),
        attachment_ids: None,
        // RLY-3-6's optional tab id. These tests are about the core, not about a quick chat, and
        // an issue conversation's prompt never carries one.
    })
}

fn rejected(outcome: &simple_issue_tracker_relay_lib::runtime::commands::CommandOutcome) -> String {
    outcome
        .rejected_code()
        .unwrap_or_else(|| panic!("expected a rejection, got {:?}", outcome.response))
        .to_string()
}

// ---------------------------------------------------------------------------
// §3.4 — at most once
// ---------------------------------------------------------------------------

#[tokio::test]
async fn the_same_command_twice_runs_once_and_replays_the_recorded_result() {
    let h = harness();
    h.conversation(A, CONV, 3, 1);

    let first = h.core.handle(A, prompt("cmd_1", CONV, 1, Some(3)), meta()).await;
    // The resend carries a different `clientRequestId` — a second tab retrying — which §3.4 says is
    // not part of the de-duplication key.
    let mut resent = prompt("cmd_1", CONV, 1, Some(3));
    if let InnerCommand::ConversationPrompt(p) = &mut resent {
        p.client_request_id = "req_from_another_tab".parse().unwrap();
    }
    let second = h.core.handle(A, resent, meta()).await;

    assert_eq!(h.backend.calls(), 1, "the CLI must be told once");
    assert_eq!(h.backend.ran(), vec!["cmd_1"]);

    let (InnerEvent::CommandCompleted(a), InnerEvent::CommandCompleted(b)) =
        (&first.response, &second.response)
    else {
        panic!("both deliveries answer with the recorded completion");
    };
    assert_eq!(a.result, b.result);
    assert_eq!(a.revision, b.revision);
    // §3.4 — "그대로 돌려준다": the replay carries the numbers the event was recorded under, not new
    // ones, so the browser does not see the same fact twice at two positions in the stream.
    assert_eq!((a.generation, a.seq), (b.generation, b.seq));
    assert_eq!(second.seq, None, "a replay records nothing");

    // And nothing extra landed in the transcript.
    let (snapshot, _) = h.core.events().snapshot(A, CONV, 50).unwrap();
    let kinds: Vec<&str> = snapshot.recent.iter().map(|e| e.kind.as_str()).collect();
    assert_eq!(kinds, vec!["command.accepted", "command.completed"]);
}

/// Design §8: "앱이 CLI 동작 시작과 완료 기록 사이에 비정상 종료되면 외부 변경이 정확히 한 번만
/// 수행됐다고 보장할 수 없다. 해당 턴을 중단·확인 불가로 표시하고 … 프롬프트 자동 재실행 … 은 하지
/// 않는다."
#[tokio::test]
async fn a_command_accepted_before_a_crash_is_never_re_run_after_the_restart() {
    let dir = tempfile::tempdir().expect("temp dir");
    let secrets = Arc::new(InMemorySecretStore::new());

    // ---- the run that dies.
    {
        let ctx = TestContext::open(dir.path(), secrets.clone());
        ctx.register(A);
        let scope = Arc::new(InMemoryScope::new());
        scope.approve_browser(A, BROWSER);
        let core = CommandCore::new(
            ctx.clone() as Arc<dyn RuntimeContext>,
            scope as Arc<dyn ScopeCheck>,
            Arc::new(FakeBackend::default()),
        );
        // Accepted — the row is written before execution — and then the process goes away without
        // ever recording a result.
        let simple_issue_tracker_relay_lib::runtime::dedupe::Begin::Fresh(token) = core
            .dedupe()
            .begin(A, "cmd_1", CONV, "req_1")
            .expect("begin")
        else {
            panic!("first delivery is fresh");
        };
        std::mem::forget(token);
    }

    // ---- the run that comes back.
    let ctx = TestContext::open(dir.path(), secrets.clone());
    let scope = Arc::new(InMemoryScope::new());
    scope.approve_browser(A, BROWSER);
    scope.remember_conversation(A, CONV);
    turns::create(
        ctx.as_ref(),
        &ConversationRow {
            deployment_id: A.into(),
            conversation_id: CONV.into(),
            kind: "issue".into(),
            project_id: None,
            issue_id: None,
            revision: 3,
            generation: 1,
        },
    )
    .unwrap();
    let backend = Arc::new(FakeBackend::default());
    let core = CommandCore::new(
        ctx.clone() as Arc<dyn RuntimeContext>,
        scope as Arc<dyn ScopeCheck>,
        backend.clone() as Arc<dyn CommandBackend>,
    );

    let outcome = core.handle(A, prompt("cmd_1", CONV, 1, Some(3)), meta()).await;
    assert_eq!(rejected(&outcome), reject::UNVERIFIED_AFTER_RESTART);
    assert_eq!(backend.calls(), 0, "no automatic re-run");

    let InnerEvent::CommandRejected(e) = &outcome.response else {
        panic!("rejected");
    };
    assert!(!e.retryable, "the browser must not retry this by itself");

    // The answer is stable: a third delivery says the same thing rather than deciding to try.
    let again = core.handle(A, prompt("cmd_1", CONV, 1, Some(3)), meta()).await;
    assert_eq!(rejected(&again), reject::UNVERIFIED_AFTER_RESTART);
    assert_eq!(backend.calls(), 0);
}

// ---------------------------------------------------------------------------
// §5 steps 8 and 9 — revision, generation, scope
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_command_built_against_an_older_revision_is_refused_and_told_the_current_one() {
    let h = harness();
    h.conversation(A, CONV, 7, 1);

    let outcome = h.core.handle(A, prompt("cmd_1", CONV, 1, Some(6)), meta()).await;
    assert_eq!(rejected(&outcome), reject::REVISION_CONFLICT);
    let InnerEvent::CommandRejected(e) = &outcome.response else {
        panic!("rejected");
    };
    assert_eq!(e.current_revision, Some(7), "§3.3 — the browser re-reads from here");
    assert!(e.retryable);
    assert_eq!(h.backend.calls(), 0);

    // §3.3 — a retry has to use a **new** command id; the old one replays the refusal.
    let replay = h.core.handle(A, prompt("cmd_1", CONV, 1, Some(7)), meta()).await;
    assert_eq!(rejected(&replay), reject::REVISION_CONFLICT);

    let fresh = h.core.handle(A, prompt("cmd_2", CONV, 1, Some(7)), meta()).await;
    assert!(fresh.rejected_code().is_none(), "the corrected retry runs");
    assert_eq!(h.backend.ran(), vec!["cmd_2"]);
}

#[tokio::test]
async fn a_command_addressed_to_a_finished_execution_generation_is_stale() {
    let h = harness();
    h.conversation(A, CONV, 4, 3);

    let outcome = h.core.handle(A, prompt("cmd_1", CONV, 2, Some(4)), meta()).await;
    assert_eq!(rejected(&outcome), reject::STALE_GENERATION);
    assert_eq!(h.backend.calls(), 0);

    // The same command against the current generation runs.
    let ok = h.core.handle(A, prompt("cmd_2", CONV, 3, Some(4)), meta()).await;
    assert!(ok.rejected_code().is_none());
}

/// D8 — "다른 서버의 대화·워크스페이스 ID 는 404". Here: the same conversation id, delivered on the
/// other server's session, is refused as out of scope rather than acted on or reported as missing.
#[tokio::test]
async fn one_servers_conversation_id_is_out_of_scope_on_another_server() {
    let h = harness();
    h.conversation(A, CONV, 3, 1);

    let outcome = h.core.handle(B, prompt("cmd_1", CONV, 1, Some(3)), meta()).await;
    assert_eq!(rejected(&outcome), reject::SCOPE);
    assert_eq!(h.backend.calls(), 0);

    // Deployment B's own conversation with the *same id* is a different conversation and works.
    h.conversation(B, CONV, 0, 1);
    let ok = h.core.handle(B, prompt("cmd_2", CONV, 1, Some(0)), meta()).await;
    assert!(ok.rejected_code().is_none());
    // A's transcript is untouched: not only did B's command not run, it left no trace in the
    // conversation it named. An approved browser must not be able to write rows into a partition
    // it has no claim on.
    let (a, _) = h.core.events().snapshot(A, CONV, 50).unwrap();
    assert!(a.recent.is_empty(), "{:?}", a.recent);
    // B's own conversation has only its own two events — the refused `cmd_1` is not among them.
    let (b, _) = h.core.events().snapshot(B, CONV, 50).unwrap();
    assert_eq!(
        b.recent.iter().map(|e| e.kind.as_str()).collect::<Vec<_>>(),
        vec!["command.accepted", "command.completed"]
    );
}

#[tokio::test]
async fn a_browser_key_this_server_never_approved_gets_the_same_refusal() {
    let h = harness();
    h.conversation(A, CONV, 3, 1);

    let stranger = CommandMeta {
        browser_key_id: "brw_neverApproved_______".into(),
        device_id: DEVICE.into(),
        account_user_id: "u_alice".into(),
        local: false,
    };
    let outcome = h.core.handle(A, prompt("cmd_1", CONV, 1, Some(3)), stranger).await;
    assert_eq!(
        rejected(&outcome),
        reject::SCOPE,
        "one code for every ownership failure — telling them apart is a probe"
    );
    assert_eq!(h.backend.calls(), 0);
}

// ---------------------------------------------------------------------------
// Design §8 — "턴 중단·세션 종료는 대기 메시지보다 우선한다"
// ---------------------------------------------------------------------------

#[tokio::test]
async fn an_interrupt_jumps_the_queue_and_the_prompt_waiting_behind_it_never_runs() {
    let h = Arc::new(harness());
    h.conversation(A, CONV, 0, 1);

    // The first prompt is held inside the backend, so it owns the lane.
    h.backend.hold("cmd_running");
    let running = {
        let h = Arc::clone(&h);
        tokio::spawn(async move {
            h.core
                .handle(A, prompt("cmd_running", CONV, 1, None), meta())
                .await
        })
    };
    tokio::time::sleep(Duration::from_millis(20)).await;

    // The second queues behind it.
    let queued = {
        let h = Arc::clone(&h);
        tokio::spawn(async move {
            h.core
                .handle(A, prompt("cmd_queued", CONV, 1, None), meta())
                .await
        })
    };
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(h.backend.calls(), 0, "nothing has run yet");

    // The interrupt does not wait for either.
    let interrupt = InnerCommand::ConversationInterrupt(ConversationInterrupt {
        command_id: "cmd_interrupt".parse().unwrap(),
        client_request_id: "req_interrupt".parse().unwrap(),
        conversation_id: CONV.parse().unwrap(),
        generation: 1,
        issued_at_ms: 1_789_000_009_000,
        expected_revision: None,
        turn_id: "turn_mdsi2P_sA4ZrpT79sGWunw".parse().unwrap(),
        reason: "user_requested".into(),
    });
    let stopped = tokio::time::timeout(Duration::from_millis(500), h.core.handle(A, interrupt, meta()))
        .await
        .expect("an interrupt must not wait for the turn it is interrupting");
    assert!(stopped.rejected_code().is_none());
    assert_eq!(h.backend.ran(), vec!["cmd_interrupt"]);

    // The queued prompt comes back refused, without ever reaching the backend.
    let queued = tokio::time::timeout(Duration::from_millis(500), queued)
        .await
        .expect("the cancelled prompt returns promptly")
        .expect("join");
    assert_eq!(rejected(&queued), reject::PREEMPTED);

    h.backend.release("cmd_running");
    let running = running.await.expect("join");
    assert!(running.rejected_code().is_none());

    assert_eq!(
        h.backend.ran(),
        vec!["cmd_interrupt", "cmd_running"],
        "the waiting message never ran"
    );
}

#[tokio::test]
async fn two_conversations_of_one_server_do_not_block_each_other() {
    let h = Arc::new(harness());
    h.conversation(A, CONV, 0, 1);
    h.conversation(A, "conv_PGEkVCVXA1oHAU3OEULtmA", 0, 1);

    h.backend.hold("cmd_slow");
    let slow = {
        let h = Arc::clone(&h);
        tokio::spawn(async move {
            h.core.handle(A, prompt("cmd_slow", CONV, 1, None), meta()).await
        })
    };
    tokio::time::sleep(Duration::from_millis(20)).await;

    let quick = tokio::time::timeout(
        Duration::from_millis(500),
        h.core
            .handle(A, prompt("cmd_quick", "conv_PGEkVCVXA1oHAU3OEULtmA", 1, None), meta()),
    )
    .await
    .expect("the other conversation must not be held up");
    assert!(quick.rejected_code().is_none());

    h.backend.release("cmd_slow");
    assert!(slow.await.expect("join").rejected_code().is_none());
    assert_eq!(h.core.lanes().len(), 2, "one lane per conversation");
}

// ---------------------------------------------------------------------------
// §4.3 — the sequence, the snapshot and the cursor
// ---------------------------------------------------------------------------

#[tokio::test]
async fn every_outcome_is_recorded_with_a_gapless_sequence_and_the_cursor_leaves_no_hole() {
    let h = harness();
    h.conversation(A, CONV, 0, 1);

    // A mix of accepted, completed and rejected, so the numbering is checked across all three.
    h.core.handle(A, prompt("cmd_1", CONV, 1, Some(0)), meta()).await;
    h.core.handle(A, prompt("cmd_2", CONV, 1, Some(99)), meta()).await; // revision conflict
    let set_model = InnerCommand::ConversationSetModel(ConversationSetModel {
        command_id: "cmd_3".parse().unwrap(),
        client_request_id: "req_3".parse().unwrap(),
        conversation_id: CONV.parse().unwrap(),
        generation: 1,
        issued_at_ms: 1,
        expected_revision: Some(1),
        model: "claude-sonnet-4-6".into(),
    });
    h.core.handle(A, set_model, meta()).await;

    let all = h
        .core
        .events()
        .events_after(A, CONV, 1, CURSOR_START)
        .expect("read events");
    let seqs: Vec<u64> = all.iter().map(|e| e.seq).collect();
    assert_eq!(seqs, (0..seqs.len() as u64).collect::<Vec<_>>(), "no gaps, from 0");
    assert_eq!(
        all.iter().map(|e| e.kind.as_str()).collect::<Vec<_>>(),
        vec![
            "command.accepted",
            "command.completed",
            "command.rejected",
            "command.accepted",
            "command.completed",
        ]
    );
    // §4.1 — the number in the row is the number inside the payload.
    for event in &all {
        assert_eq!(event.payload["seq"].as_u64(), Some(event.seq));
    }

    // Design §8 — read the snapshot and the cursor together, then subscribe from the cursor.
    let (snapshot, cursor) = h.core.events().snapshot(A, CONV, 2).expect("snapshot");
    assert_eq!(snapshot.recent.len(), 2);
    assert_eq!(cursor, snapshot.recent.last().unwrap().seq as i64);
    assert_eq!(snapshot.truncated_before_seq, Some(3));

    h.core.handle(A, prompt("cmd_4", CONV, 1, None), meta()).await;
    let after = h
        .core
        .events()
        .events_after(A, CONV, snapshot.generation, cursor)
        .expect("read after cursor");

    let seen: Vec<u64> = snapshot
        .recent
        .iter()
        .chain(after.iter())
        .map(|e| e.seq)
        .collect();
    let mut sorted = seen.clone();
    sorted.dedup();
    assert_eq!(sorted, seen, "nothing is delivered twice");
    assert_eq!(
        seen,
        (3..=6).collect::<Vec<u64>>(),
        "snapshot ∪ after is contiguous — no event fell between the two reads"
    );
}

#[tokio::test]
async fn starting_a_conversation_registers_it_and_numbers_its_events_from_zero() {
    let h = harness();

    let start = InnerCommand::ConversationStart(ConversationStart {
        command_id: "cmd_start".parse().unwrap(),
        client_request_id: "req_start".parse().unwrap(),
        conversation_id: CONV.parse().unwrap(),
        generation: 1,
        issued_at_ms: 1_789_000_000_000,
        expected_revision: None,
        workspace_id: Some("wks_Dv9-WBNZPiULBKiZyhDXkQ".parse().unwrap()),
        runner_id: "rnr_8_YKxGubwT9Py97i4qTakQ".parse().unwrap(),
        model: "claude-opus-5".into(),
        mode: "plan".into(),
        title: Some("DEV-1284 로그인 만료 처리".into()),
        context: None,
        instructions: None,
    });
    let outcome = h.core.handle(A, start, meta()).await;
    assert!(outcome.rejected_code().is_none(), "{:?}", outcome.response);

    // The conversation is now this server's, so the next command passes step 9 and step 8.
    let (snapshot, _) = h.core.events().snapshot(A, CONV, 50).expect("snapshot");
    // Plan P3 §1.7: the run path is chosen from the runner; one this app does not know takes the
    // resident path, whose start then refuses it.
    assert_eq!(snapshot.kind, "resident");
    // v2: `conversation.start` names no project, so the row carries none.
    assert_eq!(snapshot.project_id, None);
    assert_eq!(snapshot.generation, 1);

    let follow_up = h
        .core
        .handle(A, prompt("cmd_1", CONV, 1, Some(snapshot.revision)), meta())
        .await;
    assert!(follow_up.rejected_code().is_none(), "{:?}", follow_up.response);
    assert_eq!(h.backend.ran(), vec!["cmd_start", "cmd_1"]);
}

// ---------------------------------------------------------------------------
// Design §8 — "출력 저장 공간이 부족하면 중단 후 알린다"
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_full_outbox_stops_new_turns_on_that_server_only_and_an_ack_lets_them_start_again() {
    // The ceiling is sized so one envelope fits and two do not; the sealed form adds a 12-byte
    // nonce and a 16-byte tag to each.
    let h = harness_with_outbox_cap(200);
    h.conversation(A, CONV, 0, 1);
    h.conversation(B, CONV, 0, 1);

    h.core.outbox().enqueue(A, &[1u8; 128]).expect("first fits");
    assert!(h.core.outbox().enqueue(A, &[2u8; 128]).is_err(), "the ceiling holds");
    assert!(!h.core.outbox().admits_new_turns(A));

    let refused = h.core.handle(A, prompt("cmd_1", CONV, 1, Some(0)), meta()).await;
    assert_eq!(rejected(&refused), reject::STORAGE_FULL);
    assert_eq!(h.backend.calls(), 0, "no new turn is started");

    // D8 — the other server is unaffected.
    let other = h.core.handle(B, prompt("cmd_2", CONV, 1, Some(0)), meta()).await;
    assert!(other.rejected_code().is_none(), "{:?}", other.response);

    // The server confirms what it has; the backlog is trimmed and A takes work again.
    let left = h.core.outbox().ack(A, 0).expect("ack");
    assert_eq!(left, 0);
    assert_eq!(h.core.outbox().pending_bytes(A).unwrap(), 0);
    assert!(h.core.outbox().admits_new_turns(A));

    let resumed = h.core.handle(A, prompt("cmd_3", CONV, 1, None), meta()).await;
    assert!(resumed.rejected_code().is_none(), "{:?}", resumed.response);
    assert_eq!(h.backend.ran(), vec!["cmd_2", "cmd_3"]);
}

#[tokio::test]
async fn an_ack_trims_the_queue_without_restarting_its_counter() {
    let h = harness();

    for i in 0u8..4 {
        assert_eq!(h.core.outbox().enqueue(A, &[i; 64]).unwrap(), i as i64);
    }
    assert_eq!(h.core.outbox().ack(A, 1).unwrap(), 2);

    let left = h.core.outbox().pending(A, CURSOR_START).unwrap();
    assert_eq!(left.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![2, 3]);
    assert_eq!(left[0].bytes, vec![2u8; 64], "the sealed bytes come back intact");

    // A server that has already seen 2 asks for what is after it.
    let tail = h.core.outbox().pending(A, 2).unwrap();
    assert_eq!(tail.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![3]);

    // The counter keeps going even once everything is acknowledged, so a server's stored cursor
    // never points past an envelope it has not seen.
    h.core.outbox().ack(A, 3).unwrap();
    assert_eq!(h.core.outbox().enqueue(A, &[9u8; 8]).unwrap(), 4);
}

// ---------------------------------------------------------------------------
// The loopback hook — a real sealed frame, through `transport::envelope`
// ---------------------------------------------------------------------------

/// The transport half of the ticket: a decoded command frame goes through the core and the response
/// carries the outcome, rather than the `command.accepted { duplicate: true }` stub this replaced.
///
/// A real [`Frame`] rather than a hand-made plaintext, because the property under test is the
/// *ordering* — §5 runs de-duplication (step 5) inside `verify_and_open`, before the AEAD (step 6),
/// so the pair is already reserved by the time the core sees the command. A test that called the
/// core directly would never exercise that seam.
#[tokio::test]
async fn a_sealed_frame_runs_through_the_core_and_a_resend_replays_the_record() {
    use p256::ecdsa::SigningKey;
    use p256::SecretKey;
    use rand_core::OsRng;
    use simple_issue_tracker_relay_lib::crypto::envelope::EnvelopeHeader;
    use simple_issue_tracker_relay_lib::crypto::frame::seal_command;
    use simple_issue_tracker_relay_lib::crypto::identity::CommandBinding;
    use simple_issue_tracker_relay_lib::crypto::session::{
        derive_session_keys, Direction, HandshakeContext,
    };
    use simple_issue_tracker_relay_lib::crypto::PROTOCOL_VERSION;
    use simple_issue_tracker_relay_lib::transport::envelope;
    use simple_issue_tracker_relay_lib::transport::Session;

    let h = harness();
    h.conversation(A, CONV, 3, 1);

    let device = SecretKey::random(&mut OsRng);
    let browser = SecretKey::random(&mut OsRng);
    let context = HandshakeContext {
        deployment_id: A,
        device_public: &device.public_key(),
        browser_public: &browser.public_key(),
        pairing_id: "pair_eBDSuDrJ2V6vMAmsykyHJg",
        key_generation: 0,
    };
    let keys = derive_session_keys(&browser, &device.public_key(), &context).expect("derive");
    let signing = SigningKey::from(&browser);
    let session = Session {
        id: "ses_test".into(),
        deployment_id: A.into(),
        browser_key_id: BROWSER.into(),
        device_id: DEVICE.into(),
        account_user_id: "u_alice".into(),
        key_generation: 0,
        browser_identity: *signing.verifying_key(),
        keys,
    };

    let now = 1_789_000_000_000u64;
    let expires_at_ms = now + 30_000;
    let header = EnvelopeHeader {
        protocol_version: PROTOCOL_VERSION,
        deployment_id: A.into(),
        key_generation: 0,
        sender_id: BROWSER.into(),
        target_id: DEVICE.into(),
        conversation_id: CONV.into(),
        seq: 1,
        expires_at_ms,
        direction: Direction::BrowserToDevice,
    };
    let binding = CommandBinding {
        deployment_id: A.into(),
        command_id: "cmd_zGXqvyeSkOnjFVYyQRmpxw".into(),
        // Must equal the plaintext's, or §5 step 7's cross-check refuses the frame before the core
        // ever sees it — which is the check that stops a relay re-addressing a signed command.
        client_request_id: "req_cmd_zGXqvyeSkOnjFVYyQRmpxw".into(),
        conversation_id: CONV.into(),
        target_device_id: DEVICE.into(),
        generation: 1,
        seq: 1,
        expires_at_ms,
    };
    let inner = serde_json::to_vec(&prompt("cmd_zGXqvyeSkOnjFVYyQRmpxw", CONV, 1, Some(3)))
        .expect("inner");
    let frame = seal_command(&header, &binding, &session.keys.browser_to_device, &signing, &inner)
        .expect("seal");

    let first = envelope::run_command(
        &frame,
        &session,
        now,
        &h.core,
        envelope::PathExpectation::default(),
    )
        .await
        .expect("the frame opens");
    assert_eq!(first["type"], "command.completed", "{first}");
    assert_eq!(first["result"]["ran"], "cmd_zGXqvyeSkOnjFVYyQRmpxw");
    assert_eq!(h.backend.calls(), 1);

    // The identical bytes again — the transport's own `seq` replay check is upstream of this, so
    // what is exercised here is §3.4: same `(deploymentId, commandId)`, recorded result, no re-run.
    let second = envelope::run_command(
        &frame,
        &session,
        now,
        &h.core,
        envelope::PathExpectation::default(),
    )
        .await
        .expect("a resend is answered, not refused");
    assert_eq!(second, first, "§3.4 — 기록된 결과를 그대로 돌려준다");
    assert_eq!(h.backend.calls(), 1, "the CLI is still told once");
}
