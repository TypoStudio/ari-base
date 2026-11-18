//! The remote transport — the calls this app makes *to* a deployment server.
//!
//! Three sections, and they authenticate differently on purpose:
//!
//!  - **The permission heartbeat** (RLY-2-11), signed per request with the device key.
//!  - **The personal-trigger job calls** (RLY-3-7): the queue listing and the claim are signed the
//!    same way, and the progress reports are not — they carry the *job* token the claim handed
//!    out, because a report has to say "this is job X" rather than "this is a machine" (design
//!    §2 of `design-personal-triggers.md`).
//!  - **The server-relayed conversation path** (RLY-4-3): [`RemoteLoop`], one independent polling
//!    loop, outbox drain and backoff state per registered server (D8).
//!
//! Every request in this file is started by this app. Nothing listens: design §7 is explicit that
//! the target app opens an outbound HTTPS connection and that no port forwarding or public listening
//! port is involved. That is also why the permission heartbeat exists even on a machine nobody uses
//! remotely — 회원 탈퇴·기기 회수·조직 접근 상실 have no other way to reach it (design §8).
//!
//! No request carries a bearer token. Each is authenticated by a signature over the request itself
//! — see [`auth::lease::device_auth_header`](crate::auth::lease::device_auth_header) — so nothing
//! long-lived and stealable leaves this machine, and the pinning between this builder and the
//! server's verifier is the `desktop/protocol/fixtures/devauth/` vectors that both sides read.
//!
//! ## Why the relayed path has no verification logic of its own
//!
//! A relayed command is a §2.2 [`Frame`], byte for byte the one the browser posted, and it goes
//! through [`envelope::run_command`] — the same function `POST /v1/conversations/:id/commands` calls.
//! §7.3 and design §8 both ask for it in the same words: 대화별 턴 직렬화, 예상 리비전, 실행 세대,
//! 영속 중복 제거를 **두 연결 경로에 공통 적용한다**. Two implementations of §5 would be two chances
//! to check a different set of things, and the one that matters is whichever the attacker picks.
//! What [`RemoteLoop`] adds is transport: cadence, backoff, ordering, delivery bookkeeping.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::auth::lease::{HeartbeatRequest, HeartbeatResponse, LeaseApi, LeaseApiError, LeaseGate};
use crate::auth::pairing::HttpPairingApi;
use crate::crypto::device_identity::DeviceIdentity;
use crate::crypto::frame::Frame;
use crate::runtime::commands::CommandCore;
use crate::runtime::context::{EventScope, RuntimeContext};
use crate::runtime::outbox::{self, Outbox};
use crate::runtime::triggers::{
    claim_path, report_path, ClaimRequest, ClaimedJob, DeviceRequest, QueuedJob, ReportAck,
    ReportRequest, TriggerApi, TriggerApiError, JOBS_PATH,
};
use crate::runtime::deployments;
use crate::transport::envelope;
use crate::transport::session::{Session, SessionRegistry};

/// How long a heartbeat may take before it counts as silence.
///
/// Shorter than the lease and shorter than the renewal interval: a call that has not answered in
/// ten seconds has already lost most of the margin the next renewal would have had, and hanging on
/// would mean the *next* three renewals never went out either.
const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// [`LeaseApi`] over HTTP against the deployment server.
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
            let base = HttpPairingApi::base(&request.deployment_id)
                .map_err(|e| LeaseApiError::Unreachable(e.to_string()))?;
            let url = format!("{base}{}", crate::auth::lease::heartbeat_path(&request.device_id));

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

// ---------------------------------------------------------------------------
// RLY-3-7 — the personal-trigger job calls
// ---------------------------------------------------------------------------

/// How long a job call may take. Longer than the heartbeat's: a claim does real work on the server
/// (the access re-check, the lock, minting a token) and giving up early would leave the server
/// holding a claim this app then never renews.
const JOB_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

/// The server's error envelope, read only for its code. `TRIGGER_APPROVAL_STALE` is the one refusal
/// the worker acts on rather than logs, so it is the one that has to survive the status code.
#[derive(serde::Deserialize)]
struct ErrorEnvelope {
    error: Option<ErrorBody>,
}

#[derive(serde::Deserialize)]
struct ErrorBody {
    code: Option<String>,
}

fn client() -> Result<reqwest::Client, TriggerApiError> {
    crate::http::builder()
        .timeout(JOB_TIMEOUT)
        .build()
        .map_err(|e| TriggerApiError::Unreachable(e.to_string()))
}

fn base_of(deployment_id: &str) -> Result<String, TriggerApiError> {
    // The same rule every other call follows: `http` only to loopback.
    HttpPairingApi::base(deployment_id).map_err(|e| TriggerApiError::Unreachable(e.to_string()))
}

/// One answer turned into either its `data` field or a refusal.
///
/// A 4xx is read for its error code before it is classified, because `409` alone cannot tell
/// "somebody else holds the lock" from "the definition changed" — and the worker does something
/// different about each.
async fn take_data(response: reqwest::Response) -> Result<serde_json::Value, TriggerApiError> {
    let status = response.status().as_u16();
    let body: serde_json::Value = response
        .json()
        .await
        .map_err(|e| TriggerApiError::Unreachable(format!("응답을 해석할 수 없습니다: {e}")))?;
    if status == 200 || status == 201 {
        return Ok(body.get("data").cloned().unwrap_or(serde_json::Value::Null));
    }
    let code = serde_json::from_value::<ErrorEnvelope>(body)
        .ok()
        .and_then(|e| e.error)
        .and_then(|e| e.code);
    if code.as_deref() == Some("TRIGGER_APPROVAL_STALE") {
        return Err(TriggerApiError::DefinitionChanged);
    }
    match status {
        // Answers. The job is not this app's to run, or this credential is finished.
        400..=499 => Err(TriggerApiError::Refused(status)),
        // Silence. A 500 says nothing about the job, and must not read as one.
        other => Err(TriggerApiError::Unreachable(format!("HTTP {other}"))),
    }
}

fn parse<T: serde::de::DeserializeOwned>(value: serde_json::Value) -> Result<T, TriggerApiError> {
    serde_json::from_value(value)
        .map_err(|e| TriggerApiError::Unreachable(format!("응답을 해석할 수 없습니다: {e}")))
}

/// [`TriggerApi`] over HTTP against the deployment server.
pub struct HttpTriggerApi;

impl TriggerApi for HttpTriggerApi {
    fn list_jobs<'a>(
        &'a self,
        request: DeviceRequest,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<QueuedJob>, TriggerApiError>> + Send + 'a>> {
        Box::pin(async move {
            let base = base_of(&request.deployment_id)?;
            // `device` is in the query and therefore *not* in the signature — the server compares
            // it with the device the signature proves, so it is an assertion to be checked rather
            // than a credential.
            let url = format!("{base}{JOBS_PATH}?device={}", request.device_id);
            let response = client()?
                .get(url)
                .header("Authorization", &request.authorization)
                .header("X-Org-Id", &request.org_id)
                .send()
                .await
                .map_err(|e| TriggerApiError::Unreachable(e.to_string()))?;
            let data = take_data(response).await?;
            let jobs = data.get("jobs").cloned().unwrap_or(serde_json::Value::Null);
            parse(jobs)
        })
    }

    fn claim<'a>(
        &'a self,
        request: ClaimRequest,
    ) -> Pin<Box<dyn Future<Output = Result<ClaimedJob, TriggerApiError>> + Send + 'a>> {
        Box::pin(async move {
            let base = base_of(&request.device.deployment_id)?;
            let url = format!("{base}{}", claim_path(&request.job_id));
            let response = client()?
                .post(url)
                .header("Authorization", &request.device.authorization)
                .header("X-Org-Id", &request.device.org_id)
                // The bytes `triggers::claim_body` built and the device signature covers (결함 5).
                .header("content-type", "application/json")
                .body(request.device.body.clone())
                .send()
                .await
                .map_err(|e| TriggerApiError::Unreachable(e.to_string()))?;
            parse(take_data(response).await?)
        })
    }

    fn report<'a>(
        &'a self,
        request: ReportRequest,
    ) -> Pin<Box<dyn Future<Output = Result<ReportAck, TriggerApiError>> + Send + 'a>> {
        Box::pin(async move {
            let base = base_of(&request.deployment_id)?;
            let url = format!("{base}{}", report_path(&request.job_id));
            let mut body = serde_json::Map::new();
            body.insert("claimedBy".into(), request.claimed_by.clone().into());
            if let Some(status) = request.status.clone() {
                body.insert("status".into(), status.into());
            }
            if let Some(session_id) = request.session_id.clone() {
                body.insert("sessionId".into(), session_id.into());
            }
            if let Some(error) = request.error.clone() {
                body.insert("error".into(), error.into());
            }
            if let Some(conversation_id) = request.conversation_id.clone() {
                body.insert("conversationId".into(), conversation_id.into());
            }
            if let Some(resumed) = request.resumed {
                body.insert("resumed".into(), resumed.into());
            }
            let response = client()?
                .patch(url)
                // The job token, not the device signature: the server has to be able to tell this
                // write from one the owner made by hand (§2).
                .header("Authorization", format!("Bearer {}", request.job_token))
                .header("X-Org-Id", &request.org_id)
                .json(&serde_json::Value::Object(body))
                .send()
                .await
                .map_err(|e| TriggerApiError::Unreachable(e.to_string()))?;
            parse(take_data(response).await?)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    /// A stale approval has to survive the status code: two different 409s mean two different
    /// things to the worker, and only the body tells them apart.
    #[tokio::test]
    async fn a_stale_approval_is_read_out_of_the_body_not_the_status() {
        let stale = http_answer(
            409,
            r#"{"success":false,"error":{"code":"TRIGGER_APPROVAL_STALE"}}"#,
        )
        .await;
        assert_eq!(stale, Err(TriggerApiError::DefinitionChanged));

        // The other 409 — somebody else holds the owner lock — is an answer, but not that one.
        let locked = http_answer(409, r#"{"success":false,"error":{"code":"AGENT_JOB_LOCKED"}}"#).await;
        assert_eq!(locked, Err(TriggerApiError::Refused(409)));

        // A 5xx says nothing about the job and must not read as a refusal.
        let down = http_answer(503, r#"{"success":false}"#).await;
        assert!(matches!(down, Err(TriggerApiError::Unreachable(_))));

        // The happy path hands back `data`, which is what every one of the three calls parses.
        let ok = http_answer(200, r#"{"success":true,"data":{"jobs":[]}}"#).await;
        assert_eq!(ok, Ok(serde_json::json!({ "jobs": [] })));
    }

    /// `take_data` takes a `reqwest::Response`, so the fixtures are built as one.
    async fn http_answer(status: u16, body: &str) -> Result<serde_json::Value, TriggerApiError> {
        let response = hyper::http::Response::builder()
            .status(status)
            .body(body.to_string())
            .expect("build response");
        take_data(reqwest::Response::from(response)).await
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
            body: crate::auth::lease::heartbeat_body(&[1], 0, None),
        };
        assert!(matches!(
            HttpLeaseApi.heartbeat(request).await,
            Err(LeaseApiError::Unreachable(_))
        ));
    }
}

// ---------------------------------------------------------------------------
// RLY-4-3 — the server-relayed command path
// ---------------------------------------------------------------------------

/// The three device routes the relayed path uses, beside the heartbeat that is already above.
///
/// The path is what the `Relay-Device` signature covers (`lease::devauth_payload`), and the server
/// rebuilds it from its own route with the query string stripped
/// (`api/src/middleware/relayDeviceAuth.js`: "mount prefix included, query string excluded"). So
/// `after`/`wait` go on the URL and never into the payload, exactly as `?device=` does on the
/// trigger queue listing.
pub fn commands_path(device_id: &str) -> String {
    format!("/api/agent/devices/{device_id}/commands")
}

pub fn ack_path(device_id: &str, command_id: &str) -> String {
    format!("/api/agent/devices/{device_id}/commands/{command_id}/ack")
}

pub fn events_path(device_id: &str) -> String {
    format!("/api/agent/devices/{device_id}/events")
}

/// RLY-4-6. The presign route for an encrypted attachment, on the device half.
///
/// Here rather than in `runtime::remote_attachments` for one reason: the path is what the
/// `Relay-Device` signature covers, and every path this app signs is written down beside the three
/// above so a route that moves is a route that moves once.
pub fn attachments_presign_path(device_id: &str) -> String {
    format!("/api/agent/devices/{device_id}/attachments/presign")
}

/// `POST /devices/:id/key-envelopes` (RLY-4-4). One record key wrapped per approved browser.
pub fn key_envelopes_path(device_id: &str) -> String {
    crate::auth::browser_approval::key_envelope_path(device_id)
}

/// How long the app waits for the command queue, over and above the server's own `wait`.
///
/// `wait` is at most 25 s, so 35 s leaves ten seconds of slack for the round trip. A long poll that
/// has not answered by then is silence, not an empty queue.
const POLL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(35);

/// How long an ack or an event batch may take. Short: both are small writes, and the app would
/// rather retry than hold the one in-flight slot.
const WRITE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// The longest `wait` the server accepts (design §7's short HTTPS poll, 0–25 s).
pub const MAX_WAIT_SECS: u8 = 25;

/// How long after the last relayed command this device still counts as "in remote use".
///
/// Design §7 splits the cadence by whether a browser is attached, and the app has no other way to
/// know: a relayed command *is* the evidence, and one that arrived a minute ago is stale evidence.
pub const REMOTE_ACTIVE_WINDOW: std::time::Duration = std::time::Duration::from_secs(60);

/// The gap between polls while a remote browser is in use. Design §7: "원격 사용 중 명령 확인 1초".
pub const ACTIVE_POLL: std::time::Duration = std::time::Duration::from_secs(1);

/// The idle window, sampled uniformly. Design §7: "유휴 상태 5~15초".
pub const IDLE_POLL_MIN: std::time::Duration = std::time::Duration::from_secs(5);
pub const IDLE_POLL_MAX: std::time::Duration = std::time::Duration::from_secs(15);

/// First and last step of the error backoff. Doubles from one to sixty seconds.
pub const BACKOFF_MIN: std::time::Duration = std::time::Duration::from_secs(1);
pub const BACKOFF_MAX: std::time::Duration = std::time::Duration::from_secs(60);

/// How long to wait before looking again while the local queue is full. Short, because the only way
/// out is an ack succeeding and nothing else will trigger one.
pub const PAUSED_POLL: std::time::Duration = std::time::Duration::from_secs(1);

/// Commands asked for in one page (`?limit=`).
///
/// The local queue cap below is checked *between* passes, so without a page bound one answer could
/// hand this app 200 commands at once and the cap would be found already exceeded. Asking for at most
/// a page at a time — and never for more than the queue has room for — is what makes the cap a limit
/// rather than a thing noticed afterwards. 32 is large enough that a busy conversation is not paced by
/// the poll interval and small enough that one pass does not hold the in-flight slot for long.
pub const COMMAND_PAGE: u32 = 32;

/// Events per `POST /devices/:id/events`. The server answers 400 `RELAY_BATCH_TOO_LARGE` above it.
pub const EVENT_BATCH: usize = 64;

/// Batches drained per pass, so one pass cannot starve the command poll behind a long backlog. The
/// rest goes out on the next pass, which is at most a second away while remote is in use.
const EVENT_BATCHES_PER_PASS: usize = 4;

/// Record key envelopes per `POST /devices/:id/key-envelopes` (RLY-4-4).
///
/// Smaller than [`EVENT_BATCH`] because an envelope is two public keys plus 48 sealed bytes and the
/// count multiplies out — one rotation of one conversation produces one envelope *per approved
/// browser*, and a user with four browsers and twenty shared conversations is eighty envelopes.
pub const ENVELOPE_BATCH: usize = 32;

/// Envelopes held locally, waiting for a server that will accept them.
///
/// Above it the **oldest** are dropped, which is the opposite of what the ack queue does and is
/// right for the opposite reason: an envelope is recomputable from `record_keys` and only the newest
/// generation is being sealed under, whereas a dropped ack is an outcome lost for good.
pub const MAX_PENDING_ENVELOPES: usize = 512;

/// Results held locally, waiting for an ack the server would accept. Mirrors the server's own
/// per-device pending-command quota (200): above it this app stops taking commands in, because every
/// entry is a result the browser has not been told about and a queue of them is a queue of work
/// whose outcome is unknown at both ends.
pub const MAX_PENDING_ACKS: usize = 200;

/// How many times a 4xx is retried before the delivery is abandoned.
///
/// A 4xx is an answer — the request as sent will never be accepted — so retrying is only worth it
/// for the case where the answer is about something transient beside the request (a quota, a
/// clock). Five attempts, then the delivery is dropped with `runtime.error`, because a queue that
/// retries a permanent refusal forever never drains.
pub const MAX_DELIVERY_ATTEMPTS: u32 = 5;

/// `runtime.error` code for a delivery this app gave up on.
pub const EVENT_CODE_DELIVERY_FAILED: &str = "relay_delivery_failed";

/// Why a relayed command was refused before it could be opened: this app holds no key for it.
///
/// Two causes, and neither is temporary:
///
///  - the browser has never opened a loopback session here, so this app has no verifying key to check
///    the §5 step 3 signature against — and no record key either, because a browser publishes its
///    record agreement key over that session, which means it could not have sealed the command;
///  - this app holds no record key at the **generation the envelope names** — a generation it never
///    had, or one whose conversation's keys are gone. A *retired* generation is not this case:
///    `all_generations` deliberately does not filter on `retired_at`, so a rotation leaves earlier
///    generations readable and answerable. It has to — design §7.2 is explicit that a key already
///    handed out cannot be recalled ("이미 내려받은 평문·과거 키는 원격으로 회수할 수 없다"), the app
///    must keep reading what it wrote under the old key, and cutting every remaining recipient off at
///    the instant of rotation would break working sessions for the browsers revocation is *for*.
///    What revocation rests on is two other things: no envelope for the new generation is ever
///    produced for a revoked browser (`recipients` filters `revoked_at IS NULL`), and `revoke_browser`
///    drops its sessions so `find_for_browser` returns nothing and its commands are refused above,
///    before any key is looked up at all.
///
/// A **diagnostic name, not a wire value.** The ack carries `state: "rejected"` and no
/// `resultEnvelope`, because sealing a `command.rejected` needs the key that is missing — and putting
/// the reason in the clear beside the ciphertext would tell the relay something README §6 says it does
/// not get to know. So the browser learns only that the command was refused; the reason is here, in
/// the app's own log.
pub const REJECT_NO_SESSION_KEY: &str = "no_session_key";

/// Why a relayed command was refused: the server's routing copy of `commandId` disagrees with the
/// signed copy inside the frame. Also a diagnostic name — see [`REJECT_NO_SESSION_KEY`]. Nothing is
/// sealed here either, and deliberately: the two ids disagree, so there is no id to seal an answer
/// under without making exactly the substitution the check exists to refuse.
pub const REJECT_ROUTING_MISMATCH: &str = "relay_routing_mismatch";

// ---------------------------------------------------------------------------
// Wire shapes
// ---------------------------------------------------------------------------

/// One relayed command, as `GET /devices/:id/commands` lists it.
///
/// Deliberately **not** `deny_unknown_fields`: the server also sends `state`, `createdAt`,
/// `sizeBytes`, `conversationId` and `expiresAtMs`, and none of them is something this app acts on.
/// Everything it acts on is inside `envelope`, which is signed and sealed — the fields beside it are
/// the relay's routing copy, and README §6 is explicit that the server is a carrier. `commandId` is
/// the exception, and it is read *in order to be compared* with the frame's own (§7.1: "권한에
/// 영향을 주는 바깥 메타데이터도 … 내부 요청과 대조").
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayedCommand {
    pub command_id: String,
    /// The §2.2 frame the browser posted, as the server stored it.
    ///
    /// Opaque to the server — it never parses it (`relayService` has a static test asserting it
    /// contains no `JSON.parse`) — so it comes back as the **string** it was stored as, and is parsed
    /// here into exactly the same [`Frame`](crate::crypto::frame::Frame) the loopback route parses.
    ///
    /// Typed as a `Value` and handled by [`frame_of`] because both encodings have been on this wire:
    /// the string the server stores, and the object §2.2 documents and the loopback route carries. A
    /// carrier that is required not to look inside is a carrier that may reasonably hand back either,
    /// and one `match` arm is cheaper than a release where the two sides disagree about which.
    pub envelope: serde_json::Value,
}

/// One relayed `envelope` field turned into a frame, whichever way the server encoded it.
fn frame_of(envelope: &serde_json::Value) -> Result<Frame, serde_json::Error> {
    match envelope.as_str() {
        Some(text) => serde_json::from_str(text),
        None => serde_json::from_value(envelope.clone()),
    }
}

/// One page of the command queue.
#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandBatch {
    #[serde(default)]
    pub commands: Vec<RelayedCommand>,
    /// Opaque. Echoed back unchanged on a timeout, so the app can keep asking from the same place.
    #[serde(default)]
    pub cursor: Option<String>,
}

/// One outbound event, as `POST /devices/:id/events` takes it.
///
/// `conversationId` is read out of the envelope's own outer fields, which are AAD: the server cannot
/// change it without the AEAD failing at the browser. `seq` is the **outbox** row's number, not the
/// envelope's: the outbox counter is per deployment and never restarts, while the envelope's `seq` is
/// a per-session AEAD counter that goes back to 0 on every renegotiation — and the server's
/// uniqueness key is `(conversationId, seq)`. `generation` is omitted; it lives inside the ciphertext
/// and the server does not read it (confirmed with RLY-4-2, who defaults it to 0).
///
/// `envelope` is the **string** the outbox row holds, not a re-serialisation of it. The server stores
/// it verbatim, so the bytes this app sealed are the bytes the browser opens — and nothing in the
/// path re-encodes JSON that a signature was taken over.
///
/// `kind` separates a snapshot from the event at the same `seq`: it is part of the server's key
/// (`(conversationId, generation, seq, kind)`), part of the record's associated data, and what picks
/// the record's nonce tag. All three had to agree before a snapshot could be uploaded at all.
///
/// **This is also the shape of an outbox row.** `runtime::share` builds one of these and enqueues it
/// whole, and [`delivery_event`] reads it straight back — one struct rather than a stored envelope
/// plus a translation step, because a translation step is a second place for the metadata beside the
/// ciphertext to stop matching the ciphertext.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeliveryEvent {
    pub conversation_id: String,
    pub seq: u64,
    pub generation: u32,
    pub kind: String,
    pub envelope: String,
}

/// One signed request, built by the loop and performed by [`RemoteApi`].
///
/// `body` is the exact bytes the signature covers, built once — the same arrangement `heartbeat_body`
/// and `triggers::claim_body` use, and for the same reason (결함 5): a second serialisation is a
/// second set of bytes and the server hashes what arrived.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceCall {
    pub deployment_id: String,
    pub device_id: String,
    pub org_id: String,
    /// The finished `Authorization` header value.
    pub authorization: String,
    /// The path the signature covers, without the query string.
    pub path: String,
    pub body: Vec<u8>,
}

/// Why a relayed call did not happen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteApiError {
    /// Silence: a 5xx, a timeout, a name that would not resolve. Says nothing about the request, so
    /// it is retried behind the backoff.
    Unreachable(String),
    /// An answer: this request, as sent, will not be accepted. Retried a bounded number of times
    /// (a quota can clear) and then abandoned.
    Refused(u16),
    /// This device's registration is finished — 401, 404 or 410, the same three the heartbeat reads
    /// that way. The loop stops; only the user can start it again.
    Revoked,
}

impl std::fmt::Display for RemoteApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RemoteApiError::Unreachable(why) => write!(f, "서버에 연결할 수 없습니다: {why}"),
            RemoteApiError::Refused(status) => write!(f, "서버가 거부했습니다 (HTTP {status})"),
            RemoteApiError::Revoked => write!(f, "이 기기의 등록이 더 이상 유효하지 않습니다"),
        }
    }
}

type ApiFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, RemoteApiError>> + Send + 'a>>;

/// The three calls the relayed path makes. A trait so the loop can be driven against a fake without
/// a socket — the properties being tested are cadence, backoff, exactly-once and ordering, none of
/// which is about HTTP.
pub trait RemoteApi: Send + Sync {
    /// `GET /devices/:id/commands?after=&wait=&limit=`. `after: None` asks from the start of the
    /// retained window, which is what a restart does.
    fn poll_commands<'a>(
        &'a self,
        call: DeviceCall,
        after: Option<String>,
        wait_secs: u8,
        limit: u32,
    ) -> ApiFuture<'a, CommandBatch>;

    /// `POST /devices/:id/commands/:commandId/ack`.
    fn ack_command<'a>(&'a self, call: DeviceCall) -> ApiFuture<'a, ()>;

    /// `POST /devices/:id/events`.
    fn send_events<'a>(&'a self, call: DeviceCall) -> ApiFuture<'a, ()>;

    /// `POST /devices/:id/key-envelopes` (RLY-4-4). Idempotent server-side — one row per
    /// `(conversation, generation, browserKeyId)` — which is what lets this be retried without
    /// bookkeeping about what has already landed.
    fn put_key_envelopes<'a>(&'a self, call: DeviceCall) -> ApiFuture<'a, ()>;
}

/// The ack body, built once so the signature and the wire agree (결함 5).
///
/// `result_envelope` is a string for the same reason [`DeliveryEvent::envelope`] is: the server stores
/// it verbatim, so sending the serialised form means the browser opens exactly the bytes this app
/// sealed rather than a re-encoding of them.
pub fn ack_body(state: &str, result_envelope: Option<&str>) -> Vec<u8> {
    let mut body = serde_json::Map::new();
    body.insert("state".into(), state.into());
    if let Some(envelope) = result_envelope {
        body.insert("resultEnvelope".into(), envelope.into());
    }
    serde_json::to_vec(&serde_json::Value::Object(body)).unwrap_or_default()
}

/// The events body. Same rule as [`ack_body`].
pub fn events_body(events: &[DeliveryEvent]) -> Vec<u8> {
    serde_json::to_vec(events).unwrap_or_default()
}

// ---------------------------------------------------------------------------
// The HTTP implementation
// ---------------------------------------------------------------------------

/// [`RemoteApi`] over HTTPS against the deployment server.
pub struct HttpRemoteApi;

impl HttpRemoteApi {
    fn client(timeout: std::time::Duration) -> Result<reqwest::Client, RemoteApiError> {
        crate::http::builder()
            .timeout(timeout)
            .build()
            .map_err(|e| RemoteApiError::Unreachable(e.to_string()))
    }

    fn base(deployment_id: &str) -> Result<String, RemoteApiError> {
        // The same rule every other call in this file follows: `http` only to loopback.
        HttpPairingApi::base(deployment_id).map_err(|e| RemoteApiError::Unreachable(e.to_string()))
    }

    /// A status turned into one of the three things the loop does about it. The same three-way split
    /// as [`classify`], because the question is the same one.
    fn classify(status: u16) -> RemoteApiError {
        match status {
            401 | 404 | 410 => RemoteApiError::Revoked,
            400..=499 => RemoteApiError::Refused(status),
            other => RemoteApiError::Unreachable(format!("HTTP {other}")),
        }
    }

    /// Sends one signed request and takes its `data`, or classifies the refusal.
    ///
    /// The body is **never** read on a failure. Design §7.1: "중계 요청·이벤트의 HTTP 본문과
    /// URL·분석·오류 로그에 평문 업무 데이터나 키를 넣지 않는다" — and an error body from this server
    /// can quote the request it refused.
    async fn finish(response: reqwest::Response) -> Result<serde_json::Value, RemoteApiError> {
        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            return Err(Self::classify(status));
        }
        let body: serde_json::Value = response
            .json()
            .await
            .map_err(|e| RemoteApiError::Unreachable(format!("응답을 해석할 수 없습니다: {e}")))?;
        Ok(body.get("data").cloned().unwrap_or(serde_json::Value::Null))
    }
}

impl RemoteApi for HttpRemoteApi {
    fn poll_commands<'a>(
        &'a self,
        call: DeviceCall,
        after: Option<String>,
        wait_secs: u8,
        limit: u32,
    ) -> ApiFuture<'a, CommandBatch> {
        Box::pin(async move {
            let base = Self::base(&call.deployment_id)?;
            // `wait` and `limit` are numbers and safe to format; `after` is a server-chosen opaque
            // string and goes through `query`, which percent-encodes it. None of the three is in the
            // signature — the server strips the query before rebuilding the payload — so this is
            // routing only.
            let mut request = Self::client(POLL_TIMEOUT)?
                .get(format!("{base}{}", call.path))
                .query(&[
                    ("wait", wait_secs.min(MAX_WAIT_SECS).to_string()),
                    ("limit", limit.max(1).to_string()),
                ])
                .header("Authorization", &call.authorization)
                .header("X-Org-Id", &call.org_id);
            if let Some(after) = after {
                request = request.query(&[("after", after)]);
            }
            let response = request
                .send()
                .await
                .map_err(|e| RemoteApiError::Unreachable(e.to_string()))?;
            let data = Self::finish(response).await?;
            serde_json::from_value(data)
                .map_err(|e| RemoteApiError::Unreachable(format!("응답을 해석할 수 없습니다: {e}")))
        })
    }

    fn ack_command<'a>(&'a self, call: DeviceCall) -> ApiFuture<'a, ()> {
        Box::pin(async move { post(call).await })
    }

    fn send_events<'a>(&'a self, call: DeviceCall) -> ApiFuture<'a, ()> {
        Box::pin(async move { post(call).await })
    }

    fn put_key_envelopes<'a>(&'a self, call: DeviceCall) -> ApiFuture<'a, ()> {
        Box::pin(async move { post(call).await })
    }
}

/// The three writes are the same request with a different path, so they are one function.
async fn post(call: DeviceCall) -> Result<(), RemoteApiError> {
    let base = HttpRemoteApi::base(&call.deployment_id)?;
    let response = HttpRemoteApi::client(WRITE_TIMEOUT)?
        .post(format!("{base}{}", call.path))
        .header("Authorization", &call.authorization)
        .header("X-Org-Id", &call.org_id)
        // Always declared, always JSON. The server rejects a body it could not capture raw rather
        // than hashing an empty one (RLY-4-2's C1 / R-2 fix), and `body` rather than `json` because
        // the signature covers exactly these bytes.
        .header("content-type", "application/json")
        .body(call.body.clone())
        .send()
        .await
        .map_err(|e| RemoteApiError::Unreachable(e.to_string()))?;
    HttpRemoteApi::finish(response).await.map(|_| ())
}

// ---------------------------------------------------------------------------
// Session lookup
// ---------------------------------------------------------------------------

/// Where the relayed path gets the **identity** a relayed command is verified against.
///
/// Not the key material — that is the part worth being precise about, because it used to be both.
/// Design §7.2 separates the two ("통신용 세션 키와 보관 기록용 키는 분리한다") and the relayed path
/// now follows it: the AEAD keys come from
/// [`derive_command_keys`](crate::crypto::records::derive_command_keys) over the conversation's record
/// key, and the counter that feeds their nonce comes from `storage::records::take_command_seq`, which
/// is persisted beside the key it protects. What is still needed from a session is the browser's
/// long-term verifying key, because §5 step 3 checks the command's signature *before* anything is
/// decrypted.
///
/// The lookup is by `envelope.senderId`, the approved browser key, which is an AAD field — the server
/// cannot change it without the AEAD failing afterwards.
///
/// A browser with no loopback session is still refused ([`REJECT_NO_SESSION_KEY`]), and that is now a
/// consequence rather than a limitation: a browser publishes its record agreement key over that
/// session (`browser.register-agreement`), so one that has never had a session has no record keys
/// either and could not have sealed the command in the first place.
pub trait RemoteSessions: Send + Sync {
    /// The open session of this browser key on this server, if it has one.
    fn find_for_browser(&self, deployment_id: &str, browser_key_id: &str) -> Option<Session>;
}

impl RemoteSessions for SessionRegistry {
    fn find_for_browser(&self, deployment_id: &str, browser_key_id: &str) -> Option<Session> {
        SessionRegistry::find_for_browser(self, deployment_id, browser_key_id)
    }
}

impl RemoteSessions for crate::transport::local::LocalTransport {
    fn find_for_browser(&self, deployment_id: &str, browser_key_id: &str) -> Option<Session> {
        self.sessions.find_for_browser(deployment_id, browser_key_id)
    }
}

// ---------------------------------------------------------------------------
// The loop
// ---------------------------------------------------------------------------

/// One registered server, as the loop needs it. The same three fields the lease and the trigger
/// worker are built from, because they are all signed with the same device credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteDeployment {
    pub deployment_id: String,
    pub device_id: String,
    pub org_id: String,
}

/// The intervals, as fields rather than constants so a test can drive the loop in milliseconds
/// instead of waiting on real minutes. Defaults are design §7's values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RemoteConfig {
    pub active_poll: std::time::Duration,
    pub idle_poll_min: std::time::Duration,
    pub idle_poll_max: std::time::Duration,
    pub paused_poll: std::time::Duration,
    pub backoff_min: std::time::Duration,
    pub backoff_max: std::time::Duration,
    pub remote_active_window: std::time::Duration,
    /// `wait=` sent while a remote browser is in use. Zero while idle — a device nobody is using
    /// should not hold a request open for 25 seconds, and on Lambda the server cannot honour it
    /// anyway (`RELAY_LONGPOLL`).
    pub active_wait_secs: u8,
}

impl Default for RemoteConfig {
    fn default() -> Self {
        RemoteConfig {
            active_poll: ACTIVE_POLL,
            idle_poll_min: IDLE_POLL_MIN,
            idle_poll_max: IDLE_POLL_MAX,
            paused_poll: PAUSED_POLL,
            backoff_min: BACKOFF_MIN,
            backoff_max: BACKOFF_MAX,
            remote_active_window: REMOTE_ACTIVE_WINDOW,
            active_wait_secs: MAX_WAIT_SECS,
        }
    }
}

/// What one pass did. Returned so a test can step the loop and so `run_loop` knows when to stop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PassOutcome {
    /// A request went out (or would have, had there been anything to send).
    Ran,
    /// Nothing was asked. The lease is not active, or this server is paused — both temporary, so the
    /// loop stays and tries again.
    Skipped,
    /// The local result queue is at [`MAX_PENDING_ACKS`]. Acks were retried; no command was taken in.
    Paused,
    /// This server is finished: `remote_enabled` was turned off, the row is gone, or the device's
    /// registration was revoked. The loop ends and the entry is forgotten.
    Stopped,
}

/// A result waiting for an ack the server will accept.
struct PendingAck {
    command_id: String,
    /// `"completed"` or `"rejected"`, as the server's monotonic state ladder takes it.
    state: &'static str,
    /// The sealed answer, serialised, when this app had keys to seal one with.
    result_envelope: Option<String>,
    attempts: u32,
}

struct Entry {
    deployment: RemoteDeployment,
    /// The server's opaque cursor. In memory only: after a restart the app asks from the start of the
    /// retained window and the persistent command de-duplication (`runtime::dedupe`) answers the
    /// repeats with their recorded results, which is §7.3's "수신 순번과 처리한 명령 ID는 재시작 후에도
    /// 유지한다" — the cursor is an optimisation, the dedupe table is the record.
    cursor: Option<String>,
    /// Monotonic instant of the last relayed command. The evidence that a browser is attached.
    last_command: Option<Instant>,
    /// Consecutive transport failures, for the backoff.
    failures: u32,
    /// Results the server has not accepted yet, oldest first.
    pending_acks: VecDeque<PendingAck>,
    /// Attempts spent on the current event batch.
    event_attempts: u32,
    /// Record key envelopes waiting to reach the server (RLY-4-4), oldest first.
    ///
    /// In memory, like `pending_acks`, and for a stronger reason: publication is **idempotent** —
    /// the server keys a row on `(conversation, generation, browserKeyId)` — and the durable source
    /// is `record_keys` itself. So a restart does not need a queue to replay; it needs to be told to
    /// look again, which is what `envelopes_seeded` is.
    pending_envelopes: VecDeque<crate::crypto::records::KeyEnvelope>,
    /// Whether this loop has yet rebuilt the publication from `record_keys` since it started.
    ///
    /// One pass after a restart re-wraps the live generation of every shared conversation for every
    /// approved browser. Without it a rotation that happened while the app was closed — or an
    /// envelope whose upload was refused right before a crash — would never be retried, and a browser
    /// would sit unable to read records with nothing ever trying again.
    envelopes_seeded: bool,
    /// Attempts spent on the current envelope batch.
    envelope_attempts: u32,
    /// True for the duration of one pass, so there is exactly one in-flight request per server.
    busy: bool,
    /// What the observer was last told, so it is only told about changes.
    reported_active: bool,
    task: Option<tokio::task::JoinHandle<()>>,
}

/// One independent polling loop per registered server (D8).
///
/// Design §7's cadence table, and the one rule that runs through all of it: a relayed command is
/// opened and run by **exactly the same** code the loopback route uses — `envelope::run_command`,
/// which is `open_command` + `CommandCore` — so the two paths cannot drift in what they verify, what
/// they de-duplicate or what they record (§7.3, design §8's "대화별 턴 직렬화, 예상 리비전, 실행 세대,
/// 영속 중복 제거를 두 연결 경로에 공통 적용한다").
///
/// Nothing here listens on a socket. Every request is started by this app (design §7: "대상 앱이
/// 서버로 외부 HTTPS 연결을 시작한다").
pub struct RemoteLoop {
    ctx: Arc<dyn RuntimeContext>,
    api: Arc<dyn RemoteApi>,
    core: Arc<CommandCore>,
    sessions: Arc<dyn RemoteSessions>,
    identity: Arc<DeviceIdentity>,
    /// RLY-2-11 + RLY-5-4. A server whose lease is not Active is not polled; wrapping it in
    /// `PausableLeaseGate` is how a tray pause reaches the relayed path too.
    gate: Arc<dyn LeaseGate>,
    outbox: Outbox,
    config: RemoteConfig,
    entries: Mutex<HashMap<String, Entry>>,
    /// Told `(deploymentId, remoteActive)` whenever it moves, so the tray can redraw.
    observer: Mutex<Option<Arc<dyn Fn(&str, bool) + Send + Sync>>>,
    /// Where this module's diagnostics go. `None` is stderr.
    log: Mutex<Option<Arc<dyn Fn(&str) + Send + Sync>>>,
}

impl RemoteLoop {
    pub fn new(
        ctx: Arc<dyn RuntimeContext>,
        api: Arc<dyn RemoteApi>,
        core: Arc<CommandCore>,
        sessions: Arc<dyn RemoteSessions>,
        identity: Arc<DeviceIdentity>,
        gate: Arc<dyn LeaseGate>,
    ) -> Arc<RemoteLoop> {
        RemoteLoop::with_config(ctx, api, core, sessions, identity, gate, RemoteConfig::default())
    }

    pub fn with_config(
        ctx: Arc<dyn RuntimeContext>,
        api: Arc<dyn RemoteApi>,
        core: Arc<CommandCore>,
        sessions: Arc<dyn RemoteSessions>,
        identity: Arc<DeviceIdentity>,
        gate: Arc<dyn LeaseGate>,
        config: RemoteConfig,
    ) -> Arc<RemoteLoop> {
        // The core's own outbox, not a second one: the size cap and the "full" mark have to be the
        // same fact the command core refuses new turns on (design §8).
        let outbox = core.outbox().clone();
        Arc::new(RemoteLoop {
            ctx,
            api,
            core,
            sessions,
            identity,
            gate,
            outbox,
            config,
            entries: Mutex::new(HashMap::new()),
            observer: Mutex::new(None),
            log: Mutex::new(None),
        })
    }

    /// Where the tray hooks in. Replaces any previous observer.
    pub fn set_observer(&self, observer: Arc<dyn Fn(&str, bool) + Send + Sync>) {
        *self.observer.lock().expect("remote lock") = Some(observer);
    }

    /// Redirects the diagnostics. Only the tests use it, and they use it to assert the one property
    /// design §7.1 states about logs: no plaintext and no envelope bytes in any of them.
    pub fn set_logger(&self, sink: Arc<dyn Fn(&str) + Send + Sync>) {
        *self.log.lock().expect("remote lock") = Some(sink);
    }

    /// Records a server without starting its loop — the seam the tests step through by hand.
    pub fn register(&self, deployment: RemoteDeployment) {
        let id = deployment.deployment_id.clone();
        self.stop_for(&id);
        self.entries.lock().expect("remote lock").insert(
            id,
            Entry {
                deployment,
                cursor: None,
                last_command: None,
                failures: 0,
                pending_acks: VecDeque::new(),
                event_attempts: 0,
                pending_envelopes: VecDeque::new(),
                envelopes_seeded: false,
                envelope_attempts: 0,
                busy: false,
                reported_active: false,
                task: None,
            },
        );
    }

    /// Registers a server and starts polling for it.
    ///
    /// Only ever called for a server whose `remote_enabled` is set; the flag is re-read on every pass
    /// so turning it off stops the loop without anything having to deregister it.
    pub fn start_for(self: &Arc<Self>, deployment: RemoteDeployment) {
        let id = deployment.deployment_id.clone();
        self.register(deployment);

        let looper = Arc::clone(self);
        let loop_id = id.clone();
        let handle = tokio::spawn(async move { looper.run_loop(loop_id).await });
        if let Some(entry) = self.entries.lock().expect("remote lock").get_mut(&id) {
            entry.task = Some(handle);
        }
    }

    /// Stops polling one server and forgets its cursor and its queue.
    ///
    /// Work already running is **not** stopped: a relayed command that reached the command core is
    /// the core's to finish, and an event it records still goes to the outbox. What stops is this
    /// app asking for more.
    pub fn stop_for(&self, deployment_id: &str) {
        let removed = self
            .entries
            .lock()
            .expect("remote lock")
            .remove(deployment_id);
        if let Some(task) = removed.and_then(|e| e.task) {
            task.abort();
        }
    }

    pub fn is_registered(&self, deployment_id: &str) -> bool {
        self.entries
            .lock()
            .expect("remote lock")
            .contains_key(deployment_id)
    }

    /// Whether a remote browser is in use on this server right now — the tray's 원격 연결.
    pub fn is_remote_active(&self, deployment_id: &str) -> bool {
        let entries = self.entries.lock().expect("remote lock");
        entries
            .get(deployment_id)
            .map(|entry| self.active(entry))
            .unwrap_or(false)
    }

    /// Results waiting for an ack. The backpressure reading, exposed for the tray and the tests.
    pub fn pending_acks(&self, deployment_id: &str) -> usize {
        let entries = self.entries.lock().expect("remote lock");
        entries
            .get(deployment_id)
            .map(|entry| entry.pending_acks.len())
            .unwrap_or(0)
    }

    // ---- the loop -------------------------------------------------------------------------

    async fn run_loop(self: Arc<Self>, deployment_id: String) {
        loop {
            let outcome = self.poll_once(&deployment_id).await;
            if outcome == PassOutcome::Stopped {
                self.stop_for(&deployment_id);
                return;
            }
            tokio::time::sleep(self.next_wait(&deployment_id, outcome)).await;
            if !self.is_registered(&deployment_id) {
                return; // deregistered while we slept
            }
        }
    }

    /// How long until the next pass. Design §7's cadence, in one place so the table in the ticket and
    /// the code are the same statement.
    ///
    /// | state | wait |
    /// |---|---|
    /// | after a failure | `backoff_min · 2^(failures-1)`, capped at `backoff_max`, ±10% |
    /// | local queue full | `paused_poll` |
    /// | a relayed command within `remote_active_window` | `active_poll`, ±10% |
    /// | otherwise | uniform in `[idle_poll_min, idle_poll_max]` |
    ///
    /// The jitter is what keeps a machine with ten servers registered from sending ten requests in
    /// the same millisecond forever after a restart — the same reasoning as `lease::JITTER_PERCENT`.
    pub fn next_wait(&self, deployment_id: &str, outcome: PassOutcome) -> std::time::Duration {
        let entries = self.entries.lock().expect("remote lock");
        let Some(entry) = entries.get(deployment_id) else {
            return self.config.idle_poll_max;
        };
        if entry.failures > 0 {
            let steps = entry.failures.saturating_sub(1).min(16);
            let grown = self
                .config
                .backoff_min
                .saturating_mul(1u32 << steps)
                .min(self.config.backoff_max);
            return jitter(grown);
        }
        if outcome == PassOutcome::Paused {
            return self.config.paused_poll;
        }
        if self.active(entry) {
            return jitter(self.config.active_poll);
        }
        between(self.config.idle_poll_min, self.config.idle_poll_max)
    }

    /// One pass over one server. Public so a test can step the loop instead of waiting on seconds.
    ///
    /// The order is deliberate: **acks first**, because each one is a result the browser is waiting
    /// for and holding them is what fills the local queue; then the command poll; then the outbox.
    /// One pass at a time per server, which is design §7's "단일 진행 요청".
    pub async fn poll_once(&self, deployment_id: &str) -> PassOutcome {
        let Some(deployment) = self.enter(deployment_id) else {
            // Either not registered, or a pass is already running. Both mean "not now"; neither is a
            // reason to stop.
            return PassOutcome::Skipped;
        };
        let outcome = self.pass(&deployment).await;
        self.leave(deployment_id);
        self.announce(deployment_id);
        outcome
    }

    async fn pass(&self, deployment: &RemoteDeployment) -> PassOutcome {
        let id = deployment.deployment_id.as_str();

        // `remote_enabled` is the user's decision and it is read from storage every pass, so turning
        // it off in the settings window stops the loop without the window having to reach into it.
        match deployments::get_deployment(self.ctx.as_ref(), id) {
            Ok(record) if !record.remote_enabled => return PassOutcome::Stopped,
            Ok(_) => {}
            // The server was removed. Nothing left to poll for, and the rows this loop would write
            // against are gone with it.
            Err(deployments::DeploymentError::NotRegistered { .. }) => return PassOutcome::Stopped,
            // Anything else is the store not answering — the protected store closed, a lock held.
            // That is silence, not a decision: ending the loop on it would mean a keychain that
            // locked for a second turned remote access off until the next restart.
            Err(e) => {
                self.log(&format!("[relay] {id} 의 원격 설정을 읽지 못했습니다: {e}"));
                return PassOutcome::Skipped;
            }
        }

        // Design §8: 서버에 연결할 수 없으면 새 작업·자동 재개를 거부한다. A lease that is not Active is
        // exactly that, and a paused server reads the same way through `PausableLeaseGate`. Nothing
        // is asked — not even the pending acks, because the credential they would be signed with is
        // the one the server has stopped accepting.
        if !self.gate.is_active(id) {
            return PassOutcome::Skipped;
        }

        // Results first, because each one is an outcome the browser is waiting for. A failure here
        // does **not** end the pass: the command queue is a different route, and what stops this app
        // taking more work in is the cap below — the same cap the server puts on a device's pending
        // queue. A server that is not answering therefore fills the queue once and then stops being
        // asked for commands, rather than being asked twice as often for nothing.
        self.flush_acks(deployment).await;

        // RLY-4-4. Before the command poll, for the same reason the acks are: an envelope that has
        // not landed is a browser that cannot read what it is about to be sent. Cheap when there is
        // nothing to do — one map lookup — and it does not end the pass on failure, because the
        // command queue is a different route (design §7.2's "남은 수신자를 대상으로 기록 키 세대를
        // 교체하여 이후 내용은 회수된 키로 읽을 수 없게 한다" only holds once the remaining recipients
        // actually have the new generation).
        self.drain_key_envelopes(deployment).await;

        // Backpressure. Every entry left in the queue is a result the browser has not been told
        // about, so taking more commands in would only deepen the set of work whose outcome is
        // unknown at both ends. Mirrors the server's own 200-per-device pending cap.
        let room = MAX_PENDING_ACKS.saturating_sub(self.pending_acks(id));
        // RLY-5-6 — 전송 적체, read where the loop already reads it.
        crate::metrics::of(id).set_acks_pending(self.pending_acks(id) as u64);
        if room == 0 {
            self.log(&format!(
                "[relay] {id} 의 결과 대기열이 가득 차 명령 수신을 멈춥니다 ({MAX_PENDING_ACKS}건)"
            ));
            return PassOutcome::Paused;
        }

        let (cursor, wait) = {
            let entries = self.entries.lock().expect("remote lock");
            let entry = entries.get(id);
            let cursor = entry.and_then(|e| e.cursor.clone());
            let wait = match entry {
                // Long-poll only while somebody is actually using this device remotely. An idle
                // device holding a 25-second request open costs the server a connection for nothing,
                // and on Lambda it cannot be honoured at all.
                Some(entry) if self.active(entry) => self.config.active_wait_secs,
                _ => 0,
            };
            (cursor, wait)
        };

        let Some(call) = self.call(deployment, "GET", commands_path(&deployment.device_id), Vec::new())
        else {
            // No signature, no request. Counted as a failure so the next attempt is behind the
            // backoff: whatever stopped the header from being built will stop the next one too, and a
            // loop retrying it at the active cadence is a loop spinning.
            self.fail(id);
            return PassOutcome::Ran;
        };
        // Never ask for more than the queue can hold, so one answer cannot overshoot the cap.
        let limit = COMMAND_PAGE.min(room as u32);
        // RLY-5-6 — 폴링 요청량, counted where the request is actually made rather than where the
        // cadence is chosen: a pass that returns early above sent nothing.
        crate::metrics::of(id).record_poll(wait);
        let batch = match self.api.poll_commands(call, cursor, wait, limit).await {
            Ok(batch) => batch,
            Err(RemoteApiError::Revoked) => {
                self.log(&format!("[relay] {id} 가 이 기기의 등록을 거부했습니다"));
                return PassOutcome::Stopped;
            }
            Err(e) => {
                self.fail(id);
                self.log(&format!("[relay] {id} 의 명령 대기열을 읽지 못했습니다: {e}"));
                return PassOutcome::Ran;
            }
        };
        self.recover(id);
        if let Some(cursor) = batch.cursor {
            self.set_cursor(id, cursor);
        }
        if !batch.commands.is_empty() {
            self.saw_command(id);
        }

        for command in batch.commands {
            self.handle(deployment, command).await;
        }

        self.drain_events(deployment).await;
        PassOutcome::Ran
    }

    // ---- one command ----------------------------------------------------------------------

    /// One relayed command, from the server's JSON to an ack.
    ///
    /// The only thing this function does that the loopback route does not is find the keys and check
    /// the server's routing copy against the frame. Everything after that is
    /// [`envelope::run_command`] — the same function, with the same `PathExpectation::default()` the
    /// `/v1/conversations/:id/commands` route uses, so §5 steps 1–9, the persistent de-duplication
    /// and the recorded result are one implementation rather than two.
    async fn handle(&self, deployment: &RemoteDeployment, command: RelayedCommand) {
        let id = deployment.deployment_id.as_str();
        crate::metrics::of(id).record_command_relayed();
        let (state, sealed) = self.execute(deployment, &command).await;

        // The outcome reaches a browser by two routes, and neither of them is this function's to
        // build:
        //
        //  - the **ack** below carries it as `resultEnvelope`, sealed for the sender. That is the
        //    answer to the command, and it is what makes a redelivered `commandId` answerable from
        //    the record without re-running it (§7.3).
        //  - the **event stream** carries it as a record, but only if the conversation is shared —
        //    and `CommandCore` has already put it there, because `EventLog::record` seals and queues
        //    every event of a shared conversation (`runtime::share`). Doing it again here would be a
        //    second copy under a second key, and doing it for an *unshared* conversation would break
        //    the invariant the protocol README states plainly: 공유하지 않은 대화는 서버에
        //    행·이벤트·키 봉투가 하나도 없다.
        //
        // What is left over is a control command (`conversationId: "-"`, §2.3) and a command on a
        // conversation nobody shared: those have no stream, so the ack is the only channel, and a
        // browser that was not holding that HTTP response cannot read the outcome at all. That is a
        // missing read route on the server side (`resultEnvelope` is stored and never served) rather
        // than something this app can seal its way out of — see the RLY-4-3b report.

        // One queue-and-send for every outcome, refusals included. A relayed command that is not
        // acknowledged is one the server keeps re-delivering forever, so there is no path out of this
        // function that does not answer.
        self.queue_ack(id, command.command_id, state, sealed);
        self.flush_acks(deployment).await;
    }

    /// Opens and runs one relayed command, answering the ack state and the sealed result.
    ///
    /// Split from [`handle`](RemoteLoop::handle) so the five refusals can `return` without each one
    /// having to remember to acknowledge — which is the same reasoning as
    /// `SeqReservation`'s `Drop`, applied to a delivery instead of a counter.
    async fn execute(
        &self,
        deployment: &RemoteDeployment,
        command: &RelayedCommand,
    ) -> (&'static str, Option<String>) {
        let id = deployment.deployment_id.as_str();
        let frame: Frame = match frame_of(&command.envelope) {
            Ok(frame) => frame,
            Err(e) => {
                // `e` is serde's message about *shape* — a missing field, a wrong type. It names no
                // value, which is why it is safe to log where the envelope itself is not.
                self.log(&format!("[relay] {id} 에서 온 봉투를 프레임으로 읽지 못했습니다: {e}"));
                return ("rejected", None);
            }
        };

        // §7.1 — the routing metadata beside the ciphertext is compared with the signed copy inside
        // it. The server chose the `commandId` in the URL this ack will go to; the browser signed the
        // one in the frame. If they differ, an ack for one command would be recorded against another.
        if frame.binding.command_id != command.command_id {
            self.log(&format!(
                "[relay] {id} 의 명령 ID 가 프레임의 것과 다릅니다 — 거부합니다 ({REJECT_ROUTING_MISMATCH})"
            ));
            return ("rejected", None);
        }

        // §5 step 2, written down (RLY-5-7, 결함 B-2). `verify_and_open` pins `deploymentId` and the
        // direction but says nothing about *which device* the frame names, and the two copies of
        // that name — the outer `targetId` in the AAD and the `targetDeviceId` the signature covers
        // — were never compared with each other either. Both are compared with this deployment's
        // enrolled `deviceId` here, before any key is looked up.
        //
        // Nothing observable changes today: a frame for another device is sealed under that
        // device's record key and would fail AEAD a few lines below. The point is that the refusal
        // stops resting on the key layout. The moment a feature hands two computers the same
        // conversation key, the AEAD stops answering and this check is what is left.
        let device_id = deployment.device_id.as_str();
        if frame.envelope.target_id != device_id || frame.binding.target_device_id != device_id {
            self.log(&format!(
                "[relay] {id} 의 명령이 다른 기기를 가리킵니다 — 거부합니다 ({})",
                crate::runtime::protocol::reject::TARGET_MISMATCH
            ));
            return ("rejected", None);
        }

        let browser_key_id = frame.envelope.sender_id.clone();
        // The identity key this frame's signature is checked against (§5 step 3). It comes from the
        // loopback session because that is where an *approved* browser key is recorded with its
        // public half; the key material below does not.
        let Some(session) = self.sessions.find_for_browser(id, &browser_key_id) else {
            // Design §7.3 — "인증된 암호화가 성립하지 않으면 로컬·원격 모두 업무 데이터를 보내지
            // 않는다". The log names which refusal it is because this one is answerable (connect over
            // loopback once) in a way a bare rejection is not — and that connection is also what
            // publishes the browser's record agreement key (`browser.register-agreement`, §3.2), so a
            // browser in this state has no record keys either.
            self.log(&format!(
                "[relay] {id} 의 {browser_key_id} 에 대한 세션 키가 없어 거부합니다 ({REJECT_NO_SESSION_KEY})"
            ));
            return ("rejected", None);
        };

        // RLY-4-4b. **The relayed path does not use the loopback session's AEAD keys.** Design §7.2
        // separates communication keys from record keys, and a relayed command has no handshake to
        // derive a session key from: after the SAS approval the only secret the two ends share is the
        // conversation's record key, so commands travel under keys derived from it
        // (`crypto::records::derive_command_keys`, README §2.1). The browser seals with the same
        // derivation, so this is the line that makes a relayed answer open at all.
        //
        // The generation comes from the **envelope**, not from the app's idea of "current". It is an
        // AAD field, so the server cannot change it without the AEAD failing, and a browser that is
        // still reading an older generation must be answerable under the key it holds. A generation
        // this app no longer has is a refusal rather than a silent fall back to the current one — the
        // whole point of a rotation is that the previous key stops being handed out.
        let key_generation = frame.envelope.key_generation;
        let conversation_id = frame.envelope.conversation_id.clone();
        let Some(record_session) =
            self.record_session(id, &session, &conversation_id, key_generation)
        else {
            self.log(&format!(
                "[relay] {id} 의 {conversation_id} 세대 {key_generation} 기록 키가 없어 거부합니다 ({REJECT_NO_SESSION_KEY})"
            ));
            return ("rejected", None);
        };
        let session = record_session;

        let now_ms = self.ctx.now_ms();
        let outcome = envelope::run_command(
            &frame,
            &session,
            now_ms,
            self.core.as_ref(),
            envelope::PathExpectation::default(),
        )
        .await;

        let (state, event) = match outcome {
            Ok(event) => {
                let rejected =
                    event.get("type").and_then(|t| t.as_str()) == Some("command.rejected");
                (if rejected { "rejected" } else { "completed" }, Some(event))
            }
            Err(e) => {
                // `reason()` is the stable short name of the check that stopped it — never a value
                // out of the frame.
                self.log(&format!("[relay] {id} 의 봉투를 열 수 없습니다: {}", e.reason()));
                ("rejected", None)
            }
        };

        // Sealed under the same record-derived keys the command arrived under, with `seq` from the
        // **persisted** counter that lives beside the record key (RLY-4-4b).
        //
        // Not the registry's outbound counter, and the difference is the whole reason that table
        // exists. A loopback session may count from 0 after a restart because its *key* is
        // renegotiated at the same moment — that, not the counter, is what `crypto/envelope.rs`
        // records as the basis for nonce uniqueness. A record key is a row and outlives the process,
        // so a counter that restarted beside it would reuse `(key, direction ‖ 0)` on the first
        // answer after every restart: plaintext XOR and tag forgery in GCM, the same class as
        // RLY-4-1 결함 1. `take_command_seq` is keyed exactly as the key is, so a rotation starts a
        // fresh counter precisely because it starts a fresh key.
        let sealed = event.as_ref().and_then(|event| {
            let seq = self.next_record_seq(id, &conversation_id, key_generation)?;
            match envelope::seal_json(&session, seq, &frame.envelope.conversation_id, now_ms, event)
            {
                Ok(sealed) => serde_json::to_string(&sealed).ok(),
                Err(e) => {
                    self.log(&format!("[relay] {id} 로 보낼 결과를 봉인하지 못했습니다: {e}"));
                    None
                }
            }
        });
        (state, sealed)
    }

    /// The relayed path's key material: the loopback session's *identity* with the record key's
    /// *AEAD keys* (RLY-4-4b).
    ///
    /// A `Session` rather than a new type because everything downstream — `run_command`,
    /// `verify_and_open`'s direction pinning, `seal_json` — already takes one, and a parallel type
    /// would be a second place the two paths could drift in what they verify. What changes is only
    /// where the 32 bytes came from.
    fn record_session(
        &self,
        deployment_id: &str,
        session: &Session,
        conversation_id: &str,
        key_generation: u32,
    ) -> Option<Session> {
        let storage = match self.ctx.storage() {
            Ok(storage) => storage,
            Err(e) => {
                self.log(&format!("[relay] {deployment_id} 의 저장소를 열지 못했습니다: {e}"));
                return None;
            }
        };
        let generations =
            crate::storage::records::all_generations(&storage, deployment_id, conversation_id)
                .ok()?;
        let stored = generations
            .into_iter()
            .find(|row| row.key_generation == key_generation)?;
        let keys = crate::crypto::records::derive_command_keys(
            &stored.key,
            deployment_id,
            conversation_id,
            key_generation,
        )
        .ok()?;
        Some(Session {
            keys,
            key_generation,
            ..session.clone()
        })
    }

    fn next_record_seq(
        &self,
        deployment_id: &str,
        conversation_id: &str,
        key_generation: u32,
    ) -> Option<u64> {
        let storage = self.ctx.storage().ok()?;
        match crate::storage::records::take_command_seq(
            &storage,
            deployment_id,
            conversation_id,
            key_generation,
        ) {
            Ok(seq) => Some(seq),
            Err(e) => {
                // No counter, no seal. Refusing to answer is the only safe outcome: sealing with a
                // number this app cannot prove it has not used before is the nonce reuse the table
                // exists to prevent.
                self.log(&format!(
                    "[relay] {deployment_id} 의 기록 명령 순번을 읽지 못해 결과를 봉인하지 않습니다: {e}"
                ));
                None
            }
        }
    }

    // ---- acks -----------------------------------------------------------------------------

    fn queue_ack(
        &self,
        deployment_id: &str,
        command_id: String,
        state: &'static str,
        result_envelope: Option<String>,
    ) {
        let mut entries = self.entries.lock().expect("remote lock");
        if let Some(entry) = entries.get_mut(deployment_id) {
            entry.pending_acks.push_back(PendingAck {
                command_id,
                state,
                result_envelope,
                attempts: 0,
            });
        }
    }

    /// Sends the result queue from the front, stopping at the first one the server has not taken.
    ///
    /// Front to back and stopping on the first failure, because the browser reads the results in the
    /// order the commands went out and reordering them would make a later turn's outcome arrive
    /// before an earlier one's.
    async fn flush_acks(&self, deployment: &RemoteDeployment) {
        let id = deployment.deployment_id.as_str();
        loop {
            let Some((command_id, body)) = self.next_ack(id) else {
                return;
            };
            let Some(call) = self.call(
                deployment,
                "POST",
                ack_path(&deployment.device_id, &command_id),
                body,
            ) else {
                return;
            };
            match self.api.ack_command(call).await {
                Ok(()) => {
                    self.pop_ack(id);
                    self.recover(id);
                }
                Err(RemoteApiError::Unreachable(why)) => {
                    self.fail(id);
                    self.log(&format!("[relay] {id} 에 결과를 전달하지 못했습니다: {why}"));
                    return;
                }
                // An answer. Retried a bounded number of times because a 429 or a 413 can clear, and
                // then abandoned — a queue that retries a permanent refusal forever never drains, and
                // the browser is better told that the result is lost than left waiting for it.
                Err(e) => {
                    if self.charge_ack(id) >= MAX_DELIVERY_ATTEMPTS {
                        self.pop_ack(id);
                        self.log(&format!(
                            "[relay] {id} 가 결과를 계속 거부해 전달을 포기합니다 ({e})"
                        ));
                        self.report_delivery_failure(id, "command-result");
                    } else {
                        self.log(&format!("[relay] {id} 가 결과를 거부했습니다 ({e})"));
                    }
                    return;
                }
            }
        }
    }

    /// The front of the queue, with its body built once so the signature covers what is sent.
    fn next_ack(&self, deployment_id: &str) -> Option<(String, Vec<u8>)> {
        let entries = self.entries.lock().expect("remote lock");
        let ack = entries.get(deployment_id)?.pending_acks.front()?;
        Some((
            ack.command_id.clone(),
            ack_body(ack.state, ack.result_envelope.as_deref()),
        ))
    }

    fn pop_ack(&self, deployment_id: &str) {
        let mut entries = self.entries.lock().expect("remote lock");
        if let Some(entry) = entries.get_mut(deployment_id) {
            entry.pending_acks.pop_front();
        }
    }

    /// Counts one attempt against the front of the queue and answers the new total.
    fn charge_ack(&self, deployment_id: &str) -> u32 {
        let mut entries = self.entries.lock().expect("remote lock");
        match entries
            .get_mut(deployment_id)
            .and_then(|entry| entry.pending_acks.front_mut())
        {
            Some(ack) => {
                ack.attempts += 1;
                ack.attempts
            }
            None => MAX_DELIVERY_ATTEMPTS,
        }
    }

    // ---- events ---------------------------------------------------------------------------

    /// Sends the outbox to the server in batches, acknowledging locally only what the server took.
    ///
    /// Design §8: "이벤트는 앱에서 순번과 함께 저장하고 **서버 수신 확인까지 전송 대기 기록을
    /// 유지한다**." `Outbox::ack` is that confirmation arriving, and it is the only thing that trims a
    /// row — an event whose delivery failed is still in the queue after a restart, which is what makes
    /// the app rather than the network responsible for it.
    ///
    /// Bounded at [`EVENT_BATCHES_PER_PASS`] so a long backlog cannot starve the command poll behind
    /// it; the rest goes out on the next pass, at most a second away while remote is in use.
    async fn drain_events(&self, deployment: &RemoteDeployment) {
        let id = deployment.deployment_id.as_str();
        for _ in 0..EVENT_BATCHES_PER_PASS {
            let pending = match self.outbox.pending(id, outbox::CURSOR_START) {
                Ok(pending) => pending,
                Err(e) => {
                    self.log(&format!("[relay] {id} 의 전송 대기 기록을 읽지 못했습니다: {e}"));
                    return;
                }
            };
            if pending.is_empty() {
                return;
            }
            let batch = &pending[..pending.len().min(EVENT_BATCH)];
            let Some(high_water) = batch.last().map(|row| row.seq) else {
                return;
            };

            let mut events = Vec::with_capacity(batch.len());
            let mut corrupt = Vec::new();
            for row in batch {
                match delivery_event(row) {
                    Some(event) => events.push(event),
                    // A row whose blob is not an envelope cannot be delivered and must not block the
                    // ones behind it. Nothing about its contents is logged — only that there was one.
                    None => corrupt.push(row.seq),
                }
            }
            if !corrupt.is_empty() {
                self.log(&format!(
                    "[relay] {id} 의 전송 대기 기록 {}건이 봉투가 아니어서 버립니다",
                    corrupt.len()
                ));
            }
            if events.is_empty() {
                self.trim(id, high_water);
                continue;
            }

            let body = events_body(&events);
            let Some(call) = self.call(deployment, "POST", events_path(&deployment.device_id), body)
            else {
                return;
            };
            match self.api.send_events(call).await {
                Ok(()) => {
                    crate::metrics::of(id).record_events_uploaded(events.len() as u64);
                    self.reset_event_attempts(id);
                    self.recover(id);
                    self.trim(id, high_water);
                }
                Err(RemoteApiError::Unreachable(why)) => {
                    self.fail(id);
                    self.log(&format!("[relay] {id} 에 이벤트를 보내지 못했습니다: {why}"));
                    return;
                }
                Err(e) => {
                    let attempts = self.charge_events(id);
                    if attempts >= MAX_DELIVERY_ATTEMPTS {
                        self.log(&format!(
                            "[relay] {id} 가 이벤트 {}건을 계속 거부해 전달을 포기합니다 ({e})",
                            events.len()
                        ));
                        self.report_delivery_failure(id, "events");
                        self.reset_event_attempts(id);
                        self.trim(id, high_water);
                    } else {
                        self.log(&format!("[relay] {id} 가 이벤트를 거부했습니다 ({e})"));
                    }
                    return;
                }
            }
        }
    }

    // ---------------------------------------------------------------------------
    // Record key envelopes (RLY-4-4)
    // ---------------------------------------------------------------------------

    /// Puts wrapped record keys on this server's publication queue.
    ///
    /// Called by `auth::browser_approval` whenever a generation is created or a browser is approved.
    /// Queued rather than sent, so a revocation is not held up by a server that is not answering:
    /// `revoke` has already written `revoked_at` and rebuilt the registry by the time it gets here,
    /// and those are what refuse the browser. The publication is what lets the *remaining* browsers
    /// read the new generation, and it can wait for the next pass.
    ///
    /// Capped like the ack queue. Dropping the **oldest** is right here where it would be wrong for
    /// acks: an ack the browser never gets is an outcome lost forever, whereas an envelope is
    /// recomputable from `record_keys` — and the newest generation is the one that matters, since
    /// nothing is being sealed under the older ones any more.
    pub fn queue_key_envelopes(
        &self,
        deployment_id: &str,
        envelopes: Vec<crate::crypto::records::KeyEnvelope>,
    ) {
        if envelopes.is_empty() {
            return;
        }
        let mut entries = self.entries.lock().expect("remote lock");
        let Some(entry) = entries.get_mut(deployment_id) else {
            // Not registered for the relay: nothing to publish to. The envelopes will be rebuilt by
            // the seeding pass if remote access is ever turned on.
            return;
        };
        entry.pending_envelopes.extend(envelopes);
        while entry.pending_envelopes.len() > MAX_PENDING_ENVELOPES {
            entry.pending_envelopes.pop_front();
        }
    }

    /// Sends the queued envelopes, in batches, with the ack/event rules.
    ///
    /// The three properties it shares with [`drain_events`](RemoteLoop::drain_events), deliberately:
    /// retry behind the backoff on silence, give up after `MAX_DELIVERY_ATTEMPTS` refusals, and
    /// **remove from the queue only on 2xx**. What it does not share is durability, because it does
    /// not need it — see `Entry::pending_envelopes`.
    async fn drain_key_envelopes(&self, deployment: &RemoteDeployment) {
        let id = deployment.deployment_id.as_str();
        self.seed_key_envelopes(deployment);

        for _ in 0..EVENT_BATCHES_PER_PASS {
            let batch: Vec<crate::crypto::records::KeyEnvelope> = {
                let entries = self.entries.lock().expect("remote lock");
                let Some(entry) = entries.get(id) else { return };
                entry
                    .pending_envelopes
                    .iter()
                    .take(ENVELOPE_BATCH)
                    .cloned()
                    .collect()
            };
            if batch.is_empty() {
                return;
            }

            let body = crate::auth::browser_approval::key_envelope_body(&batch);
            let Some(call) =
                self.call(deployment, "POST", key_envelopes_path(&deployment.device_id), body)
            else {
                return;
            };
            match self.api.put_key_envelopes(call).await {
                Ok(()) => {
                    self.reset_envelope_attempts(id);
                    self.recover(id);
                    self.drop_sent_envelopes(id, batch.len());
                }
                Err(RemoteApiError::Unreachable(why)) => {
                    self.fail(id);
                    self.log(&format!("[relay] {id} 에 기록 키 봉투를 보내지 못했습니다: {why}"));
                    return;
                }
                Err(e) => {
                    let attempts = self.charge_envelopes(id);
                    if attempts >= MAX_DELIVERY_ATTEMPTS {
                        // Dropped rather than retried forever, and said out loud: the consequence is
                        // that the browsers in this batch cannot read the generation it carried, and
                        // a silent queue would leave that looking like a decryption bug later.
                        self.log(&format!(
                            "[relay] {id} 가 기록 키 봉투 {}건을 계속 거부해 전달을 포기합니다 — 해당 브라우저는 이 세대를 읽지 못합니다 ({e})",
                            batch.len()
                        ));
                        self.report_delivery_failure(id, "key-envelopes");
                        self.reset_envelope_attempts(id);
                        self.drop_sent_envelopes(id, batch.len());
                    } else {
                        self.log(&format!("[relay] {id} 가 기록 키 봉투를 거부했습니다 ({e})"));
                    }
                    return;
                }
            }
        }
    }

    /// Once per loop lifetime: rebuilds the publication from `record_keys`.
    ///
    /// Why this exists rather than a durable queue — a restart, a rotation while the app was closed,
    /// and an upload refused just before a crash are all the same situation, and all three are fixed
    /// by re-wrapping the live generation of every shared conversation. The server keys a row on
    /// `(conversation, generation, browserKeyId)`, so re-sending what it already has costs one write
    /// and changes nothing.
    fn seed_key_envelopes(&self, deployment: &RemoteDeployment) {
        let id = deployment.deployment_id.as_str();
        {
            let mut entries = self.entries.lock().expect("remote lock");
            let Some(entry) = entries.get_mut(id) else { return };
            if entry.envelopes_seeded {
                return;
            }
            // Set before the work, not after: a failure to build the plan must not make every later
            // pass try again at the active cadence. The next restart is the retry.
            entry.envelopes_seeded = true;
        }

        let identity = match crate::crypto::device_identity::DeviceIdentity::load_or_create(
            self.ctx.secrets(),
        ) {
            Ok(identity) => identity,
            Err(e) => {
                self.log(&format!("[relay] {id} 의 기기 신원 키를 열지 못해 기록 키를 발행하지 못합니다: {e}"));
                return;
            }
        };
        let agreement =
            match crate::crypto::records::AppAgreementKey::load_or_create(self.ctx.secrets()) {
                Ok(agreement) => agreement,
                Err(e) => {
                    self.log(&format!(
                        "[relay] {id} 의 기록 합의 키를 열지 못해 기록 키를 발행하지 못합니다: {e}"
                    ));
                    return;
                }
            };

        let planned = {
            let storage = match self.ctx.storage() {
                Ok(storage) => storage,
                Err(e) => {
                    self.log(&format!("[relay] {id} 의 저장소를 열지 못했습니다: {e}"));
                    return;
                }
            };
            let browsers = match crate::auth::browser_approval::live_browser_ids(storage.conn(), id)
            {
                Ok(browsers) => browsers,
                Err(e) => {
                    self.log(&format!("[relay] {id} 의 승인된 브라우저를 읽지 못했습니다: {e}"));
                    return;
                }
            };
            let mut planned = Vec::new();
            for browser in browsers {
                match crate::auth::browser_approval::plan_for_browser(
                    &storage,
                    &identity,
                    &agreement,
                    id,
                    &browser,
                    // The live generation only. A browser's history scope was decided when it was
                    // approved and is not re-granted by a restart — that decision is the user's
                    // (design §7.2, "앱이 별도로 승인한 범위의 키만 전달한다") and this loop is not it.
                    crate::auth::browser_approval::RecordScope::CurrentGeneration,
                ) {
                    Ok(plan) => planned.extend(plan.envelopes),
                    Err(e) => self.log(&format!(
                        "[relay] {id} 의 {browser} 에 대한 기록 키를 준비하지 못했습니다: {e}"
                    )),
                }
            }
            planned
        };
        self.queue_key_envelopes(id, planned);
    }

    fn drop_sent_envelopes(&self, deployment_id: &str, count: usize) {
        let mut entries = self.entries.lock().expect("remote lock");
        if let Some(entry) = entries.get_mut(deployment_id) {
            for _ in 0..count {
                entry.pending_envelopes.pop_front();
            }
        }
    }

    fn charge_envelopes(&self, deployment_id: &str) -> u32 {
        let mut entries = self.entries.lock().expect("remote lock");
        entries
            .get_mut(deployment_id)
            .map(|entry| {
                entry.envelope_attempts += 1;
                entry.envelope_attempts
            })
            .unwrap_or(MAX_DELIVERY_ATTEMPTS)
    }

    fn reset_envelope_attempts(&self, deployment_id: &str) {
        let mut entries = self.entries.lock().expect("remote lock");
        if let Some(entry) = entries.get_mut(deployment_id) {
            entry.envelope_attempts = 0;
        }
    }

    /// How many envelopes are waiting. For the tests and the diagnostics surface.
    pub fn pending_key_envelopes(&self, deployment_id: &str) -> usize {
        self.entries
            .lock()
            .expect("remote lock")
            .get(deployment_id)
            .map(|entry| entry.pending_envelopes.len())
            .unwrap_or(0)
    }

    fn trim(&self, deployment_id: &str, up_to_seq: i64) {
        if let Err(e) = self.outbox.ack(deployment_id, up_to_seq) {
            self.log(&format!(
                "[relay] {deployment_id} 의 전송 대기 기록을 정리하지 못했습니다: {e}"
            ));
        }
    }

    fn charge_events(&self, deployment_id: &str) -> u32 {
        let mut entries = self.entries.lock().expect("remote lock");
        match entries.get_mut(deployment_id) {
            Some(entry) => {
                entry.event_attempts += 1;
                entry.event_attempts
            }
            None => MAX_DELIVERY_ATTEMPTS,
        }
    }

    fn reset_event_attempts(&self, deployment_id: &str) {
        let mut entries = self.entries.lock().expect("remote lock");
        if let Some(entry) = entries.get_mut(deployment_id) {
            entry.event_attempts = 0;
        }
    }

    /// Design §8's "출력 저장 공간이 부족하면 중단 후 알린다", for the other way a delivery can end:
    /// not full, but refused. On the `Deployment` scope, which is **not** recorded — writing an event
    /// row to report that events are not being delivered is the one thing this must not do.
    fn report_delivery_failure(&self, deployment_id: &str, what: &str) {
        self.ctx.emit(
            EventScope::Deployment(deployment_id.to_string()),
            "runtime.error",
            serde_json::json!({
                "type": "runtime.error",
                "code": EVENT_CODE_DELIVERY_FAILED,
                "message": "서버가 전달을 거부해 일부 결과를 보내지 못했습니다.",
                "what": what,
                "fatal": false,
            }),
        );
    }

    // ---- entry bookkeeping ----------------------------------------------------------------

    /// Takes the one in-flight slot for this server, or answers `None`.
    fn enter(&self, deployment_id: &str) -> Option<RemoteDeployment> {
        let mut entries = self.entries.lock().expect("remote lock");
        let entry = entries.get_mut(deployment_id)?;
        if entry.busy {
            return None;
        }
        entry.busy = true;
        Some(entry.deployment.clone())
    }

    fn leave(&self, deployment_id: &str) {
        let mut entries = self.entries.lock().expect("remote lock");
        if let Some(entry) = entries.get_mut(deployment_id) {
            entry.busy = false;
        }
    }

    fn set_cursor(&self, deployment_id: &str, cursor: String) {
        let mut entries = self.entries.lock().expect("remote lock");
        if let Some(entry) = entries.get_mut(deployment_id) {
            entry.cursor = Some(cursor);
        }
    }

    fn saw_command(&self, deployment_id: &str) {
        let mut entries = self.entries.lock().expect("remote lock");
        if let Some(entry) = entries.get_mut(deployment_id) {
            entry.last_command = Some(self.ctx.monotonic());
        }
    }

    fn fail(&self, deployment_id: &str) {
        let mut entries = self.entries.lock().expect("remote lock");
        if let Some(entry) = entries.get_mut(deployment_id) {
            entry.failures = entry.failures.saturating_add(1);
            // RLY-5-6 — one reconnection *episode*, counted as it begins. Not once per retry: a
            // connection that came back after three tries would otherwise report a 33 % success
            // rate, and design §9's 재연결 성공률 is about whether it came back at all.
            if entry.failures == 1 {
                crate::metrics::of(deployment_id).record_reconnect_attempt();
            }
        }
    }

    fn recover(&self, deployment_id: &str) {
        let mut entries = self.entries.lock().expect("remote lock");
        if let Some(entry) = entries.get_mut(deployment_id) {
            // The other half of the episode. Only when there was one — every successful pass calls
            // this, and a loop that never failed has not reconnected.
            if entry.failures > 0 {
                crate::metrics::of(deployment_id).record_reconnect_success();
            }
            entry.failures = 0;
        }
    }

    /// Monotonic, like every other interval in this app: a wall-clock correction must not make a
    /// device that was in use a second ago look idle, or the other way round.
    fn active(&self, entry: &Entry) -> bool {
        entry
            .last_command
            .map(|at| self.ctx.monotonic().saturating_duration_since(at) < self.config.remote_active_window)
            .unwrap_or(false)
    }

    /// Tells the observer when 원격 연결 turns on or off for this server, and only then.
    fn announce(&self, deployment_id: &str) {
        // Read before the write lock, through the same predicate the cadence uses. Two readings of
        // "is a browser attached" is how the tray comes to disagree with the poll interval.
        let active = self.is_remote_active(deployment_id);
        let moved = {
            let mut entries = self.entries.lock().expect("remote lock");
            match entries.get_mut(deployment_id) {
                Some(entry) if entry.reported_active != active => {
                    entry.reported_active = active;
                    Some(active)
                }
                _ => None,
            }
        };
        let Some(active) = moved else { return };
        let observer = self.observer.lock().expect("remote lock").clone();
        if let Some(observer) = observer {
            observer(deployment_id, active);
        }
    }

    /// The signed `Authorization` header for one request, or `None` when this app cannot build one.
    ///
    /// The body is passed in and carried through unchanged, so the bytes the signature covers and the
    /// bytes that go on the wire are one buffer (결함 5).
    fn call(
        &self,
        deployment: &RemoteDeployment,
        method: &str,
        path: String,
        body: Vec<u8>,
    ) -> Option<DeviceCall> {
        let ts_ms = self.ctx.now_ms() as i64;
        let authorization = match crate::auth::lease::device_auth_header(
            self.identity.as_ref(),
            &deployment.deployment_id,
            &deployment.device_id,
            ts_ms,
            method,
            &path,
            &body,
        ) {
            Ok(header) => header,
            Err(e) => {
                self.log(&format!("[relay] 기기 서명을 만들 수 없습니다: {e}"));
                return None;
            }
        };
        Some(DeviceCall {
            deployment_id: deployment.deployment_id.clone(),
            device_id: deployment.device_id.clone(),
            org_id: deployment.org_id.clone(),
            authorization,
            path,
            body,
        })
    }

    /// Every diagnostic this module writes goes through here.
    ///
    /// One funnel rather than twenty `eprintln!`s, because design §7.1's rule about logs — "중계
    /// 요청·이벤트의 HTTP 본문과 URL·분석·오류 로그에 평문 업무 데이터나 키를 넣지 않는다" — is a
    /// property of *every* line and is only checkable if there is one place they all pass through.
    /// `tests/remote_transport.rs` installs a sink here and asserts it.
    fn log(&self, line: &str) {
        let sink = self.log.lock().expect("remote lock").clone();
        match sink {
            Some(sink) => sink(line),
            None => eprintln!("{line}"),
        }
    }
}

/// One outbox row, read back as the delivery item it was written as.
///
/// `None` for a row that is not one — a blob from an older build, or a corrupt decrypt. The drain
/// drops those rather than letting one bad row block the queue behind it, and logs the count and
/// nothing else.
fn delivery_event(row: &outbox::PendingEnvelope) -> Option<DeliveryEvent> {
    serde_json::from_slice(&row.bytes).ok()
}

/// ±10% of `base`, never zero.
fn jitter(base: std::time::Duration) -> std::time::Duration {
    let span = base.as_millis() as u64 / 5; // 20% wide, so ±10%
    if span == 0 {
        return base;
    }
    let offset = random_below(span + 1);
    let low = base.as_millis() as u64 - span / 2;
    std::time::Duration::from_millis(low + offset)
}

/// Uniform in `[low, high]`. `high <= low` answers `low`.
fn between(low: std::time::Duration, high: std::time::Duration) -> std::time::Duration {
    let (low_ms, high_ms) = (low.as_millis() as u64, high.as_millis() as u64);
    if high_ms <= low_ms {
        return low;
    }
    std::time::Duration::from_millis(low_ms + random_below(high_ms - low_ms + 1))
}

/// `0..n`. `OsRng` rather than a seeded generator: this is anti-thundering-herd spread, and the app
/// already depends on `OsRng` for key material, so it is one source of randomness rather than two.
fn random_below(n: u64) -> u64 {
    if n <= 1 {
        return 0;
    }
    let mut raw = [0u8; 8];
    rand_core::RngCore::fill_bytes(&mut rand_core::OsRng, &mut raw);
    u64::from_le_bytes(raw) % n
}

/// The relay loop is where a wrapped record key leaves this machine (RLY-4-4).
///
/// `auth::browser_approval` decides *what* to publish and this decides *when*: the loop already owns
/// the device credential, the backoff and the one-request-at-a-time rule for each server, and a
/// second uploader beside it would be a second set of all three.
///
/// Queue-and-return rather than send-and-wait. A revocation must not be held up by a server that is
/// not answering — by the time this is called `revoked_at` is written and the registry rebuilt, and
/// those are what refuse the browser. What the publication buys is the *remaining* browsers' ability
/// to read the new generation, and that can wait for the next pass.
impl crate::auth::browser_approval::KeyEnvelopeApi for RemoteLoop {
    fn put_envelopes(
        &self,
        deployment_id: &str,
        _device_id: &str,
        envelopes: &[crate::crypto::records::KeyEnvelope],
    ) -> Result<(), crate::auth::browser_approval::ApprovalError> {
        // `device_id` is ignored on purpose: this loop holds the registration for this server and
        // signs with it, so taking the caller's copy would be a second place the two could disagree.
        self.queue_key_envelopes(deployment_id, envelopes.to_vec());
        Ok(())
    }
}
