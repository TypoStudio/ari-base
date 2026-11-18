//! Pausing, stopping, signing out and being revoked — one coordinator (RLY-5-4).
//!
//! Design §8 puts four different endings next to each other, and the whole ticket is that they are
//! *different*:
//!
//! > 연결 일시 중지는 신규 요청을 차단하되 실행 중 작업을 임의로 끊지 않으며, 전체 작업 중단은 별도
//! > 메뉴다. 로그아웃은 해당 계정의 작업·연결·파생 자격 증명을 종료·회수하고 캐시를 비운다.
//!
//! | | 신규 요청 | 실행 중 작업 | 임대 갱신 | 트리거 폴링 | 자격 증명 | 페어링 | 상태 |
//! |---|---|---|---|---|---|---|---|
//! | [`pause`](Lifecycle::pause) | 거부(503 · `paused`) | **유지** | 계속 | 멈춤 | 유지 | 유지 | 일시 중지 |
//! | [`resume`](Lifecycle::resume) | 허용 | — | 계속 | 재개 | 유지 | 유지 | 임대 상태 |
//! | [`abort_all_work`](Lifecycle::abort_all_work) | **허용** | 전부 중단 | 계속 | 계속 | 유지 | 유지 | **그대로** |
//! | [`logout`](Lifecycle::logout) | 거부 | 그 서버만 중단 | 멈춤 | 멈춤 | 회수·삭제 | **함께 회수** | 다시 인증 필요 |
//! | [`logout_account`](Lifecycle::logout_account) | 그 계정 브라우저만 거부 | 그 계정만 중단 | 그 계정만 멈춤 | 그 계정만 멈춤 | 그 계정만 회수 | 그 계정만 회수 | 남은 계정의 임대 상태 |
//! | [`device_revoked`](Lifecycle::device_revoked) · [`org_access_lost`](Lifecycle::org_access_lost) | 거부 | 즉시 중단 | 멈춤 | 멈춤 | 회수·삭제 | 유지 | 다시 인증 필요 |
//! | [`lease_expired`](Lifecycle::lease_expired) | 거부(임대) | 중단 | 계속(재시도) | 멈춤 | 유지 | 유지 | 연결 안 됨 |
//!
//! Two of those rows are the ones that get implemented wrongly by accident, so they are stated
//! rather than left to the code:
//!
//!  - **A pause is not a stop.** The agent behind a paused server keeps editing files and keeps
//!    writing its transcript. What stops is *arriving* work: the loopback guard answers `503` and
//!    the command core answers `command.rejected{paused}`. Pausing is also not a logout — the lease
//!    keeps being renewed, because letting it lapse would turn a two-minute pause into a
//!    re-authentication.
//!  - **A logout *is* a device removal now (RLY-4-10).** It used to be the opposite, and the change
//!    is not a policy reversal — it is that the thing being given up changed. The app's credential
//!    used to be a separate device-code login, so signing out could leave the pairing standing;
//!    the credential **is** the pairing now, minted by `approve` and destroyed by
//!    `DELETE /api/agent/devices/:deviceId`. So 로그아웃 is 이 서버 연결 해제: the device row is
//!    revoked on the server and here, and the browser approvals that hung off it go with it (they
//!    join a live enrolment — `enrollment::load_approved_browsers`). Signing back in means pairing
//!    again, which is now one native window rather than a window plus a browser sign-in.
//!
//! ## Several accounts per deployment (IST-75)
//!
//! A connection is `(deployment_id, account_user_id)`. Several accounts — possibly in different orgs
//! — can be paired to one server at once: each pairing is its own device on the server with its own
//! agent token, its own permission lease and its own trigger loop, and every credential lookup names
//! the account it acts as (a conversation's, a browser approval's, a trigger connection's). A second
//! account pairing a server *adds* a connection; the same account pairing again replaces only its
//! own (the server revokes that owner's earlier device of this computer, across orgs).
//!
//! So endings come in two widths:
//!
//!  - **Per account** — [`logout_account`](Lifecycle::logout_account) (the settings window's
//!    per-account disconnect) and an account's own device revocation or lost org access. That
//!    account's lease and trigger loop stop, its claimed trigger job is aborted, the sessions of its
//!    conversations stop, its browsers' loopback sessions close, its device is revoked on the server,
//!    its credentials go and its registration row is revoked. The server's other accounts keep all of
//!    theirs, and the server's status is re-read from the leases that remain. Deployment-wide caches
//!    (the logins file, the MCP token file, the sessions index) are not deleted — only that account's
//!    entries are removed. When the account is the server's **last** live one, this is exactly
//!    [`logout`](Lifecycle::logout).
//!  - **Per server** — [`logout`](Lifecycle::logout) ends every account.
//!
//! Things that cannot be told apart by account are still per server: dispatch jobs, a pause, and
//! 전체 작업 중단.
//!
//! ## Why a coordinator and not six call sites
//!
//! Every one of these endings has to touch the same five things — sessions, jobs, the trigger
//! worker, the lease loop, the loopback session table — and the interesting failure is always a
//! *missing* one: a logout that leaves the trigger loop polling, an abort that forgets the server
//! still thinks a job is running, a revocation that stops new turns while an agent carries on. With
//! one object the table above is a set of methods rather than a set of conventions, and the lease
//! manager's own interrupt becomes [`lease_expired`] instead of a second copy of it (it reaches this
//! through [`SessionInterrupter`], which is the seam it already had).
//!
//! Everything the coordinator drives is behind a small trait, for the reason
//! [`super::lease::SessionInterrupter`] is: it keeps this file off `tauri::Manager` and lets the
//! whole table be tested without a tray, a browser or a CLI.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use serde_json::json;

use crate::runtime::context::{DeploymentFile, EventScope};
use crate::runtime::jobs::{JobStatus, JobStore};
use crate::runtime::{conversations, logins, sessions, RuntimeContext};
use crate::state::ConnectionStatus;
use crate::storage::secrets::SecretScope;
use crate::transport::{ApprovedBrowsers, PausedDeployments};

use super::lease::{LeaseGate, SessionInterrupter};

/// ISO-8601, the spelling every timestamp column in this schema uses.
fn iso_now(now_ms: u64) -> String {
    chrono::DateTime::from_timestamp_millis(now_ms as i64)
        .unwrap_or_else(chrono::Utc::now)
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// `runtime.error` code for work the person at this computer stopped on purpose (design §8's 전체
/// 작업 중단). Distinct from `lease_expired` and from a runner failing: nothing is wrong, and the
/// browser should say so rather than offering a retry of something nobody wants retried.
pub const EVENT_CODE_ABORTED_BY_USER: &str = "aborted_by_user";

type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

// ---------------------------------------------------------------------------
// The seams
// ---------------------------------------------------------------------------

/// Ending a server's work, gently or firmly.
///
/// Two methods because design §8 asks for two different things: a lease running out *interrupts* the
/// turn (the CLI is told to stop what it is doing and stays alive), while 전체 작업 중단 and a logout
/// *stop* the session (the process tree goes). Both are per deployment (D8).
pub trait SessionControl: Send + Sync {
    /// Interrupts every in-flight turn, answering how many were reached.
    fn interrupt_deployment<'a>(&'a self, deployment_id: &'a str) -> BoxFuture<'a, usize>;

    /// Terminates every session, answering the ids it stopped.
    fn stop_deployment<'a>(&'a self, deployment_id: &'a str) -> BoxFuture<'a, Vec<String>>;

    /// The ids of every session of that deployment — what an account-scoped ending picks its own
    /// sessions out of (IST-75).
    fn session_ids<'a>(&'a self, deployment_id: &'a str) -> BoxFuture<'a, Vec<String>>;

    /// Interrupts the named sessions only, answering how many were reached.
    fn interrupt_sessions<'a>(
        &'a self,
        deployment_id: &'a str,
        ids: &'a [String],
    ) -> BoxFuture<'a, usize>;

    /// Terminates the named sessions only, answering the ids it stopped.
    fn stop_sessions<'a>(
        &'a self,
        deployment_id: &'a str,
        ids: &'a [String],
    ) -> BoxFuture<'a, Vec<String>>;
}

impl SessionControl for sessions::SessionStore {
    fn interrupt_deployment<'a>(&'a self, deployment_id: &'a str) -> BoxFuture<'a, usize> {
        // The same loop `lease::SessionInterrupter` runs, and deliberately the same one: an
        // interrupt is an interrupt whoever asked for it.
        Box::pin(async move { SessionInterrupter::interrupt_deployment(self, deployment_id).await })
    }

    fn stop_deployment<'a>(&'a self, deployment_id: &'a str) -> BoxFuture<'a, Vec<String>> {
        Box::pin(async move { sessions::stop_deployment(self, deployment_id).await })
    }

    fn session_ids<'a>(&'a self, deployment_id: &'a str) -> BoxFuture<'a, Vec<String>> {
        Box::pin(async move {
            self.list(deployment_id)
                .await
                .into_iter()
                .map(|session| session.id)
                .collect()
        })
    }

    fn interrupt_sessions<'a>(
        &'a self,
        deployment_id: &'a str,
        ids: &'a [String],
    ) -> BoxFuture<'a, usize> {
        Box::pin(async move {
            let mut reached = 0;
            for id in ids {
                if sessions::interrupt(self, deployment_id, id).await.is_ok() {
                    reached += 1;
                }
            }
            reached
        })
    }

    fn stop_sessions<'a>(
        &'a self,
        deployment_id: &'a str,
        ids: &'a [String],
    ) -> BoxFuture<'a, Vec<String>> {
        Box::pin(async move {
            let mut stopped = Vec::new();
            for id in ids {
                if sessions::stop(self, deployment_id, id).await.is_ok() {
                    stopped.push(id.clone());
                }
            }
            stopped
        })
    }
}

/// The personal-trigger worker, as this file needs it (RLY-3-7).
pub trait TriggerControl: Send + Sync {
    /// Deregisters the server's polling loop. Used by a logout and a revocation — **not** by a
    /// pause, which stops polling through the lease gate ([`PausableLeaseGate`]) so that resuming
    /// needs no enrolment to be read back.
    fn stop_polling(&self, deployment_id: &str);

    /// Tells the server its claimed job was aborted and kills its session. `false` when there was
    /// none.
    fn abort_running<'a>(&'a self, deployment_id: &'a str, reason: &'a str) -> BoxFuture<'a, bool>;

    /// [`stop_polling`](TriggerControl::stop_polling) for one account of the server (IST-75).
    fn stop_polling_account(&self, deployment_id: &str, account_user_id: &str);

    /// [`abort_running`](TriggerControl::abort_running) for one account of the server (IST-75).
    fn abort_running_account<'a>(
        &'a self,
        deployment_id: &'a str,
        account_user_id: &'a str,
        reason: &'a str,
    ) -> BoxFuture<'a, bool>;
}

impl TriggerControl for crate::runtime::triggers::TriggerWorker {
    fn stop_polling(&self, deployment_id: &str) {
        self.stop_for(deployment_id);
    }

    fn abort_running<'a>(&'a self, deployment_id: &'a str, reason: &'a str) -> BoxFuture<'a, bool> {
        Box::pin(async move { self.abort_running(deployment_id, reason).await })
    }

    fn stop_polling_account(&self, deployment_id: &str, account_user_id: &str) {
        self.stop_account(deployment_id, account_user_id);
    }

    fn abort_running_account<'a>(
        &'a self,
        deployment_id: &'a str,
        account_user_id: &'a str,
        reason: &'a str,
    ) -> BoxFuture<'a, bool> {
        Box::pin(async move {
            self.abort_running_account(deployment_id, account_user_id, reason)
                .await
        })
    }
}

/// The permission lease (RLY-2-11), as this file needs it.
pub trait LeaseControl: Send + Sync {
    /// Stops renewing for one server and forgets its lease. The server's own copy expires on its
    /// clock, so nothing has to be told.
    fn stop_renewing(&self, deployment_id: &str);

    /// What that server's leases say its connection is doing — the best of its accounts' — for the
    /// moment a pause is lifted or an account leaves. `None` when no account is registered.
    fn connection_status(&self, deployment_id: &str) -> Option<ConnectionStatus>;

    /// [`stop_renewing`](LeaseControl::stop_renewing) for one account of the server (IST-75).
    fn stop_renewing_account(&self, deployment_id: &str, account_user_id: &str);
}

impl LeaseControl for super::lease::LeaseManager {
    fn stop_renewing(&self, deployment_id: &str) {
        self.stop_for(deployment_id);
    }

    fn stop_renewing_account(&self, deployment_id: &str, account_user_id: &str) {
        self.stop_account(deployment_id, account_user_id);
    }

    fn connection_status(&self, deployment_id: &str) -> Option<ConnectionStatus> {
        self.state(deployment_id).map(|state| state.connection_status())
    }
}

/// The loopback connection sessions (RLY-2-5).
pub trait LoopbackSessions: Send + Sync {
    /// Closes every session bound to that server, answering how many. The next request from those
    /// tabs is a 401 and they re-run the handshake.
    fn revoke_deployment(&self, deployment_id: &str) -> usize;

    /// Closes the sessions of the browsers that act as one account of that server (IST-75).
    fn revoke_account(&self, deployment_id: &str, account_user_id: &str) -> usize;
}

impl LoopbackSessions for crate::transport::SessionRegistry {
    fn revoke_deployment(&self, deployment_id: &str) -> usize {
        crate::transport::SessionRegistry::revoke_deployment(self, deployment_id)
    }

    fn revoke_account(&self, deployment_id: &str, account_user_id: &str) -> usize {
        crate::transport::SessionRegistry::revoke_account(self, deployment_id, account_user_id)
    }
}

/// The app hands over the whole transport rather than the registry: the registry is a field of it,
/// and only the transport is behind an `Arc`.
impl LoopbackSessions for crate::transport::LocalTransport {
    fn revoke_deployment(&self, deployment_id: &str) -> usize {
        self.sessions.revoke_deployment(deployment_id)
    }

    fn revoke_account(&self, deployment_id: &str, account_user_id: &str) -> usize {
        self.sessions.revoke_account(deployment_id, account_user_id)
    }
}

/// Ending one account's registration on one server: revoke there, clear here.
///
/// The production implementation is [`DeviceLogout`](super::disconnect::DeviceLogout) — RLY-4-10's
/// signed `DELETE /api/agent/devices/:deviceId`, which takes the agent token with it. Behind a
/// trait so the table below can be tested without a server.
pub trait AccountLogout: Send + Sync {
    /// `true` when the server agreed. The local teardown is unconditional either way, so a `false`
    /// is a message for the user and not a failure of the sign-out.
    fn logout_account<'a>(
        &'a self,
        deployment_id: &'a str,
        user_id: &'a str,
    ) -> BoxFuture<'a, bool>;
}

/// Where the app's server list comes from. A closure rather than a trait: the only caller reads
/// `deployments` out of the protected store, and a test wants a fixed list.
pub type DeploymentIds = Arc<dyn Fn() -> Vec<String> + Send + Sync>;

/// Where a connection status change goes: `AppState` plus a tray redraw, in the app.
pub type StatusSink = Arc<dyn Fn(&str, ConnectionStatus) + Send + Sync>;

/// A [`LeaseGate`] that also refuses a paused server.
///
/// This is how "trigger polling stops while paused" happens without the pause having to deregister
/// anything: the trigger worker already asks its gate before every poll (design §8 — 서버에 연결할
/// 수 없으면 새 작업·자동 재개를 거부한다), and a pause is the same answer for a different reason.
/// Resuming therefore needs no bookkeeping at all, which is what keeps a pause from being able to
/// lose a server's enrolment.
pub struct PausableLeaseGate {
    inner: Arc<dyn LeaseGate>,
    pauses: Arc<PausedDeployments>,
}

impl PausableLeaseGate {
    pub fn new(inner: Arc<dyn LeaseGate>, pauses: Arc<PausedDeployments>) -> PausableLeaseGate {
        PausableLeaseGate { inner, pauses }
    }
}

impl LeaseGate for PausableLeaseGate {
    fn is_active(&self, deployment_id: &str) -> bool {
        !self.pauses.is_paused(deployment_id) && self.inner.is_active(deployment_id)
    }
}

// ---------------------------------------------------------------------------
// What an operation did
// ---------------------------------------------------------------------------

/// What [`Lifecycle::abort_all_work`] reached. Reported so the tray — and a test — can tell "there
/// was nothing running" from "something was running and is not any more".
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AbortReport {
    pub sessions_stopped: usize,
    pub jobs_cancelled: usize,
    pub trigger_jobs_aborted: usize,
}

impl AbortReport {
    pub fn is_empty(&self) -> bool {
        self.sessions_stopped == 0 && self.jobs_cancelled == 0 && self.trigger_jobs_aborted == 0
    }
}

/// What [`Lifecycle::logout`] did to one server.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LogoutReport {
    /// Accounts whose credentials were cleared here.
    pub accounts: Vec<String>,
    /// How many of them the server also destroyed its own copy of.
    pub revoked: usize,
    pub sessions_stopped: usize,
    pub jobs_cancelled: usize,
    pub loopback_sessions_closed: usize,
}

/// Why a server's work ended, for the message the browser is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndReason {
    UserAbort,
    Logout,
    DeviceRevoked,
    OrgAccessLost,
}

impl EndReason {
    fn message(self) -> &'static str {
        match self {
            EndReason::UserAbort => "사용자가 전체 작업을 중단했습니다",
            EndReason::Logout => "이 서버에서 로그아웃해 실행 중 작업을 중단했습니다",
            EndReason::DeviceRevoked => "기기 등록이 회수되어 실행 중 작업을 중단했습니다",
            EndReason::OrgAccessLost => "조직 접근 권한이 없어 실행 중 작업을 중단했습니다",
        }
    }

    /// The `runtime.error` code. Everything that is not the user's own decision keeps its own code,
    /// because the browser offers different things for "you stopped this" and "your access ended".
    fn code(self) -> &'static str {
        match self {
            EndReason::UserAbort => EVENT_CODE_ABORTED_BY_USER,
            EndReason::Logout => "logged_out",
            EndReason::DeviceRevoked => "device_revoked",
            EndReason::OrgAccessLost => "org_access_lost",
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
    jobs: JobStore,
    accounts: Arc<dyn AccountLogout>,
    deployment_ids: DeploymentIds,
    status: Mutex<Option<StatusSink>>,
    // Set after construction: the app builds the transport, the leases and the trigger worker in
    // that order, and any of the three can be absent on a machine whose credential store refused.
    triggers: Mutex<Option<Arc<dyn TriggerControl>>>,
    leases: Mutex<Option<Arc<dyn LeaseControl>>>,
    loopback: Mutex<Option<Arc<dyn LoopbackSessions>>>,
    /// The in-memory browser registry, so ending a registration can drop the approvals that hung
    /// off it without waiting for a restart (RLY-4-10). Absent on a build with no loopback listener.
    browsers: Mutex<Option<Arc<ApprovedBrowsers>>>,
}

impl Lifecycle {
    pub fn new(
        ctx: Arc<dyn RuntimeContext>,
        pauses: Arc<PausedDeployments>,
        sessions: Arc<dyn SessionControl>,
        jobs: JobStore,
        accounts: Arc<dyn AccountLogout>,
        deployment_ids: DeploymentIds,
    ) -> Arc<Lifecycle> {
        Arc::new(Lifecycle {
            ctx,
            pauses,
            sessions,
            jobs,
            accounts,
            deployment_ids,
            status: Mutex::new(None),
            triggers: Mutex::new(None),
            leases: Mutex::new(None),
            loopback: Mutex::new(None),
            browsers: Mutex::new(None),
        })
    }

    pub fn set_status_sink(&self, sink: StatusSink) {
        *self.status.lock().expect("lifecycle lock") = Some(sink);
    }

    pub fn set_triggers(&self, triggers: Arc<dyn TriggerControl>) {
        *self.triggers.lock().expect("lifecycle lock") = Some(triggers);
    }

    pub fn set_leases(&self, leases: Arc<dyn LeaseControl>) {
        *self.leases.lock().expect("lifecycle lock") = Some(leases);
    }

    pub fn set_loopback(&self, loopback: Arc<dyn LoopbackSessions>) {
        *self.loopback.lock().expect("lifecycle lock") = Some(loopback);
    }

    pub fn set_browsers(&self, browsers: Arc<ApprovedBrowsers>) {
        *self.browsers.lock().expect("lifecycle lock") = Some(browsers);
    }

    /// The pause table, for the guard and the command core to be built from.
    pub fn pauses(&self) -> &Arc<PausedDeployments> {
        &self.pauses
    }

    // ---- 연결 일시 중지 ----

    /// Blocks new requests for one server, leaving everything that is running alone.
    ///
    /// Nothing is torn down: the lease keeps renewing (a pause is not a logout), the sessions keep
    /// their children, and the trigger loop stops asking only because its gate now says no. See the
    /// table in the module header.
    pub fn pause(&self, deployment_id: &str) {
        self.pauses.set(deployment_id, true);
        self.announce(deployment_id, ConnectionStatus::Paused);
    }

    /// Lifts a pause and puts the lease's own verdict back on the tray.
    pub fn resume(&self, deployment_id: &str) {
        self.pauses.set(deployment_id, false);
        let status = self
            .leases
            .lock()
            .expect("lifecycle lock")
            .as_ref()
            .and_then(|leases| leases.connection_status(deployment_id))
            // A server with no lease loop — never paired, or a build with no credential store — has
            // nothing to connect with. The next heartbeat corrects it if there is one.
            .unwrap_or(ConnectionStatus::Unpaired);
        self.announce(deployment_id, status);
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
        let mut report = AbortReport::default();
        for id in self.deployments() {
            let one = self.end_work(&id, EndReason::UserAbort).await;
            report.sessions_stopped += one.sessions_stopped;
            report.jobs_cancelled += one.jobs_cancelled;
            report.trigger_jobs_aborted += one.trigger_jobs_aborted;
        }
        report
    }

    // ---- 로그아웃 ----

    /// Ends one server's work, connections and derived credentials — for every account connected
    /// to it — and clears its caches. The settings window's per-account
    /// disconnect is [`logout_account`](Lifecycle::logout_account).
    ///
    /// What survives: the project mappings and the templates. Those describe this computer's
    /// folders and this person's habits, they are not derived from a registration, and re-deriving
    /// them is manual work a sign-out has no business creating.
    ///
    /// What does **not** survive, since RLY-4-10: the registration itself and the browser approvals
    /// that hang off it. See the module header — the credential is the pairing now, so a sign-out
    /// that left the pairing standing would be leaving the credential standing.
    pub async fn logout(&self, deployment_id: &str) -> LogoutReport {
        self.stop_auto_connect(deployment_id);
        self.stop_connection(deployment_id);
        let ended = self.end_work(deployment_id, EndReason::Logout).await;

        let mut report = LogoutReport {
            sessions_stopped: ended.sessions_stopped,
            jobs_cancelled: ended.jobs_cancelled,
            ..LogoutReport::default()
        };

        // The browser's connection sessions. Their keys were agreed under a registration that is
        // about to be finished, so the next request is a 401 rather than a session that outlives it.
        let loopback = self.loopback.lock().expect("lifecycle lock").clone();
        if let Some(loopback) = loopback {
            report.loopback_sessions_closed = loopback.revoke_deployment(deployment_id);
        }

        // Every account: the remembered logins and the live registrations together, because a
        // registration whose server sent no credential has no logins row and still has a device to
        // revoke. `DeviceLogout` is RLY-4-10's: revoke that account's device on the server — which
        // destroys its agent token with it — give up the minted MCP credential, then clear both here.
        for account in self.accounts_of(deployment_id).await {
            if self.accounts.logout_account(deployment_id, &account).await {
                report.revoked += 1;
            }
            report.accounts.push(account);
        }
        self.clear_derived_credentials(deployment_id, &report.accounts, true);
        self.clear_login_caches(deployment_id);
        self.end_registration(deployment_id, None);

        // 다시 인증 필요, as the table at the top of this module records. `Unpaired` (연결 없음) was
        // tried here (RLY-5-49) on the reasoning that a deliberate sign-out leaves nothing to
        // re-authenticate — which is true, but the row is a decision that was written down, and two
        // tests defend it. Changing it is a call for whoever owns that table, not a side effect of
        // naming the never-connected state.
        self.announce(deployment_id, ConnectionStatus::ReauthRequired);
        report
    }

    /// Disconnects one account from one server, leaving the server's other accounts connected
    /// (IST-75) — the settings window's per-account 연결 해제.
    ///
    /// When it is the server's last live account this **is** [`logout`](Lifecycle::logout), so a
    /// single-account server behaves exactly as before. Otherwise only that account's connection
    /// ends: its loops, its claimed trigger job, the sessions of its conversations, its browsers'
    /// loopback sessions, its device on the server, its credentials and its registration row. The
    /// deployment-wide caches stay (only its own entries leave them), and the server's status is
    /// re-read from the leases that remain.
    pub async fn logout_account(&self, deployment_id: &str, account_user_id: &str) -> LogoutReport {
        if !self.has_other_account(deployment_id, account_user_id) {
            return self.logout(deployment_id).await;
        }
        self.end_account(deployment_id, account_user_id, EndReason::Logout)
            .await
    }

    /// The account-scoped ending [`logout_account`](Lifecycle::logout_account) and an account's own
    /// revocation share. The caller has already checked that another account stays connected.
    async fn end_account(
        &self,
        deployment_id: &str,
        account_user_id: &str,
        reason: EndReason,
    ) -> LogoutReport {
        self.stop_auto_connect(deployment_id);
        if let Some(leases) = self.leases.lock().expect("lifecycle lock").clone() {
            leases.stop_renewing_account(deployment_id, account_user_id);
        }
        if let Some(triggers) = self.triggers.lock().expect("lifecycle lock").clone() {
            triggers.stop_polling_account(deployment_id, account_user_id);
        }

        let ids = self.account_sessions(deployment_id, account_user_id).await;
        let stopped = self.sessions.stop_sessions(deployment_id, &ids).await;
        let triggers = self.triggers.lock().expect("lifecycle lock").clone();
        if let Some(triggers) = triggers {
            triggers
                .abort_running_account(deployment_id, account_user_id, reason.message())
                .await;
        }
        self.report_stopped(deployment_id, &stopped, reason);

        let mut report = LogoutReport {
            sessions_stopped: stopped.len(),
            ..LogoutReport::default()
        };
        let loopback = self.loopback.lock().expect("lifecycle lock").clone();
        if let Some(loopback) = loopback {
            report.loopback_sessions_closed = loopback.revoke_account(deployment_id, account_user_id);
        }
        if self
            .accounts
            .logout_account(deployment_id, account_user_id)
            .await
        {
            report.revoked += 1;
        }
        report.accounts.push(account_user_id.to_string());
        self.clear_derived_credentials(deployment_id, &report.accounts, false);
        self.end_registration(deployment_id, Some(account_user_id));

        // The server is still connected through its other accounts; say what their leases say.
        let status = self
            .leases
            .lock()
            .expect("lifecycle lock")
            .as_ref()
            .and_then(|leases| leases.connection_status(deployment_id))
            .unwrap_or(ConnectionStatus::Disconnected);
        self.announce(deployment_id, status);
        report
    }

    // ---- the lease loop's three endings ----

    /// The device was revoked on the server (RLY-2-11 detected it). Logout, plus the interrupt the
    /// lease manager has already started: design §8 — "회원 탈퇴·기기 회수·조직 접근 상실은 새 작업을
    /// 즉시 막고 실행 중 작업에도 통지 또는 임대 만료로 반영한다".
    pub async fn device_revoked(&self, deployment_id: &str) {
        self.revoked(deployment_id, EndReason::DeviceRevoked).await;
    }

    /// The owner is no longer a member of an org this device was enrolled for.
    pub async fn org_access_lost(&self, deployment_id: &str) {
        self.revoked(deployment_id, EndReason::OrgAccessLost).await;
    }

    /// One account's device was revoked on the server (IST-75). Ends that account only, unless it
    /// is the server's last, in which case it is [`device_revoked`](Lifecycle::device_revoked).
    pub async fn account_device_revoked(&self, deployment_id: &str, account_user_id: &str) {
        self.account_revoked(deployment_id, account_user_id, EndReason::DeviceRevoked)
            .await;
    }

    /// One account lost access to the org its device was enrolled for (IST-75). Same widths as
    /// [`account_device_revoked`](Lifecycle::account_device_revoked).
    pub async fn account_org_access_lost(&self, deployment_id: &str, account_user_id: &str) {
        self.account_revoked(deployment_id, account_user_id, EndReason::OrgAccessLost)
            .await;
    }

    async fn account_revoked(&self, deployment_id: &str, account_user_id: &str, reason: EndReason) {
        if self.has_other_account(deployment_id, account_user_id) {
            self.end_account(deployment_id, account_user_id, reason).await;
        } else {
            self.revoked(deployment_id, reason).await;
        }
    }

    async fn revoked(&self, deployment_id: &str, reason: EndReason) {
        self.stop_auto_connect(deployment_id);
        self.stop_connection(deployment_id);
        self.end_work(deployment_id, reason).await;
        // The credentials are finished on that server whatever this app does, so they are cleared
        // rather than left to look usable — and so is the registration, for the same reason as in
        // `logout`: the server has already ended it, and a local row saying otherwise is a row that
        // would let a browser connect to a computer that can no longer answer for it.
        let loopback = self.loopback.lock().expect("lifecycle lock").clone();
        if let Some(loopback) = loopback {
            loopback.revoke_deployment(deployment_id);
        }
        let accounts = self.accounts_of(deployment_id).await;
        for account in &accounts {
            self.accounts.logout_account(deployment_id, account).await;
        }
        self.clear_derived_credentials(deployment_id, &accounts, true);
        self.clear_login_caches(deployment_id);
        self.end_registration(deployment_id, None);
        self.announce(deployment_id, ConnectionStatus::ReauthRequired);
    }

    /// The lease ran out. Interrupts that server's turns and nothing else — the connection is not
    /// finished, the next heartbeat may well restore it, and the credentials are still good.
    ///
    /// This is the effect the lease manager used to apply itself; it reaches it through
    /// [`SessionInterrupter`] now so that "what happens when work has to stop" is in one file. The
    /// *trigger* stays there: only the lease loop knows when a lease has run out.
    pub async fn lease_expired(&self, deployment_id: &str) -> usize {
        self.sessions.interrupt_deployment(deployment_id).await
    }

    /// One account's lease ran out or was refused (IST-75). Interrupts that account's turns; with no
    /// other account connected to the server, every turn of the server, as before.
    pub async fn account_lease_expired(&self, deployment_id: &str, account_user_id: &str) -> usize {
        if !self.has_other_account(deployment_id, account_user_id) {
            return self.lease_expired(deployment_id).await;
        }
        let ids = self.account_sessions(deployment_id, account_user_id).await;
        self.sessions.interrupt_sessions(deployment_id, &ids).await
    }

    // ---- shared steps ----

    /// Stops the two loops that keep talking to one server.
    fn stop_connection(&self, deployment_id: &str) {
        if let Some(leases) = self.leases.lock().expect("lifecycle lock").clone() {
            leases.stop_renewing(deployment_id);
        }
        if let Some(triggers) = self.triggers.lock().expect("lifecycle lock").clone() {
            triggers.stop_polling(deployment_id);
        }
    }

    /// Stops one server's running work: sessions, jobs, and the claimed trigger job.
    ///
    /// The trigger job is reported to its server before its session is killed, because a job left
    /// `running` there blocks the next one until its lease lapses — the app knowing it stopped is
    /// not the same as the server knowing.
    async fn end_work(&self, deployment_id: &str, reason: EndReason) -> AbortReport {
        let stopped = self.sessions.stop_deployment(deployment_id).await;
        let cancelled = self.cancel_jobs(deployment_id).await;
        // The guard is dropped on its own line: a `MutexGuard` held across the `.await` below would
        // make this future `!Send`, and the tray spawns it.
        let triggers = self.triggers.lock().expect("lifecycle lock").clone();
        let trigger = match triggers {
            Some(triggers) => triggers
                .abort_running(deployment_id, reason.message())
                .await,
            None => false,
        };

        self.report_stopped(deployment_id, &stopped, reason);
        AbortReport {
            sessions_stopped: stopped.len(),
            jobs_cancelled: cancelled,
            trigger_jobs_aborted: usize::from(trigger),
        }
    }

    /// Cancels every unfinished job of one server (`dispatch::cancel_job`'s flag, set directly on
    /// the store so a job that finished between the two steps is not an error).
    async fn cancel_jobs(&self, deployment_id: &str) -> usize {
        let mut cancelled = 0;
        for job in self.jobs.list(deployment_id).await {
            if !matches!(job.status, JobStatus::Queued | JobStatus::Running) {
                continue;
            }
            if self
                .jobs
                .request_cancel(deployment_id, &job.id)
                .await
                .is_ok()
            {
                cancelled += 1;
            }
        }
        cancelled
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

    /// Deletes the secrets a login produced: the minted MCP token and the login token of each named
    /// account, and — on a whole-server ending (`bare`) — any leftover bare `login-token` mirror an
    /// older build wrote.
    ///
    /// `login::logout` already removes each account's own entries; this is the sweep that catches
    /// what a half-finished login left behind — an MCP token minted for an account whose logins row
    /// never got written is otherwise a working credential nothing names.
    fn clear_derived_credentials(&self, deployment_id: &str, accounts: &[String], bare: bool) {
        let scope = SecretScope::Deployment(deployment_id);
        let mut names = Vec::new();
        if bare {
            names.push(crate::storage::secrets::NAME_LOGIN_TOKEN.to_string());
        }
        for account in accounts {
            names.push(format!("mcp-token/{account}"));
            names.push(format!(
                "{}/{account}",
                crate::storage::secrets::NAME_LOGIN_TOKEN
            ));
        }
        for name in names {
            if let Err(e) = self.ctx.secrets().delete(scope, &name) {
                eprintln!("[relay] 자격 증명 정리 실패 ({name}): {e}");
            }
        }
    }

    /// A window of this server that is still open must not register this computer again a moment
    /// later (IST-86-4, U3). Every deliberate ending comes through here — the user's 연결 해제, and
    /// the server revoking the device or the org — and a lease that merely lapsed does not. First,
    /// so a registration racing the ending finds it off.
    fn stop_auto_connect(&self, deployment_id: &str) {
        if let Err(e) = crate::runtime::deployments::set_auto_connect(self.ctx.as_ref(), deployment_id, false) {
            eprintln!("[relay] 앱 창 자동 연결을 끄지 못했습니다: {e}");
        }
    }

    /// Ends this app's registration on one server — one account's (`Some`) or every account's
    /// (`None`) — here (RLY-4-10, IST-75).
    ///
    /// The server-side half is `DeviceLogout`'s signed `DELETE`; this is the local row, and it runs
    /// whether or not that reached the server — the app has given up the registration either way,
    /// and a row that outlived it would keep the lease loop and the browser registry believing in a
    /// `deviceId` nothing will answer for.
    ///
    /// The approvals need no write of their own: `load_approved_browsers` joins a live enrolment, so
    /// rebuilding the registry from the table is what drops them. Rebuilt here rather than at the
    /// next start, because a browser tab that is still open would otherwise be re-admitted the
    /// moment it re-ran the handshake.
    fn end_registration(&self, deployment_id: &str, account_user_id: Option<&str>) {
        let Ok(storage) = self.ctx.storage() else {
            return;
        };
        let at = iso_now(self.ctx.now_ms());
        let revoked = match account_user_id {
            Some(account) => super::enrollment::revoke(storage.conn(), deployment_id, account, &at),
            None => super::enrollment::revoke_all(storage.conn(), deployment_id, &at),
        };
        if let Err(e) = revoked {
            eprintln!("[relay] 등록 해제 실패: {e}");
            return;
        }
        let browsers = self.browsers.lock().expect("lifecycle lock").clone();
        if let Some(browsers) = browsers {
            // App windows' approvals of the ended registration go with it (IST-86-4); their
            // sessions were closed with the rest above.
            if let Err(e) = super::enrollment::rebuild_registry(storage.conn(), &browsers) {
                eprintln!("[relay] 브라우저 승인 목록을 다시 읽지 못했습니다: {e}");
            }
        }
    }

    /// Deletes the per-server files that are *derived from the login* and nothing else.
    ///
    /// Logins index, MCP config, sessions index. Project mappings and templates stay: they describe
    /// this computer's folders and this person's habits, they are not credentials, and re-deriving
    /// them is manual work a sign-out has no business creating.
    fn clear_login_caches(&self, deployment_id: &str) {
        for file in [
            DeploymentFile::Logins,
            DeploymentFile::McpToken,
            DeploymentFile::SessionsIndex,
        ] {
            let path = self.ctx.deployment_file(deployment_id, file);
            match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => eprintln!("[relay] 캐시 정리 실패 ({}): {e}", path.display()),
            }
        }
    }

    fn deployments(&self) -> Vec<String> {
        (self.deployment_ids)()
    }

    /// The accounts live on a server: its live registrations. Read from the protected store; a
    /// store that cannot be opened has no registrations to speak of.
    fn live_accounts(&self, deployment_id: &str) -> Vec<String> {
        let Ok(storage) = self.ctx.storage() else {
            return Vec::new();
        };
        super::enrollment::enrollments_of(storage.conn(), deployment_id)
            .map(|rows| rows.into_iter().map(|row| row.account_user_id).collect())
            .unwrap_or_default()
    }

    /// Whether some account other than this one is still connected to the server — the question
    /// that decides whether an account's ending is per account or the whole server's (IST-75).
    fn has_other_account(&self, deployment_id: &str, account_user_id: &str) -> bool {
        self.live_accounts(deployment_id)
            .iter()
            .any(|account| account != account_user_id)
    }

    /// Every account a whole-server ending has to reach: the remembered logins and the live
    /// registrations, without repeats.
    async fn accounts_of(&self, deployment_id: &str) -> Vec<String> {
        let mut accounts: Vec<String> = logins::for_deployment(self.ctx.as_ref(), deployment_id)
            .await
            .into_iter()
            .map(|login| login.user_id)
            .collect();
        for account in self.live_accounts(deployment_id) {
            if !accounts.contains(&account) {
                accounts.push(account);
            }
        }
        accounts
    }

    /// The sessions of the server that run as this account: those joined to one of its
    /// conversations (IST-75). A session joined to no conversation cannot be attributed and is
    /// left alone — the whole-server endings reach it.
    async fn account_sessions(&self, deployment_id: &str, account_user_id: &str) -> Vec<String> {
        let mut out = Vec::new();
        for id in self.sessions.session_ids(deployment_id).await {
            let conversation =
                match conversations::conversation_of_session(self.ctx.as_ref(), deployment_id, &id) {
                    Ok(Some(conversation)) => conversation,
                    _ => continue,
                };
            if conversations::account_of(self.ctx.as_ref(), deployment_id, &conversation)
                == account_user_id
            {
                out.push(id);
            }
        }
        out
    }

    fn announce(&self, deployment_id: &str, status: ConnectionStatus) {
        if let Some(sink) = self.status.lock().expect("lifecycle lock").clone() {
            sink(deployment_id, status);
        }
    }
}

/// The lease manager's interrupt, routed through the coordinator (RLY-2-11 → RLY-5-4).
///
/// The manager keeps deciding *when* — it owns the clock and the verdict — and this decides *what*,
/// so a lease running out and a logout stop work the same way rather than through two loops that
/// have to be kept in step.
impl SessionInterrupter for Lifecycle {
    fn interrupt_deployment<'a>(
        &'a self,
        deployment_id: &'a str,
    ) -> Pin<Box<dyn Future<Output = usize> + Send + 'a>> {
        Box::pin(async move { self.lease_expired(deployment_id).await })
    }

    fn interrupt_account<'a>(
        &'a self,
        deployment_id: &'a str,
        account_user_id: &'a str,
    ) -> Pin<Box<dyn Future<Output = usize> + Send + 'a>> {
        Box::pin(async move {
            self.account_lease_expired(deployment_id, account_user_id)
                .await
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::jobs::{Job, JobMode};
    use crate::runtime::test_ctx::InMemoryRuntimeContext;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const A: &str = "https://issue.example-a.test";
    const B: &str = "http://localhost:5173";

    #[derive(Default)]
    struct FakeSessions {
        interrupted: Mutex<Vec<String>>,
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
        fn interrupt_deployment<'a>(&'a self, deployment_id: &'a str) -> BoxFuture<'a, usize> {
            Box::pin(async move {
                self.interrupted
                    .lock()
                    .unwrap()
                    .push(deployment_id.to_string());
                self.live
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|(d, _)| d == deployment_id)
                    .count()
            })
        }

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

        fn session_ids<'a>(&'a self, deployment_id: &'a str) -> BoxFuture<'a, Vec<String>> {
            Box::pin(async move {
                self.live
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|(d, _)| d == deployment_id)
                    .map(|(_, s)| s.clone())
                    .collect()
            })
        }

        fn interrupt_sessions<'a>(
            &'a self,
            deployment_id: &'a str,
            ids: &'a [String],
        ) -> BoxFuture<'a, usize> {
            Box::pin(async move {
                let live = self.live.lock().unwrap();
                ids.iter()
                    .filter(|id| live.iter().any(|(d, s)| d == deployment_id && s == *id))
                    .inspect(|id| self.interrupted.lock().unwrap().push((*id).clone()))
                    .count()
            })
        }

        fn stop_sessions<'a>(
            &'a self,
            deployment_id: &'a str,
            ids: &'a [String],
        ) -> BoxFuture<'a, Vec<String>> {
            Box::pin(async move {
                let mut live = self.live.lock().unwrap();
                let mine: Vec<String> = ids
                    .iter()
                    .filter(|id| live.iter().any(|(d, s)| d == deployment_id && s == *id))
                    .cloned()
                    .collect();
                live.retain(|(d, s)| !(d == deployment_id && mine.contains(s)));
                self.stopped.lock().unwrap().extend(mine.iter().cloned());
                mine
            })
        }
    }

    #[derive(Default)]
    struct FakeTriggers {
        stopped: Mutex<Vec<String>>,
        aborted: Mutex<Vec<(String, String)>>,
        running: Mutex<Vec<String>>,
        stopped_accounts: Mutex<Vec<(String, String)>>,
        aborted_accounts: Mutex<Vec<(String, String)>>,
    }

    impl TriggerControl for FakeTriggers {
        fn stop_polling(&self, deployment_id: &str) {
            self.stopped.lock().unwrap().push(deployment_id.to_string());
        }

        fn abort_running<'a>(
            &'a self,
            deployment_id: &'a str,
            reason: &'a str,
        ) -> BoxFuture<'a, bool> {
            Box::pin(async move {
                let mut running = self.running.lock().unwrap();
                if !running.iter().any(|d| d == deployment_id) {
                    return false;
                }
                running.retain(|d| d != deployment_id);
                self.aborted
                    .lock()
                    .unwrap()
                    .push((deployment_id.to_string(), reason.to_string()));
                true
            })
        }

        fn stop_polling_account(&self, deployment_id: &str, account_user_id: &str) {
            self.stopped_accounts
                .lock()
                .unwrap()
                .push((deployment_id.to_string(), account_user_id.to_string()));
        }

        fn abort_running_account<'a>(
            &'a self,
            deployment_id: &'a str,
            account_user_id: &'a str,
            _reason: &'a str,
        ) -> BoxFuture<'a, bool> {
            Box::pin(async move {
                self.aborted_accounts
                    .lock()
                    .unwrap()
                    .push((deployment_id.to_string(), account_user_id.to_string()));
                true
            })
        }
    }

    #[derive(Default)]
    struct FakeLeases {
        stopped: Mutex<Vec<String>>,
        stopped_accounts: Mutex<Vec<(String, String)>>,
    }

    impl LeaseControl for FakeLeases {
        fn stop_renewing(&self, deployment_id: &str) {
            self.stopped.lock().unwrap().push(deployment_id.to_string());
        }

        fn stop_renewing_account(&self, deployment_id: &str, account_user_id: &str) {
            self.stopped_accounts
                .lock()
                .unwrap()
                .push((deployment_id.to_string(), account_user_id.to_string()));
        }

        fn connection_status(&self, _deployment_id: &str) -> Option<ConnectionStatus> {
            Some(ConnectionStatus::Connected)
        }
    }

    #[derive(Default)]
    struct FakeLoopback {
        revoked: Mutex<Vec<String>>,
        revoked_accounts: Mutex<Vec<(String, String)>>,
    }

    impl LoopbackSessions for FakeLoopback {
        fn revoke_deployment(&self, deployment_id: &str) -> usize {
            self.revoked.lock().unwrap().push(deployment_id.to_string());
            1
        }

        fn revoke_account(&self, deployment_id: &str, account_user_id: &str) -> usize {
            self.revoked_accounts
                .lock()
                .unwrap()
                .push((deployment_id.to_string(), account_user_id.to_string()));
            1
        }
    }

    #[derive(Default)]
    struct FakeAccounts {
        calls: Mutex<Vec<(String, String)>>,
        revoked: AtomicUsize,
    }

    impl AccountLogout for FakeAccounts {
        fn logout_account<'a>(
            &'a self,
            deployment_id: &'a str,
            user_id: &'a str,
        ) -> BoxFuture<'a, bool> {
            Box::pin(async move {
                self.calls
                    .lock()
                    .unwrap()
                    .push((deployment_id.to_string(), user_id.to_string()));
                self.revoked.fetch_add(1, Ordering::SeqCst);
                true
            })
        }
    }

    struct Harness {
        lifecycle: Arc<Lifecycle>,
        sessions: Arc<FakeSessions>,
        triggers: Arc<FakeTriggers>,
        leases: Arc<FakeLeases>,
        loopback: Arc<FakeLoopback>,
        accounts: Arc<FakeAccounts>,
        jobs: JobStore,
        statuses: Arc<Mutex<Vec<(String, ConnectionStatus)>>>,
        pauses: Arc<PausedDeployments>,
    }

    fn harness(sessions: Arc<FakeSessions>) -> Harness {
        let ctx: Arc<dyn RuntimeContext> = Arc::new(InMemoryRuntimeContext::new());
        let pauses = Arc::new(PausedDeployments::new());
        let jobs = JobStore::new(2);
        let triggers = Arc::new(FakeTriggers::default());
        let leases = Arc::new(FakeLeases::default());
        let loopback = Arc::new(FakeLoopback::default());
        let accounts = Arc::new(FakeAccounts::default());
        let statuses = Arc::new(Mutex::new(Vec::new()));

        let lifecycle = Lifecycle::new(
            Arc::clone(&ctx),
            Arc::clone(&pauses),
            Arc::clone(&sessions) as Arc<dyn SessionControl>,
            jobs.clone(),
            Arc::clone(&accounts) as Arc<dyn AccountLogout>,
            Arc::new(|| vec![A.to_string(), B.to_string()]),
        );
        lifecycle.set_triggers(Arc::clone(&triggers) as Arc<dyn TriggerControl>);
        lifecycle.set_leases(Arc::clone(&leases) as Arc<dyn LeaseControl>);
        lifecycle.set_loopback(Arc::clone(&loopback) as Arc<dyn LoopbackSessions>);
        let recorder = Arc::clone(&statuses);
        lifecycle.set_status_sink(Arc::new(move |id: &str, status| {
            recorder.lock().unwrap().push((id.to_string(), status));
        }));

        Harness {
            lifecycle,
            sessions,
            triggers,
            leases,
            loopback,
            accounts,
            jobs,
            statuses,
            pauses,
        }
    }

    fn job(deployment_id: &str, id: &str) -> Job {
        let mut job = Job::new(
            deployment_id.to_string(),
            "DEV-1".to_string(),
            JobMode::Execute,
            "runner".to_string(),
            "model".to_string(),
        );
        job.id = id.to_string();
        job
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
        assert!(h.sessions.interrupted.lock().unwrap().is_empty());
        assert!(
            h.leases.stopped.lock().unwrap().is_empty(),
            "a pause is not a logout — the lease keeps renewing"
        );
        assert!(
            h.triggers.stopped.lock().unwrap().is_empty(),
            "polling stops through the gate, not by deregistering"
        );
        assert_eq!(
            h.statuses.lock().unwrap().as_slice(),
            [(A.to_string(), ConnectionStatus::Paused)]
        );

        h.lifecycle.resume(A);
        assert!(!h.pauses.is_paused(A));
        // The lease's own verdict comes back, rather than a guess.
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
        h.jobs.insert(job(A, "job_a")).await;
        h.triggers.running.lock().unwrap().push(A.to_string());

        let report = h.lifecycle.abort_all_work().await;
        assert_eq!(report.sessions_stopped, 2, "every server's sessions");
        assert_eq!(report.jobs_cancelled, 1);
        assert_eq!(report.trigger_jobs_aborted, 1);
        assert_eq!(
            h.jobs
                .cancel_flag("job_a")
                .await
                .map(|f| f.load(Ordering::SeqCst)),
            Some(true)
        );
        assert_eq!(
            h.triggers.aborted.lock().unwrap()[0].1,
            "사용자가 전체 작업을 중단했습니다"
        );

        assert!(!h.pauses.is_paused(A), "aborting work does not pause");
        assert!(h.leases.stopped.lock().unwrap().is_empty(), "and does not log out");
        assert!(
            h.statuses.lock().unwrap().is_empty(),
            "no status moved: the connections are still up"
        );
    }

    /// Logging out of A ends A and leaves B alone, and keeps the pairings.
    #[tokio::test]
    async fn logging_out_of_one_server_leaves_the_other_working() {
        let sessions = FakeSessions::with_session(A, "s1");
        sessions
            .live
            .lock()
            .unwrap()
            .push((B.to_string(), "s2".to_string()));
        let h = harness(sessions);

        let report = h.lifecycle.logout(A).await;
        assert_eq!(report.sessions_stopped, 1, "A's session only");
        assert_eq!(report.loopback_sessions_closed, 1);
        assert_eq!(h.leases.stopped.lock().unwrap().as_slice(), [A.to_string()]);
        assert_eq!(h.triggers.stopped.lock().unwrap().as_slice(), [A.to_string()]);
        assert_eq!(h.loopback.revoked.lock().unwrap().as_slice(), [A.to_string()]);
        assert_eq!(
            h.statuses.lock().unwrap().last().cloned(),
            Some((A.to_string(), ConnectionStatus::ReauthRequired))
        );

        // B is untouched by every one of those steps.
        assert!(!h.sessions.stopped.lock().unwrap().contains(&B.to_string()));
        assert!(!h.leases.stopped.lock().unwrap().contains(&B.to_string()));
        assert!(!h.loopback.revoked.lock().unwrap().contains(&B.to_string()));
    }

    /// A revoked device is a logout plus an immediate stop, and it says which of the two it was.
    #[tokio::test]
    async fn a_revoked_device_stops_work_and_clears_the_connection() {
        let h = harness(FakeSessions::with_session(A, "s1"));
        h.triggers.running.lock().unwrap().push(A.to_string());

        h.lifecycle.device_revoked(A).await;
        assert_eq!(h.sessions.stopped.lock().unwrap().as_slice(), [A.to_string()]);
        assert_eq!(h.leases.stopped.lock().unwrap().as_slice(), [A.to_string()]);
        assert_eq!(
            h.triggers.aborted.lock().unwrap()[0].1,
            "기기 등록이 회수되어 실행 중 작업을 중단했습니다"
        );
        assert_eq!(
            h.statuses.lock().unwrap().last().cloned(),
            Some((A.to_string(), ConnectionStatus::ReauthRequired))
        );
        // Nothing was signed in, so nothing was revoked — and that is not an error.
        assert_eq!(h.accounts.revoked.load(Ordering::SeqCst), 0);
    }

    /// A lease running out interrupts that server's turns and nothing else: the loops keep going,
    /// the credentials stay, and the other server never hears about it.
    #[tokio::test]
    async fn an_expired_lease_only_interrupts_its_own_server() {
        let sessions = FakeSessions::with_session(A, "s1");
        sessions
            .live
            .lock()
            .unwrap()
            .push((B.to_string(), "s2".to_string()));
        let h = harness(sessions);

        let interrupted = SessionInterrupter::interrupt_deployment(h.lifecycle.as_ref(), A).await;
        assert_eq!(interrupted, 1);
        assert_eq!(h.sessions.interrupted.lock().unwrap().as_slice(), [A.to_string()]);
        assert!(
            h.sessions.stopped.lock().unwrap().is_empty(),
            "an interrupt is not a kill (design §8)"
        );
        assert!(h.leases.stopped.lock().unwrap().is_empty());
        assert!(h.accounts.calls.lock().unwrap().is_empty());
        assert!(h.statuses.lock().unwrap().is_empty(), "the lease loop owns the status here");
    }

    /// The gate the trigger worker polls behind: a pause is refused the same way a dead lease is,
    /// which is what stops polling without deregistering anything.
    #[test]
    fn the_pausable_gate_refuses_a_paused_server() {
        struct Always;
        impl LeaseGate for Always {
            fn is_active(&self, _deployment_id: &str) -> bool {
                true
            }
        }
        let pauses = Arc::new(PausedDeployments::new());
        let gate = PausableLeaseGate::new(Arc::new(Always), Arc::clone(&pauses));

        assert!(gate.is_active(A));
        pauses.set(A, true);
        assert!(!gate.is_active(A));
        assert!(gate.is_active(B), "one server only");
        pauses.set(A, false);
        assert!(gate.is_active(A));
    }
}
