//! The measurements design §9 gates the rollout on (RLY-5-6).
//!
//! `src/metrics.rs` has its own unit tests for the arithmetic — percentiles, the 200-sample window,
//! per-deployment isolation. What those cannot check is the thing that actually breaks: **whether
//! the hooks are wired to the code that does the work.** A registry nobody calls reports zeros
//! forever, and every threshold in `docs/relay-rollout.md` would be met by a relay that never ran.
//!
//! So this file drives the real objects and reads the registry afterwards:
//!
//!   - a command through [`CommandCore`] — the same `run_gated` a relayed command reaches through
//!     `envelope::run_command` (`transport::remote::RemoteLoop::execute`) and the same one the
//!     loopback route reaches, which is §7.3's "두 연결 경로에 공통 적용한다" — produces exactly one
//!     `command_to_first_event_ms` sample;
//!   - a [`RemoteLoop`] pass counts one poll and carries the `wait` it asked for;
//!   - a failing loop that comes back counts one reconnection episode and one success, not one per
//!     retry;
//!   - the snapshot JSON carries no identifier and no work data (the canary).
//!
//! **Every test uses its own deployment id.** The registry is process-global and the test binary is
//! threaded, so a shared id would make these tests each other's noise — and the isolation that
//! prevents it is the same D8 property the app needs.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use simple_issue_tracker_relay_lib::auth::lease::LeaseGate;
use simple_issue_tracker_relay_lib::crypto::device_identity::DeviceIdentity;
use simple_issue_tracker_relay_lib::metrics;
use simple_issue_tracker_relay_lib::runtime::commands::{
    BackendFuture, BackendRequest, CommandBackend, CommandCore, CommandMeta, InMemoryScope,
    ScopeCheck,
};
use simple_issue_tracker_relay_lib::runtime::context::RuntimeContext;
use simple_issue_tracker_relay_lib::runtime::deployments;
use simple_issue_tracker_relay_lib::runtime::protocol::{CapabilitiesGet, InnerCommand, MetricsGet};
use simple_issue_tracker_relay_lib::runtime::test_ctx::InMemoryRuntimeContext;
use simple_issue_tracker_relay_lib::transport::remote::{
    CommandBatch, DeviceCall, PassOutcome, RemoteApi, RemoteApiError, RemoteConfig,
    RemoteDeployment, RemoteLoop, RemoteSessions,
};
use simple_issue_tracker_relay_lib::transport::session::Session;

const BROWSER: &str = "brw_19CAqY3_VUp3r-nz-R9mxA";
const DEVICE: &str = "dev_5BsJZSPshSbKBs11uZRzuQ";
const ORG: &str = "org_a";

// ---------------------------------------------------------------------------
// A command core with nothing behind it
// ---------------------------------------------------------------------------

#[derive(Default)]
struct OkBackend;

impl CommandBackend for OkBackend {
    fn run<'a>(
        &'a self,
        _request: BackendRequest,
    ) -> BackendFuture<'a, Result<serde_json::Value, String>> {
        Box::pin(async move { Ok(serde_json::json!({ "ok": true })) })
    }
}

fn core(ctx: &Arc<InMemoryRuntimeContext>, deployment_id: &str) -> CommandCore {
    let scope = Arc::new(InMemoryScope::new());
    scope.approve_browser(deployment_id, BROWSER);
    CommandCore::new(
        ctx.clone() as Arc<dyn RuntimeContext>,
        scope as Arc<dyn ScopeCheck>,
        Arc::new(OkBackend),
    )
}

fn meta() -> CommandMeta {
    CommandMeta {
        browser_key_id: BROWSER.into(),
        device_id: DEVICE.into(),
        account_user_id: "u_alice".into(),
        local: false,
    }
}

/// `metrics.get` on the control conversation (§2.3) — a read that needs no conversation row, no
/// revision and no turn, so the test is about the measurement rather than about `conversation.start`.
fn metrics_command(command_id: &str) -> InnerCommand {
    InnerCommand::MetricsGet(MetricsGet {
        command_id: command_id.into(),
        client_request_id: format!("req_{command_id}"),
        conversation_id: "-".into(),
        generation: 0,
        issued_at_ms: 1,
        expected_revision: None,
    })
}

fn capabilities_command(command_id: &str) -> InnerCommand {
    InnerCommand::CapabilitiesGet(CapabilitiesGet {
        command_id: command_id.into(),
        client_request_id: format!("req_{command_id}"),
        conversation_id: "-".into(),
        generation: 0,
        issued_at_ms: 1,
        expected_revision: None,
    })
}

fn snapshot(deployment_id: &str) -> metrics::Snapshot {
    metrics::of(deployment_id).snapshot()
}

// ---------------------------------------------------------------------------
// A remote loop with nothing behind it either
// ---------------------------------------------------------------------------

/// Answers command polls from a script. Nothing is sealed and no command is ever delivered: what is
/// under test here is the counting, and a page with a frame in it would need the whole crypto
/// harness `tests/remote_transport.rs` already carries for the execution properties.
#[derive(Default)]
struct PollApi {
    pages: Mutex<Vec<Result<CommandBatch, RemoteApiError>>>,
    waits: Mutex<Vec<u8>>,
}

impl PollApi {
    fn new() -> Arc<PollApi> {
        Arc::new(PollApi::default())
    }

    fn queue_error(&self, error: RemoteApiError) {
        self.pages.lock().unwrap().push(Err(error));
    }

    fn waits(&self) -> Vec<u8> {
        self.waits.lock().unwrap().clone()
    }
}

impl RemoteApi for PollApi {
    fn poll_commands<'a>(
        &'a self,
        _call: DeviceCall,
        _after: Option<String>,
        wait_secs: u8,
        _limit: u32,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<CommandBatch, RemoteApiError>> + Send + 'a>,
    > {
        Box::pin(async move {
            self.waits.lock().unwrap().push(wait_secs);
            let next = {
                let mut pages = self.pages.lock().unwrap();
                if pages.is_empty() {
                    None
                } else {
                    Some(pages.remove(0))
                }
            };
            next.unwrap_or_else(|| Ok(CommandBatch::default()))
        })
    }

    fn ack_command<'a>(
        &'a self,
        _call: DeviceCall,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), RemoteApiError>> + Send + 'a>>
    {
        Box::pin(async move { Ok(()) })
    }

    fn send_events<'a>(
        &'a self,
        _call: DeviceCall,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), RemoteApiError>> + Send + 'a>>
    {
        Box::pin(async move { Ok(()) })
    }

    fn put_key_envelopes<'a>(
        &'a self,
        _call: DeviceCall,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), RemoteApiError>> + Send + 'a>>
    {
        Box::pin(async move { Ok(()) })
    }
}

/// No browser has a session here, which is fine: an empty command page never needs one.
#[derive(Default)]
struct NoSessions;

impl RemoteSessions for NoSessions {
    fn find_for_browser(&self, _deployment_id: &str, _browser_key_id: &str) -> Option<Session> {
        None
    }
}

struct AlwaysOn;

impl LeaseGate for AlwaysOn {
    fn is_active(&self, _deployment_id: &str) -> bool {
        true
    }
}

fn remote_loop(
    ctx: &Arc<InMemoryRuntimeContext>,
    deployment_id: &str,
    api: Arc<PollApi>,
) -> Arc<RemoteLoop> {
    ctx.register_deployment(deployment_id);
    deployments::set_remote_enabled(ctx.as_ref(), deployment_id, true).expect("turn remote on");

    let identity =
        Arc::new(DeviceIdentity::load_or_create(ctx.secrets()).expect("a device identity key"));
    let looper = RemoteLoop::with_config(
        ctx.clone() as Arc<dyn RuntimeContext>,
        api as Arc<dyn RemoteApi>,
        Arc::new(core(ctx, deployment_id)),
        Arc::new(NoSessions) as Arc<dyn RemoteSessions>,
        identity,
        Arc::new(AlwaysOn) as Arc<dyn LeaseGate>,
        RemoteConfig {
            active_poll: Duration::from_millis(10),
            idle_poll_min: Duration::from_millis(50),
            idle_poll_max: Duration::from_millis(150),
            paused_poll: Duration::from_millis(10),
            backoff_min: Duration::from_millis(10),
            backoff_max: Duration::from_millis(600),
            remote_active_window: Duration::from_secs(60),
            active_wait_secs: 25,
        },
    );
    // Quiet: the failure paths log, and a test run is not the place for it.
    looper.set_logger(Arc::new(|_line: &str| {}));
    looper.register(RemoteDeployment {
        deployment_id: deployment_id.to_string(),
        device_id: DEVICE.to_string(),
        org_id: ORG.to_string(),
    });
    looper
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_command_produces_exactly_one_first_event_sample() {
    const D: &str = "https://metrics-one.example.test";
    let ctx = Arc::new(InMemoryRuntimeContext::new());
    ctx.register_deployment(D);
    let core = core(&ctx, D);

    assert_eq!(
        snapshot(D).command_to_first_event_samples,
        0,
        "nothing has run yet"
    );

    core.handle(D, metrics_command("cmd_1"), meta()).await;

    let after_one = snapshot(D);
    assert_eq!(after_one.command_to_first_event_samples, 1);
    // A measurement, not a guess: the p50 of one sample is that sample, and it has to be a real
    // number rather than the `None` an unmeasured deployment reports.
    assert!(after_one.command_to_first_event_p50_ms.is_some());
    assert!(
        after_one.command_to_first_event_p95_ms.unwrap() < 60_000,
        "a local command cannot take a minute"
    );

    // A second command of a different type, to show the hook is on the command path rather than on
    // one arm of it.
    core.handle(D, capabilities_command("cmd_2"), meta()).await;
    assert_eq!(snapshot(D).command_to_first_event_samples, 2);

    // §3.4 — a resend of `cmd_1` is answered from the dedupe record without running, so it is not a
    // new measurement of anything.
    core.handle(D, metrics_command("cmd_1"), meta()).await;
    assert_eq!(
        snapshot(D).command_to_first_event_samples,
        2,
        "a duplicate is answered, not measured"
    );
}

#[tokio::test]
async fn a_refused_command_is_not_counted_as_a_first_event() {
    const D: &str = "https://metrics-refused.example.test";
    let ctx = Arc::new(InMemoryRuntimeContext::new());
    ctx.register_deployment(D);
    // A scope that approves nobody: the command is refused at §5 step 9, before anything is
    // recorded. A latency for a command that never ran would be a number with no meaning.
    let core = CommandCore::new(
        ctx.clone() as Arc<dyn RuntimeContext>,
        Arc::new(InMemoryScope::new()) as Arc<dyn ScopeCheck>,
        Arc::new(OkBackend),
    );

    let outcome = core.handle(D, metrics_command("cmd_1"), meta()).await;
    assert!(!outcome.is_accepted());
    assert_eq!(snapshot(D).command_to_first_event_samples, 0);
}

#[tokio::test]
async fn one_deployments_measurements_are_not_anothers() {
    const A: &str = "https://metrics-iso-a.example.test";
    const B: &str = "https://metrics-iso-b.example.test";
    let ctx = Arc::new(InMemoryRuntimeContext::new());
    ctx.register_deployment(A);
    ctx.register_deployment(B);
    let core_a = core(&ctx, A);
    let core_b = core(&ctx, B);

    core_a.handle(A, metrics_command("cmd_a1"), meta()).await;
    core_a.handle(A, metrics_command("cmd_a2"), meta()).await;
    core_b.handle(B, metrics_command("cmd_b1"), meta()).await;

    assert_eq!(snapshot(A).command_to_first_event_samples, 2);
    assert_eq!(snapshot(B).command_to_first_event_samples, 1);
}

#[tokio::test]
async fn a_poll_is_counted_with_the_wait_it_asked_for() {
    const D: &str = "https://metrics-poll.example.test";
    let ctx = Arc::new(InMemoryRuntimeContext::new());
    let api = PollApi::new();
    let looper = remote_loop(&ctx, D, api.clone());

    assert_eq!(snapshot(D).poll_requests_total, 0);

    for _ in 0..3 {
        assert_eq!(looper.poll_once(D).await, PassOutcome::Ran);
    }

    let after = snapshot(D);
    assert_eq!(after.poll_requests_total, 3);
    // Idle — no relayed command has arrived — so design §7's long poll is not used and the server is
    // not asked to hold anything open. That is the property `pollWaitTotalMs` exists to show.
    assert_eq!(api.waits(), vec![0, 0, 0]);
    assert_eq!(after.poll_wait_total_ms, 0);
    // The last minute, which is all three of them.
    assert_eq!(after.poll_requests_per_minute, 3);
}

#[tokio::test]
async fn a_reconnection_is_one_episode_and_one_success_however_many_retries_it_took() {
    const D: &str = "https://metrics-reconnect.example.test";
    let ctx = Arc::new(InMemoryRuntimeContext::new());
    let api = PollApi::new();
    let looper = remote_loop(&ctx, D, api.clone());

    // Three failures in a row, then the server answers again.
    for _ in 0..3 {
        api.queue_error(RemoteApiError::Unreachable("no route to host".into()));
    }
    for _ in 0..3 {
        looper.poll_once(D).await;
    }

    let failing = snapshot(D);
    assert_eq!(
        failing.reconnect_attempts, 1,
        "one disconnect, not one per retry — a 3-retry recovery must not read as 33 %"
    );
    assert_eq!(failing.reconnect_successes, 0);

    looper.poll_once(D).await;

    let recovered = snapshot(D);
    assert_eq!(recovered.reconnect_attempts, 1);
    assert_eq!(recovered.reconnect_successes, 1);

    // And a second episode is a second pair, so the ratio stays a ratio.
    api.queue_error(RemoteApiError::Unreachable("no route to host".into()));
    looper.poll_once(D).await;
    looper.poll_once(D).await;
    let again = snapshot(D);
    assert_eq!(again.reconnect_attempts, 2);
    assert_eq!(again.reconnect_successes, 2);
}

#[tokio::test]
async fn a_pass_that_never_reached_the_network_is_not_a_poll() {
    const D: &str = "https://metrics-stopped.example.test";
    let ctx = Arc::new(InMemoryRuntimeContext::new());
    let api = PollApi::new();
    let looper = remote_loop(&ctx, D, api.clone());

    // The user turns remote access off. The pass returns before any request is built, so nothing
    // was polled — and a counter that moved here would report traffic that does not exist.
    deployments::set_remote_enabled(ctx.as_ref(), D, false).expect("turn remote off");
    assert_eq!(looper.poll_once(D).await, PassOutcome::Stopped);

    assert_eq!(snapshot(D).poll_requests_total, 0);
    assert!(api.waits().is_empty());
}

#[tokio::test]
async fn the_snapshot_carries_numbers_and_nothing_else() {
    const D: &str = "https://metrics-canary.example.test";
    let ctx = Arc::new(InMemoryRuntimeContext::new());
    ctx.register_deployment(D);
    let core = core(&ctx, D);

    // Run a command, so the snapshot is taken over a registry that has actually seen ids go past:
    // `cmd_…`, `req_…`, `brw_…`, `dev_…` and a conversation id were all in scope at the hook.
    core.handle(D, metrics_command("cmd_secret_1"), meta()).await;

    // What `metrics.get` answers — this deployment only, which is what a browser may read.
    let per_deployment =
        serde_json::to_string(&metrics::of(D).snapshot()).expect("serialise the snapshot");
    // What `settings_metrics` answers — every deployment, which is what the 복사 button copies.
    let view = serde_json::to_string(&metrics::registry().view(0)).expect("serialise the view");

    for body in [&per_deployment, &view] {
        for needle in [
            "cmd_", "req_", "brw_", "dev_", "conv_", "ses_", "cmd_secret_1", BROWSER, DEVICE,
        ] {
            assert!(
                !body.contains(needle),
                "the diagnostics carry `{needle}`: {body}"
            );
        }
    }

    // The one string that is allowed, and only in the view: the origin the user typed.
    assert!(view.contains(D), "the view has to say which server");
    assert!(
        !per_deployment.contains(D),
        "a per-deployment answer does not need to repeat the deployment"
    );

    // And it is not empty — a canary over an empty object would pass for the wrong reason.
    let parsed: serde_json::Value = serde_json::from_str(&per_deployment).expect("json");
    assert!(parsed["commandToFirstEventSamples"].as_u64().unwrap() >= 1);
    for (_, value) in parsed.as_object().expect("an object") {
        assert!(
            value.is_number() || value.is_null(),
            "every field is a count or `null`, found {value}"
        );
    }
}
