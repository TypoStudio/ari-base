//! Pausing and stopping — one coordinator (RLY-5-4).
//!
//! Design §8 puts the endings next to each other, and the point is that they are *different*:
//!
//! > 연결 일시 중지는 신규 요청을 차단하되 실행 중 작업을 임의로 끊지 않으며, 전체 작업 중단은 별도
//! > 메뉴다.
//!
//! | | 신규 요청 | 실행 중 작업 | 상태 |
//! |---|---|---|---|
//! | [`pause`](Lifecycle::pause) | 거부(503 · `paused`) | **유지** | 일시 중지 |
//! | [`resume`](Lifecycle::resume) | 허용 | — | 연결 없음 |
//! | [`abort_all_work`](Lifecycle::abort_all_work) | **허용** | 전부 중단 | **그대로** |
//!
//! **A pause is not a stop.** The agent behind a paused server keeps editing files and keeps
//! writing its transcript. What stops is *arriving* work: the loopback guard answers `503` and the
//! command core answers `command.rejected{paused}`.
//!
//! P2 removed the logout, device-revocation and lease endings with pairing, enrolment and the
//! permission lease: at T1/T2 there is no registration to end and no lease to lapse.
//!
//! Everything the coordinator drives is behind a small trait, which keeps this file off
//! `tauri::Manager` and lets the table be tested without a tray, a browser or a CLI.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use serde_json::json;

use crate::runtime::context::EventScope;
use crate::runtime::{conversations, sessions, RuntimeContext};
use crate::state::ConnectionStatus;
use crate::transport::PausedDeployments;

/// `runtime.error` code for work the person at this computer stopped on purpose (design §8's 전체
/// 작업 중단). Distinct from a runner failing: nothing is wrong, and the
/// browser should say so rather than offering a retry of something nobody wants retried.
pub const EVENT_CODE_ABORTED_BY_USER: &str = "aborted_by_user";

type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

// ---------------------------------------------------------------------------
// The seams
// ---------------------------------------------------------------------------

/// Ending a server's work: 전체 작업 중단 *stops* the session (the process tree goes). Per
/// deployment (D8).
pub trait SessionControl: Send + Sync {
    /// Terminates every session, answering the ids it stopped.
    fn stop_deployment<'a>(&'a self, deployment_id: &'a str) -> BoxFuture<'a, Vec<String>>;
}

impl SessionControl for sessions::SessionStore {
    fn stop_deployment<'a>(&'a self, deployment_id: &'a str) -> BoxFuture<'a, Vec<String>> {
        Box::pin(async move { sessions::stop_deployment(self, deployment_id).await })
    }
}

/// Where the app's server list comes from. A closure rather than a trait: the only caller reads
/// `deployments` out of the protected store, and a test wants a fixed list.
pub type DeploymentIds = Arc<dyn Fn() -> Vec<String> + Send + Sync>;

/// Where a connection status change goes: `AppState` plus a tray redraw, in the app.
pub type StatusSink = Arc<dyn Fn(&str, ConnectionStatus) + Send + Sync>;

// ---------------------------------------------------------------------------
// What an operation did
// ---------------------------------------------------------------------------

/// What [`Lifecycle::abort_all_work`] reached. Reported so the tray — and a test — can tell "there
/// was nothing running" from "something was running and is not any more".
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AbortReport {
    pub sessions_stopped: usize,
}

impl AbortReport {
    pub fn is_empty(&self) -> bool {
        self.sessions_stopped == 0
    }
}

/// Why a server's work ended, for the message the browser is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndReason {
    UserAbort,
}

impl EndReason {
    fn message(self) -> &'static str {
        match self {
            EndReason::UserAbort => "사용자가 전체 작업을 중단했습니다",
        }
    }

    /// The `runtime.error` code.
    fn code(self) -> &'static str {
        match self {
            EndReason::UserAbort => EVENT_CODE_ABORTED_BY_USER,
        }
    }
}

// ---------------------------------------------------------------------------
// The coordinator
// ---------------------------------------------------------------------------

pub struct Lifecycle {
    ctx: Arc<dyn RuntimeContext>,
    pauses: Arc<PausedDeployments>,
    sessions: Arc<dyn SessionControl>,
    deployment_ids: DeploymentIds,
    status: Mutex<Option<StatusSink>>,
    /// The command core's elevation table (S-01), so 전체 작업 중단 ends every page's elevation too.
    elevations: Mutex<Option<Arc<crate::runtime::permissions::Elevations>>>,
}

impl Lifecycle {
    pub fn new(
        ctx: Arc<dyn RuntimeContext>,
        pauses: Arc<PausedDeployments>,
        sessions: Arc<dyn SessionControl>,
        deployment_ids: DeploymentIds,
    ) -> Arc<Lifecycle> {
        Arc::new(Lifecycle {
            ctx,
            pauses,
            sessions,
            deployment_ids,
            status: Mutex::new(None),
            elevations: Mutex::new(None),
        })
    }

    pub fn set_status_sink(&self, sink: StatusSink) {
        *self.status.lock().expect("lifecycle lock") = Some(sink);
    }

    pub fn set_elevations(&self, elevations: Arc<crate::runtime::permissions::Elevations>) {
        *self.elevations.lock().expect("lifecycle lock") = Some(elevations);
    }

    /// S-01: what this computer granted to an origin's pages ends when the origin is removed.
    pub fn origin_removed(&self, deployment_id: &str) {
        if let Some(elevations) = self.elevations.lock().expect("lifecycle lock").as_ref() {
            elevations.end_origin(deployment_id);
        }
    }

    /// The pause table, for the guard and the command core to be built from.
    pub fn pauses(&self) -> &Arc<PausedDeployments> {
        &self.pauses
    }

    // ---- 연결 일시 중지 ----

    /// Blocks new requests for one server, leaving everything that is running alone.
    ///
    /// Nothing is torn down: the sessions keep their children. See the table in the module header.
    pub fn pause(&self, deployment_id: &str) {
        self.pauses.set(deployment_id, true);
        self.announce(deployment_id, ConnectionStatus::Paused);
    }

    /// Lifts a pause and puts the row back on the status a row starts in (`AppState::set_deployments`).
    pub fn resume(&self, deployment_id: &str) {
        self.pauses.set(deployment_id, false);
        self.announce(deployment_id, ConnectionStatus::Connected);
    }

    /// Every server at once. No menu offers it since the tray's 연결 일시 중지 ▸ 전체 went (IST-86-3).
    pub fn pause_all(&self, paused: bool) {
        self.pauses.set_all(paused);
        for id in self.deployments() {
            if paused {
                self.announce(&id, ConnectionStatus::Paused);
            } else {
                self.resume(&id);
            }
        }
    }

    pub fn is_paused(&self, deployment_id: &str) -> bool {
        self.pauses.is_paused(deployment_id)
    }

    // ---- 전체 작업 중단 ----

    /// Stops everything this computer is running, for every server, and pauses nothing.
    ///
    /// The separate menu item design §8 asks for. New work is still accepted afterwards — somebody
    /// who wants the connection closed as well pauses it, and the two being one button is exactly
    /// the confusion the design separates.
    pub async fn abort_all_work(&self) -> AbortReport {
        // S-01: what this computer granted to pages ends before the work does.
        if let Some(elevations) = self.elevations.lock().expect("lifecycle lock").as_ref() {
            elevations.end_all();
        }
        let mut report = AbortReport::default();
        for id in self.deployments() {
            let one = self.end_work(&id, EndReason::UserAbort).await;
            report.sessions_stopped += one.sessions_stopped;
        }
        report
    }

    /// Stops one server's running work: its sessions.
    async fn end_work(&self, deployment_id: &str, reason: EndReason) -> AbortReport {
        let stopped = self.sessions.stop_deployment(deployment_id).await;
        self.report_stopped(deployment_id, &stopped, reason);
        AbortReport {
            sessions_stopped: stopped.len(),
        }
    }

    /// Tells the browser, per conversation, that its turn was ended and why.
    ///
    /// Per conversation because that is where the message is read: a conversation-scoped
    /// `runtime.error` lands in the transcript the page is already polling. A session with no
    /// conversation (a quick chat, a trigger job) has nobody polling it, so those collapse into one
    /// deployment-scoped event rather than being dropped — the settings window and the tray read
    /// that stream.
    fn report_stopped(&self, deployment_id: &str, stopped: &[String], reason: EndReason) {
        let payload = |extra: serde_json::Value| {
            let mut base = json!({
                "code": reason.code(),
                "message": reason.message(),
                "fatal": false,
            });
            if let (Some(base), Some(extra)) = (base.as_object_mut(), extra.as_object()) {
                for (key, value) in extra {
                    base.insert(key.clone(), value.clone());
                }
            }
            base
        };

        let mut orphans = 0;
        for session_id in stopped {
            match conversations::conversation_of_session(self.ctx.as_ref(), deployment_id, session_id)
            {
                Ok(Some(conversation_id)) => self.ctx.emit(
                    EventScope::Conversation {
                        deployment_id: deployment_id.to_string(),
                        conversation_id,
                    },
                    "runtime.error",
                    payload(json!({})),
                ),
                // No join, or no store to read it from. Either way there is no transcript to put
                // this in.
                _ => orphans += 1,
            }
        }
        if orphans > 0 || stopped.is_empty() {
            self.ctx.emit(
                EventScope::Deployment(deployment_id.to_string()),
                "runtime.error",
                payload(json!({ "interrupted": stopped.len(), "unattached": orphans })),
            );
        }
    }

    fn deployments(&self) -> Vec<String> {
        (self.deployment_ids)()
    }

    fn announce(&self, deployment_id: &str, status: ConnectionStatus) {
        if let Some(sink) = self.status.lock().expect("lifecycle lock").clone() {
            sink(deployment_id, status);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::test_ctx::InMemoryRuntimeContext;

    const A: &str = "https://issue.example-a.test";
    const B: &str = "http://localhost:5173";

    #[derive(Default)]
    struct FakeSessions {
        stopped: Mutex<Vec<String>>,
        live: Mutex<Vec<(String, String)>>,
    }

    impl FakeSessions {
        fn with_session(deployment_id: &str, session_id: &str) -> Arc<FakeSessions> {
            let fake = FakeSessions::default();
            fake.live
                .lock()
                .unwrap()
                .push((deployment_id.to_string(), session_id.to_string()));
            Arc::new(fake)
        }
    }

    impl SessionControl for FakeSessions {
        fn stop_deployment<'a>(&'a self, deployment_id: &'a str) -> BoxFuture<'a, Vec<String>> {
            Box::pin(async move {
                self.stopped.lock().unwrap().push(deployment_id.to_string());
                let mut live = self.live.lock().unwrap();
                let mine: Vec<String> = live
                    .iter()
                    .filter(|(d, _)| d == deployment_id)
                    .map(|(_, s)| s.clone())
                    .collect();
                live.retain(|(d, _)| d != deployment_id);
                mine
            })
        }
    }

    struct Harness {
        lifecycle: Arc<Lifecycle>,
        sessions: Arc<FakeSessions>,
        statuses: Arc<Mutex<Vec<(String, ConnectionStatus)>>>,
        pauses: Arc<PausedDeployments>,
    }

    fn harness(sessions: Arc<FakeSessions>) -> Harness {
        let ctx: Arc<dyn RuntimeContext> = Arc::new(InMemoryRuntimeContext::new());
        let pauses = Arc::new(PausedDeployments::new());
        let statuses = Arc::new(Mutex::new(Vec::new()));

        let lifecycle = Lifecycle::new(
            Arc::clone(&ctx),
            Arc::clone(&pauses),
            Arc::clone(&sessions) as Arc<dyn SessionControl>,
            Arc::new(|| vec![A.to_string(), B.to_string()]),
        );
        let recorder = Arc::clone(&statuses);
        lifecycle.set_status_sink(Arc::new(move |id: &str, status| {
            recorder.lock().unwrap().push((id.to_string(), status));
        }));

        Harness {
            lifecycle,
            sessions,
            statuses,
            pauses,
        }
    }

    /// A pause is a refusal, not a stop: the table is set, the status moves, and nothing was asked
    /// to end.
    #[tokio::test]
    async fn pausing_blocks_new_work_and_ends_none() {
        let h = harness(FakeSessions::with_session(A, "s1"));
        h.lifecycle.pause(A);

        assert!(h.pauses.is_paused(A), "the guard and the core read this");
        assert!(!h.pauses.is_paused(B), "one server only (D8)");
        assert!(h.sessions.stopped.lock().unwrap().is_empty());
        assert_eq!(
            h.statuses.lock().unwrap().as_slice(),
            [(A.to_string(), ConnectionStatus::Paused)]
        );

        h.lifecycle.resume(A);
        assert!(!h.pauses.is_paused(A));
        // Back to the status a row starts in (`AppState::set_deployments`).
        assert_eq!(
            h.statuses.lock().unwrap().last().cloned(),
            Some((A.to_string(), ConnectionStatus::Connected))
        );
    }

    /// 전체 covers every server, and lifting it lifts every one — including a server that had been
    /// paused on its own.
    #[tokio::test]
    async fn pause_all_covers_every_server_and_resumes_every_one() {
        let h = harness(Arc::new(FakeSessions::default()));
        h.lifecycle.pause(A);
        h.lifecycle.pause_all(true);
        assert!(h.pauses.is_paused(A) && h.pauses.is_paused(B));

        h.lifecycle.pause_all(false);
        assert!(!h.pauses.is_paused(A), "no server is left paused by a flag nobody can see");
        assert!(!h.pauses.is_paused(B));
    }

    /// S-01: 전체 작업 중단 also ends every elevation this computer granted to a page.
    #[tokio::test]
    async fn aborting_all_work_ends_every_elevation() {
        use crate::runtime::permissions::{Elevation, Elevations, GrantKey};
        let h = harness(FakeSessions::with_session(A, "s1"));
        let elevations = Arc::new(Elevations::new());
        let (a, b) = (GrantKey::new(A, None, "rnr_a", "/w", "default"), GrantKey::new(B, None, "rnr_b", "/w", "default"));
        assert!(elevations.grant(&a, "conv_a", Elevation::Bypass, elevations.grant_generation(A, &a.account, "rnr_a", "conv_a")));
        assert!(elevations.grant(&b, "conv_b", Elevation::Approve, elevations.grant_generation(B, &b.account, "rnr_b", "conv_b")));
        h.lifecycle.set_elevations(Arc::clone(&elevations));

        h.lifecycle.abort_all_work().await;
        assert_eq!(elevations.level(&a), Elevation::None);
        assert_eq!(elevations.level(&b), Elevation::None);
    }

    /// S-01: removing an origin ends its grants and no other origin's — and a question of it that was
    /// on screen while it was removed grants nothing when answered.
    #[tokio::test]
    async fn removing_an_origin_ends_its_elevations() {
        use crate::runtime::permissions::{Elevation, Elevations, GrantKey};
        let h = harness(FakeSessions::with_session(A, "s1"));
        let elevations = Arc::new(Elevations::new());
        let of = |d: &str| GrantKey::new(d, None, "rnr", "/w", "default");
        let generation = |d: &str, c: &str| elevations.grant_generation(d, &of(d).account, "rnr", c);
        assert!(elevations.grant(&of(A), "conv_a", Elevation::Approve, generation(A, "conv_a")));
        assert!(elevations.grant(&of(B), "conv_b", Elevation::Approve, generation(B, "conv_b")));
        let asked_before = generation(A, "conv_c");
        h.lifecycle.set_elevations(Arc::clone(&elevations));

        h.lifecycle.origin_removed(A);
        assert_eq!(elevations.level(&of(A)), Elevation::None);
        assert_eq!(elevations.level(&of(B)), Elevation::Approve);
        assert!(!elevations.grant(&of(A), "conv_c", Elevation::Approve, asked_before), "a yes to a question asked before");
        assert!(elevations.grant(&of(A), "conv_c", Elevation::Approve, generation(A, "conv_c")), "a new question may grant");
    }

    /// 전체 작업 중단 stops work everywhere and changes no connection status — it is the separate
    /// menu item, not a pause.
    #[tokio::test]
    async fn aborting_all_work_stops_work_and_leaves_the_connections_alone() {
        let sessions = FakeSessions::with_session(A, "s1");
        sessions
            .live
            .lock()
            .unwrap()
            .push((B.to_string(), "s2".to_string()));
        let h = harness(sessions);

        let report = h.lifecycle.abort_all_work().await;
        assert_eq!(report.sessions_stopped, 2, "every server's sessions");

        assert!(!h.pauses.is_paused(A), "aborting work does not pause");
        assert!(
            h.statuses.lock().unwrap().is_empty(),
            "no status moved: the connections are still up"
        );
    }
}
