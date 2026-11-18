//! In-process measurement (RLY-5-6).
//!
//! Design §9 names four things to measure before the feature is switched on for anybody:
//! 명령부터 첫 이벤트까지의 지연, 폴링 요청량, 전송 적체, 재연결 성공률. This file is all four,
//! and nothing else.
//!
//! ## What it is not
//!
//! It is not telemetry. Nothing here leaves the machine on its own: the snapshot is read by the
//! settings window (`settings_metrics`), by a browser the app already approved (`metrics.get`), and
//! by the app's own log every ten minutes. There is no exporter, no endpoint and no upload.
//!
//! It is also not a place business data can end up. Design §7.1 — "URL·분석·오류 로그에 평문 업무
//! 데이터나 키를 넣지 않는다" — applies to a diagnostics surface more than anywhere else, because a
//! diagnostic is the thing a user pastes into a bug report. So **every value in this file is a
//! number**, the only string is the `deploymentId` the registry is keyed by, and
//! [`Snapshot`] has no field that could hold anything else. A test (`tests/metrics.rs`) reads the
//! serialised snapshot back and fails on any string that looks like a `cmd_`/`conv_`/`dev_`/`brw_`
//! id, so that property is checked rather than promised.
//!
//! ## Why a process-global registry
//!
//! The hooks are one line each in five files that have no shared owner — the two transports, the
//! outbox, the lease manager and the command core. Threading a handle from `lib::run` through all of
//! them would mean changing five constructors and every test that builds one, to carry a thing that
//! is the same object in every case. A `OnceLock` costs one atomic load at each hook and lets a hook
//! be added by adding a line.
//!
//! Everything is per **deployment** (D8): two servers are two independent polling loops with
//! independent backoff, and one average over both would describe neither.
//!
//! ## No new dependencies
//!
//! Counters are `AtomicU64`; the latency samples are a fixed 200-entry ring behind a `Mutex`, which
//! is the whole of the "histogram". A sketch (t-digest, HDR) would be the right structure for
//! millions of samples; this one is read by a settings window and covers, at the app's own cadence,
//! rather more than the last few minutes of work.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// How many command→first-event samples are kept per deployment.
///
/// A ring rather than a total: a p95 over the whole run of the app would be dominated by whatever
/// the first minutes after a cold start looked like, and the question the rollout gate asks
/// ("is it fast enough *now*") is about recent work.
pub const SAMPLE_WINDOW: usize = 200;

/// The window `pollRequestsPerMinute` counts over.
const MINUTE: Duration = Duration::from_secs(60);

/// A bound on the poll timestamps kept for that window. At the busiest cadence design §7 allows
/// (1 s while a browser is attached) a minute holds 60; the cap is only there so a clock jump or a
/// pathological loop cannot grow the queue without limit.
const POLL_TIMESTAMPS_MAX: usize = 1024;

/// The interval of the log line in [`spawn_logger`].
pub const LOG_EVERY: Duration = Duration::from_secs(600);

/// The last [`SAMPLE_WINDOW`] latency samples, and the percentiles over them.
///
/// Nearest-rank (no interpolation): with 200 integers of milliseconds an interpolated percentile
/// would be a more precise answer to a question nobody asked, and nearest-rank always returns a
/// value that was actually observed — which is what makes a threshold in `docs/relay-rollout.md`
/// checkable against a single number in the snapshot.
#[derive(Default)]
pub struct Samples {
    values: VecDeque<u64>,
}

impl Samples {
    pub fn record(&mut self, value: u64) {
        if self.values.len() == SAMPLE_WINDOW {
            self.values.pop_front();
        }
        self.values.push_back(value);
    }

    pub fn len(&self) -> usize {
        self.values.len()
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// Nearest-rank percentile. `quantile` is 0.0–1.0; `None` when nothing has been recorded.
    pub fn percentile(&self, quantile: f64) -> Option<u64> {
        if self.values.is_empty() {
            return None;
        }
        let mut sorted: Vec<u64> = self.values.iter().copied().collect();
        sorted.sort_unstable();
        let n = sorted.len() as f64;
        // ceil(q·n), clamped to 1..=n, then zero-based.
        let rank = (quantile * n).ceil().max(1.0).min(n) as usize;
        Some(sorted[rank - 1])
    }
}

/// One deployment's counters. Every field is a number.
#[derive(Default)]
pub struct DeploymentMetrics {
    /// Milliseconds from a command being taken in to the first event it produced
    /// (`command.accepted`). The latency design §9 asks for.
    first_event: Mutex<Samples>,
    /// When each command poll went out, pruned to the last minute on every touch.
    poll_times: Mutex<VecDeque<Instant>>,
    poll_requests_total: AtomicU64,
    /// The sum of the `wait` this app asked the server to hold requests open for. Together with
    /// `poll_requests_total` it is how much of the polling was long-poll rather than chatter.
    poll_wait_total_ms: AtomicU64,
    /// Gauges. Set rather than added: the truth is whatever the last read of the outbox said.
    outbox_pending_bytes: AtomicU64,
    outbox_pending_items: AtomicU64,
    acks_pending: AtomicU64,
    /// A *disconnect episode*, not a retry: one attempt per fall from healthy into backoff, one
    /// success per recovery out of it. Counting retries instead would report a 30 % success rate
    /// for a connection that came back every single time after three tries.
    reconnect_attempts: AtomicU64,
    reconnect_successes: AtomicU64,
    lease_renew_ok: AtomicU64,
    lease_renew_fail: AtomicU64,
    commands_relayed_total: AtomicU64,
    events_uploaded_total: AtomicU64,
}

impl DeploymentMetrics {
    // ---- latency ----------------------------------------------------------------------------

    /// One command→first-event sample, in milliseconds.
    pub fn record_first_event_ms(&self, millis: u64) {
        self.first_event.lock().expect("metrics lock").record(millis);
    }

    // ---- polling ----------------------------------------------------------------------------

    /// One command poll went out, asking the server to hold it open for `wait_secs`.
    pub fn record_poll(&self, wait_secs: u8) {
        self.poll_requests_total.fetch_add(1, Ordering::Relaxed);
        self.poll_wait_total_ms
            .fetch_add(u64::from(wait_secs) * 1000, Ordering::Relaxed);
        let mut times = self.poll_times.lock().expect("metrics lock");
        let now = Instant::now();
        prune(&mut times, now);
        if times.len() < POLL_TIMESTAMPS_MAX {
            times.push_back(now);
        }
    }

    // ---- gauges -----------------------------------------------------------------------------

    /// What the outbox is holding for this server. Bytes and rows, from one read of it.
    pub fn set_outbox_pending(&self, items: u64, bytes: u64) {
        self.outbox_pending_items.store(items, Ordering::Relaxed);
        self.outbox_pending_bytes.store(bytes, Ordering::Relaxed);
    }

    /// Results waiting for an ack the server will accept.
    pub fn set_acks_pending(&self, count: u64) {
        self.acks_pending.store(count, Ordering::Relaxed);
    }

    // ---- reconnection -----------------------------------------------------------------------

    /// A healthy connection started failing. Called once per episode, not once per retry.
    pub fn record_reconnect_attempt(&self) {
        self.reconnect_attempts.fetch_add(1, Ordering::Relaxed);
    }

    /// A failing connection answered again.
    pub fn record_reconnect_success(&self) {
        self.reconnect_successes.fetch_add(1, Ordering::Relaxed);
    }

    /// A loopback session open, which is a reconnection from the browser's side: the attempt and
    /// its outcome are known at the same instant, so both are recorded in one call.
    pub fn record_session_open(&self, ok: bool) {
        self.record_reconnect_attempt();
        if ok {
            self.record_reconnect_success();
        }
    }

    // ---- work -------------------------------------------------------------------------------

    pub fn record_lease_renew(&self, ok: bool) {
        if ok {
            self.lease_renew_ok.fetch_add(1, Ordering::Relaxed);
        } else {
            self.lease_renew_fail.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn record_command_relayed(&self) {
        self.commands_relayed_total.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_events_uploaded(&self, count: u64) {
        self.events_uploaded_total.fetch_add(count, Ordering::Relaxed);
    }

    /// Everything above, as numbers.
    pub fn snapshot(&self) -> Snapshot {
        let samples = self.first_event.lock().expect("metrics lock");
        let polls_per_minute = {
            let mut times = self.poll_times.lock().expect("metrics lock");
            prune(&mut times, Instant::now());
            times.len() as u64
        };
        Snapshot {
            command_to_first_event_p50_ms: samples.percentile(0.50),
            command_to_first_event_p95_ms: samples.percentile(0.95),
            command_to_first_event_samples: samples.len() as u64,
            poll_requests_total: self.poll_requests_total.load(Ordering::Relaxed),
            poll_requests_per_minute: polls_per_minute,
            poll_wait_total_ms: self.poll_wait_total_ms.load(Ordering::Relaxed),
            outbox_pending_bytes: self.outbox_pending_bytes.load(Ordering::Relaxed),
            outbox_pending_items: self.outbox_pending_items.load(Ordering::Relaxed),
            acks_pending: self.acks_pending.load(Ordering::Relaxed),
            reconnect_attempts: self.reconnect_attempts.load(Ordering::Relaxed),
            reconnect_successes: self.reconnect_successes.load(Ordering::Relaxed),
            lease_renew_ok: self.lease_renew_ok.load(Ordering::Relaxed),
            lease_renew_fail: self.lease_renew_fail.load(Ordering::Relaxed),
            commands_relayed_total: self.commands_relayed_total.load(Ordering::Relaxed),
            events_uploaded_total: self.events_uploaded_total.load(Ordering::Relaxed),
        }
    }
}

fn prune(times: &mut VecDeque<Instant>, now: Instant) {
    while let Some(front) = times.front() {
        if now.saturating_duration_since(*front) >= MINUTE {
            times.pop_front();
        } else {
            break;
        }
    }
}

/// One deployment's numbers. **Numbers only** — see the module note.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    /// `null` until a command has been run. Not `0`: "no measurement" and "instant" are different
    /// answers, and a rollout gate that read one as the other would pass on an idle machine.
    pub command_to_first_event_p50_ms: Option<u64>,
    pub command_to_first_event_p95_ms: Option<u64>,
    pub command_to_first_event_samples: u64,
    pub poll_requests_total: u64,
    pub poll_requests_per_minute: u64,
    pub poll_wait_total_ms: u64,
    pub outbox_pending_bytes: u64,
    pub outbox_pending_items: u64,
    pub acks_pending: u64,
    pub reconnect_attempts: u64,
    pub reconnect_successes: u64,
    pub lease_renew_ok: u64,
    pub lease_renew_fail: u64,
    pub commands_relayed_total: u64,
    pub events_uploaded_total: u64,
}

impl Snapshot {
    /// The one line this deployment contributes to the app log. Counts only, no ids.
    pub fn log_line(&self) -> String {
        format!(
            "p50={} p95={} n={} polls={} polls/min={} wait_ms={} outbox={}B/{} acks={} \
             reconnect={}/{} lease={}/{} cmds={} events={}",
            self.command_to_first_event_p50_ms
                .map(|v| v.to_string())
                .unwrap_or_else(|| "-".into()),
            self.command_to_first_event_p95_ms
                .map(|v| v.to_string())
                .unwrap_or_else(|| "-".into()),
            self.command_to_first_event_samples,
            self.poll_requests_total,
            self.poll_requests_per_minute,
            self.poll_wait_total_ms,
            self.outbox_pending_bytes,
            self.outbox_pending_items,
            self.acks_pending,
            self.reconnect_successes,
            self.reconnect_attempts,
            self.lease_renew_ok,
            self.lease_renew_fail,
            self.commands_relayed_total,
            self.events_uploaded_total,
        )
    }
}

/// Every deployment's numbers, as the settings window reads them.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MetricsView {
    /// When this snapshot was taken, epoch milliseconds. The one value in the view that is not a
    /// counter: a pasted diagnostic with no time on it cannot be compared with a log line.
    pub taken_at_ms: u64,
    pub deployments: Vec<DeploymentSnapshot>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeploymentSnapshot {
    /// The server origin. The **only** identifier in this file, and it is one the user typed.
    pub deployment_id: String,
    #[serde(flatten)]
    pub metrics: Snapshot,
}

/// The registry. One per process.
#[derive(Default)]
pub struct Registry {
    deployments: Mutex<HashMap<String, Arc<DeploymentMetrics>>>,
}

impl Registry {
    /// This deployment's counters, creating them on first use.
    ///
    /// Creating on read is deliberate: a hook must not have to know whether the deployment has been
    /// registered, and an entry is fourteen integers.
    pub fn deployment(&self, deployment_id: &str) -> Arc<DeploymentMetrics> {
        let mut map = self.deployments.lock().expect("metrics lock");
        if let Some(found) = map.get(deployment_id) {
            return Arc::clone(found);
        }
        let created = Arc::new(DeploymentMetrics::default());
        map.insert(deployment_id.to_string(), Arc::clone(&created));
        created
    }

    /// Everything, sorted by deployment so two readings are comparable.
    pub fn view(&self, taken_at_ms: u64) -> MetricsView {
        let map = self.deployments.lock().expect("metrics lock");
        let mut rows: Vec<DeploymentSnapshot> = map
            .iter()
            .map(|(id, m)| DeploymentSnapshot {
                deployment_id: id.clone(),
                metrics: m.snapshot(),
            })
            .collect();
        rows.sort_by(|a, b| a.deployment_id.cmp(&b.deployment_id));
        MetricsView {
            taken_at_ms,
            deployments: rows,
        }
    }

    /// Drops every counter. Only the tests use it — the app's counters live as long as the process.
    pub fn reset(&self) {
        self.deployments.lock().expect("metrics lock").clear();
    }
}

static REGISTRY: OnceLock<Registry> = OnceLock::new();

/// The process-wide registry.
pub fn registry() -> &'static Registry {
    REGISTRY.get_or_init(Registry::default)
}

/// The one-line-per-deployment hook site helper, so a caller writes
/// `metrics::of("https://…").record_poll(25)`.
pub fn of(deployment_id: &str) -> Arc<DeploymentMetrics> {
    registry().deployment(deployment_id)
}

/// Writes one line per deployment to the app log every [`LOG_EVERY`], at INFO.
///
/// stderr, like every other diagnostic in this app (there is no log plugin, by design: a tray app
/// that writes its own rotating file is a thing to maintain and an extra place work data could
/// land). Counts only — the line is [`Snapshot::log_line`], which has no ids in it beyond the
/// deployment origin.
///
/// Started from `lib::run`; a headless test never calls it.
///
/// `tauri::async_runtime::spawn`, not `tokio::spawn`: the caller is Tauri's `setup`, which runs on
/// the main thread before any reactor is entered, and a bare `tokio::spawn` there panics inside
/// `did_finish_launching` — a non-unwinding frame, so the process aborts rather than reports. The
/// rest of this app's background tasks are started the same way, or from inside a `block_on`.
pub fn spawn_logger() {
    tauri::async_runtime::spawn(async move {
        let mut ticker = tokio::time::interval(LOG_EVERY);
        // The first tick fires immediately, and a line of zeros at startup says nothing.
        ticker.tick().await;
        loop {
            ticker.tick().await;
            for row in registry().view(0).deployments {
                eprintln!(
                    "[relay] INFO metrics {} {}",
                    row.deployment_id,
                    row.metrics.log_line()
                );
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_percentiles_are_nearest_rank_over_what_was_recorded() {
        let mut samples = Samples::default();
        assert_eq!(samples.percentile(0.5), None, "nothing recorded is not zero");
        for value in 1..=100u64 {
            samples.record(value);
        }
        assert_eq!(samples.len(), 100);
        // Nearest rank: ceil(0.5·100) = 50th smallest = 50; ceil(0.95·100) = 95th = 95.
        assert_eq!(samples.percentile(0.50), Some(50));
        assert_eq!(samples.percentile(0.95), Some(95));
        assert_eq!(samples.percentile(1.0), Some(100));
        // Order must not matter.
        let mut shuffled = Samples::default();
        for value in [9, 1, 7, 3, 5] {
            shuffled.record(value);
        }
        assert_eq!(shuffled.percentile(0.50), Some(5));
    }

    #[test]
    fn only_the_last_two_hundred_samples_count() {
        let mut samples = Samples::default();
        // 400 slow ones, then 200 fast ones: the slow half must have fallen out of the window.
        for _ in 0..400 {
            samples.record(9_000);
        }
        for _ in 0..SAMPLE_WINDOW {
            samples.record(10);
        }
        assert_eq!(samples.len(), SAMPLE_WINDOW);
        assert_eq!(samples.percentile(0.95), Some(10));
    }

    #[test]
    fn one_deployments_numbers_are_not_anothers() {
        let registry = Registry::default();
        let a = registry.deployment("https://a.test");
        let b = registry.deployment("https://b.test");

        a.record_first_event_ms(120);
        a.record_poll(25);
        a.record_poll(0);
        a.record_command_relayed();
        a.set_outbox_pending(3, 4096);
        b.record_first_event_ms(4_000);
        b.record_reconnect_attempt();

        let view = registry.view(7);
        assert_eq!(view.taken_at_ms, 7);
        assert_eq!(view.deployments.len(), 2);
        // Sorted, so the rows can be read positionally.
        assert_eq!(view.deployments[0].deployment_id, "https://a.test");

        let a_snap = &view.deployments[0].metrics;
        assert_eq!(a_snap.command_to_first_event_p95_ms, Some(120));
        assert_eq!(a_snap.poll_requests_total, 2);
        assert_eq!(a_snap.poll_wait_total_ms, 25_000);
        assert_eq!(a_snap.commands_relayed_total, 1);
        assert_eq!(a_snap.outbox_pending_items, 3);
        assert_eq!(a_snap.outbox_pending_bytes, 4096);
        assert_eq!(a_snap.reconnect_attempts, 0, "B's episode is not A's");

        let b_snap = &view.deployments[1].metrics;
        assert_eq!(b_snap.command_to_first_event_p95_ms, Some(4_000));
        assert_eq!(b_snap.poll_requests_total, 0, "A's polls are not B's");
        assert_eq!(b_snap.reconnect_attempts, 1);
    }

    #[test]
    fn the_same_deployment_id_is_the_same_counters() {
        let registry = Registry::default();
        registry.deployment("https://a.test").record_poll(0);
        registry.deployment("https://a.test").record_poll(0);
        assert_eq!(registry.view(0).deployments[0].metrics.poll_requests_total, 2);
        assert_eq!(registry.view(0).deployments.len(), 1);
    }

    #[test]
    fn a_reconnect_episode_is_counted_once_and_its_recovery_once() {
        let registry = Registry::default();
        let m = registry.deployment("https://a.test");
        m.record_reconnect_attempt();
        m.record_reconnect_success();
        m.record_session_open(true);
        m.record_session_open(false);
        let snap = registry.view(0).deployments[0].metrics.clone();
        assert_eq!(snap.reconnect_attempts, 3);
        assert_eq!(snap.reconnect_successes, 2);
    }

    #[test]
    fn the_log_line_carries_counts_and_no_identifiers() {
        let registry = Registry::default();
        let m = registry.deployment("https://a.test");
        m.record_first_event_ms(42);
        m.record_command_relayed();
        let line = registry.view(0).deployments[0].metrics.log_line();
        assert!(line.contains("p50=42"), "{line}");
        assert!(line.contains("cmds=1"), "{line}");
        for prefix in ["cmd_", "conv_", "dev_", "brw_", "req_", "ses_"] {
            assert!(!line.contains(prefix), "{line} carries {prefix}");
        }
    }

    /// The logger is started from Tauri's `setup`, which is the main thread with no reactor
    /// entered. A bare `tokio::spawn` there panicked in `did_finish_launching` — a frame that
    /// cannot unwind, so the process aborted before the tray ever appeared, and `cargo test` never
    /// saw it because no test started the app. This test is that caller: no runtime, no
    /// `#[tokio::test]`, just the call.
    #[test]
    fn the_logger_starts_from_a_thread_with_no_reactor_of_its_own() {
        spawn_logger();
    }
}
