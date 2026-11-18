//! The measurements design §9 gates the rollout on (RLY-5-6).
//!
//! `src/metrics.rs` has its own unit tests for the arithmetic — percentiles, the 200-sample window,
//! per-deployment isolation. What those cannot check is the thing that actually breaks: **whether
//! the hooks are wired to the code that does the work.** A registry nobody calls reports zeros
//! forever, and every threshold in `docs/relay-rollout.md` would be met by a relay that never ran.
//!
//! So this file drives the real objects and reads the registry afterwards:
//!
//!   - a command through [`CommandCore`] — the same `run_gated` the loopback route reaches —
//!     produces exactly one `command_to_first_event_ms` sample;
//!   - the snapshot JSON carries no identifier and no work data (the canary).
//!
//! **Every test uses its own deployment id.** The registry is process-global and the test binary is
//! threaded, so a shared id would make these tests each other's noise — and the isolation that
//! prevents it is the same D8 property the app needs.

use std::sync::Arc;

use simple_issue_tracker_relay_lib::metrics;
use simple_issue_tracker_relay_lib::runtime::commands::{
    BackendFuture, BackendRequest, CommandBackend, CommandCore, CommandMeta, InMemoryScope,
    ScopeCheck,
};
use simple_issue_tracker_relay_lib::runtime::context::RuntimeContext;
use simple_issue_tracker_relay_lib::runtime::protocol::{CapabilitiesGet, InnerCommand, MetricsGet};
use simple_issue_tracker_relay_lib::runtime::test_ctx::InMemoryRuntimeContext;

const BROWSER: &str = "brw_19CAqY3_VUp3r-nz-R9mxA";
const DEVICE: &str = "dev_5BsJZSPshSbKBs11uZRzuQ";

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
        command_id: command_id.parse().unwrap(),
        client_request_id: format!("req_{command_id}").parse().unwrap(),
        conversation_id: "-".parse().unwrap(),
        generation: 0,
        issued_at_ms: 1,
        expected_revision: None,
    })
}

fn capabilities_command(command_id: &str) -> InnerCommand {
    InnerCommand::CapabilitiesGet(CapabilitiesGet {
        command_id: command_id.parse().unwrap(),
        client_request_id: format!("req_{command_id}").parse().unwrap(),
        conversation_id: "-".parse().unwrap(),
        generation: 0,
        issued_at_ms: 1,
        expected_revision: None,
    })
}

fn snapshot(deployment_id: &str) -> metrics::Snapshot {
    metrics::of(deployment_id).snapshot()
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
