//! Permission leases end to end (RLY-2-11).
//!
//! Four properties carry the ticket, and each one is a way an agent could otherwise keep running
//! after it should have stopped:
//!
//!  1. a lease that keeps being renewed stays active, and nothing is interrupted;
//!  2. a definite refusal — revoked, or the owner's org access gone — stops work *now*;
//!  3. silence does not: new work is refused, running work is left alone until the lease expires;
//!  4. the lease is compared on the **wall** clock, so a machine that slept through its window
//!     finds it expired rather than finding it extended by however long the lid was shut.
//!
//! (4) is the one that needs a controllable clock, which is why this file builds its own
//! `RuntimeContext` — the crate's `InMemoryRuntimeContext` is `#[cfg(test)]` and has no settable
//! `now_ms`. Everything else about the context here is the real thing, including `emit`.
//!
//! The last test is the contract with the API: the three vectors in
//! `desktop/protocol/fixtures/devauth/` are built here and verified in `api/test/relayLease.test.js`,
//! so the two implementations of the signed header are pinned to each other rather than to two
//! readings of the ticket.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use simple_issue_tracker_relay_lib::auth::lease::{
    self, HeartbeatRequest, HeartbeatResponse, LeaseApi, LeaseApiError, LeaseDeployment,
    LeaseManager, LeaseState, SessionInterrupter, SAFETY_MARGIN_MS,
};
use simple_issue_tracker_relay_lib::auth::LeaseGate;
use simple_issue_tracker_relay_lib::crypto::device_identity::DeviceIdentity;
use simple_issue_tracker_relay_lib::crypto::keys::{b64, public_to_jwk, unb64};
use simple_issue_tracker_relay_lib::runtime::context::{
    app_file_path, deployment_file_path, lock_storage, AppFile, DeploymentFile, RuntimeContext,
    RuntimeError, SharedStorageSlot, StorageRef,
};
use simple_issue_tracker_relay_lib::runtime::events::{EventFilter, EventSink, RuntimeEvent};
use simple_issue_tracker_relay_lib::runtime::native::{NativeConfirm, NativeDecision, NativeUi};
use simple_issue_tracker_relay_lib::storage::secrets::{
    InMemorySecretStore, SecretScope, SecretStore, NAME_DEVICE_IDENTITY,
};

const A: &str = "https://issue.example-a.test";
const B: &str = "http://localhost:5173";
const DEVICE_A: &str = "dev_5BsJZSPshSbKBs11uZRzuQ";
const DEVICE_B: &str = "dev_zGXqvyeSkOnjFVYyQRmpxw";
const ORG: &str = "org_a";
const LEASE_MS: i64 = 60_000;

// ---------------------------------------------------------------------------
// A context whose wall clock the test moves
// ---------------------------------------------------------------------------

struct TestContext {
    dir: tempfile::TempDir,
    secrets: InMemorySecretStore,
    storage: SharedStorageSlot,
    events: EventSink,
    ui: RefusingUi,
    now_ms: AtomicU64,
    recorder: Mutex<tokio::sync::mpsc::UnboundedReceiver<RuntimeEvent>>,
}

impl TestContext {
    fn new(now_ms: u64) -> Arc<TestContext> {
        let events = EventSink::new();
        let recorder = Mutex::new(events.subscribe(EventFilter::All));
        Arc::new(TestContext {
            dir: tempfile::tempdir().expect("temp dir"),
            secrets: InMemorySecretStore::new(),
            // No store: every event this ticket emits is `Deployment`-scoped, which `emit` fans out
            // without recording. A test that needed one would be testing the event log, not leases.
            storage: Arc::new(Mutex::new(None)),
            events,
            ui: RefusingUi,
            now_ms: AtomicU64::new(now_ms),
            recorder,
        })
    }

    /// Moves the wall clock. The monotonic clock is untouched — which is the whole point of the
    /// two-clock test.
    fn set_now_ms(&self, now_ms: u64) {
        self.now_ms.store(now_ms, Ordering::SeqCst);
    }

    fn drain(&self) -> Vec<RuntimeEvent> {
        let mut rx = self.recorder.lock().expect("recorder lock");
        let mut out = Vec::new();
        while let Ok(event) = rx.try_recv() {
            out.push(event);
        }
        out
    }
}

impl RuntimeContext for TestContext {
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
        &self.secrets
    }
    fn storage(&self) -> Result<StorageRef<'_>, RuntimeError> {
        lock_storage(&self.storage)
    }
    fn ui(&self) -> &dyn NativeUi {
        &self.ui
    }
    fn now_ms(&self) -> u64 {
        self.now_ms.load(Ordering::SeqCst)
    }
}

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
// A server that answers whatever the test last told it to
// ---------------------------------------------------------------------------

struct FakeApi {
    /// `deploymentId -> the next answer`. Per server, because half these tests are about one
    /// server failing while another does not (D8).
    answers: Mutex<std::collections::HashMap<String, Result<HeartbeatResponse, LeaseApiError>>>,
    calls: Mutex<Vec<HeartbeatRequest>>,
}

impl FakeApi {
    fn new() -> Arc<FakeApi> {
        Arc::new(FakeApi {
            answers: Mutex::new(std::collections::HashMap::new()),
            calls: Mutex::new(Vec::new()),
        })
    }

    /// A lease of `LEASE_MS`, granted by a server whose clock reads exactly `server_now_ms`.
    fn grant(&self, deployment_id: &str, server_now_ms: i64) {
        self.answers.lock().expect("api lock").insert(
            deployment_id.to_string(),
            Ok(HeartbeatResponse {
                lease_until: server_now_ms + LEASE_MS,
                renew_every_ms: 15_000,
                server_now_ms,
                revoked: false,
                org_ids: vec![ORG.to_string()],
            }),
        );
    }

    fn refuse(&self, deployment_id: &str, error: LeaseApiError) {
        self.answers
            .lock()
            .expect("api lock")
            .insert(deployment_id.to_string(), Err(error));
    }

    fn calls(&self) -> Vec<HeartbeatRequest> {
        self.calls.lock().expect("api lock").clone()
    }
}

impl LeaseApi for FakeApi {
    fn heartbeat<'a>(
        &'a self,
        request: HeartbeatRequest,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<HeartbeatResponse, LeaseApiError>> + Send + 'a>,
    > {
        let answer = self
            .answers
            .lock()
            .expect("api lock")
            .get(&request.deployment_id)
            .cloned()
            .unwrap_or(Err(LeaseApiError::Unreachable("no answer queued".into())));
        self.calls.lock().expect("api lock").push(request);
        Box::pin(async move { answer })
    }
}

/// Records which servers were asked to stop, instead of killing processes.
#[derive(Default)]
struct FakeSessions {
    interrupted: Mutex<Vec<String>>,
}

impl FakeSessions {
    fn interrupted(&self) -> Vec<String> {
        self.interrupted.lock().expect("sessions lock").clone()
    }
}

impl SessionInterrupter for FakeSessions {
    fn interrupt_deployment<'a>(
        &'a self,
        deployment_id: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = usize> + Send + 'a>> {
        Box::pin(async move {
            self.interrupted
                .lock()
                .expect("sessions lock")
                .push(deployment_id.to_string());
            1
        })
    }
}

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

struct Harness {
    ctx: Arc<TestContext>,
    api: Arc<FakeApi>,
    sessions: Arc<FakeSessions>,
    leases: Arc<LeaseManager>,
}

fn harness(now_ms: u64) -> Harness {
    let ctx = TestContext::new(now_ms);
    let api = FakeApi::new();
    let sessions = Arc::new(FakeSessions::default());
    let identity = Arc::new(DeviceIdentity::load_or_create(ctx.secrets()).expect("identity"));
    let leases = LeaseManager::new(
        ctx.clone() as Arc<dyn RuntimeContext>,
        api.clone() as Arc<dyn LeaseApi>,
        identity,
        sessions.clone() as Arc<dyn SessionInterrupter>,
    );
    Harness {
        ctx,
        api,
        sessions,
        leases,
    }
}

fn deployment(deployment_id: &str, device_id: &str) -> LeaseDeployment {
    LeaseDeployment {
        deployment_id: deployment_id.to_string(),
        device_id: device_id.to_string(),
        org_id: ORG.to_string(),
        protocol_versions: vec![1],
        account_user_id: "u_alice".into(),
    }
}

/// Registers without starting a task, so the tests drive `renew_once`/`tick` themselves and no
/// assertion depends on a real fifteen seconds passing.
fn register(h: &Harness, deployment_id: &str, device_id: &str) {
    h.leases.register(deployment(deployment_id, device_id));
}

// ---------------------------------------------------------------------------
// 1. renewal
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_renewed_lease_stays_active_and_nothing_is_interrupted() {
    let h = harness(1_789_000_000_000);
    register(&h, A, DEVICE_A);
    h.api.grant(A, 1_789_000_000_000);

    h.leases.renew_once(A).await;
    assert_eq!(h.leases.state(A), Some(LeaseState::Active));
    assert!(LeaseGate::is_active(h.leases.as_ref(), A));

    // Halfway through the window, and again after a renewal: still active, still nothing stopped.
    h.ctx.set_now_ms(1_789_000_030_000);
    h.leases.tick().await;
    assert_eq!(h.leases.state(A), Some(LeaseState::Active));

    h.api.grant(A, 1_789_000_030_000);
    h.leases.renew_once(A).await;
    h.ctx.set_now_ms(1_789_000_050_000);
    h.leases.tick().await;
    assert_eq!(h.leases.state(A), Some(LeaseState::Active));
    assert!(h.sessions.interrupted().is_empty());

    // And the heartbeat carried a credential for this server and this device.
    let calls = h.api.calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].org_id, ORG);
    assert!(calls[0]
        .authorization
        .starts_with(&format!("Relay-Device {DEVICE_A}.")));
}

/// IST-75: two accounts paired to one server are two leases — two devices, two heartbeats — and
/// ending one leaves the other renewing. The observer is told which account moved.
#[tokio::test]
async fn two_accounts_on_one_server_hold_their_own_leases() {
    let h = harness(1_789_000_000_000);
    let seen: Arc<Mutex<Vec<(String, String, LeaseState)>>> = Arc::new(Mutex::new(Vec::new()));
    let recorder = Arc::clone(&seen);
    h.leases.set_observer(Arc::new(move |d: &str, account: &str, state| {
        recorder.lock().unwrap().push((d.to_string(), account.to_string(), state));
    }));
    h.leases.register(deployment(A, DEVICE_A));
    h.leases.register(LeaseDeployment {
        account_user_id: "u_bob".into(),
        ..deployment(A, "dev_bob")
    });
    h.api.grant(A, 1_789_000_000_000);

    h.leases.renew_once(A).await;
    let devices: Vec<String> = h.api.calls().into_iter().map(|c| c.device_id).collect();
    assert_eq!(devices, vec![DEVICE_A.to_string(), "dev_bob".to_string()], "one heartbeat each");
    assert_eq!(h.leases.account_state(A, "u_alice"), Some(LeaseState::Active));
    assert_eq!(h.leases.account_state(A, "u_bob"), Some(LeaseState::Active));
    assert_eq!(h.leases.snapshot().len(), 2);
    let mut moved: Vec<String> = seen.lock().unwrap().iter().map(|(_, a, _)| a.clone()).collect();
    moved.sort();
    assert_eq!(moved, vec!["u_alice".to_string(), "u_bob".to_string()]);

    // Bob disconnects: his lease goes, Alice's stays and keeps the server active.
    h.leases.stop_account(A, "u_bob");
    assert_eq!(h.leases.account_state(A, "u_bob"), None);
    assert_eq!(h.leases.account_state(A, "u_alice"), Some(LeaseState::Active));
    assert!(LeaseGate::is_active(h.leases.as_ref(), A));

    // The whole-server stop ends the rest.
    h.leases.stop_for(A);
    assert_eq!(h.leases.state(A), None);
}

#[tokio::test]
async fn an_unregistered_server_is_never_active() {
    let h = harness(1_789_000_000_000);
    assert!(!LeaseGate::is_active(h.leases.as_ref(), A));
    assert_eq!(h.leases.state(A), None);

    // Registered but not yet answered is not active either — a lease is something a server grants,
    // not something the app assumes while it waits.
    register(&h, A, DEVICE_A);
    assert!(!LeaseGate::is_active(h.leases.as_ref(), A));
    assert_eq!(h.leases.state(A), Some(LeaseState::Expired));
}

// ---------------------------------------------------------------------------
// 2. a definite refusal stops work now
// ---------------------------------------------------------------------------

/// RLY-5-44. A `401` is not a revocation, and the difference is not cosmetic: `LeaseState::Revoked`
/// is what makes `lib.rs` run `Lifecycle::device_revoked`, which marks the enrolment revoked and
/// drops every browser approval joined to it. Doing that over a signature the server would not take
/// leaves a computer the server still lists as live, paired in the browser, and unable to answer a
/// single handshake — which is how this was found.
#[tokio::test]
async fn a_refused_signature_is_silence_and_keeps_the_registration() {
    let h = harness(1_789_000_000_000);
    register(&h, A, DEVICE_A);
    h.api.grant(A, 1_789_000_000_000);
    h.leases.renew_once(A).await;

    h.api.refuse(A, LeaseApiError::Unauthenticated);
    h.leases.renew_once(A).await;

    // Not `Revoked`, so nothing ends the registration.
    assert_ne!(h.leases.state(A), Some(LeaseState::Revoked));
    // And not an immediate stop either: silence lets running work expire with the lease it holds,
    // the same as an unreachable server (design §8).
    assert!(h.sessions.interrupted().is_empty());

    // A clock that re-syncs, or a proxy that comes back, heals on the next beat.
    h.api.grant(A, 1_789_000_030_000);
    h.leases.renew_once(A).await;
    assert!(LeaseGate::is_active(h.leases.as_ref(), A));
}

#[tokio::test]
async fn a_revoked_device_is_refused_and_its_sessions_are_interrupted() {
    let h = harness(1_789_000_000_000);
    register(&h, A, DEVICE_A);
    h.api.grant(A, 1_789_000_000_000);
    h.leases.renew_once(A).await;
    assert!(LeaseGate::is_active(h.leases.as_ref(), A));

    h.api.refuse(A, LeaseApiError::Revoked);
    h.leases.renew_once(A).await;

    assert_eq!(h.leases.state(A), Some(LeaseState::Revoked));
    assert!(!LeaseGate::is_active(h.leases.as_ref(), A));
    // Immediately — not at the end of the window it still nominally holds.
    assert_eq!(h.sessions.interrupted(), vec![A.to_string()]);
    assert_eq!(
        LeaseState::Revoked.connection_status().label(),
        "다시 연결 필요"
    );

    let codes: Vec<String> = h
        .ctx
        .drain()
        .into_iter()
        .filter(|e| e.name == "runtime.error")
        .map(|e| e.payload["code"].as_str().unwrap_or_default().to_string())
        .collect();
    assert_eq!(codes, vec![lease::EVENT_CODE_LEASE_EXPIRED]);
}

#[tokio::test]
async fn losing_org_access_is_refused_and_interrupts_the_same_way() {
    let h = harness(1_789_000_000_000);
    register(&h, A, DEVICE_A);
    h.api.grant(A, 1_789_000_000_000);
    h.leases.renew_once(A).await;

    h.api.refuse(A, LeaseApiError::OrgAccessLost);
    h.leases.renew_once(A).await;

    assert_eq!(h.leases.state(A), Some(LeaseState::OrgAccessLost));
    assert!(!LeaseGate::is_active(h.leases.as_ref(), A));
    assert_eq!(h.sessions.interrupted(), vec![A.to_string()]);
    assert_eq!(
        LeaseState::OrgAccessLost.connection_status().label(),
        "다시 연결 필요"
    );
}

// ---------------------------------------------------------------------------
// 3. silence is not a refusal
// ---------------------------------------------------------------------------

#[tokio::test]
async fn an_unreachable_server_refuses_new_work_but_lets_running_work_finish_its_lease() {
    let start = 1_789_000_000_000u64;
    let h = harness(start);
    register(&h, A, DEVICE_A);
    h.api.grant(A, start as i64);
    h.leases.renew_once(A).await;

    h.api
        .refuse(A, LeaseApiError::Unreachable("connection refused".into()));
    h.leases.renew_once(A).await;

    // New work: refused. Running work: untouched — the server said nothing about entitlement.
    assert_eq!(h.leases.state(A), Some(LeaseState::ServerUnreachable));
    assert!(!LeaseGate::is_active(h.leases.as_ref(), A));
    assert!(h.sessions.interrupted().is_empty());
    assert_eq!(
        LeaseState::ServerUnreachable.connection_status().label(),
        "연결 안 됨"
    );

    // Still nothing at the halfway mark.
    h.ctx.set_now_ms(start + 30_000);
    h.leases.tick().await;
    assert!(h.sessions.interrupted().is_empty());

    // One millisecond past `lease_until - SAFETY_MARGIN`, the work does stop.
    h.ctx
        .set_now_ms((start as i64 + LEASE_MS - SAFETY_MARGIN_MS + 1) as u64);
    h.leases.tick().await;
    assert_eq!(h.leases.state(A), Some(LeaseState::Expiring));
    assert_eq!(h.sessions.interrupted(), vec![A.to_string()]);

    // And it stops once, however many ticks land afterwards.
    h.ctx.set_now_ms(start + 90_000);
    h.leases.tick().await;
    h.leases.tick().await;
    assert_eq!(h.leases.state(A), Some(LeaseState::Expired));
    assert_eq!(h.sessions.interrupted(), vec![A.to_string()]);
}

// ---------------------------------------------------------------------------
// 4. the two clocks
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_wall_clock_jump_expires_the_lease_even_though_monotonic_time_barely_moved() {
    let start = 1_789_000_000_000u64;
    let h = harness(start);
    register(&h, A, DEVICE_A);
    h.api.grant(A, start as i64);

    let before = Instant::now();
    h.leases.renew_once(A).await;
    assert_eq!(h.leases.state(A), Some(LeaseState::Active));

    // The lid was shut. The wall clock is two minutes further on; the monotonic clock, which
    // stopped while the machine was suspended, has barely moved.
    h.ctx.set_now_ms(start + 120_000);
    h.leases.tick().await;

    assert!(
        before.elapsed() < std::time::Duration::from_secs(1),
        "the monotonic clock must not have been what expired this lease"
    );
    assert_eq!(h.leases.state(A), Some(LeaseState::Expired));
    assert!(!LeaseGate::is_active(h.leases.as_ref(), A));
    assert_eq!(h.sessions.interrupted(), vec![A.to_string()]);
}

#[tokio::test]
async fn the_offset_is_taken_from_the_servers_own_numbers_not_from_ours() {
    // This machine's clock is an hour fast. The lease still lasts a minute, because
    // `serverNowMs` and `leaseUntil` come from one reply and the difference between them is what
    // is measured.
    let local = 1_789_003_600_000u64;
    let server = 1_789_000_000_000i64;
    let h = harness(local);
    register(&h, A, DEVICE_A);
    h.api.grant(A, server);
    h.leases.renew_once(A).await;

    assert_eq!(h.leases.state(A), Some(LeaseState::Active));
    h.ctx.set_now_ms(local + 30_000);
    h.leases.tick().await;
    assert_eq!(h.leases.state(A), Some(LeaseState::Active));

    h.ctx.set_now_ms(local + LEASE_MS as u64 + 1);
    h.leases.tick().await;
    assert_eq!(h.leases.state(A), Some(LeaseState::Expired));
}

// ---------------------------------------------------------------------------
// 5. servers are independent (D8)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn one_revoked_server_does_not_touch_the_other() {
    let start = 1_789_000_000_000u64;
    let h = harness(start);
    register(&h, A, DEVICE_A);
    register(&h, B, DEVICE_B);
    h.api.grant(A, start as i64);
    h.api.grant(B, start as i64);
    h.leases.renew_once(A).await;
    h.leases.renew_once(B).await;

    h.api.refuse(A, LeaseApiError::Revoked);
    h.leases.renew_once(A).await;

    assert_eq!(h.leases.state(A), Some(LeaseState::Revoked));
    assert_eq!(h.leases.state(B), Some(LeaseState::Active));
    assert!(!LeaseGate::is_active(h.leases.as_ref(), A));
    assert!(LeaseGate::is_active(h.leases.as_ref(), B));
    assert_eq!(h.sessions.interrupted(), vec![A.to_string()]);

    let snapshot = h.leases.snapshot();
    assert_eq!(snapshot.len(), 2);
    // Sorted by deployment id, so the tray does not reshuffle itself between renewals.
    assert_eq!(snapshot[0].deployment_id, B);
    assert_eq!(snapshot[0].state, LeaseState::Active);
    assert_eq!(snapshot[1].deployment_id, A);
    assert_eq!(snapshot[1].state, LeaseState::Revoked);

    // Deregistering A leaves B alone and makes A unknown rather than inactive.
    h.leases.stop_for(A);
    assert_eq!(h.leases.state(A), None);
    assert_eq!(h.leases.state(B), Some(LeaseState::Active));
}

#[tokio::test]
async fn each_server_signs_with_its_own_device_id_and_origin() {
    let h = harness(1_789_000_000_000);
    register(&h, A, DEVICE_A);
    register(&h, B, DEVICE_B);
    h.api.grant(A, 1_789_000_000_000);
    h.api.grant(B, 1_789_000_000_000);
    h.leases.renew_once(A).await;
    h.leases.renew_once(B).await;

    let calls = h.api.calls();
    let for_a = calls.iter().find(|c| c.deployment_id == A).expect("a");
    let for_b = calls.iter().find(|c| c.deployment_id == B).expect("b");
    assert_ne!(for_a.authorization, for_b.authorization);
    assert!(for_a.authorization.contains(DEVICE_A));
    assert!(for_b.authorization.contains(DEVICE_B));
}

// ---------------------------------------------------------------------------
// 6. the header vectors, shared with the API
// ---------------------------------------------------------------------------

/// The three cases the fixtures pin: an https deployment, a plaintext loopback one (the local
/// docker stack), and a second device on the same server.
fn vectors() -> Vec<Vector> {
    vec![
        Vector {
            name: "devauth-https",
            label: "heartbeat against an https deployment",
            scalar: [
                0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e,
                0x0f, 0x10, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x1b, 0x1c,
                0x1d, 0x1e, 0x1f, 0x20,
            ],
            deployment_origin: A,
            device_id: DEVICE_A,
            ts_ms: 1_789_000_000_000,
            method: "POST",
            body: r#"{"protocolVersions":[1],"runningConversations":0}"#,
        },
        Vector {
            name: "devauth-loopback",
            label: "heartbeat against the local docker stack (http on loopback)",
            scalar: [
                0x2f, 0x1e, 0x0d, 0x7c, 0x6b, 0x5a, 0x49, 0x38, 0x27, 0x16, 0x05, 0xf4, 0xe3, 0xd2,
                0xc1, 0xb0, 0x9f, 0x8e, 0x7d, 0x6c, 0x5b, 0x4a, 0x39, 0x28, 0x17, 0x06, 0xf5, 0xe4,
                0xd3, 0xc2, 0xb1, 0xa0,
            ],
            deployment_origin: B,
            device_id: DEVICE_B,
            ts_ms: 1_789_000_045_000,
            method: "POST",
            body: r#"{"protocolVersions":[1],"runningConversations":3}"#,
        },
        Vector {
            name: "devauth-second-device",
            label: "a second device on the first server — same origin, different id and key",
            scalar: [
                0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11, 0x00, 0xff, 0xee, 0xdd, 0xcc, 0xbb, 0xaa,
                0x99, 0x88, 0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11, 0x00, 0xff, 0xee, 0xdd, 0xcc,
                0xbb, 0xaa, 0x99, 0x87,
            ],
            deployment_origin: A,
            device_id: DEVICE_B,
            ts_ms: 1_789_000_090_000,
            method: "POST",
            // The empty case, pinned on purpose: `lp(sha256(""))` is in the payload, so "no body"
            // is a value both sides have to encode the same way (결함 5).
            body: "",
        },
    ]
}

struct Vector {
    name: &'static str,
    label: &'static str,
    scalar: [u8; 32],
    deployment_origin: &'static str,
    device_id: &'static str,
    ts_ms: i64,
    method: &'static str,
    /// The exact request body the signature covers (DEVAUTH-v2, 결함 5). Recorded in the fixture as
    /// a string so the API test can hash the same bytes.
    body: &'static str,
}

fn identity_from(scalar: &[u8; 32]) -> DeviceIdentity {
    let store = InMemorySecretStore::new();
    store
        .put(SecretScope::App, NAME_DEVICE_IDENTITY, &b64(scalar))
        .expect("seed the identity key");
    DeviceIdentity::load_or_create(&store).expect("identity")
}

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../protocol/fixtures/devauth")
}

fn build(vector: &Vector) -> serde_json::Value {
    let identity = identity_from(&vector.scalar);
    let path = lease::heartbeat_path(vector.device_id);
    let payload = lease::devauth_payload(
        vector.deployment_origin,
        vector.device_id,
        vector.ts_ms,
        vector.method,
        &path,
        vector.body.as_bytes(),
    )
    .expect("payload");
    let authorization = lease::device_auth_header(
        &identity,
        vector.deployment_origin,
        vector.device_id,
        vector.ts_ms,
        vector.method,
        &path,
        vector.body.as_bytes(),
    )
    .expect("header");
    let public = identity.public_jwk();

    serde_json::json!({
        "label": vector.label,
        "deploymentOrigin": vector.deployment_origin,
        "deviceId": vector.device_id,
        "tsMs": vector.ts_ms,
        "method": vector.method,
        "path": path,
        "body": vector.body,
        // The private half is in the fixture on purpose: a vector nobody can re-sign is a vector
        // nobody can extend. It protects nothing — it is a key invented for this file.
        "privateJwk": {
            "kty": "EC", "crv": "P-256",
            "d": b64(&vector.scalar), "x": public.x, "y": public.y,
        },
        "publicJwk": { "kty": "EC", "crv": "P-256", "x": public.x, "y": public.y },
        "payloadHex": hex(&payload),
        "authorization": authorization,
    })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Builds each vector and compares it with the file on disk. `RELAY_REGEN_FIXTURES=1` writes
/// instead of asserting, which is how the files were made and how a deliberate change to the
/// payload is carried across to `api/test/relayLease.test.js`.
#[test]
fn the_devauth_fixtures_match_what_this_build_produces() {
    let dir = fixtures_dir();
    let regen = std::env::var("RELAY_REGEN_FIXTURES").as_deref() == Ok("1");
    if regen {
        std::fs::create_dir_all(&dir).expect("fixture dir");
    }

    for vector in vectors() {
        let built = build(&vector);
        let path = dir.join(format!("{}.json", vector.name));
        let text = format!("{}\n", serde_json::to_string_pretty(&built).expect("json"));

        if regen {
            std::fs::write(&path, &text).expect("write fixture");
            continue;
        }

        let on_disk = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("{path:?}: {e} — run with RELAY_REGEN_FIXTURES=1"));
        let on_disk: serde_json::Value = serde_json::from_str(&on_disk).expect("fixture is json");
        assert_eq!(
            on_disk, built,
            "{} drifted from this build — the API verifies these bytes",
            vector.name
        );
    }
}

/// The fixtures, read back and checked the way the API checks them: rebuild the payload from the
/// fields, verify the signature in the header against the recorded public key.
#[test]
fn every_fixture_verifies_against_its_own_public_key_and_not_a_changed_path() {
    for vector in vectors() {
        let file = fixtures_dir().join(format!("{}.json", vector.name));
        let doc: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&file).expect("read")).expect("json");

        let identity = identity_from(&vector.scalar);
        let path = doc["path"].as_str().expect("path");
        let body = doc["body"].as_str().expect("body");
        let payload = lease::devauth_payload(
            doc["deploymentOrigin"].as_str().expect("origin"),
            doc["deviceId"].as_str().expect("device"),
            doc["tsMs"].as_i64().expect("ts"),
            doc["method"].as_str().expect("method"),
            path,
            body.as_bytes(),
        )
        .expect("payload");
        assert_eq!(hex(&payload), doc["payloadHex"].as_str().expect("hex"));

        let credential = doc["authorization"]
            .as_str()
            .expect("authorization")
            .strip_prefix("Relay-Device ")
            .expect("scheme");
        let parts: Vec<&str> = credential.splitn(3, '.').collect();
        assert_eq!(parts[0], doc["deviceId"].as_str().unwrap());
        assert_eq!(parts[1], doc["tsMs"].as_i64().unwrap().to_string());

        let raw = unb64(parts[2]).expect("base64url");
        let signature = p256::ecdsa::Signature::from_slice(&raw).expect("64-byte r||s");
        let key = identity.verifying_key();
        assert!(ecdsa::signature::Verifier::verify(&key, &payload, &signature).is_ok());

        // The path is inside the signature, so a captured heartbeat is not a capture of anything
        // else on the same server.
        let tampered = lease::devauth_payload(
            doc["deploymentOrigin"].as_str().unwrap(),
            doc["deviceId"].as_str().unwrap(),
            doc["tsMs"].as_i64().unwrap(),
            doc["method"].as_str().unwrap(),
            &format!("{path}/../../revoke"),
            body.as_bytes(),
        )
        .expect("payload");
        assert!(ecdsa::signature::Verifier::verify(&key, &tampered, &signature).is_err());

        // And the body, which is what DEVAUTH-v2 added (결함 5): the same request line carrying
        // something else is not what this header authenticates.
        let other_body = lease::devauth_payload(
            doc["deploymentOrigin"].as_str().unwrap(),
            doc["deviceId"].as_str().unwrap(),
            doc["tsMs"].as_i64().unwrap(),
            doc["method"].as_str().unwrap(),
            path,
            format!("{body} ").as_bytes(),
        )
        .expect("payload");
        assert!(ecdsa::signature::Verifier::verify(&key, &other_body, &signature).is_err());

        // And the recorded public key really is the one in the fixture.
        let public = public_to_jwk(&p256::PublicKey::from(&key));
        assert_eq!(public.x, doc["publicJwk"]["x"].as_str().unwrap());
        assert_eq!(public.y, doc["publicJwk"]["y"].as_str().unwrap());
    }
}
