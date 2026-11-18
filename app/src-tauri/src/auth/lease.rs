//! Permission leases — what makes a revocation on the server reach this machine (RLY-2-11).
//!
//! The app is behind somebody's router holding CLI processes open. Nothing the server does can
//! push into it: 회원 탈퇴, 기기 회수 and 조직 접근 상실 all happen on a screen this app never sees.
//! So the direction is reversed — the app asks, every 15 seconds, and the answer is a **lease**
//! that runs out 60 seconds later (design §8). Work stops because the app stops hearing "yes",
//! not because it was told "no".
//!
//! ## Two clocks, and why neither one is enough
//!
//! - **The server's lease expiry is compared on the wall clock** (`ctx.now_ms()`), corrected by the
//!   offset the server's own `serverNowMs` reveals. A monotonic clock stops while the machine is
//!   suspended, so a laptop closed mid-session would come back believing its lease still had
//!   however long the lid was shut left on it. That is `jobguard.rs`'s reasoning and it is the same
//!   reasoning here.
//! - **The renewal interval and the check interval are monotonic** (`tokio::time::sleep`, which is
//!   `ctx.monotonic()`'s clock). A wall-clock step — NTP correcting, a user fixing the date —
//!   must not turn into a burst of heartbeats or a skipped check.
//!
//! The test that holds this together is `a_wall_clock_jump_expires_the_lease_even_though_monotonic_time_barely_moved`.
//!
//! ## One lease per deployment (D8)
//!
//! Servers are independent. A revoked device on server A must not stop server B's conversations,
//! and an unreachable server A must not stop them either. Every entry here is keyed on
//! `deployment_id` and has its own task, its own lease and its own verdict.
//!
//! ## What a lease gates
//!
//! [`LeaseGate`] is one method, injected into
//! [`CommandCore`](crate::runtime::commands::CommandCore). New turns and auto-resume are refused
//! with `command.rejected { code: "lease_inactive" }` when the lease is not [`LeaseState::Active`].
//! Reads, stops and interrupts are not gated: the way out of a dead lease is to look and to stop.
//!
//! Running work is allowed until `lease_until_ms - SAFETY_MARGIN_MS`; at that point the
//! deployment's sessions are interrupted and `runtime.error { code: "lease_expired" }` is emitted.
//! `Revoked` and `OrgAccessLost` interrupt immediately — those are answers, not silence — while
//! `ServerUnreachable` refuses new work and leaves running work alone until the lease actually
//! runs out (design §8: "서버에 연결할 수 없으면 새 작업·자동 재개를 거부한다").

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ecdsa::signature::Signer;
use rand_core::RngCore;
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::crypto::device_identity::DeviceIdentity;
use crate::crypto::keys::b64;
use crate::crypto::wire::{put_bytes, WireError};
use crate::runtime::context::{EventScope, RuntimeContext};
use crate::runtime::sessions::{self, SessionStore};
use crate::state::ConnectionStatus;

/// `"SITKRELAY-DEVAUTH-v2"`. A different label from `ENROLL_LABEL`, so an enrolment signature can
/// never be presented as an authentication one.
///
/// v2 added `lp(sha256(body))` to the payload (RLY-4-1 결함 5). The label moved with it so that a v1
/// header — one that covered the request line but not what the request carried — cannot verify
/// against a server that reads v2, and vice versa. There is no version negotiation here: the app and
/// the deployment it talks to are released together.
pub const DEVAUTH_LABEL: &[u8] = b"SITKRELAY-DEVAUTH-v2";

/// Shaved off the lease so work stops *before* the server considers it gone. The same purpose as
/// `jobguard::SAFETY_MARGIN_MS`, smaller because a heartbeat is four times more frequent than a
/// job renewal and the round trip it has to cover is correspondingly shorter.
pub const SAFETY_MARGIN_MS: i64 = 10_000;

/// Used until a server answers with its own `renewEveryMs`.
pub const DEFAULT_RENEW_EVERY_MS: u64 = 15_000;

/// How often the wall clock is re-read. Also why waking from sleep needs no detection of its own:
/// a machine that slept past its lease simply finds it expired on the next tick.
pub const TICK: Duration = Duration::from_secs(2);

/// Renewals are spread by up to ±10%, so a machine with ten servers registered does not send ten
/// heartbeats in the same millisecond forever after a restart.
const JITTER_PERCENT: u64 = 10;

/// The `runtime.error` code emitted when a lease runs out under running work.
pub const EVENT_CODE_LEASE_EXPIRED: &str = "lease_expired";

// ---------------------------------------------------------------------------
// The signed request header
// ---------------------------------------------------------------------------

/// `"SITKRELAY-DEVAUTH-v2" ‖ lp(deploymentOrigin) ‖ lp(deviceId) ‖ lp(tsMs) ‖ lp(method) ‖ lp(path)
///  ‖ lp(sha256(body))`
///
/// Public because the server builds the same bytes (`relayDeviceService.deviceAuthPayload`) and the
/// two implementations are pinned to each other by the fixtures in
/// `desktop/protocol/fixtures/devauth/`, not by two readings of a spec.
///
/// Every field answers a way the header could otherwise be lifted: the origin keeps a header signed
/// for one deployment from working on another (D8), the timestamp keeps it from working for long,
/// the method and path keep a captured heartbeat from being replayed as something else, and the body
/// hash keeps it from being replayed as the *same* request carrying different data — which is what a
/// 60-second window without it was worth on `PATCH …/jobs/:id` (RLY-4-1 결함 5).
///
/// `body` is the exact bytes that will be sent. A request with no body passes `&[]`, which hashes to
/// SHA-256 of the empty string rather than being left out: the payload always has six
/// length-prefixed fields, so "no body" and "a body that happens to be empty" are one case.
pub fn devauth_payload(
    deployment_origin: &str,
    device_id: &str,
    ts_ms: i64,
    method: &str,
    path: &str,
    body: &[u8],
) -> Result<Vec<u8>, WireError> {
    let mut out = Vec::new();
    out.extend_from_slice(DEVAUTH_LABEL);
    put_bytes(&mut out, deployment_origin.as_bytes())?;
    put_bytes(&mut out, device_id.as_bytes())?;
    put_bytes(&mut out, ts_ms.to_string().as_bytes())?;
    put_bytes(&mut out, method.as_bytes())?;
    put_bytes(&mut out, path.as_bytes())?;
    put_bytes(&mut out, Sha256::digest(body).as_slice())?;
    Ok(out)
}

/// The whole `Authorization` header value: `Relay-Device <deviceId>.<tsMs>.<sig>`.
///
/// There is no session and no token — the credential *is* this signature, over these six fields.
/// Replaying it inside its 60-second window is accepted by design (the server keeps no nonce
/// table); what it can be replayed *as* is the one request it was signed for, body included.
///
/// `body` must be the exact bytes the caller then sends. Both call sites build the body once and
/// pass the same slice to the sender ([`heartbeat_body`], `triggers::claim_body`) — a second
/// serialisation is a second set of bytes, and the server hashes what arrived.
pub fn device_auth_header(
    identity: &DeviceIdentity,
    deployment_origin: &str,
    device_id: &str,
    ts_ms: i64,
    method: &str,
    path: &str,
    body: &[u8],
) -> Result<String, WireError> {
    let payload = devauth_payload(deployment_origin, device_id, ts_ms, method, path, body)?;
    let signature: p256::ecdsa::Signature = Signer::sign(identity.signing_key(), &payload);
    let raw: [u8; 64] = signature.to_bytes().into();
    Ok(format!("Relay-Device {device_id}.{ts_ms}.{}", b64(&raw)))
}

/// The path the heartbeat is sent to, and therefore the path its signature covers.
pub fn heartbeat_path(device_id: &str) -> String {
    format!("/api/agent/devices/{device_id}/heartbeat")
}

/// The heartbeat's JSON body, built once and used twice: the signature covers these bytes and
/// [`HttpLeaseApi`] puts these same bytes on the wire.
///
/// One function rather than a `json!` literal at each end, because "the two must be byte-identical"
/// is not something two literals can promise (결함 5).
///
/// `device_name` rides along when this machine has been given one (RLY-5-72). The name used to be
/// sent once, at enrolment, so renaming the computer afterwards changed nothing anywhere else — the
/// browser's picker reads the server's device row, not this app. It is left out of the body
/// entirely when there is no name, which keeps the bytes identical to what an older build sent.
pub fn heartbeat_body(
    protocol_versions: &[u32],
    running_conversations: u32,
    device_name: Option<&str>,
) -> Vec<u8> {
    let mut body = json!({
        "protocolVersions": protocol_versions,
        "runningConversations": running_conversations,
    });
    if let Some(name) = device_name.map(str::trim).filter(|name| !name.is_empty()) {
        body["deviceName"] = json!(name);
    }
    serde_json::to_vec(&body).unwrap_or_default()
}

// ---------------------------------------------------------------------------
// The lease itself
// ---------------------------------------------------------------------------

/// One server's live lease.
#[derive(Debug, Clone)]
pub struct Lease {
    pub deployment_id: String,
    /// When the server says this lease ends, on **the server's** wall clock.
    pub lease_until_ms: i64,
    /// `serverNowMs - ctx.now_ms()` at the moment of the reply. Added to the local wall clock so
    /// the comparison is made in the server's frame rather than in ours; both numbers come from
    /// one reply, so the round trip cancels out of the difference.
    pub server_offset_ms: i64,
    /// Monotonic. Only ever used to answer "how long since we last heard anything" — never to
    /// decide whether the lease is still good.
    pub last_renewed: Instant,
}

impl Lease {
    /// The current time in the server's frame.
    pub fn server_now_ms(&self, ctx: &dyn RuntimeContext) -> i64 {
        ctx.now_ms() as i64 + self.server_offset_ms
    }
}

/// What a deployment's lease is doing. The tray's four labels are derived from this, not stored
/// alongside it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeaseState {
    /// Renewed and comfortably inside its window. The only state that admits new work.
    Active,
    /// Past `lease_until - SAFETY_MARGIN` but not yet past `lease_until`. Running work has been
    /// interrupted; the app is out of time to finish it safely.
    Expiring,
    /// Past `lease_until`, or never granted one.
    Expired,
    /// The server says this device is revoked. 다시 인증 필요.
    Revoked,
    /// The owner is no longer an active member of every org this device was enrolled for.
    OrgAccessLost,
    /// The last heartbeat did not get an answer, and the lease has not run out yet. New work is
    /// refused; what is already running keeps going until expiry (design §8).
    ServerUnreachable,
}

impl LeaseState {
    /// How good a state is for the server as a whole, lowest best (IST-75). A server with several
    /// accounts connected shows its best account's state: one account's lapsed lease does not make
    /// a server that another account is actively connected to read as disconnected.
    fn rank(self) -> u8 {
        match self {
            LeaseState::Active => 0,
            LeaseState::Expiring => 1,
            LeaseState::ServerUnreachable => 2,
            LeaseState::Expired => 3,
            LeaseState::OrgAccessLost => 4,
            LeaseState::Revoked => 5,
        }
    }

    /// What the tray shows for this server (design §2's four labels).
    ///
    /// `Revoked` and `OrgAccessLost` are the two the user can do something about, so they get
    /// `다시 인증 필요`; the rest are indistinguishable from the outside — the server is simply not
    /// answering for this app any more.
    pub fn connection_status(self) -> ConnectionStatus {
        match self {
            LeaseState::Active => ConnectionStatus::Connected,
            LeaseState::Expiring | LeaseState::Expired | LeaseState::ServerUnreachable => {
                ConnectionStatus::Disconnected
            }
            LeaseState::Revoked | LeaseState::OrgAccessLost => ConnectionStatus::ReauthRequired,
        }
    }
}

/// The one question the command core asks. A single method on purpose: the core must not be able
/// to read, wait on or renew a lease, only to find out whether there is one.
pub trait LeaseGate: Send + Sync {
    fn is_active(&self, deployment_id: &str) -> bool;
}

/// For builds and tests with no lease manager attached — the loopback-only app, and every
/// `CommandCore` test that is about something else.
pub struct AlwaysActive;

impl LeaseGate for AlwaysActive {
    fn is_active(&self, _deployment_id: &str) -> bool {
        true
    }
}

// ---------------------------------------------------------------------------
// The server call
// ---------------------------------------------------------------------------

/// What one heartbeat sends. Built by the manager, performed by [`LeaseApi`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeartbeatRequest {
    pub deployment_id: String,
    pub device_id: String,
    /// Sent as `X-Org-Id`. Not part of the signature — `deviceId` is only unique under its org
    /// (D8) — so it is a lookup hint and naming the wrong one finds nothing.
    pub org_id: String,
    /// The finished `Authorization` header value.
    pub authorization: String,
    pub protocol_versions: Vec<u32>,
    pub running_conversations: u32,
    /// The request body, already serialised by [`heartbeat_body`]. Sent verbatim: the signature in
    /// `authorization` covers `sha256` of exactly these bytes (결함 5), so re-serialising the two
    /// fields above at the sender would be a different request than the one that was signed.
    pub body: Vec<u8>,
}

/// The server's answer. `leaseUntil` and `serverNowMs` are epoch milliseconds from the same reply.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HeartbeatResponse {
    pub lease_until: i64,
    #[serde(default)]
    pub renew_every_ms: u64,
    pub server_now_ms: i64,
    #[serde(default)]
    pub revoked: bool,
    #[serde(default)]
    pub org_ids: Vec<String>,
}

/// Why a heartbeat did not produce a lease.
///
/// Four outcomes rather than an error string, because the app does different things with them:
/// end the registration and say 다시 인증 필요, the same for a lost org, or carry on quietly until
/// the lease runs out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LeaseApiError {
    /// The server said this device is finished — `410 Gone`, or `revoked: true` in a heartbeat it
    /// answered. Definite, and the only answer that ends the registration on this side.
    Revoked,
    /// The owner lost access to one of the device's orgs.
    OrgAccessLost,
    /// `401` — the request was not accepted *as this device* (RLY-5-44).
    ///
    /// Deliberately **not** [`Revoked`](LeaseApiError::Revoked). The server has a separate answer
    /// for a revoked device and uses it; a 401 is `DEVICE_AUTH_SKEW` (the signed timestamp fell
    /// outside the server's 60-second window — a clock that drifted over a sleep is enough),
    /// `DEVICE_AUTH_INVALID`, or an `Authorization` header something in between stripped. None of
    /// those is a revocation and every one of them can heal on the next attempt, while treating
    /// them as one **destroys the registration and every browser approval hanging off it**
    /// (`Lifecycle::device_revoked`) for a device the server still lists as live. That is the state
    /// this was found in: the server had the computer, the browser had its pairing, and the app
    /// refused every handshake with `origin-rejected` because it had thrown its own enrolment away.
    ///
    /// So it is silence: new work is refused, running work expires normally, the registration
    /// stays, and the loop keeps asking.
    Unauthenticated,
    /// No answer, or an answer this app could not read. Says nothing about entitlement.
    Unreachable(String),
}

impl std::fmt::Display for LeaseApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LeaseApiError::Revoked => write!(f, "기기 등록이 회수되었습니다"),
            LeaseApiError::OrgAccessLost => write!(f, "조직 접근 권한이 없습니다"),
            LeaseApiError::Unauthenticated => {
                write!(f, "서버가 이 기기의 서명을 받아들이지 않았습니다 (시계 차이일 수 있습니다)")
            }
            LeaseApiError::Unreachable(why) => write!(f, "서버에 연결할 수 없습니다: {why}"),
        }
    }
}

/// The heartbeat call. A trait so the manager can be driven by a fake with no network and no
/// clock of its own; [`HttpLeaseApi`] is the real one.
pub trait LeaseApi: Send + Sync {
    fn heartbeat<'a>(
        &'a self,
        request: HeartbeatRequest,
    ) -> Pin<Box<dyn Future<Output = Result<HeartbeatResponse, LeaseApiError>> + Send + 'a>>;
}

/// How long a heartbeat may take before it counts as silence.
///
/// Shorter than the lease and shorter than the renewal interval: a call that has not answered in
/// ten seconds has already lost most of the margin the next renewal would have had, and hanging on
/// would mean the *next* three renewals never went out either.
const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// [`LeaseApi`] over HTTP against the deployment server.
///
/// Moved here from the deleted remote transport: the heartbeat is the one call of it this app keeps.
pub struct HttpLeaseApi;

impl LeaseApi for HttpLeaseApi {
    fn heartbeat<'a>(
        &'a self,
        request: HeartbeatRequest,
    ) -> Pin<Box<dyn Future<Output = Result<HeartbeatResponse, LeaseApiError>> + Send + 'a>> {
        Box::pin(async move {
            // The same rule the pairing calls follow: `http` only to loopback, so a credential is
            // never put on the wire in the clear to a machine on the network. Reused rather than
            // restated — one spelling of "where may this app talk" is the point of it.
            let base = crate::auth::pairing::HttpPairingApi::base(&request.deployment_id)
                .map_err(|e| LeaseApiError::Unreachable(e.to_string()))?;
            let url = format!("{base}{}", heartbeat_path(&request.device_id));

            let client = crate::http::builder()
                .timeout(TIMEOUT)
                .build()
                .map_err(|e| LeaseApiError::Unreachable(e.to_string()))?;

            let response = client
                .post(url)
                .header("Authorization", &request.authorization)
                .header("X-Org-Id", &request.org_id)
                // `.body` rather than `.json`: the signature in `authorization` covers `sha256` of
                // exactly these bytes (결함 5), and a second serialisation of the same two fields is
                // a different request from the one that was signed. `lease::heartbeat_body` built
                // them.
                .header("content-type", "application/json")
                .body(request.body.clone())
                .send()
                .await
                .map_err(|e| LeaseApiError::Unreachable(e.to_string()))?;

            let status = response.status().as_u16();
            if status != 200 {
                return Err(classify(status));
            }

            let body: serde_json::Value = response
                .json()
                .await
                .map_err(|e| LeaseApiError::Unreachable(e.to_string()))?;
            let data = body.get("data").cloned().unwrap_or(serde_json::Value::Null);
            serde_json::from_value(data)
                .map_err(|e| LeaseApiError::Unreachable(format!("응답을 해석할 수 없습니다: {e}")))
        })
    }
}

/// A refusal status turned into one of the things the app does about it.
///
/// `404` joins `410` under [`LeaseApiError::Revoked`]: a device this server has never heard of and
/// one it has cut off are the same situation from here, and a 404 is also what the whole feature
/// being switched off looks like (`requireRelayEnabled`, `docs/relay-rollout.md`).
///
/// **`401` does not** (RLY-5-44). The server answers a revoked device with `410 DEVICE_REVOKED`
/// and has no need of a second way to say it; its 401s are `DEVICE_AUTH_SKEW` and
/// `DEVICE_AUTH_INVALID` — a clock, a signature, a stripped header. Ending the registration over
/// one throws away every browser approval for a device the server still considers live, and the
/// only way back is to pair again. See [`LeaseApiError::Unauthenticated`].
///
/// Every other status is silence, because a 500 or a 502 says nothing about entitlement and must
/// not look like a revocation.
fn classify(status: u16) -> LeaseApiError {
    match status {
        404 | 410 => LeaseApiError::Revoked,
        401 => LeaseApiError::Unauthenticated,
        403 => LeaseApiError::OrgAccessLost,
        other => LeaseApiError::Unreachable(format!("HTTP {other}")),
    }
}

/// Ending the turns of one server, without the manager having to know what a session is.
///
/// A trait for the same two reasons `jobguard::SessionKiller` is one: it keeps the lease loop off
/// `tauri::Manager`, and it cuts the compile cycle that would otherwise tie this module to the
/// whole session machinery.
pub trait SessionInterrupter: Send + Sync {
    /// Interrupts every in-flight turn of that deployment, and answers how many were reached.
    /// Errors are not interesting: a session that is already gone is the outcome that was wanted.
    fn interrupt_deployment<'a>(
        &'a self,
        deployment_id: &'a str,
    ) -> Pin<Box<dyn Future<Output = usize> + Send + 'a>>;

    /// Interrupts the in-flight turns that run as one account of that deployment (IST-75) — what a
    /// single account's lease running out, or being refused, stops. Defaults to the whole
    /// deployment, which is exact for an implementation that cannot tell accounts apart.
    fn interrupt_account<'a>(
        &'a self,
        deployment_id: &'a str,
        account_user_id: &'a str,
    ) -> Pin<Box<dyn Future<Output = usize> + Send + 'a>> {
        let _ = account_user_id;
        self.interrupt_deployment(deployment_id)
    }
}

impl SessionInterrupter for SessionStore {
    fn interrupt_deployment<'a>(
        &'a self,
        deployment_id: &'a str,
    ) -> Pin<Box<dyn Future<Output = usize> + Send + 'a>> {
        Box::pin(async move {
            let mut stopped = 0usize;
            // `list` is already scoped to the server (D8), so one server's lease running out can
            // never reach another's sessions.
            for session in self.list(deployment_id).await {
                if sessions::interrupt(self, deployment_id, &session.id)
                    .await
                    .is_ok()
                {
                    stopped += 1;
                }
            }
            stopped
        })
    }
}

// ---------------------------------------------------------------------------
// The manager
// ---------------------------------------------------------------------------

/// One connected account on one server, as the manager needs it. Built from that account's
/// `enrollments` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeaseDeployment {
    pub deployment_id: String,
    pub device_id: String,
    pub org_id: String,
    pub protocol_versions: Vec<u32>,
    /// The account this device was registered for (IST-75). Each account connected to a server is
    /// its own device there and holds its own lease.
    pub account_user_id: String,
}

/// Picks the enrollment to start a lease for, out of everything this app has registered.
///
/// A function rather than two copies of the same `find`: the renewal loops are started in two
/// places — at boot for every row, and after a pairing for the one just made (RLY-5-22) — and the
/// second one was simply missing, so a server paired while the app was running had no lease and
/// refused the first command with `lease_inactive`.
///
/// Per account (IST-75): after a pairing only the account that just paired gets a new loop, so the
/// server's other accounts keep theirs untouched.
///
/// `None` when there is no row, or when the row names no organisation: the lease is taken *for* an
/// org, so there is nothing to ask for.
pub fn lease_for_deployment(
    rows: Vec<super::enrollment::EnrolledDevice>,
    deployment_id: &str,
    account_user_id: &str,
    protocol_versions: Vec<u32>,
) -> Option<LeaseDeployment> {
    let row = rows
        .into_iter()
        .find(|row| row.deployment_id == deployment_id && row.account_user_id == account_user_id)?;
    lease_for_enrollment(row, protocol_versions)
}

/// The lease one enrolment row asks for, or `None` when it names no organisation.
pub fn lease_for_enrollment(
    row: super::enrollment::EnrolledDevice,
    protocol_versions: Vec<u32>,
) -> Option<LeaseDeployment> {
    let org_id = row.org_ids.first().cloned()?;
    Some(LeaseDeployment {
        deployment_id: row.deployment_id,
        device_id: row.device_id,
        org_id,
        protocol_versions,
        account_user_id: row.account_user_id,
    })
}

/// What the manager's entries are keyed by: `(deployment_id, account_user_id)` (IST-75).
type ConnectionKey = (String, String);

fn key(deployment_id: &str, account_user_id: &str) -> ConnectionKey {
    (deployment_id.to_string(), account_user_id.to_string())
}

/// Called on every state change of one connection: `(deployment_id, account_user_id, state)`.
pub type LeaseObserver = Arc<dyn Fn(&str, &str, LeaseState) + Send + Sync>;

/// What the last answer said, independent of what the clock says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    Ok,
    Unreachable,
    Revoked,
    OrgAccessLost,
}

struct Entry {
    deployment: LeaseDeployment,
    lease: Option<Lease>,
    verdict: Verdict,
    /// Set once the deployment's sessions have been interrupted for this lease, so a two-second
    /// tick does not interrupt the same sessions thirty times a minute.
    interrupted: bool,
    renew_every_ms: u64,
    task: Option<tokio::task::JoinHandle<()>>,
}

/// One entry's public shape, for the tray and the settings screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeaseSnapshot {
    pub deployment_id: String,
    pub account_user_id: String,
    pub state: LeaseState,
    /// `None` until the first successful heartbeat.
    pub lease_until_ms: Option<i64>,
}

/// One renewal loop per connected account per server (D8, IST-75).
pub struct LeaseManager {
    ctx: Arc<dyn RuntimeContext>,
    api: Arc<dyn LeaseApi>,
    identity: Arc<DeviceIdentity>,
    sessions: Arc<dyn SessionInterrupter>,
    entries: Mutex<HashMap<ConnectionKey, Entry>>,
    /// Told about every state *change*, so the tray is redrawn when something actually moved.
    observer: Mutex<Option<LeaseObserver>>,
}

impl LeaseManager {
    pub fn new(
        ctx: Arc<dyn RuntimeContext>,
        api: Arc<dyn LeaseApi>,
        identity: Arc<DeviceIdentity>,
        sessions: Arc<dyn SessionInterrupter>,
    ) -> Arc<LeaseManager> {
        Arc::new(LeaseManager {
            ctx,
            api,
            identity,
            sessions,
            entries: Mutex::new(HashMap::new()),
            observer: Mutex::new(None),
        })
    }

    /// Where the tray hooks in. Replaces any previous observer. It is told which account moved, so
    /// a revocation of one account ends that account only.
    pub fn set_observer(&self, observer: LeaseObserver) {
        *self.observer.lock().expect("lease lock") = Some(observer);
    }

    /// Records a server without starting its loop. Registering one that is already there replaces
    /// its registration — that is what an updated enrolment is.
    ///
    /// Separate from [`start_for`](LeaseManager::start_for) so the tests can step the loop by hand
    /// (`renew_once`, `tick`) instead of waiting on real seconds, and so a caller that only wants
    /// to know about a server does not have to spawn a task to say so.
    pub fn register(&self, deployment: LeaseDeployment) {
        let id = key(&deployment.deployment_id, &deployment.account_user_id);
        self.stop_account(&id.0, &id.1);
        self.entries.lock().expect("lease lock").insert(
            id,
            Entry {
                deployment,
                lease: None,
                verdict: Verdict::Ok,
                interrupted: false,
                renew_every_ms: DEFAULT_RENEW_EVERY_MS,
                task: None,
            },
        );
    }

    /// Registers a connection and starts renewing for it.
    pub fn start_for(self: &Arc<Self>, deployment: LeaseDeployment) {
        let id = key(&deployment.deployment_id, &deployment.account_user_id);
        self.register(deployment);

        let manager = Arc::clone(self);
        let loop_id = id.clone();
        let handle = tokio::spawn(async move { manager.run_loop(loop_id).await });
        if let Some(entry) = self.entries.lock().expect("lease lock").get_mut(&id) {
            entry.task = Some(handle);
        }
    }

    /// Stops renewing for every account of one server and forgets their leases. The server's own
    /// copies still expire on its clock, so nothing has to be told.
    pub fn stop_for(&self, deployment_id: &str) {
        let removed: Vec<Entry> = {
            let mut entries = self.entries.lock().expect("lease lock");
            let keys: Vec<ConnectionKey> = entries
                .keys()
                .filter(|(d, _)| d == deployment_id)
                .cloned()
                .collect();
            keys.iter().filter_map(|k| entries.remove(k)).collect()
        };
        for task in removed.into_iter().filter_map(|e| e.task) {
            task.abort();
        }
    }

    /// Stops renewing for one account of one server (IST-75). The server's other accounts keep
    /// their leases.
    pub fn stop_account(&self, deployment_id: &str, account_user_id: &str) {
        let removed = self
            .entries
            .lock()
            .expect("lease lock")
            .remove(&key(deployment_id, account_user_id));
        if let Some(task) = removed.and_then(|e| e.task) {
            task.abort();
        }
    }

    /// Every registered connection and what its lease is doing, sorted so the tray order is stable.
    pub fn snapshot(&self) -> Vec<LeaseSnapshot> {
        let entries = self.entries.lock().expect("lease lock");
        let mut out: Vec<LeaseSnapshot> = entries
            .iter()
            .map(|((deployment_id, account_user_id), entry)| LeaseSnapshot {
                deployment_id: deployment_id.clone(),
                account_user_id: account_user_id.clone(),
                state: self.state_of(entry),
                lease_until_ms: entry.lease.as_ref().map(|l| l.lease_until_ms),
            })
            .collect();
        out.sort_by(|a, b| {
            (&a.deployment_id, &a.account_user_id).cmp(&(&b.deployment_id, &b.account_user_id))
        });
        out
    }

    /// The gate's answer: whether **any** account connected to this server holds an active lease.
    /// An unregistered server is not active — a conversation cannot belong to a server this app is
    /// not connected to.
    pub fn is_active(&self, deployment_id: &str) -> bool {
        self.state(deployment_id) == Some(LeaseState::Active)
    }

    /// This server's current state — the best of its accounts' (see [`LeaseState::rank`]) — or
    /// `None` when no account of it is registered.
    pub fn state(&self, deployment_id: &str) -> Option<LeaseState> {
        let entries = self.entries.lock().expect("lease lock");
        entries
            .iter()
            .filter(|((d, _), _)| d == deployment_id)
            .map(|(_, entry)| self.state_of(entry))
            .min_by_key(|state| state.rank())
    }

    /// One account's state on one server, or `None` when it is not registered (IST-75).
    pub fn account_state(&self, deployment_id: &str, account_user_id: &str) -> Option<LeaseState> {
        let entries = self.entries.lock().expect("lease lock");
        entries
            .get(&key(deployment_id, account_user_id))
            .map(|entry| self.state_of(entry))
    }

    /// The keys of one server's connections, sorted.
    fn keys_of(&self, deployment_id: &str) -> Vec<ConnectionKey> {
        let mut keys: Vec<ConnectionKey> = self
            .entries
            .lock()
            .expect("lease lock")
            .keys()
            .filter(|(d, _)| d == deployment_id)
            .cloned()
            .collect();
        keys.sort();
        keys
    }

    /// The verdict and the clock, combined.
    ///
    /// The clock half is only consulted when the server has not said something definite: being
    /// told "revoked" outranks holding a lease that has not run out yet, because the lease is only
    /// ever a stand-in for an answer we cannot get.
    fn state_of(&self, entry: &Entry) -> LeaseState {
        match entry.verdict {
            Verdict::Revoked => return LeaseState::Revoked,
            Verdict::OrgAccessLost => return LeaseState::OrgAccessLost,
            _ => {}
        }
        let Some(lease) = entry.lease.as_ref() else {
            // Nothing granted yet. Not an error — it is what every server looks like for the first
            // second after the app starts.
            return match entry.verdict {
                Verdict::Unreachable => LeaseState::ServerUnreachable,
                _ => LeaseState::Expired,
            };
        };
        let now = lease.server_now_ms(self.ctx.as_ref());
        if now >= lease.lease_until_ms {
            LeaseState::Expired
        } else if now >= lease.lease_until_ms - SAFETY_MARGIN_MS {
            LeaseState::Expiring
        } else if entry.verdict == Verdict::Unreachable {
            LeaseState::ServerUnreachable
        } else {
            LeaseState::Active
        }
    }

    // ---- the loop ----

    /// Alternates renewals (monotonic interval, jittered) with clock checks (`TICK`, monotonic),
    /// so a stalled network cannot also stall the expiry check.
    async fn run_loop(self: Arc<Self>, id: ConnectionKey) {
        // The first heartbeat goes out straight away: a registered server with no lease admits no
        // work, and waiting fifteen seconds for that to change is a visible pause at startup.
        self.renew_key(&id).await;
        let mut since_renew = Duration::ZERO;
        loop {
            tokio::time::sleep(TICK).await;
            if self.account_state(&id.0, &id.1).is_none() {
                return; // deregistered while we slept
            }
            self.tick_one(&id).await;

            since_renew += TICK;
            let due = Duration::from_millis(self.renew_interval_ms(&id));
            if since_renew >= due {
                since_renew = Duration::ZERO;
                self.renew_key(&id).await;
            }
        }
    }

    fn renew_interval_ms(&self, id: &ConnectionKey) -> u64 {
        let base = self
            .entries
            .lock()
            .expect("lease lock")
            .get(id)
            .map(|e| e.renew_every_ms)
            .unwrap_or(DEFAULT_RENEW_EVERY_MS);
        jitter(base)
    }

    /// One heartbeat for every account of one server, and everything that follows from the
    /// answers. Public so a test can drive the loop a step at a time rather than waiting on real
    /// seconds.
    pub async fn renew_once(&self, deployment_id: &str) {
        for id in self.keys_of(deployment_id) {
            self.renew_key(&id).await;
        }
    }

    /// One heartbeat for one account of one server (IST-75).
    pub async fn renew_account(&self, deployment_id: &str, account_user_id: &str) {
        self.renew_key(&key(deployment_id, account_user_id)).await;
    }

    async fn renew_key(&self, id: &ConnectionKey) {
        let Some(deployment) = self
            .entries
            .lock()
            .expect("lease lock")
            .get(id)
            .map(|e| e.deployment.clone())
        else {
            return;
        };
        let deployment_id = deployment.deployment_id.as_str();

        let ts_ms = self.ctx.now_ms() as i64;
        let path = heartbeat_path(&deployment.device_id);
        let running = self.running_conversations();
        // Read per heartbeat rather than cached: the settings window can rename this machine at any
        // moment, and the next beat is how that reaches the server.
        let device_name = crate::commands_settings::read_device_name(self.ctx.as_ref());
        let body = heartbeat_body(
            &deployment.protocol_versions,
            running,
            Some(device_name.as_str()),
        );
        let authorization = match device_auth_header(
            &self.identity,
            &deployment.deployment_id,
            &deployment.device_id,
            ts_ms,
            "POST",
            &path,
            &body,
        ) {
            Ok(header) => header,
            Err(e) => {
                // Nothing about the server; this app cannot build its own credential. Treated as
                // silence, which refuses new work and leaves running work to expire normally.
                self.apply_error(id, LeaseApiError::Unreachable(e.to_string()))
                    .await;
                return;
            }
        };

        let request = HeartbeatRequest {
            deployment_id: deployment.deployment_id.clone(),
            device_id: deployment.device_id.clone(),
            org_id: deployment.org_id.clone(),
            authorization,
            protocol_versions: deployment.protocol_versions.clone(),
            running_conversations: running,
            body,
        };

        // The lock is never held across this await: a heartbeat can take seconds, and the tick
        // that decides whether to interrupt has to keep running while it does.
        let answer = self.api.heartbeat(request).await;
        // RLY-5-6. A revocation is not a failed renewal — the call worked and the answer was no —
        // but it is not an `ok` either, and counting it as one would make a device that lost its
        // registration look healthy right up to the moment it stopped working.
        crate::metrics::of(deployment_id)
            .record_lease_renew(matches!(&answer, Ok(response) if !response.revoked));
        match answer {
            Ok(response) if response.revoked => {
                self.apply_error(id, LeaseApiError::Revoked).await
            }
            Ok(response) => self.apply_lease(id, response),
            Err(e) => self.apply_error(id, e).await,
        }
    }

    /// Not tracked here: the number is a report, and the manager has no session store of its own
    /// beyond the interrupter. Sent as zero until RLY-2-7 routes conversations through it.
    fn running_conversations(&self) -> u32 {
        0
    }

    fn apply_lease(&self, id: &ConnectionKey, response: HeartbeatResponse) {
        let deployment_id = id.0.as_str();
        let before = self.account_state(&id.0, &id.1);
        {
            let mut entries = self.entries.lock().expect("lease lock");
            let Some(entry) = entries.get_mut(id) else {
                return;
            };
            entry.verdict = Verdict::Ok;
            entry.interrupted = false;
            if response.renew_every_ms > 0 {
                entry.renew_every_ms = response.renew_every_ms;
            }
            entry.lease = Some(Lease {
                deployment_id: deployment_id.to_string(),
                lease_until_ms: response.lease_until,
                // Both numbers come from this one reply, so the round trip cancels out. The local
                // wall clock is read here rather than before the request for the same reason
                // `jobguard::deadline_for` anchors to `request_started_ms`: the correction has to
                // describe the clocks, not the network.
                server_offset_ms: response.server_now_ms - self.ctx.now_ms() as i64,
                last_renewed: self.ctx.monotonic(),
            });
        }
        self.announce(id, before);
    }

    async fn apply_error(&self, id: &ConnectionKey, error: LeaseApiError) {
        let before = self.account_state(&id.0, &id.1);
        {
            let mut entries = self.entries.lock().expect("lease lock");
            let Some(entry) = entries.get_mut(id) else {
                return;
            };
            entry.verdict = match error {
                LeaseApiError::Revoked => Verdict::Revoked,
                LeaseApiError::OrgAccessLost => Verdict::OrgAccessLost,
                // A refused signature is silence, not an answer about entitlement — see the
                // variant. The lease it already holds keeps running out on its own.
                LeaseApiError::Unauthenticated | LeaseApiError::Unreachable(_) => {
                    Verdict::Unreachable
                }
            };
        }
        // A definite refusal stops work now; silence does not (design §8).
        if matches!(error, LeaseApiError::Revoked | LeaseApiError::OrgAccessLost) {
            self.interrupt_once(id, &error.to_string()).await;
        }
        self.announce(id, before);
    }

    /// One clock check for every registered connection. Public for the same reason as
    /// [`renew_once`](LeaseManager::renew_once).
    pub async fn tick(&self) {
        let ids: Vec<ConnectionKey> = self
            .entries
            .lock()
            .expect("lease lock")
            .keys()
            .cloned()
            .collect();
        for id in ids {
            self.tick_one(&id).await;
        }
    }

    async fn tick_one(&self, id: &ConnectionKey) {
        let (state, has_lease, already) = {
            let entries = self.entries.lock().expect("lease lock");
            let Some(entry) = entries.get(id) else {
                return;
            };
            (
                self.state_of(entry),
                entry.lease.is_some(),
                entry.interrupted,
            )
        };

        // Only a lease that was actually granted and then ran out stops work. A server that has
        // never answered has nothing running to stop, and saying `lease_expired` for it would be
        // a lie about what happened.
        let ran_out = has_lease && matches!(state, LeaseState::Expiring | LeaseState::Expired);
        if ran_out && !already {
            self.interrupt_once(id, "권한 임대가 만료되어 실행 중 작업을 중단했습니다")
                .await;
            self.announce(id, None);
        }
    }

    /// Interrupts the account's sessions once per lease and emits `runtime.error`.
    async fn interrupt_once(&self, id: &ConnectionKey, message: &str) {
        {
            let mut entries = self.entries.lock().expect("lease lock");
            let Some(entry) = entries.get_mut(id) else {
                return;
            };
            if entry.interrupted {
                return;
            }
            entry.interrupted = true;
        }
        let stopped = self.sessions.interrupt_account(&id.0, &id.1).await;
        self.ctx.emit(
            EventScope::Deployment(id.0.clone()),
            "runtime.error",
            json!({
                "code": EVENT_CODE_LEASE_EXPIRED,
                "message": message,
                "fatal": false,
                "interrupted": stopped,
            }),
        );
    }

    /// Tells the observer when one connection's state actually moved. `before = None` forces the
    /// call, which is what an interrupt needs — the state may be the same on both sides of it.
    fn announce(&self, id: &ConnectionKey, before: Option<LeaseState>) {
        let after = match self.account_state(&id.0, &id.1) {
            Some(state) => state,
            None => return,
        };
        if before == Some(after) {
            return;
        }
        let observer = self.observer.lock().expect("lease lock").clone();
        if let Some(observer) = observer {
            observer(&id.0, &id.1, after);
        }
    }
}

impl LeaseGate for LeaseManager {
    fn is_active(&self, deployment_id: &str) -> bool {
        LeaseManager::is_active(self, deployment_id)
    }
}

/// `base` ± up to [`JITTER_PERCENT`]. `OsRng` rather than a seeded generator because there is
/// nothing to reproduce here and the crate already depends on it for the identity key.
fn jitter(base: u64) -> u64 {
    let spread = base * JITTER_PERCENT / 100;
    if spread == 0 {
        return base;
    }
    let offset = (rand_core::OsRng.next_u64() % (spread * 2 + 1)) as i64 - spread as i64;
    (base as i64 + offset).max(1) as u64
}

#[cfg(test)]
mod tests {
    /// RLY-5-72. The name reaches the server on every beat, so renaming this machine in the
    /// settings window shows up in the browser's picker instead of only in this app.
    mod heartbeat_name {
        use super::super::heartbeat_body;

        #[test]
        fn a_named_machine_sends_its_name() {
            let body: serde_json::Value =
                serde_json::from_slice(&heartbeat_body(&[1], 0, Some("업무용 Mac"))).unwrap();
            assert_eq!(body["deviceName"], "업무용 Mac");
            assert_eq!(body["protocolVersions"], serde_json::json!([1]));
            assert_eq!(body["runningConversations"], 0);
        }

        #[test]
        fn an_unnamed_machine_says_nothing_about_its_name() {
            // Not `""`: an empty string is a *claim* the server would have to decide what to do
            // with, and the answer would be "ignore it". The bytes stay what an older build sent.
            for name in [None, Some(""), Some("   ")] {
                let body: serde_json::Value =
                    serde_json::from_slice(&heartbeat_body(&[1], 0, name)).unwrap();
                assert!(body.get("deviceName").is_none(), "{name:?}");
            }
        }

        #[test]
        fn the_name_is_trimmed_before_it_travels() {
            let body: serde_json::Value =
                serde_json::from_slice(&heartbeat_body(&[1], 0, Some("  집 PC \n"))).unwrap();
            assert_eq!(body["deviceName"], "집 PC");
        }
    }

    /// The pairing-time lease start (RLY-5-22). Boot starts a loop per row; a pairing made while
    /// the app is running has to start its own, and did not — the browser's first command came back
    /// `lease_inactive` on a registration that was otherwise fine.
    mod picking_the_enrollment {
        use super::super::lease_for_deployment;
        use crate::auth::enrollment::EnrolledDevice;

        fn row(deployment: &str, orgs: &[&str]) -> EnrolledDevice {
            EnrolledDevice {
                deployment_id: deployment.into(),
                device_id: format!("dev_{deployment}"),
                org_ids: orgs.iter().map(|o| (*o).to_string()).collect(),
                account_user_id: "u_alice".into(),
            }
        }

        #[test]
        fn takes_the_row_for_that_server_and_its_first_org() {
            let rows = vec![row("https://a.test", &["org_a"]), row("http://localhost:5173", &["org_l", "org_second"])];

            let picked = lease_for_deployment(rows, "http://localhost:5173", "u_alice", vec![1]).expect("picked");

            assert_eq!(picked.deployment_id, "http://localhost:5173");
            assert_eq!(picked.device_id, "dev_http://localhost:5173");
            assert_eq!(picked.org_id, "org_l", "the first org, as boot does it");
            assert_eq!(picked.protocol_versions, vec![1]);
            assert_eq!(picked.account_user_id, "u_alice");
        }

        #[test]
        fn takes_the_row_of_the_account_that_paired() {
            // IST-75: two accounts on one server; the pairing-time start is for the new one only.
            let mut bob = row("https://a.test", &["org_b"]);
            bob.account_user_id = "u_bob".into();
            bob.device_id = "dev_bob".into();
            let rows = vec![row("https://a.test", &["org_a"]), bob];

            let picked = lease_for_deployment(rows, "https://a.test", "u_bob", vec![1]).expect("picked");
            assert_eq!(picked.device_id, "dev_bob");
            assert_eq!(picked.org_id, "org_b");
        }

        #[test]
        fn nothing_for_a_server_with_no_row() {
            assert!(lease_for_deployment(vec![row("https://a.test", &["org_a"])], "https://b.test", "u_alice", vec![1]).is_none());
            assert!(lease_for_deployment(vec![row("https://a.test", &["org_a"])], "https://a.test", "u_bob", vec![1]).is_none());
        }

        #[test]
        fn nothing_when_the_row_names_no_organisation() {
            // The lease is taken for an org, so there is nothing to ask for. Boot logs and skips;
            // this is the same decision in one place.
            assert!(lease_for_deployment(vec![row("https://a.test", &[])], "https://a.test", "u_alice", vec![1]).is_none());
        }
    }

    use super::*;
    use crate::storage::secrets::InMemorySecretStore;

    #[test]
    fn the_payload_binds_every_field() {
        let identity = DeviceIdentity::load_or_create(&InMemorySecretStore::new()).expect("key");
        let base =
            devauth_payload("https://a.test", "dev_1", 100, "POST", "/p", b"{}").expect("payload");

        for other in [
            devauth_payload("https://b.test", "dev_1", 100, "POST", "/p", b"{}"),
            devauth_payload("https://a.test", "dev_2", 100, "POST", "/p", b"{}"),
            devauth_payload("https://a.test", "dev_1", 101, "POST", "/p", b"{}"),
            devauth_payload("https://a.test", "dev_1", 100, "DELETE", "/p", b"{}"),
            devauth_payload("https://a.test", "dev_1", 100, "POST", "/q", b"{}"),
            // 결함 5: the body is a signed field too, and an empty body is a *value* rather than
            // an absent one — `sha256("")` is in the payload, so these are three distinct requests.
            devauth_payload("https://a.test", "dev_1", 100, "POST", "/p", b"{\"a\":1}"),
            devauth_payload("https://a.test", "dev_1", 100, "POST", "/p", b""),
        ] {
            assert_ne!(base, other.expect("payload"));
        }

        // And it is not an enrolment payload, whatever the fields.
        let enroll = crate::crypto::device_identity::enrollment_payload(
            "https://a.test",
            "dev_1",
            "100",
            "POST",
            &identity.public_key(),
        )
        .expect("payload");
        assert_ne!(base, enroll);
    }

    #[test]
    fn the_header_carries_the_device_id_the_timestamp_and_the_signature() {
        let identity = DeviceIdentity::load_or_create(&InMemorySecretStore::new()).expect("key");
        let header = device_auth_header(
            &identity,
            "https://a.test",
            "dev_5BsJZSPshSbKBs11uZRzuQ",
            1_789_000_000_000,
            "POST",
            "/api/agent/devices/dev_5BsJZSPshSbKBs11uZRzuQ/heartbeat",
            &heartbeat_body(&[1], 0, None),
        )
        .expect("header");

        let credential = header
            .strip_prefix("Relay-Device ")
            .expect("the scheme the server matches on");
        let parts: Vec<&str> = credential.splitn(3, '.').collect();
        assert_eq!(parts[0], "dev_5BsJZSPshSbKBs11uZRzuQ");
        assert_eq!(parts[1], "1789000000000");

        let raw = crate::crypto::keys::unb64(parts[2]).expect("base64url");
        assert_eq!(raw.len(), 64, "64-byte r||s, never DER");
        let signature = p256::ecdsa::Signature::from_slice(&raw).expect("signature");
        let payload = devauth_payload(
            "https://a.test",
            "dev_5BsJZSPshSbKBs11uZRzuQ",
            1_789_000_000_000,
            "POST",
            "/api/agent/devices/dev_5BsJZSPshSbKBs11uZRzuQ/heartbeat",
            &heartbeat_body(&[1], 0, None),
        )
        .expect("payload");
        assert!(
            ecdsa::signature::Verifier::verify(&identity.verifying_key(), &payload, &signature)
                .is_ok()
        );

        // 결함 5 — the same header over a different body does not verify. This is the capture the
        // v1 payload allowed: 60 seconds to re-send the request line with data of one's choosing.
        let swapped = devauth_payload(
            "https://a.test",
            "dev_5BsJZSPshSbKBs11uZRzuQ",
            1_789_000_000_000,
            "POST",
            "/api/agent/devices/dev_5BsJZSPshSbKBs11uZRzuQ/heartbeat",
            &heartbeat_body(&[1], 7, None),
        )
        .expect("payload");
        assert!(
            ecdsa::signature::Verifier::verify(&identity.verifying_key(), &swapped, &signature)
                .is_err(),
            "the signature covers the body"
        );
    }

    #[test]
    fn a_state_maps_to_exactly_one_tray_label() {
        assert_eq!(
            LeaseState::Active.connection_status(),
            ConnectionStatus::Connected
        );
        for unreachable in [
            LeaseState::Expiring,
            LeaseState::Expired,
            LeaseState::ServerUnreachable,
        ] {
            assert_eq!(
                unreachable.connection_status(),
                ConnectionStatus::Disconnected
            );
        }
        for reauth in [LeaseState::Revoked, LeaseState::OrgAccessLost] {
            assert_eq!(reauth.connection_status(), ConnectionStatus::ReauthRequired);
        }
    }

    #[test]
    fn jitter_stays_within_ten_percent_and_never_reaches_zero() {
        for _ in 0..200 {
            let value = jitter(15_000);
            assert!((13_500..=16_500).contains(&value), "{value}");
        }
        assert_eq!(jitter(1), 1, "too small to spread");
    }

    #[test]
    fn only_a_definite_refusal_ends_the_registration() {
        assert_eq!(classify(410), LeaseApiError::Revoked);
        assert_eq!(classify(404), LeaseApiError::Revoked);
        assert_eq!(classify(403), LeaseApiError::OrgAccessLost);
        // RLY-5-44. The server says `410` when a device is revoked. Its 401s are a clock outside
        // the 60-second window, a signature it would not take, a header something stripped — and
        // ending the registration over one leaves a paired computer unable to be connected to.
        assert_eq!(classify(401), LeaseApiError::Unauthenticated);
        for quiet in [500, 502, 503, 429, 418] {
            assert!(
                matches!(classify(quiet), LeaseApiError::Unreachable(_)),
                "HTTP {quiet} says nothing about entitlement"
            );
        }
    }

    #[tokio::test]
    async fn a_plaintext_host_on_the_network_is_refused_before_anything_is_sent() {
        let request = HeartbeatRequest {
            deployment_id: "http://issue.example-a.test".into(),
            device_id: "dev_5BsJZSPshSbKBs11uZRzuQ".into(),
            org_id: "org_a".into(),
            authorization: "Relay-Device dev_5BsJZSPshSbKBs11uZRzuQ.1.sig".into(),
            protocol_versions: vec![1],
            running_conversations: 0,
            body: heartbeat_body(&[1], 0, None),
        };
        assert!(matches!(
            HttpLeaseApi.heartbeat(request).await,
            Err(LeaseApiError::Unreachable(_))
        ));
    }
}
