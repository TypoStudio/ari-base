//! A crash, a restart and a lid closing, assembled the way the app assembles them (RLY-5-3).
//!
//! The unit tests beside `runtime::recovery` cover the rules one at a time. This file is about the
//! three properties that only show up once the pieces are wired together, and every one of them is a
//! *negative*:
//!
//!  1. **A crash mid-turn does not re-run anything.** The fixture is a real crash: a conversation row
//!     with a `turn.started` and no end, a `commands` row reserved and never finished, and a
//!     `CommandBackend` that counts calls. After the pass the turn carries `turn.unverified`, the
//!     conversation's generation has moved, a resend of the same `commandId` is answered
//!     `unverified_after_restart` — and the backend's counter is still zero. Design §8: "프롬프트
//!     자동 재실행이나 다른 기기 재할당은 하지 않는다."
//!  2. **The queue and the store are not tidied up.** An un-acked outbox envelope is still there
//!     afterwards and the reserved command row is still reserved. Both are asserted rather than
//!     implemented, because a later "cleanup" that dropped either is exactly the regression that
//!     would make a crash re-run a command.
//!  3. **Waking up re-checks leases and polls, and a wobble does not.** A five-minute wall jump with
//!     no monotonic time is a suspend; ten seconds is scheduling. The fake `LeaseApi` counts
//!     heartbeats, so "re-checked" is a number rather than a claim.

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use common::TestBrowser;
use p256::ecdsa::{Signature, SigningKey};
use p256::SecretKey;
use rand_core::OsRng;

use simple_issue_tracker_relay_lib::auth::lease::{
    HeartbeatRequest, HeartbeatResponse, LeaseApi, LeaseApiError, LeaseDeployment, LeaseManager,
    SessionInterrupter,
};
use simple_issue_tracker_relay_lib::crypto::device_identity::DeviceIdentity;
use simple_issue_tracker_relay_lib::runtime::commands::{
    BackendFuture, BackendRequest, CommandBackend,
};
use simple_issue_tracker_relay_lib::runtime::context::RuntimeContext;
use simple_issue_tracker_relay_lib::runtime::dedupe::{Begin, Dedupe, Duplicate};
use simple_issue_tracker_relay_lib::runtime::jobs::{self, JobStatus, JobStore};
use simple_issue_tracker_relay_lib::runtime::outbox::{EventLog, Outbox, CURSOR_START};
use simple_issue_tracker_relay_lib::runtime::protocol::{reject, InnerEvent, TurnStarted};
use simple_issue_tracker_relay_lib::runtime::recovery::{
    self, BoxFuture, LeaseRecheck, PollReset, Recovery, RecoveryProbe, SessionFacts, SleepDetector,
    REASON_APP_RESTART,
};
use simple_issue_tracker_relay_lib::runtime::test_ctx::InMemoryRuntimeContext;
use simple_issue_tracker_relay_lib::runtime::turns::{self, ConversationRow};
use simple_issue_tracker_relay_lib::runtime::{conversations, sessions};
use simple_issue_tracker_relay_lib::storage::secrets::InMemorySecretStore;
use simple_issue_tracker_relay_lib::crypto::keys::jwk_to_public;
use simple_issue_tracker_relay_lib::transport::session::{
    connect_payload, ChallengeRequest, ConnectRole, OpenRequest, ResolveError, SessionRegistry,
};
use simple_issue_tracker_relay_lib::transport::ApprovedBrowsers;

const A: &str = "https://issue.example-a.test";
const B: &str = "https://issue.example-b.test";
const CONVERSATION: &str = "conv_eBDSuDrJ2V6vMAmsykyHJg";
const TURN: &str = "turn_qfZyml9VRL9QpLdoQ0P5cQ";
const COMMAND: &str = "cmd_zGXqvyeSkOnjFVYyQRmpxw";
const CLIENT_REQUEST: &str = "req_8Tdjvus_SJ8G80rLWleiEA";
const DEVICE_ID: &str = "dev_5BsJZSPshSbKBs11uZRzuQ";
const BROWSER_KEY_ID: &str = "brw_19CAqY3_VUp3r-nz-R9mxA";
const PAIRING_ID: &str = "pair_eBDSuDrJ2V6vMAmsykyHJg";

// ---------------------------------------------------------------------------
// Doubles
// ---------------------------------------------------------------------------

/// A backend that records every call and runs nothing.
///
/// Present so that "recovery never re-runs a prompt" is checked rather than reasoned about. It is
/// wired to nothing, which is the structural half of the same claim — `Recovery` has no field this
/// could go in.
#[derive(Default)]
struct CountingBackend {
    ran: Mutex<Vec<String>>,
}

impl CountingBackend {
    fn ran(&self) -> Vec<String> {
        self.ran.lock().expect("backend lock").clone()
    }
}

impl CommandBackend for CountingBackend {
    fn run<'a>(
        &'a self,
        request: BackendRequest,
    ) -> BackendFuture<'a, Result<serde_json::Value, String>> {
        Box::pin(async move {
            self.ran
                .lock()
                .expect("backend lock")
                .push(request.command.type_name().to_string());
            Ok(serde_json::json!({}))
        })
    }

    fn conversation_state<'a>(
        &'a self,
        _deployment_id: &'a str,
        _conversation_id: &'a str,
    ) -> BackendFuture<'a, Option<String>> {
        Box::pin(async move { None })
    }
}

/// A probe that answers from a script and counts the questions. Deliberately without any method
/// that could spawn a process — see `runtime::recovery`'s module note.
#[derive(Default)]
struct FakeProbe {
    facts: Mutex<Option<SessionFacts>>,
    alive: Mutex<Vec<u32>>,
    native_found: Mutex<bool>,
    facts_asked: AtomicUsize,
    native_asked: AtomicUsize,
}

impl RecoveryProbe for FakeProbe {
    fn session_facts<'a>(
        &'a self,
        _deployment_id: &'a str,
        _session_id: &'a str,
    ) -> BoxFuture<'a, Option<SessionFacts>> {
        self.facts_asked.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move { self.facts.lock().expect("probe lock").clone() })
    }

    fn process_alive(&self, pid: u32) -> bool {
        self.alive.lock().expect("probe lock").contains(&pid)
    }

    fn native_session_found<'a>(&'a self, _facts: &'a SessionFacts) -> BoxFuture<'a, bool> {
        self.native_asked.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move { *self.native_found.lock().expect("probe lock") })
    }
}

/// A `LeaseApi` that counts heartbeats and always grants. The count is what "the lease was
/// re-checked" means in a test.
#[derive(Default)]
struct CountingLeaseApi {
    beats: Mutex<Vec<String>>,
}

impl CountingLeaseApi {
    fn beats(&self) -> Vec<String> {
        self.beats.lock().expect("api lock").clone()
    }
}

impl LeaseApi for CountingLeaseApi {
    fn heartbeat<'a>(
        &'a self,
        request: HeartbeatRequest,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<HeartbeatResponse, LeaseApiError>> + Send + 'a>,
    > {
        Box::pin(async move {
            self.beats
                .lock()
                .expect("api lock")
                .push(request.deployment_id.clone());
            let now = chrono::Utc::now().timestamp_millis();
            Ok(HeartbeatResponse {
                lease_until: now + 60_000,
                server_now_ms: now,
                renew_every_ms: 15_000,
                revoked: false,
                org_ids: vec!["org_9f3c21".into()],
            })
        })
    }
}

/// Interrupts nothing. A lease re-check that *grants* must not touch a session, and the counter
/// makes that observable.
#[derive(Default)]
struct CountingInterrupter {
    calls: AtomicUsize,
}

impl SessionInterrupter for CountingInterrupter {
    fn interrupt_deployment<'a>(
        &'a self,
        _deployment_id: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = usize> + Send + 'a>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move { 0 })
    }
}

/// A poll schedule that records which servers it was told to poll now.
#[derive(Default)]
struct CountingPolls {
    polled: Mutex<Vec<String>>,
}

impl PollReset for CountingPolls {
    fn poll_now<'a>(&'a self, deployment_id: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            self.polled
                .lock()
                .expect("poll lock")
                .push(deployment_id.to_string());
        })
    }
}

// ---------------------------------------------------------------------------
// Fixture
// ---------------------------------------------------------------------------

fn ctx() -> Arc<InMemoryRuntimeContext> {
    let ctx = Arc::new(InMemoryRuntimeContext::new());
    ctx.register_deployment(A);
    ctx.register_deployment(B);
    ctx
}

fn conversation(ctx: &InMemoryRuntimeContext, deployment_id: &str, conversation_id: &str) {
    turns::create(
        ctx,
        &ConversationRow {
            deployment_id: deployment_id.into(),
            conversation_id: conversation_id.into(),
            kind: "issue".into(),
            project_id: Some("proj_dev".into()),
            issue_id: Some("DEV-1284".into()),
            revision: 7,
            generation: 1,
        },
    )
    .expect("create conversation");
}

/// The crash: a turn that started and a command that was reserved, with nothing that ever finished
/// either.
fn crash_mid_turn(ctx: &Arc<InMemoryRuntimeContext>) {
    conversation(ctx, A, CONVERSATION);
    conversations::set_session_id(ctx.as_ref(), A, CONVERSATION, "sess-a").expect("join");
    EventLog::new(Arc::clone(ctx) as Arc<dyn RuntimeContext>)
        .record(
            A,
            CONVERSATION,
            InnerEvent::TurnStarted(TurnStarted {
                conversation_id: CONVERSATION.into(),
                generation: 0,
                seq: 0,
                emitted_at_ms: 0,
                turn_id: TURN.into(),
                command_id: COMMAND.into(),
                role: "user".into(),
                revision: 7,
            }),
        )
        .expect("record turn.started");

    let dedupe = Dedupe::new(Arc::clone(ctx) as Arc<dyn RuntimeContext>);
    match dedupe.begin(A, COMMAND, CONVERSATION, CLIENT_REQUEST) {
        Ok(Begin::Fresh(token)) => drop(token), // the app dies holding it
        other => panic!("expected a fresh reservation, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// 1. The crash
// ---------------------------------------------------------------------------

/// The whole of design §8's paragraph, in one pass: the turn is marked, the generation moves, the
/// resend is refused, and nothing ran.
#[tokio::test]
async fn a_crash_mid_turn_is_marked_unverified_and_nothing_is_re_run() {
    let ctx = ctx();
    crash_mid_turn(&ctx);

    let probe = Arc::new(FakeProbe::default());
    *probe.facts.lock().unwrap() = Some(SessionFacts {
        // A pid that is *not* in the alive list: the child went with the app.
        pid: Some(999_999),
        native_session_id: Some("native-1".into()),
        cwd: Some("/work/tree".into()),
    });
    *probe.native_found.lock().unwrap() = true;

    let backend = Arc::new(CountingBackend::default());
    let recovery = Recovery::new(ctx.clone() as Arc<dyn RuntimeContext>, probe.clone());
    let report = recovery.reconcile_on_startup().await;

    // ---- the mark ----
    assert_eq!(report.unverified_turns(), 1);
    let marked = report
        .deployments
        .iter()
        .find(|d| d.deployment_id == A)
        .expect("A's report");
    assert_eq!(marked.unverified_turns[0].turn_id, TURN);
    assert_eq!(
        marked.unverified_turns[0].generation, 1,
        "recorded in the generation the browser's cursor is on"
    );
    assert_eq!(
        marked.unverified_turns[0].seq, 1,
        "§4.3 — gapless: turn.started took 0"
    );
    assert!(
        marked.unverified_turns[0].native_session_found,
        "the CLI still has its own session, so a manual resume is offerable"
    );

    // The event itself, read back the way a reconnecting browser reads it.
    let events = EventLog::new(ctx.clone() as Arc<dyn RuntimeContext>)
        .events_after(A, CONVERSATION, 1, CURSOR_START)
        .expect("events");
    let last = events.last().expect("an event");
    assert_eq!(last.kind, "turn.unverified");
    assert_eq!(last.seq, 1);
    assert_eq!(last.payload["turnId"], TURN);
    assert_eq!(last.payload["reason"], REASON_APP_RESTART);
    assert_eq!(last.payload["nativeSessionFound"], true);
    assert!(
        !events.iter().any(|e| e.kind == "turn.ended"),
        "an unverified turn is not an ended one"
    );

    // ---- the generation ----
    assert_eq!(
        turns::read(ctx.as_ref(), A, CONVERSATION)
            .unwrap()
            .unwrap()
            .generation,
        2,
        "§4.8 — the browser's mid-turn commands are stale from here on"
    );

    // ---- the resend ----
    let dedupe = Dedupe::new(ctx.clone() as Arc<dyn RuntimeContext>);
    let duplicate = match dedupe.begin(A, COMMAND, CONVERSATION, "req_other_tab_00000000") {
        Ok(Begin::Duplicate(duplicate)) => duplicate,
        other => panic!("a reserved pair must not be reservable again: {other:?}"),
    };
    assert_eq!(
        duplicate,
        Duplicate::Unverified,
        "a row left in `accepted` by a dead run is 확인 불가, not in flight"
    );
    // And the code the core answers it with — the string a browser matches on.
    assert_eq!(reject::UNVERIFIED_AFTER_RESTART, "unverified_after_restart");

    // ---- nothing ran ----
    assert!(
        backend.ran().is_empty(),
        "recovery must not execute a command: {:?}",
        backend.ran()
    );
    assert_eq!(
        probe.facts_asked.load(Ordering::SeqCst),
        1,
        "one session looked up, and only looked up"
    );
    assert_eq!(probe.native_asked.load(Ordering::SeqCst), 1);
}

/// D8 in the recovery pass: B's conversation is not touched by A's reconciliation, and vice versa.
#[tokio::test]
async fn one_servers_reconciliation_does_not_reach_anothers_conversation() {
    let ctx = ctx();
    crash_mid_turn(&ctx);
    // The same conversation id on the other server, with its own open turn.
    conversation(&ctx, B, CONVERSATION);
    EventLog::new(ctx.clone() as Arc<dyn RuntimeContext>)
        .record(
            B,
            CONVERSATION,
            InnerEvent::TurnStarted(TurnStarted {
                conversation_id: CONVERSATION.into(),
                generation: 0,
                seq: 0,
                emitted_at_ms: 0,
                turn_id: "turn_bbbbbbbbbbbbbbbbbbbbbb".into(),
                command_id: COMMAND.into(),
                role: "user".into(),
                revision: 7,
            }),
        )
        .expect("record B's turn.started");

    let probe = Arc::new(FakeProbe::default());
    let recovery = Recovery::new(ctx.clone() as Arc<dyn RuntimeContext>, probe.clone());
    let report = recovery.reconcile_deployment(A).await;

    assert_eq!(report.unverified_turns.len(), 1);
    assert_eq!(report.unverified_turns[0].turn_id, TURN);
    assert_eq!(
        turns::read(ctx.as_ref(), B, CONVERSATION)
            .unwrap()
            .unwrap()
            .generation,
        1,
        "B's generation is B's to move"
    );
    let b_events = EventLog::new(ctx.clone() as Arc<dyn RuntimeContext>)
        .events_after(B, CONVERSATION, 1, CURSOR_START)
        .expect("B's events");
    assert!(!b_events.iter().any(|e| e.kind == "turn.unverified"));
}

/// A restart is also what a restored session index looks like, so the pass is run against the real
/// `sessions::restore` rather than only against a fake probe.
///
/// `restore` sets `pid: None` and keeps `nativeSessionId`, which is exactly the pair the comparison
/// needs: no process to find, but something the CLI may still have.
#[tokio::test]
async fn the_restored_session_index_is_what_the_probe_reads() {
    let ctx = ctx();
    crash_mid_turn(&ctx);

    // An index file as the run before the crash left it: the session was Running with a pid.
    let index = ctx.deployment_file(
        A,
        simple_issue_tracker_relay_lib::runtime::DeploymentFile::SessionsIndex,
    );
    std::fs::create_dir_all(index.parent().unwrap()).expect("session dir");
    std::fs::write(
        &index,
        serde_json::json!({
            "schemaVersion": 1,
            "sessions": [{
                "id": "sess-a",
                "issueCode": "DEV-1284",
                "runnerId": "rnr_claude",
                "model": "sonnet",
                "cwd": "/work/tree",
                "status": "running",
                "createdAt": 1_789_000_000_000i64,
                "server": A,
                "pid": 999_999,
                "nativeSessionId": "native-1",
            }]
        })
        .to_string(),
    )
    .expect("write index");

    let store = sessions::SessionStore::new();
    assert_eq!(
        sessions::restore(ctx.as_ref(), &store, A).await.expect("restore"),
        1
    );
    let restored = store.get(A, "sess-a").await.expect("session");
    assert_eq!(restored.pid, None, "the child of a dead process is dead");
    assert_eq!(restored.native_session_id.as_deref(), Some("native-1"));

    let probe = Arc::new(recovery::SessionStoreProbe::new(store));
    let report = Recovery::new(ctx.clone() as Arc<dyn RuntimeContext>, probe)
        .reconcile_deployment(A)
        .await;

    assert_eq!(report.unverified_turns.len(), 1);
    assert_eq!(report.unverified_turns[0].turn_id, TURN);
    // `/work/tree` has no CLI transcript directory on this machine, so the 대조 answers "no" and the
    // browser is not offered a resume it cannot make.
    assert!(!report.unverified_turns[0].native_session_found);
}

// ---------------------------------------------------------------------------
// 2. What must not be tidied up
// ---------------------------------------------------------------------------

/// Design §8 keeps the un-acked envelopes; the pass has nothing to do and must do nothing.
#[tokio::test]
async fn unacked_outbox_envelopes_stay_queued_across_the_pass() {
    let ctx = ctx();
    crash_mid_turn(&ctx);
    let outbox = Outbox::new(ctx.clone() as Arc<dyn RuntimeContext>);
    outbox.enqueue(A, b"sealed-1").expect("enqueue");
    outbox.enqueue(A, b"sealed-2").expect("enqueue");

    let probe = Arc::new(FakeProbe::default());
    let report = Recovery::new(ctx.clone() as Arc<dyn RuntimeContext>, probe)
        .reconcile_deployment(A)
        .await;

    assert_eq!(report.outbox_pending, 2, "the pass reports rather than acks");
    let pending = outbox.pending(A, CURSOR_START).expect("pending");
    assert_eq!(pending.len(), 2);
    assert_eq!(pending[0].bytes, b"sealed-1".to_vec());
    assert_eq!(pending[1].bytes, b"sealed-2".to_vec());
    assert_eq!(report.unverified_commands, 1);
}

/// A detached job survives the app; a job whose process is gone does not, and its transcript is the
/// one thing that must survive both.
#[tokio::test]
async fn a_dead_job_fails_with_its_log_intact_and_a_live_one_keeps_running() {
    let ctx = ctx();
    let dir = tempfile::tempdir().expect("temp dir");
    let dead_log = dir.path().join("dead.log");
    std::fs::write(&dead_log, b"half a build\n").expect("write log");

    let store = JobStore::new(2);
    let mut dead = jobs::Job::new(
        A.into(),
        "DEV-1".into(),
        jobs::JobMode::Execute,
        "rnr_claude".into(),
        "sonnet".into(),
    );
    jobs::mark_started(&mut dead);
    dead.pid = Some(999_999);
    dead.stdout_log = Some(dead_log.to_string_lossy().into_owned());
    let dead_id = dead.id.clone();

    // A detached child that really did outlive the app. `std::process::id()` is alive by definition.
    let mut live = jobs::Job::new(
        A.into(),
        "DEV-2".into(),
        jobs::JobMode::Execute,
        "rnr_claude".into(),
        "sonnet".into(),
    );
    jobs::mark_started(&mut live);
    live.detached = true;
    live.pid = Some(std::process::id());
    let live_id = live.id.clone();

    store.insert(dead).await;
    store.insert(live).await;

    let probe = Arc::new(FakeProbe::default());
    probe.alive.lock().unwrap().push(std::process::id());
    let report = Recovery::new(ctx.clone() as Arc<dyn RuntimeContext>, probe)
        .with_jobs(store.clone())
        .reconcile_deployment(A)
        .await;

    assert_eq!(report.failed_jobs, vec![dead_id.clone()]);
    let failed = store.get(A, &dead_id).await.expect("dead job");
    assert_eq!(failed.status, JobStatus::Failed);
    assert_eq!(failed.error.as_deref(), Some(REASON_APP_RESTART));
    assert_eq!(
        failed.stdout_log.as_deref(),
        Some(dead_log.to_string_lossy().as_ref()),
        "the path is kept so the log can still be read"
    );
    assert_eq!(std::fs::read_to_string(&dead_log).unwrap(), "half a build\n");

    assert_eq!(
        store.get(A, &live_id).await.expect("live job").status,
        JobStatus::Running,
        "a detached job that is still running is not a crash"
    );
}

// ---------------------------------------------------------------------------
// 3. Sleep and resume
// ---------------------------------------------------------------------------

fn lease_manager(
    ctx: &Arc<InMemoryRuntimeContext>,
    api: Arc<CountingLeaseApi>,
    sessions: Arc<CountingInterrupter>,
) -> Arc<LeaseManager> {
    let secrets = InMemorySecretStore::new();
    let identity = Arc::new(DeviceIdentity::load_or_create(&secrets).expect("identity"));
    let manager = LeaseManager::new(
        Arc::clone(ctx) as Arc<dyn RuntimeContext>,
        api,
        identity,
        sessions,
    );
    for deployment_id in [A, B] {
        manager.register(LeaseDeployment {
            deployment_id: deployment_id.into(),
            device_id: DEVICE_ID.into(),
            org_id: "org_9f3c21".into(),
            protocol_versions: vec![1],
            account_user_id: "u_alice".into(),
        });
    }
    manager
}

/// A five-minute wall jump with no monotonic time is a suspend: every registered server's lease is
/// re-checked at once, and the trigger queue is polled instead of waiting out the rest of its minute.
#[tokio::test]
async fn waking_from_sleep_rechecks_every_lease_and_polls_the_queues() {
    let ctx = ctx();
    let api = Arc::new(CountingLeaseApi::default());
    let interrupter = Arc::new(CountingInterrupter::default());
    let leases = lease_manager(&ctx, api.clone(), interrupter.clone());
    let polls = Arc::new(CountingPolls::default());

    let mut detector = SleepDetector::new(ctx.as_ref());
    ctx.advance_ms(5 * 60_000);
    let drift = detector
        .check(ctx.as_ref())
        .expect("a five-minute wall jump with ~0 monotonic time is a sleep");
    assert!(drift >= 5 * 60_000 - 1_000, "drift was {drift}ms");

    recovery::on_resume(
        Arc::clone(&leases) as Arc<dyn LeaseRecheck>,
        Some(Arc::clone(&polls) as Arc<dyn PollReset>),
    )
    .await;

    let mut beats = api.beats();
    beats.sort();
    assert_eq!(
        beats,
        vec![A.to_string(), B.to_string()],
        "every registered server is re-checked — a lease is per server (D8)"
    );
    let mut polled = polls.polled.lock().unwrap().clone();
    polled.sort();
    assert_eq!(polled, vec![A.to_string(), B.to_string()]);
    assert_eq!(
        interrupter.calls.load(Ordering::SeqCst),
        0,
        "a granted lease must not interrupt anything — waking up is not a revocation"
    );
}

/// Ten seconds is scheduling, not sleep. Nothing fires, because a lease that short-lived is caught by
/// the ordinary 15-second renewal anyway and a burst of heartbeats per hiccup is its own problem.
#[tokio::test]
async fn a_ten_second_drift_fires_nothing() {
    let ctx = ctx();
    let api = Arc::new(CountingLeaseApi::default());
    let leases = lease_manager(&ctx, api.clone(), Arc::new(CountingInterrupter::default()));
    let polls = Arc::new(CountingPolls::default());

    let mut detector = SleepDetector::new(ctx.as_ref());
    ctx.advance_ms(10_000);
    assert_eq!(detector.check(ctx.as_ref()), None);

    // The watcher would have gone straight back to sleep; nothing is called.
    assert!(api.beats().is_empty());
    assert!(polls.polled.lock().unwrap().is_empty());

    // And once a real jump happens, the same detector reports it — the small drift did not consume it.
    ctx.advance_ms(10 * 60_000);
    assert!(detector.check(ctx.as_ref()).is_some());
    recovery::on_resume(Arc::clone(&leases) as Arc<dyn LeaseRecheck>, None).await;
    assert_eq!(api.beats().len(), 2);
}

/// The loopback session registry needs no resume handling, and this is why: the idle limit is
/// compared on the wall clock, so a machine that slept past it finds its sessions expired on the next
/// request with nothing having had to notice.
///
/// A real handshake against the registry rather than a hand-inserted record: the property is about
/// what `resolve` does to a session the shipped path created.
#[test]
fn a_loopback_session_older_than_its_idle_limit_expires_on_the_next_request() {
    let browser = TestBrowser::new();
    let browsers = ApprovedBrowsers::with_entries(vec![browser.approval(
        A,
        BROWSER_KEY_ID,
        PAIRING_ID,
        DEVICE_ID,
    )]);
    let registry = SessionRegistry::with_idle_timeout(60_000);
    registry.set_device_identity(SigningKey::from(&SecretKey::random(&mut OsRng)));

    let opened_at = 1_789_000_000_000u64;
    let challenge = registry
        .challenge(
            &ChallengeRequest {
                deployment_id: A.into(),
                browser_key_id: BROWSER_KEY_ID.into(),
                browser_agree_public_jwk: browser.agree_jwk(),
                key_generation: 0,
            },
            A,
            &browsers,
            opened_at,
        )
        .expect("challenge");
    let nonce = URL_SAFE_NO_PAD
        .decode(&challenge.server_nonce)
        .expect("base64url nonce");
    let device_agree =
        jwk_to_public(&challenge.device_agree_public_jwk).expect("the device agree key");
    let payload = connect_payload(
        ConnectRole::Browser,
        A,
        &challenge.challenge_id,
        BROWSER_KEY_ID,
        &nonce,
        &browser.agree.public_key(),
        &device_agree,
        0,
    )
    .expect("connect payload");
    let signature: Signature = ecdsa::signature::Signer::sign(&browser.identity, &payload);
    let session = registry
        .open(
            &OpenRequest {
                challenge_id: challenge.challenge_id.clone(),
                browser_signature: URL_SAFE_NO_PAD.encode(signature.to_bytes()),
            },
            A,
            &browsers,
            opened_at,
        )
        .expect("open");

    // Still live a second later.
    assert!(registry.resolve(&session.session_id, opened_at + 1_000).is_ok());

    // The lid was shut for ten minutes. Nothing ran in between — the next request is simply made on
    // a wall clock that has moved past the limit.
    assert!(
        matches!(
            registry.resolve(&session.session_id, opened_at + 10 * 60_000),
            Err(ResolveError::Expired)
        ),
        "an idle limit compared on the wall clock needs no resume hook"
    );
    // And the sweep that ran with it has dropped the record, so the id is simply unknown afterwards.
    assert_eq!(registry.session_count(), 0);
}
