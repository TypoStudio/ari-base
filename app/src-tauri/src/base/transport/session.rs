//! Connection sessions: the authenticated key exchange and the table the guard resolves
//! `X-Agent-Session` against (RLY-2-5, design §6 steps 4–5).
//!
//! Two requests make a session:
//!
//! 1. `POST /v1/connections/challenge` — the page names the deployment it believes it is
//!    talking to, the browser key id its window's attach installed, and a fresh ECDH public key.
//!    The app answers with a nonce, its own fresh ECDH public key, and **its signature over the
//!    transcript** (`deviceSignature`, RLY-4-1 결함 4). The page checks that signature against the
//!    device public key the attach answer handed it, which is what makes the handshake mutual:
//!    without it a relay standing in the middle of the challenge could impersonate the device and
//!    be handed the page's command plaintexts.
//! 2. `POST /v1/connections/open` — the page signs the whole transcript with the **identity** key
//!    its window's attach approved (`shell::agent_window`, T1/T2). Only a page whose identity key is
//!    already in [`ApprovedBrowsers`] for that deployment can produce it, which is what design §7.2
//!    means by "서버가 보내 준 공개 키만으로 새 상대를 자동 신뢰하지 않는다" — no server is in this
//!    path at all.
//!
//! Both signatures cover the same transcript ([`connect_payload`]), differing only in the role
//! suffix on the label: the device signs under `…-CONNECT-v1:device` and the browser under
//! `…-CONNECT-v1:browser` (R-4). Neither can be lifted onto another challenge because the nonce and
//! both agreement points are inside, and neither can be presented as the other's because the two
//! never sign byte-identical bytes — which is a property of the payload rather than of the fact
//! that the approved key sets happen to be disjoint.
//!
//! The session that comes out is bound to one `deploymentId` (D8). Everything downstream — the
//! guard's origin check, the envelope's `deploymentId`, the de-duplication tuple — reads it from
//! here rather than from the request.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use ecdsa::signature::Verifier;
use p256::ecdsa::{Signature, SigningKey, VerifyingKey};
use p256::{PublicKey, SecretKey};
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};

use crate::crypto::keys::{jwk_to_public, public_sec1, public_to_jwk, KeyError, PublicJwk};
use crate::crypto::session::{derive_session_keys, HandshakeContext, SessionKeys};
use crate::crypto::wire::{put_bytes, put_u32, WireError};
use crate::runtime::origins::BUNDLED_ORIGIN;

/// Opaque session id prefix. Not one of the protocol's `<prefix>_` identifiers (§1): a session id
/// never travels inside an envelope, it is a loopback-only bearer value in one header.
pub const SESSION_ID_PREFIX: &str = "ses_";
pub const CHALLENGE_ID_PREFIX: &str = "chl_";

/// The header every post-handshake request carries.
pub const SESSION_HEADER: &str = "x-agent-session";

/// How long a session survives without a request. Design §6 step 5 asks for a "짧은 연결 세션";
/// 15 minutes is long enough that a browser tab reading a conversation does not re-handshake
/// mid-read, and short enough that a closed tab's session is gone before the user notices.
pub const DEFAULT_IDLE_TIMEOUT_MS: u64 = 15 * 60 * 1000;

/// How long a challenge waits for its `/open`. One round trip on loopback; two minutes is slack.
pub const CHALLENGE_TTL_MS: u64 = 2 * 60 * 1000;

/// Server nonce length. 256 bits, so two challenges never collide and the browser's signature is
/// over something it could not have precomputed.
pub const NONCE_LEN: usize = 32;

/// Label stem for the `/v1/connections/open` signature payload.
///
/// Its own label, like `SITKRELAY-SIG-v1`, so a connect signature can never verify as a command
/// signature and vice versa. The role suffix
/// ([`ConnectRole`]) is appended to it; neither half of the handshake signs this stem alone.
pub const CONNECT_LABEL: &[u8] = b"SITKRELAY-CONNECT-v1";

/// Which side of the handshake a transcript belongs to (R-4, `docs/relay-crypto-decision.md`).
///
/// The two signatures over one challenge used to cover byte-identical bytes. Confusion did not
/// arise from that — each side verifies with the *other's* key and the two keys are generated on
/// two different machines — but the argument that it does not arise is an argument about key
/// custody rather than about the bytes. With the role in the label the bytes say it themselves: a
/// device signature presented as a browser one verifies against nothing, whatever key it is
/// checked with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectRole {
    /// This app — `deviceSignature` on the challenge response.
    Device,
    /// The page with the approved key — `browserSignature` on `/v1/connections/open`.
    Browser,
}

impl ConnectRole {
    /// Appended to [`CONNECT_LABEL`], so the effective labels are `SITKRELAY-CONNECT-v1:device` and
    /// `SITKRELAY-CONNECT-v1:browser`. The browser builds the same two strings
    /// (`web/src/agent/relay/client.ts`, `pairing.ts`).
    pub fn suffix(self) -> &'static [u8] {
        match self {
            ConnectRole::Device => b":device",
            ConnectRole::Browser => b":browser",
        }
    }
}

/// The bytes `/v1/connections/open` verifies.
///
/// `"SITKRELAY-CONNECT-v1" ‖ role ‖ lp(deploymentId) ‖ lp(challengeId) ‖ lp(browserKeyId) ‖
///  lp(serverNonce) ‖ lp(browserAgreeSec1) ‖ lp(deviceAgreeSec1) ‖ u32(keyGeneration)`
///
/// Public because the browser builds the same bytes; two readings of a spec is how the two sides
/// drift apart.
///
/// Every value that decides *who* the session belongs to is in here. `deploymentId` binds it to
/// one server (D8), the two SEC1 points bind it to this exact key agreement so a relayed or
/// replayed signature cannot be lifted onto a different one, the nonce makes it fresh, and `role`
/// keeps the device's transcript and the browser's from ever being the same bytes (R-4).
pub fn connect_payload(
    role: ConnectRole,
    deployment_id: &str,
    challenge_id: &str,
    browser_key_id: &str,
    server_nonce: &[u8],
    browser_agree_public: &PublicKey,
    device_agree_public: &PublicKey,
    key_generation: u32,
) -> Result<Vec<u8>, WireError> {
    let mut out = Vec::from(CONNECT_LABEL);
    out.extend_from_slice(role.suffix());
    put_bytes(&mut out, deployment_id.as_bytes())?;
    put_bytes(&mut out, challenge_id.as_bytes())?;
    put_bytes(&mut out, browser_key_id.as_bytes())?;
    put_bytes(&mut out, server_nonce)?;
    put_bytes(&mut out, &public_sec1(browser_agree_public))?;
    put_bytes(&mut out, &public_sec1(device_agree_public))?;
    put_u32(&mut out, key_generation);
    Ok(out)
}

// ---------------------------------------------------------------------------
// Approved browsers
// ---------------------------------------------------------------------------

/// One browser key an app window's attach approved for one deployment (T1/T2).
#[derive(Debug, Clone)]
pub struct ApprovedBrowser {
    pub deployment_id: String,
    /// `brw_…`, the id the page chose for its key.
    pub browser_key_id: String,
    /// The public key the committed document made. A session can only be opened by whoever holds
    /// its private half, which never leaves that document.
    pub identity_public: VerifyingKey,
    /// A fresh id per attach (the field keeps its protocol name). Bound into the handshake
    /// transcript, so a session key derived under one approval cannot be reused under another.
    pub pairing_id: String,
    /// This install's own device id (`shell::agent_window::local_device_id`). The `senderId` of
    /// every sealed response.
    pub device_id: String,
    /// The account the window acts as: `origins::LOCAL_ACCOUNT` for the app's own surfaces (T1, T2).
    /// Recorded on every conversation the window starts; a conversation is seen and driven only by
    /// windows of its own account (`runtime::conversations::visible_to`).
    pub principal: String,
}

/// The approvals the transport checks `/v1/connections/open` against, and the list of deployment
/// origins the guard will answer a pre-session request from.
///
/// Window approvals (IST-86-4, P2): one per app window, for the key the document committed in it
/// made, held in memory only. Beside them, the approvals an app feature keeps across restarts, if it
/// keeps any ([`StoredBrowsers`], `AppFeature::stored_browsers`) — every lookup reads both. Without
/// one (the default), there are window approvals only, as before.
#[derive(Default)]
pub struct ApprovedBrowsers {
    windows: Mutex<HashMap<String, WindowApproval>>,
    stored: Option<&'static dyn StoredBrowsers>,
}

/// Browser keys an app feature approved **outside an app window** and keeps across restarts — a
/// browser elsewhere on this computer that the person approved in a native window, say. The feature
/// decides who is in it; the transport only reads it, on every request, so a key the feature drops
/// is refused on its next request. A key it answers is held to every rule a window's key is: the
/// origin must be the approval's deployment and live (`TransportHost::deployment_live`), its
/// account's connection must stand (`TransportHost::account_live`), and its sessions act as the
/// approval's `principal`. Reopens design Q9 (security review S-69): a product that supplies one
/// owns how a key gets in.
pub trait StoredBrowsers: Send + Sync {
    /// The live approval of `browser_key_id` on `deployment_id`, if there is one.
    fn find(&self, deployment_id: &str, browser_key_id: &str) -> Option<ApprovedBrowser>;
    /// Whether any live approval is on `deployment_id`.
    fn knows_deployment(&self, deployment_id: &str) -> bool;
    /// The deployments with a live approval.
    fn deployments(&self) -> Vec<String> {
        Vec::new()
    }
}

/// What a stored approval must be to be read at all (second security review M-A): never on the app's
/// own bundled origin, and acting as a real server account — not empty and not the app's own
/// (`origins::server_principal_ok`). The app's own account is what the app's own windows act as: it
/// sees every conversation that records no account and holds the app's own screens' baseline
/// (`permissions::baseline`), so a browser outside an app window never acts as it, whatever the
/// feature stored.
fn stored_approval_ok(entry: &ApprovedBrowser) -> bool {
    entry.deployment_id != BUNDLED_ORIGIN && crate::runtime::origins::server_principal_ok(&entry.principal)
}

/// Why [`ApprovedBrowsers::approve_window`] would not install an approval.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowApprovalRefused {
    /// Another window of that server, or a stored approval, already holds this key id.
    KeyInUse,
    /// The window holds the approval of a later document.
    Superseded,
}

/// An app window's approval (IST-86-4): the public key one committed document made, bound to the
/// window label and to the document's epoch (`shell::window_login`). Never written to storage and
/// never a record key recipient.
#[derive(Debug, Clone)]
pub struct WindowApproval {
    pub label: String,
    pub epoch: u64,
    pub entry: ApprovedBrowser,
}

impl ApprovedBrowsers {
    pub fn new() -> ApprovedBrowsers {
        ApprovedBrowsers::default()
    }

    /// The registry with an app feature's stored approvals beside the windows'.
    pub fn with_stored(stored: &'static dyn StoredBrowsers) -> ApprovedBrowsers {
        ApprovedBrowsers { stored: Some(stored), ..ApprovedBrowsers::default() }
    }

    pub fn find(&self, deployment_id: &str, browser_key_id: &str) -> Option<ApprovedBrowser> {
        self.windows
            .lock()
            .expect("window approvals lock")
            .values()
            .find(|w| {
                w.entry.deployment_id == deployment_id && w.entry.browser_key_id == browser_key_id
            })
            .map(|w| w.entry.clone())
            .or_else(|| {
                self.stored
                    .and_then(|stored| stored.find(deployment_id, browser_key_id))
                    .filter(stored_approval_ok)
            })
            // A stored approval answers only for the key and origin it was asked about.
            .filter(|entry| entry.deployment_id == deployment_id && entry.browser_key_id == browser_key_id)
    }

    /// Whether any browser is approved for this deployment. The guard's pre-session allow-list:
    /// an origin nobody approved a key for never reaches a handler.
    pub fn knows_deployment(&self, deployment_id: &str) -> bool {
        self.windows
            .lock()
            .expect("window approvals lock")
            .values()
            .any(|w| w.entry.deployment_id == deployment_id)
            || (deployment_id != BUNDLED_ORIGIN
                && self.stored.is_some_and(|stored| stored.knows_deployment(deployment_id)))
    }

    pub fn deployments(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .windows
            .lock()
            .expect("window approvals lock")
            .values()
            .map(|w| w.entry.deployment_id.clone())
            .collect();
        out.extend(
            self.stored
                .map(|stored| stored.deployments())
                .unwrap_or_default()
                .into_iter()
                .filter(|d| d != BUNDLED_ORIGIN),
        );
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Whether an app window's approval answers for `browser_key_id` on `deployment_id` — what a
    /// feature checks before it stores an approval of its own for that key id, the converse of the
    /// stored-key check in [`approve_window`](Self::approve_window).
    pub fn window_holds(&self, deployment_id: &str, browser_key_id: &str) -> bool {
        self.windows
            .lock()
            .expect("window approvals lock")
            .values()
            .any(|w| w.entry.deployment_id == deployment_id && w.entry.browser_key_id == browser_key_id)
    }

    /// Runs `admit` unless a window holds `browser_key_id` on `deployment_id`, answering `None`
    /// then. `admit` runs under the window lock, which [`approve_window`](Self::approve_window)
    /// holds while it reads the stored approvals: a feature that stores an approval in `admit` and
    /// a window claiming the same key id cannot both succeed.
    pub fn unless_window_holds<R>(&self, deployment_id: &str, browser_key_id: &str, admit: impl FnOnce() -> R) -> Option<R> {
        let windows = self.windows.lock().expect("window approvals lock");
        if windows
            .values()
            .any(|w| w.entry.deployment_id == deployment_id && w.entry.browser_key_id == browser_key_id)
        {
            return None;
        }
        Some(admit())
    }

    // ---- app windows (IST-86-4) ----

    /// Installs a window's approval, replacing the one its previous document had. Answers the
    /// replaced approval, whose sessions the caller closes.
    ///
    /// The key id is the page's to choose, so it is checked against every other approval of that
    /// server: on a match this approval would answer for someone else's key, and ending the window
    /// would close that browser's sessions. A window that already holds a later document's approval
    /// keeps it — epochs only move forward.
    pub fn approve_window(
        &self,
        approval: WindowApproval,
    ) -> Result<Option<ApprovedBrowser>, WindowApprovalRefused> {
        let mut windows = self.windows.lock().expect("window approvals lock");
        if windows
            .get(&approval.label)
            .is_some_and(|current| current.epoch > approval.epoch)
        {
            return Err(WindowApprovalRefused::Superseded);
        }
        let same_key = |entry: &ApprovedBrowser| {
            entry.deployment_id == approval.entry.deployment_id
                && entry.browser_key_id == approval.entry.browser_key_id
        };
        let taken = windows
            .values()
            .any(|w| w.label != approval.label && same_key(&w.entry))
            || self.stored.is_some_and(|stored| {
                stored
                    .find(&approval.entry.deployment_id, &approval.entry.browser_key_id)
                    .is_some_and(|entry| same_key(&entry))
            });
        if taken {
            return Err(WindowApprovalRefused::KeyInUse);
        }
        Ok(windows
            .insert(approval.label.clone(), approval)
            .map(|old| old.entry))
    }

    /// Drops `label`'s approval if it is still the one made for `epoch`. What an install that lost
    /// to a commit takes back: its own approval, never a newer document's.
    pub fn revoke_window_if(&self, label: &str, epoch: u64) -> Option<ApprovedBrowser> {
        let mut windows = self.windows.lock().expect("window approvals lock");
        if windows.get(label)?.epoch != epoch {
            return None;
        }
        windows.remove(label).map(|w| w.entry)
    }

    /// Drops `label`'s approval: its document is gone, or its window is.
    pub fn revoke_window(&self, label: &str) -> Option<ApprovedBrowser> {
        self.windows
            .lock()
            .expect("window approvals lock")
            .remove(label)
            .map(|w| w.entry)
    }

    /// Drops every window approval on one origin.
    pub fn revoke_windows_for(&self, deployment_id: &str) -> Vec<ApprovedBrowser> {
        let mut windows = self.windows.lock().expect("window approvals lock");
        let mut dropped = Vec::new();
        windows.retain(|_, w| {
            let hit = w.entry.deployment_id == deployment_id;
            if hit {
                dropped.push(w.entry.clone());
            }
            !hit
        });
        dropped
    }

    /// Drops every window approval of one account on one origin: that account's connection ended,
    /// and the origin's other accounts keep theirs.
    pub fn revoke_windows_of(&self, deployment_id: &str, principal: &str) -> Vec<ApprovedBrowser> {
        let mut windows = self.windows.lock().expect("window approvals lock");
        let mut dropped = Vec::new();
        windows.retain(|_, w| {
            let hit = w.entry.deployment_id == deployment_id && w.entry.principal == principal;
            if hit {
                dropped.push(w.entry.clone());
            }
            !hit
        });
        dropped
    }

    /// The label of the window whose approval `browser_key_id` is on `deployment_id`, if any.
    pub fn window_of(&self, deployment_id: &str, browser_key_id: &str) -> Option<String> {
        self.windows
            .lock()
            .expect("window approvals lock")
            .values()
            .find(|w| w.entry.deployment_id == deployment_id && w.entry.browser_key_id == browser_key_id)
            .map(|w| w.label.clone())
    }

    /// `label`'s approval and the epoch it was made in.
    pub fn window_approval(&self, label: &str) -> Option<WindowApproval> {
        self.windows
            .lock()
            .expect("window approvals lock")
            .get(label)
            .cloned()
    }

    /// How many app windows hold an approval.
    pub fn window_count(&self) -> usize {
        self.windows.lock().expect("window approvals lock").len()
    }
}

// ---------------------------------------------------------------------------
// Wire shapes
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChallengeRequest {
    pub deployment_id: String,
    pub browser_key_id: String,
    pub browser_agree_public_jwk: PublicJwk,
    pub key_generation: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChallengeResponse {
    pub challenge_id: String,
    /// base64url, no padding.
    pub server_nonce: String,
    pub device_agree_public_jwk: PublicJwk,
    pub expires_at_ms: u64,
    /// base64url of the 64-byte `r ‖ s` over [`connect_payload`], made with this machine's
    /// long-term identity key (결함 4). The page verifies it against the device public key its
    /// window's attach answer gave it and refuses to call `/open` if it does not check out.
    pub device_signature: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OpenRequest {
    pub challenge_id: String,
    /// base64url of the 64-byte `r ‖ s`, as WebCrypto produces it.
    pub browser_signature: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenResponse {
    pub session_id: String,
    pub deployment_id: String,
    pub device_id: String,
    pub key_generation: u32,
    pub idle_timeout_ms: u64,
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// Why a handshake was refused. Each variant maps to one status in [`SessionError::status`], and
/// the mapping is deliberately coarse: only "this challenge was already spent" is distinguishable
/// from outside, because that is the one case a well-behaved browser has to react to differently.
#[derive(Debug, PartialEq, Eq)]
pub enum SessionError {
    /// The request `Origin` is not the `deploymentId` the body names (D8).
    OriginMismatch,
    /// No such challenge, or it timed out.
    UnknownChallenge,
    /// The challenge already produced a session.
    ChallengeConsumed,
    /// No approval for `(deploymentId, browserKeyId)`.
    UnknownBrowserKey,
    /// The agree key is not a P-256 point, or the signature is not 64 bytes.
    MalformedKeyMaterial,
    /// The identity signature did not verify over the transcript.
    SignatureInvalid,
    /// HKDF refused, or a transcript field was longer than its length prefix allows.
    Derive,
    /// The proposed `keyGeneration` is not ahead of the last one this `(deployment, browserKeyId)`
    /// opened a session under (결함 7). The browser has to propose a higher one.
    StaleKeyGeneration,
    /// This machine has no identity key to sign the transcript with, so it cannot prove to the
    /// page that it is the device its attach answer named. The protected store refused (design §7.2);
    /// there is no unsigned handshake to fall back to.
    NoDeviceIdentity,
}

impl SessionError {
    /// 409 for a spent challenge, 403 for everything else. A browser that gets 409 has to start a
    /// new challenge; a page that gets 403 has to attach again, and telling it *which* of the
    /// four 403 reasons applied would only help someone probing for approved key ids.
    pub fn status(&self) -> u16 {
        match self {
            // Both mean "this attempt is spent, start another one with a fresh value" — the one
            // class of refusal an honest browser has to react to rather than give up on.
            SessionError::ChallengeConsumed | SessionError::StaleKeyGeneration => 409,
            // Nothing about the caller: this app cannot produce its own half of the handshake.
            SessionError::NoDeviceIdentity => 503,
            _ => 403,
        }
    }

    /// The stderr word for the rejection log. Never reaches the client.
    pub fn reason(&self) -> &'static str {
        match self {
            SessionError::OriginMismatch => "origin-not-deployment",
            SessionError::UnknownChallenge => "unknown-challenge",
            SessionError::ChallengeConsumed => "challenge-consumed",
            SessionError::UnknownBrowserKey => "browser-key-not-approved",
            SessionError::MalformedKeyMaterial => "malformed-key-material",
            SessionError::SignatureInvalid => "connect-signature-invalid",
            SessionError::Derive => "handshake-derive-failed",
            SessionError::StaleKeyGeneration => "key-generation-not-ahead",
            SessionError::NoDeviceIdentity => "device-identity-unavailable",
        }
    }
}

impl std::fmt::Display for SessionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.reason())
    }
}

impl std::error::Error for SessionError {}

impl From<KeyError> for SessionError {
    fn from(_: KeyError) -> Self {
        SessionError::MalformedKeyMaterial
    }
}

/// Why `X-Agent-Session` did not resolve. Both are 401: an unknown id and a timed-out id are the
/// same instruction to the browser — handshake again.
#[derive(Debug, PartialEq, Eq)]
pub enum ResolveError {
    Unknown,
    Expired,
}

impl ResolveError {
    pub fn reason(&self) -> &'static str {
        match self {
            ResolveError::Unknown => "unknown-session",
            ResolveError::Expired => "expired-session",
        }
    }
}

// ---------------------------------------------------------------------------
// Session table
// ---------------------------------------------------------------------------

/// One open connection session. Cloned out of the registry for the life of one request.
#[derive(Clone)]
pub struct Session {
    pub id: String,
    /// The server this session may speak for, and nothing else (D8).
    pub deployment_id: String,
    pub browser_key_id: String,
    pub device_id: String,
    pub key_generation: u32,
    pub keys: SessionKeys,
    /// The identity key every inbound command frame is verified against.
    pub browser_identity: VerifyingKey,
}

/// Written by hand rather than derived: `SessionKeys` has a `Debug` that prints both AEAD keys,
/// and a session reaches a log line whenever a request is rejected.
impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("id", &self.id)
            .field("deployment_id", &self.deployment_id)
            .field("browser_key_id", &self.browser_key_id)
            .field("key_generation", &self.key_generation)
            .field("keys", &"<redacted>")
            .finish_non_exhaustive()
    }
}

struct SessionRecord {
    session: Session,
    /// Outbound (`device-to-browser`) AEAD counter. One per session, shared by every conversation
    /// — §3.1: splitting it per conversation repeats a nonce under one key.
    outbound_seq: u64,
    /// Highest inbound `outer.seq` accepted so far. Gaps are allowed (§3.1), going backwards is not.
    inbound_seq: Option<u64>,
    /// Inbound `outer.seq` values a request has reserved and not yet committed or released (R-1).
    ///
    /// Without it the check and the record are two separate lock acquisitions with a whole command
    /// between them, so two *different* frames claiming the same `seq` both pass — the check has
    /// nothing to compare the second one against until the first one commits. Holding the value
    /// here makes the pair a compare-and-set again, spread over the time the frame takes to verify
    /// and run.
    in_flight_seq: HashSet<u64>,
    last_seen_ms: u64,
}

struct ChallengeRecord {
    deployment_id: String,
    browser_key_id: String,
    key_generation: u32,
    nonce: [u8; NONCE_LEN],
    device_agree_secret: SecretKey,
    browser_agree_public: PublicKey,
    expires_at_ms: u64,
    consumed: bool,
}

#[derive(Default)]
struct Inner {
    challenges: HashMap<String, ChallengeRecord>,
    sessions: HashMap<String, SessionRecord>,
    /// The highest `keyGeneration` that has actually **opened** a session, per
    /// `(deploymentId, browserKeyId)` (결함 7).
    ///
    /// Recorded at `/open` rather than at `/challenge` on purpose: a challenge is unauthenticated,
    /// so bumping this there would let anyone who knows an approved `browserKeyId` send
    /// `keyGeneration: u32::MAX` once and lock the real browser out of every later handshake.
    ///
    /// In memory, like everything else here. A restart forgets it, and after a restart the first
    /// challenge of any generation is accepted again — which is sound because the device agreement
    /// secret is fresh per challenge, so a repeated generation still derives a different key. The
    /// check is defence in depth on top of that, not the thing the nonce invariant rests on.
    key_generations: HashMap<(String, String), u32>,
}

/// The challenge and session tables. In memory on purpose: a session is a key agreement, and a
/// restart has to renegotiate one anyway (§7.2, "세션 재연결 시 새 키를 협상한다").
pub struct SessionRegistry {
    inner: Mutex<Inner>,
    /// This machine's long-term identity key, installed after startup by
    /// [`LocalTransport::set_device_identity`](super::local::LocalTransport::set_device_identity).
    /// It signs the challenge transcript so the browser can tell this app apart from anything else
    /// answering on the port (결함 4). Unset, `/challenge` answers 503 — there is no unsigned
    /// handshake.
    device_identity: Mutex<Option<SigningKey>>,
    idle_timeout_ms: u64,
    challenge_ttl_ms: u64,
}

impl Default for SessionRegistry {
    fn default() -> Self {
        SessionRegistry::new()
    }
}

impl SessionRegistry {
    pub fn new() -> SessionRegistry {
        SessionRegistry::with_idle_timeout(DEFAULT_IDLE_TIMEOUT_MS)
    }

    pub fn with_idle_timeout(idle_timeout_ms: u64) -> SessionRegistry {
        SessionRegistry {
            inner: Mutex::new(Inner::default()),
            device_identity: Mutex::new(None),
            idle_timeout_ms,
            challenge_ttl_ms: CHALLENGE_TTL_MS,
        }
    }

    pub fn idle_timeout_ms(&self) -> u64 {
        self.idle_timeout_ms
    }

    /// Installs the key `/challenge` signs its transcript with. Idempotent; called once at startup.
    pub fn set_device_identity(&self, signing: SigningKey) {
        *self.device_identity.lock().expect("device identity lock") = Some(signing);
    }

    /// Step 1 of the handshake. `origin` is the request's `Origin`, already known to be present.
    pub fn challenge(
        &self,
        request: &ChallengeRequest,
        origin: &str,
        browsers: &ApprovedBrowsers,
        now_ms: u64,
    ) -> Result<ChallengeResponse, SessionError> {
        // D8, and the reason this is checked here rather than only in the guard: the guard knows
        // the origin is *an* approved deployment, this knows it is *the* one the body names.
        if request.deployment_id != origin {
            return Err(SessionError::OriginMismatch);
        }
        // A challenge for a browser key nobody approved is refused before any key is generated, so
        // probing costs the app no ECDH.
        if browsers
            .find(&request.deployment_id, &request.browser_key_id)
            .is_none()
        {
            return Err(SessionError::UnknownBrowserKey);
        }

        // 결함 7. `keyGeneration` is *proposed* by the browser (`ChallengeRequest`) and enforced
        // here: it has to be ahead of the last one this browser key actually opened a session
        // under. A browser that reloaded and forgot its counter gets a 409 and proposes a higher
        // one; see `nextKeyGeneration` in web/src/agent/relay/pairing.ts.
        {
            let inner = self.inner.lock().expect("session registry lock");
            let seen = inner.key_generations.get(&(
                request.deployment_id.clone(),
                request.browser_key_id.clone(),
            ));
            if matches!(seen, Some(last) if request.key_generation <= *last) {
                return Err(SessionError::StaleKeyGeneration);
            }
        }

        // Before any key is generated: an app with no identity cannot prove it is the device the
        // attach answer named,
        // and an unsigned challenge is not something the browser may act on.
        let device_signing = self
            .device_identity
            .lock()
            .expect("device identity lock")
            .clone()
            .ok_or(SessionError::NoDeviceIdentity)?;

        let browser_agree_public = jwk_to_public(&request.browser_agree_public_jwk)?;
        // Fresh per challenge: the agree key is ephemeral, unlike the long-term identity key.
        let device_agree_secret = SecretKey::random(&mut OsRng);
        let device_agree_public = device_agree_secret.public_key();

        let mut nonce = [0u8; NONCE_LEN];
        OsRng.fill_bytes(&mut nonce);
        let challenge_id = opaque_id(CHALLENGE_ID_PREFIX);
        let expires_at_ms = now_ms.saturating_add(self.challenge_ttl_ms);

        // 결함 4 — the device half of the mutual authentication. The same transcript `/open`
        // verifies the page against, signed with the identity key the attach answer handed the
        // page. A relay that stood in the middle of this exchange could produce everything else
        // in this response; it cannot produce this.
        let transcript = connect_payload(
            // This app's half, under the `:device` label (R-4).
            ConnectRole::Device,
            &request.deployment_id,
            &challenge_id,
            &request.browser_key_id,
            &nonce,
            &browser_agree_public,
            &device_agree_public,
            request.key_generation,
        )
        .map_err(|_| SessionError::Derive)?;
        let device_signature: Signature =
            ecdsa::signature::Signer::sign(&device_signing, &transcript);

        let response = ChallengeResponse {
            challenge_id: challenge_id.clone(),
            server_nonce: URL_SAFE_NO_PAD.encode(nonce),
            device_agree_public_jwk: public_to_jwk(&device_agree_public),
            expires_at_ms,
            device_signature: URL_SAFE_NO_PAD.encode(device_signature.to_bytes()),
        };

        let mut inner = self.inner.lock().expect("session registry lock");
        prune(&mut inner, now_ms, self.idle_timeout_ms);
        inner.challenges.insert(
            challenge_id,
            ChallengeRecord {
                deployment_id: request.deployment_id.clone(),
                browser_key_id: request.browser_key_id.clone(),
                key_generation: request.key_generation,
                nonce,
                device_agree_secret,
                browser_agree_public,
                expires_at_ms,
                consumed: false,
            },
        );
        Ok(response)
    }

    /// Step 2. Verifies the identity signature, derives the session keys, and issues the id.
    pub fn open(
        &self,
        request: &OpenRequest,
        origin: &str,
        browsers: &ApprovedBrowsers,
        now_ms: u64,
    ) -> Result<OpenResponse, SessionError> {
        let mut inner = self.inner.lock().expect("session registry lock");
        prune(&mut inner, now_ms, self.idle_timeout_ms);

        let challenge = inner
            .challenges
            .get(&request.challenge_id)
            .ok_or(SessionError::UnknownChallenge)?;
        // Before the signature: a challenge that already produced a session is spent whatever the
        // signature says, and answering 409 tells an honest browser to start a new one.
        if challenge.consumed {
            return Err(SessionError::ChallengeConsumed);
        }
        if challenge.deployment_id != origin {
            return Err(SessionError::OriginMismatch);
        }

        let approved = browsers
            .find(&challenge.deployment_id, &challenge.browser_key_id)
            .ok_or(SessionError::UnknownBrowserKey)?;

        let device_agree_public = challenge.device_agree_secret.public_key();
        let payload = connect_payload(
            // The browser's half, under the `:browser` label (R-4). A `deviceSignature` replayed
            // here covers different bytes and cannot verify.
            ConnectRole::Browser,
            &challenge.deployment_id,
            &request.challenge_id,
            &challenge.browser_key_id,
            &challenge.nonce,
            &challenge.browser_agree_public,
            &device_agree_public,
            challenge.key_generation,
        )
        .map_err(|_| SessionError::Derive)?;

        let raw = URL_SAFE_NO_PAD
            .decode(&request.browser_signature)
            .map_err(|_| SessionError::MalformedKeyMaterial)?;
        let signature =
            Signature::from_slice(&raw).map_err(|_| SessionError::MalformedKeyMaterial)?;
        approved
            .identity_public
            .verify(&payload, &signature)
            .map_err(|_| SessionError::SignatureInvalid)?;

        let context = HandshakeContext {
            deployment_id: &challenge.deployment_id,
            device_public: &device_agree_public,
            browser_public: &challenge.browser_agree_public,
            pairing_id: &approved.pairing_id,
            key_generation: challenge.key_generation,
        };
        let keys = derive_session_keys(
            &challenge.device_agree_secret,
            &challenge.browser_agree_public,
            &context,
        )
        .map_err(|_| SessionError::Derive)?;

        let session = Session {
            id: opaque_id(SESSION_ID_PREFIX),
            deployment_id: challenge.deployment_id.clone(),
            browser_key_id: challenge.browser_key_id.clone(),
            device_id: approved.device_id.clone(),
            key_generation: challenge.key_generation,
            keys,
            browser_identity: approved.identity_public,
        };
        let response = OpenResponse {
            session_id: session.id.clone(),
            deployment_id: session.deployment_id.clone(),
            device_id: session.device_id.clone(),
            key_generation: session.key_generation,
            idle_timeout_ms: self.idle_timeout_ms,
        };

        // Consumed rather than removed: the record has to outlive the session it made, otherwise a
        // replayed `/open` would answer 403 "unknown challenge" instead of 409.
        if let Some(record) = inner.challenges.get_mut(&request.challenge_id) {
            record.consumed = true;
        }
        // 결함 7. The generation ledger moves only now, with an authenticated handshake behind it.
        inner
            .key_generations
            .entry((session.deployment_id.clone(), session.browser_key_id.clone()))
            .and_modify(|last| *last = (*last).max(session.key_generation))
            .or_insert(session.key_generation);
        inner.sessions.insert(
            session.id.clone(),
            SessionRecord {
                session,
                outbound_seq: 0,
                inbound_seq: None,
                in_flight_seq: HashSet::new(),
                last_seen_ms: now_ms,
            },
        );
        Ok(response)
    }

    /// Resolves `X-Agent-Session` and restarts the idle timer.
    pub fn resolve(&self, session_id: &str, now_ms: u64) -> Result<Session, ResolveError> {
        let mut inner = self.inner.lock().expect("session registry lock");

        // The lookup comes before the sweep so a session that has just run out is reported as
        // `Expired` once rather than as `Unknown` — the two are the same 401 to the browser, but
        // only one of them is a true answer in the stderr line.
        let outcome = match inner.sessions.get_mut(session_id) {
            None => Err(ResolveError::Unknown),
            Some(record) if expired(record.last_seen_ms, now_ms, self.idle_timeout_ms) => {
                Err(ResolveError::Expired)
            }
            Some(record) => {
                record.last_seen_ms = now_ms;
                Ok(record.session.clone())
            }
        };

        prune(&mut inner, now_ms, self.idle_timeout_ms);
        outcome
    }

    /// Takes the next outbound AEAD counter value for this session.
    pub fn next_outbound_seq(&self, session_id: &str) -> Option<u64> {
        let mut inner = self.inner.lock().expect("session registry lock");
        let record = inner.sessions.get_mut(session_id)?;
        let seq = record.outbound_seq;
        record.outbound_seq = record.outbound_seq.checked_add(1)?;
        Some(seq)
    }

    /// Claims this inbound `outer.seq` for one frame, or refuses it (R-1).
    ///
    /// §3.1 allows gaps (the outer counter is a transport counter), so the comparison is `>` and not
    /// `== +1`. Going backwards or repeating is a replay of a frame the AEAD would happily open
    /// again, because a nonce is only unique — not single-use — from the cipher's point of view.
    ///
    /// The counter is not *moved* here. README §5 puts the signature (step 3) before any state
    /// change, and an unauthenticated frame claiming `seq = u64::MAX` that moved the high-water mark
    /// would shut the session down for every later frame (결함 2). So the value is held as a
    /// reservation instead: taken under this lock, released by [`SeqReservation`]'s `Drop` if the
    /// frame turns out not to verify, and folded into the high-water mark by
    /// [`SeqReservation::commit`] once it does. The reservation is what closes the window 결함 2's
    /// fix opened — between a bare "may I?" and the commit after execution, two different frames at
    /// the same `seq` both got a yes (R-1).
    ///
    /// `None` means refused: an unknown session, an already-accepted `seq`, or one another request
    /// is holding right now.
    pub fn reserve_inbound_seq(&self, session_id: &str, seq: u64) -> Option<SeqReservation<'_>> {
        {
            let mut inner = self.inner.lock().expect("session registry lock");
            let record = inner.sessions.get_mut(session_id)?;
            if matches!(record.inbound_seq, Some(previous) if seq <= previous) {
                return None;
            }
            if !record.in_flight_seq.insert(seq) {
                return None;
            }
        }
        Some(SeqReservation {
            registry: self,
            session_id: session_id.to_string(),
            seq,
            settled: false,
        })
    }

    /// Records an inbound `outer.seq` that a verified frame arrived under, and drops its
    /// reservation.
    ///
    /// Only ever reached once `verify_and_open` has returned `Ok` for that frame, so the value being
    /// written is one the browser's identity key signed for. Still guarded by the same comparison:
    /// two verified frames can race, and the later commit must not pull the counter backwards.
    ///
    /// Private: the only way to get here is through a [`SeqReservation`], which is the point — a
    /// commit without a reservation behind it is the race R-1 is about.
    fn commit_inbound_seq(&self, session_id: &str, seq: u64) {
        let mut inner = self.inner.lock().expect("session registry lock");
        let Some(record) = inner.sessions.get_mut(session_id) else {
            return;
        };
        record.in_flight_seq.remove(&seq);
        if !matches!(record.inbound_seq, Some(previous) if seq <= previous) {
            record.inbound_seq = Some(seq);
        }
    }

    /// Gives a reserved `outer.seq` back without moving the high-water mark.
    ///
    /// A frame that did not verify must leave no trace: the browser will renegotiate keys and resend
    /// the same command under the same `seq`, and a value left reserved would refuse that resend for
    /// as long as the session lives.
    fn release_inbound_seq(&self, session_id: &str, seq: u64) {
        let mut inner = self.inner.lock().expect("session registry lock");
        if let Some(record) = inner.sessions.get_mut(session_id) {
            record.in_flight_seq.remove(&seq);
        }
    }

    /// The open session of one approved browser key on one server, if it has one (RLY-4-3).
    ///
    /// The relayed path has no `X-Agent-Session` header to resolve — a command arriving from the
    /// deployment server names its sender by `envelope.senderId`, which is the browser key. Until
    /// RLY-4-4 gives the relayed path record keys of its own, this is how it finds key material:
    /// the session that browser already opened over loopback. Sharing it is not a shortcut, it is
    /// the only safe arrangement while the keys are shared — the AEAD nonce is `direction ‖ seq`
    /// under one key, so the two paths must also share the counters, which they do by sharing the
    /// session id.
    ///
    /// Answers the most recently opened session when a browser has more than one, so a reconnect
    /// wins over the session it replaced.
    pub fn find_for_browser(&self, deployment_id: &str, browser_key_id: &str) -> Option<Session> {
        let inner = self.inner.lock().expect("session registry lock");
        inner
            .sessions
            .values()
            .filter(|record| {
                record.session.deployment_id == deployment_id
                    && record.session.browser_key_id == browser_key_id
            })
            .max_by_key(|record| record.last_seen_ms)
            .map(|record| record.session.clone())
    }

    /// Closes every connection session of one server, and every half-finished challenge for it
    /// (RLY-5-4). Answers how many sessions were closed.
    ///
    /// Signing out of a server has to make its open browser sessions stop working *now*: the keys
    /// were agreed under a login that no longer exists. Only that server's rows go — another
    /// deployment's tab is unaffected (D8) — and a browser that comes back re-runs the handshake,
    /// which is what §7.2's "세션 재연결 시 새 키를 협상한다" already asks of it.
    pub fn revoke_deployment(&self, deployment_id: &str) -> usize {
        let mut inner = self.inner.lock().expect("session registry lock");
        let before = inner.sessions.len();
        inner
            .sessions
            .retain(|_, record| record.session.deployment_id != deployment_id);
        // A challenge is a session one step from existing, so it goes too — otherwise a `/open` that
        // was already in flight would mint a session for the account that just signed out.
        inner
            .challenges
            .retain(|_, record| record.deployment_id != deployment_id);
        before - inner.sessions.len()
    }

    /// Closes the sessions and half-finished challenges of **one** browser key on one server, and
    /// answers how many sessions went (RLY-4-4).
    ///
    /// Narrower than [`revoke_deployment`](SessionRegistry::revoke_deployment) because the question
    /// is narrower: one window's approval ending must leave the other windows on the same origin
    /// working, so the coarse call would be a second, silent revocation nobody asked for.
    ///
    /// This is **not** what makes a revocation take effect — `transport::guard` re-reads
    /// [`ApprovedBrowsers`] on every request, so a removed key is refused from the next one whether
    /// or not this ran (design §7.2). What it does is stop the app from holding agreed key material
    /// for a peer it will never answer again, and stop an `/open` that was already in flight from
    /// minting a session for the key that just lost its approval.
    ///
    /// The key generation ledger is deliberately **kept**: it is keyed by `(deployment,
    /// browserKeyId)` and its job is to refuse a generation that does not move forward. Forgetting it
    /// on revocation would let a re-attach with the same key id start over at a generation the app has
    /// already seen.
    pub fn revoke_browser(&self, deployment_id: &str, browser_key_id: &str) -> usize {
        let mut inner = self.inner.lock().expect("session registry lock");
        let before = inner.sessions.len();
        inner.sessions.retain(|_, record| {
            record.session.deployment_id != deployment_id
                || record.session.browser_key_id != browser_key_id
        });
        inner.challenges.retain(|_, record| {
            record.deployment_id != deployment_id || record.browser_key_id != browser_key_id
        });
        before - inner.sessions.len()
    }

    pub fn session_count(&self) -> usize {
        self.inner
            .lock()
            .expect("session registry lock")
            .sessions
            .len()
    }
}

/// One inbound `outer.seq` held for the life of one frame (R-1).
///
/// Taken by [`SessionRegistry::reserve_inbound_seq`]. [`commit`](SeqReservation::commit) folds the
/// value into the session's high-water mark; dropping it without committing gives the value back.
/// That asymmetry is deliberate — every `?` and every early `return` on the route between the
/// reservation and the commit is a frame that did **not** verify, and there are eight of them. A
/// release that had to be written at each one is a release that will be forgotten at the ninth.
#[must_use = "an uncommitted reservation is released, so a verified frame's seq would not be recorded"]
pub struct SeqReservation<'a> {
    registry: &'a SessionRegistry,
    session_id: String,
    seq: u64,
    settled: bool,
}

impl SeqReservation<'_> {
    /// The frame verified. Moves the high-water mark past this `seq`.
    pub fn commit(mut self) {
        self.settled = true;
        self.registry.commit_inbound_seq(&self.session_id, self.seq);
    }

    /// The `seq` this reservation holds, for a log line or an assertion.
    pub fn seq(&self) -> u64 {
        self.seq
    }
}

impl Drop for SeqReservation<'_> {
    fn drop(&mut self) {
        if !self.settled {
            self.registry
                .release_inbound_seq(&self.session_id, self.seq);
        }
    }
}

fn expired(last_seen_ms: u64, now_ms: u64, idle_timeout_ms: u64) -> bool {
    now_ms.saturating_sub(last_seen_ms) >= idle_timeout_ms
}

fn prune(inner: &mut Inner, now_ms: u64, idle_timeout_ms: u64) {
    inner
        .challenges
        .retain(|_, record| now_ms < record.expires_at_ms);
    inner
        .sessions
        .retain(|_, record| !expired(record.last_seen_ms, now_ms, idle_timeout_ms));
}

/// `<prefix>` + 22 base64url characters = 128 bits, the protocol's identifier shape (§1).
fn opaque_id(prefix: &str) -> String {
    let mut raw = [0u8; 16];
    OsRng.fill_bytes(&mut raw);
    format!("{prefix}{}", URL_SAFE_NO_PAD.encode(raw))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ecdsa::signature::Signer;
    use p256::ecdsa::SigningKey;

    const DEPLOYMENT_A: &str = "https://issue.example-a.test";
    const DEPLOYMENT_B: &str = "https://issue.example-b.test";
    const NOW: u64 = 1_789_000_000_000;

    struct Browser {
        identity: SigningKey,
        agree: SecretKey,
    }

    fn new_browser() -> Browser {
        Browser {
            identity: SigningKey::from(&SecretKey::random(&mut OsRng)),
            agree: SecretKey::random(&mut OsRng),
        }
    }

    /// A registry with an identity installed, which is every registry the app builds: `/challenge`
    /// has to sign its transcript and answers 503 without a key (결함 4).
    fn registry() -> (SessionRegistry, VerifyingKey) {
        let signing = SigningKey::from(&SecretKey::random(&mut OsRng));
        let verifying = *signing.verifying_key();
        let registry = SessionRegistry::new();
        registry.set_device_identity(signing);
        (registry, verifying)
    }

    /// The browser's key, approved for the app window `main` (the only kind of approval since P2).
    fn approvals(deployment_id: &str, browser: &Browser) -> ApprovedBrowsers {
        let browsers = ApprovedBrowsers::new();
        browsers
            .approve_window(WindowApproval {
                label: "main".into(),
                epoch: 1,
                entry: ApprovedBrowser {
                    deployment_id: deployment_id.into(),
                    browser_key_id: "brw_19CAqY3_VUp3r-nz-R9mxA".into(),
                    identity_public: *browser.identity.verifying_key(),
                    pairing_id: "pair_eBDSuDrJ2V6vMAmsykyHJg".into(),
                    device_id: "dev_5BsJZSPshSbKBs11uZRzuQ".into(),
                    principal: crate::runtime::origins::LOCAL_ACCOUNT.into(),
                },
            })
            .expect("approve the window");
        browsers
    }

    fn challenge_request(deployment_id: &str, browser: &Browser) -> ChallengeRequest {
        ChallengeRequest {
            deployment_id: deployment_id.into(),
            browser_key_id: "brw_19CAqY3_VUp3r-nz-R9mxA".into(),
            browser_agree_public_jwk: public_to_jwk(&browser.agree.public_key()),
            key_generation: 0,
        }
    }

    fn sign_open(browser: &Browser, challenge: &ChallengeResponse, deployment_id: &str) -> OpenRequest {
        sign_open_at(browser, challenge, deployment_id, 0)
    }

    /// The generation is in the transcript, so a challenge proposed at 4 has to be signed at 4.
    fn sign_open_at(
        browser: &Browser,
        challenge: &ChallengeResponse,
        deployment_id: &str,
        key_generation: u32,
    ) -> OpenRequest {
        let nonce = URL_SAFE_NO_PAD
            .decode(&challenge.server_nonce)
            .expect("nonce is base64url");
        let device_agree = jwk_to_public(&challenge.device_agree_public_jwk).expect("device jwk");
        let payload = connect_payload(
            ConnectRole::Browser,
            deployment_id,
            &challenge.challenge_id,
            "brw_19CAqY3_VUp3r-nz-R9mxA",
            &nonce,
            &browser.agree.public_key(),
            &device_agree,
            key_generation,
        )
        .expect("payload");
        let signature: Signature = browser.identity.sign(&payload);
        OpenRequest {
            challenge_id: challenge.challenge_id.clone(),
            browser_signature: URL_SAFE_NO_PAD.encode(signature.to_bytes()),
        }
    }

    #[test]
    fn a_challenge_and_a_signed_open_produce_a_session() {
        let browser = new_browser();
        let browsers = approvals(DEPLOYMENT_A, &browser);
        let (registry, _device) = registry();

        let challenge = registry
            .challenge(&challenge_request(DEPLOYMENT_A, &browser), DEPLOYMENT_A, &browsers, NOW)
            .expect("challenge");
        assert_eq!(challenge.server_nonce.len(), 43, "32 bytes of base64url");

        let opened = registry
            .open(&sign_open(&browser, &challenge, DEPLOYMENT_A), DEPLOYMENT_A, &browsers, NOW)
            .expect("open");
        assert_eq!(opened.deployment_id, DEPLOYMENT_A);
        assert_eq!(opened.device_id, "dev_5BsJZSPshSbKBs11uZRzuQ");
        assert!(opened.session_id.starts_with(SESSION_ID_PREFIX));

        let session = registry.resolve(&opened.session_id, NOW).expect("resolve");
        assert_eq!(session.deployment_id, DEPLOYMENT_A);

        // The browser derives the same keys from its own side of the exchange.
        let device_agree = jwk_to_public(&challenge.device_agree_public_jwk).expect("device jwk");
        let context = HandshakeContext {
            deployment_id: DEPLOYMENT_A,
            device_public: &device_agree,
            browser_public: &browser.agree.public_key(),
            pairing_id: "pair_eBDSuDrJ2V6vMAmsykyHJg",
            key_generation: 0,
        };
        let browser_keys =
            derive_session_keys(&browser.agree, &device_agree, &context).expect("browser derive");
        assert_eq!(browser_keys, session.keys);
    }

    /// 결함 4. The challenge is signed by the device, over the same transcript `/open` verifies the
    /// browser against. Without this the handshake is one-directional and anything that answers on
    /// the port — a relay, once the exchange is server-mediated — is handed the browser's plaintexts.
    #[test]
    fn the_challenge_is_signed_with_the_devices_identity_key() {
        let browser = new_browser();
        let browsers = approvals(DEPLOYMENT_A, &browser);
        let (registry, device) = registry();

        let request = challenge_request(DEPLOYMENT_A, &browser);
        let challenge = registry
            .challenge(&request, DEPLOYMENT_A, &browsers, NOW)
            .expect("challenge");

        let raw = URL_SAFE_NO_PAD
            .decode(&challenge.device_signature)
            .expect("base64url");
        assert_eq!(raw.len(), 64, "64-byte r||s, never DER");
        let signature = Signature::from_slice(&raw).expect("signature");

        let device_agree = jwk_to_public(&challenge.device_agree_public_jwk).expect("device jwk");
        let transcript = |role| {
            connect_payload(
                role,
                DEPLOYMENT_A,
                &challenge.challenge_id,
                &request.browser_key_id,
                &URL_SAFE_NO_PAD.decode(&challenge.server_nonce).expect("nonce"),
                &browser.agree.public_key(),
                &device_agree,
                request.key_generation,
            )
            .expect("payload")
        };
        let payload = transcript(ConnectRole::Device);
        assert!(device.verify(&payload, &signature).is_ok());
        // R-4 — and it is the *device's* transcript. The same signature checked against the
        // browser's half of the same challenge does not verify, so a `deviceSignature` cannot be
        // presented to `/open` as a `browserSignature` even if the two keys were ever confused.
        assert!(device
            .verify(&transcript(ConnectRole::Browser), &signature)
            .is_err());

        // It is this challenge's, not a challenge's: the nonce and both agreement points are inside,
        // so the signature cannot be lifted onto the next exchange.
        let second = registry
            .challenge(
                &ChallengeRequest { key_generation: 1, ..challenge_request(DEPLOYMENT_A, &browser) },
                DEPLOYMENT_A,
                &browsers,
                NOW,
            )
            .expect("challenge");
        assert_ne!(second.device_signature, challenge.device_signature);
        assert!(device.verify(&payload, &Signature::from_slice(
            &URL_SAFE_NO_PAD.decode(&second.device_signature).expect("base64url")
        ).expect("signature")).is_err());
    }

    /// And an app that has no identity has no handshake. Design §7.2: a protected store that refused
    /// stops the feature rather than falling back to something unauthenticated.
    #[test]
    fn without_an_identity_key_there_is_no_challenge_at_all() {
        let browser = new_browser();
        let browsers = approvals(DEPLOYMENT_A, &browser);
        let registry = SessionRegistry::new();

        let error = registry
            .challenge(&challenge_request(DEPLOYMENT_A, &browser), DEPLOYMENT_A, &browsers, NOW)
            .unwrap_err();
        assert_eq!(error, SessionError::NoDeviceIdentity);
        assert_eq!(error.status(), 503, "nothing about the caller");
    }

    /// 결함 7. `keyGeneration` is proposed by the browser and enforced here. The ledger moves on
    /// `/open`, not on `/challenge`: bumping it on an unauthenticated request would let anyone who
    /// knows an approved browser key send `u32::MAX` once and lock the real browser out for good.
    #[test]
    fn a_key_generation_that_does_not_move_forward_is_refused() {
        let browser = new_browser();
        let browsers = approvals(DEPLOYMENT_A, &browser);
        let (registry, _device) = registry();

        let at = |generation: u32| ChallengeRequest {
            key_generation: generation,
            ..challenge_request(DEPLOYMENT_A, &browser)
        };

        // Nothing recorded yet, so any generation is a first one — and repeats are free until a
        // session actually opens.
        let first = registry
            .challenge(&at(4), DEPLOYMENT_A, &browsers, NOW)
            .expect("a fresh browser key has no ledger entry");
        registry
            .challenge(&at(4), DEPLOYMENT_A, &browsers, NOW)
            .expect("an unopened challenge moves nothing");

        registry
            .open(
                &sign_open_at(&browser, &first, DEPLOYMENT_A, 4),
                DEPLOYMENT_A,
                &browsers,
                NOW,
            )
            .expect("open");

        for stale in [0u32, 3, 4] {
            let error = registry
                .challenge(&at(stale), DEPLOYMENT_A, &browsers, NOW)
                .unwrap_err();
            assert_eq!(error, SessionError::StaleKeyGeneration, "generation {stale}");
            // 409, so an honest browser knows to propose a higher one rather than give up.
            assert_eq!(error.status(), 409);
        }
        registry
            .challenge(&at(5), DEPLOYMENT_A, &browsers, NOW)
            .expect("ahead of the last one that opened a session");

        // The ledger is per `(deployment, browserKeyId)`: another server's count is not this one's.
        let on_b = approvals(DEPLOYMENT_B, &browser);
        registry
            .challenge(
                &ChallengeRequest { deployment_id: DEPLOYMENT_B.into(), ..at(0) },
                DEPLOYMENT_B,
                &on_b,
                NOW,
            )
            .expect("B has its own ledger");
    }

    #[test]
    fn a_challenge_can_only_be_spent_once() {
        let browser = new_browser();
        let browsers = approvals(DEPLOYMENT_A, &browser);
        let (registry, _device) = registry();

        let challenge = registry
            .challenge(&challenge_request(DEPLOYMENT_A, &browser), DEPLOYMENT_A, &browsers, NOW)
            .expect("challenge");
        let open = sign_open(&browser, &challenge, DEPLOYMENT_A);

        registry.open(&open, DEPLOYMENT_A, &browsers, NOW).expect("first open");
        assert_eq!(
            registry.open(&open, DEPLOYMENT_A, &browsers, NOW).unwrap_err(),
            SessionError::ChallengeConsumed
        );
        assert_eq!(registry.session_count(), 1, "the replay made no second session");
    }

    #[test]
    fn a_browser_key_nobody_approved_gets_no_challenge_and_no_session() {
        let browser = new_browser();
        let stranger = new_browser();
        let browsers = approvals(DEPLOYMENT_A, &browser);
        let (registry, _device) = registry();

        // Unapproved at the challenge already.
        let mut request = challenge_request(DEPLOYMENT_A, &stranger);
        request.browser_key_id = "brw_not_approved______".into();
        assert_eq!(
            registry.challenge(&request, DEPLOYMENT_A, &browsers, NOW).unwrap_err(),
            SessionError::UnknownBrowserKey
        );

        // And the approved key id signed by the wrong identity gets no session either.
        let challenge = registry
            .challenge(&challenge_request(DEPLOYMENT_A, &stranger), DEPLOYMENT_A, &browsers, NOW)
            .expect("challenge");
        assert_eq!(
            registry
                .open(&sign_open(&stranger, &challenge, DEPLOYMENT_A), DEPLOYMENT_A, &browsers, NOW)
                .unwrap_err(),
            SessionError::SignatureInvalid
        );
        assert_eq!(registry.session_count(), 0);
    }

    #[test]
    fn a_handshake_for_one_server_cannot_be_run_from_another_origin() {
        let browser = new_browser();
        let browsers = approvals(DEPLOYMENT_A, &browser);
        let (registry, _device) = registry();

        assert_eq!(
            registry
                .challenge(&challenge_request(DEPLOYMENT_A, &browser), DEPLOYMENT_B, &browsers, NOW)
                .unwrap_err(),
            SessionError::OriginMismatch
        );

        let challenge = registry
            .challenge(&challenge_request(DEPLOYMENT_A, &browser), DEPLOYMENT_A, &browsers, NOW)
            .expect("challenge");
        assert_eq!(
            registry
                .open(&sign_open(&browser, &challenge, DEPLOYMENT_A), DEPLOYMENT_B, &browsers, NOW)
                .unwrap_err(),
            SessionError::OriginMismatch
        );
    }

    #[test]
    fn an_idle_session_stops_resolving() {
        let browser = new_browser();
        let browsers = approvals(DEPLOYMENT_A, &browser);
        let (registry, _device) = registry();
        let challenge = registry
            .challenge(&challenge_request(DEPLOYMENT_A, &browser), DEPLOYMENT_A, &browsers, NOW)
            .expect("challenge");
        let opened = registry
            .open(&sign_open(&browser, &challenge, DEPLOYMENT_A), DEPLOYMENT_A, &browsers, NOW)
            .expect("open");

        // Each request restarts the timer, so activity keeps it alive past the raw timeout.
        let near = NOW + DEFAULT_IDLE_TIMEOUT_MS - 1;
        assert!(registry.resolve(&opened.session_id, near).is_ok());
        assert!(registry
            .resolve(&opened.session_id, near + DEFAULT_IDLE_TIMEOUT_MS - 1)
            .is_ok());

        let late = near + DEFAULT_IDLE_TIMEOUT_MS - 1 + DEFAULT_IDLE_TIMEOUT_MS;
        assert_eq!(
            registry.resolve(&opened.session_id, late).unwrap_err(),
            ResolveError::Expired
        );
        assert_eq!(
            registry.resolve(&opened.session_id, late).unwrap_err(),
            ResolveError::Unknown,
            "an expired session is dropped, not kept around"
        );
    }

    #[test]
    fn an_expired_challenge_is_gone_before_it_can_be_opened() {
        let browser = new_browser();
        let browsers = approvals(DEPLOYMENT_A, &browser);
        let (registry, _device) = registry();
        let challenge = registry
            .challenge(&challenge_request(DEPLOYMENT_A, &browser), DEPLOYMENT_A, &browsers, NOW)
            .expect("challenge");

        assert_eq!(
            registry
                .open(
                    &sign_open(&browser, &challenge, DEPLOYMENT_A),
                    DEPLOYMENT_A,
                    &browsers,
                    NOW + CHALLENGE_TTL_MS
                )
                .unwrap_err(),
            SessionError::UnknownChallenge
        );
    }

    #[test]
    fn the_outbound_counter_never_repeats_and_the_inbound_one_never_goes_back() {
        let browser = new_browser();
        let browsers = approvals(DEPLOYMENT_A, &browser);
        let (registry, _device) = registry();
        let challenge = registry
            .challenge(&challenge_request(DEPLOYMENT_A, &browser), DEPLOYMENT_A, &browsers, NOW)
            .expect("challenge");
        let id = registry
            .open(&sign_open(&browser, &challenge, DEPLOYMENT_A), DEPLOYMENT_A, &browsers, NOW)
            .expect("open")
            .session_id;

        assert_eq!(registry.next_outbound_seq(&id), Some(0));
        assert_eq!(registry.next_outbound_seq(&id), Some(1));
        assert_eq!(registry.next_outbound_seq("ses_nope"), None);

        let accept = |seq: u64| match registry.reserve_inbound_seq(&id, seq) {
            Some(reservation) => {
                reservation.commit();
                true
            }
            None => false,
        };
        assert!(accept(0));
        assert!(accept(7), "gaps are allowed (§3.1)");
        assert!(!accept(7), "a repeat is a replay");
        assert!(!accept(3), "so is going backwards");

        // 결함 2: a reservation is not a commit. A frame that never passed the signature check must
        // leave the counter exactly where it was, so dropping the reservation has to undo it.
        assert!(registry.reserve_inbound_seq(&id, 7).is_none());
        drop(registry.reserve_inbound_seq(&id, u64::MAX));
        assert!(
            accept(8),
            "u64::MAX was only reserved, and the reservation was released on drop"
        );
    }

    /// R-1. The hole 결함 2's fix opened: the check and the record became two lock acquisitions with
    /// a whole command between them, so two *different* frames claiming one `seq` both got a yes.
    ///
    /// Two frames at one `seq` is not a nonce reuse on this side — the receiver never encrypts under
    /// it — but it is exactly the sender misbehaviour the counter exists to detect, and letting both
    /// through means the detection is gone.
    #[test]
    fn two_frames_cannot_hold_the_same_inbound_seq_at_once() {
        let browser = new_browser();
        let browsers = approvals(DEPLOYMENT_A, &browser);
        let (registry, _device) = registry();
        let challenge = registry
            .challenge(&challenge_request(DEPLOYMENT_A, &browser), DEPLOYMENT_A, &browsers, NOW)
            .expect("challenge");
        let id = registry
            .open(&sign_open(&browser, &challenge, DEPLOYMENT_A), DEPLOYMENT_A, &browsers, NOW)
            .expect("open")
            .session_id;

        let first = registry
            .reserve_inbound_seq(&id, 4)
            .expect("nothing holds seq 4 yet");
        assert!(
            registry.reserve_inbound_seq(&id, 4).is_none(),
            "a second frame at the same seq is refused while the first is in flight"
        );
        // Still refused after the first one commits — now because the high-water mark is past it.
        first.commit();
        assert!(registry.reserve_inbound_seq(&id, 4).is_none());

        // The released case: a frame that fails verification gives the value back, because the
        // browser renegotiates keys and resends the *same* command under the same `seq`.
        let failed = registry.reserve_inbound_seq(&id, 5).expect("seq 5 is free");
        assert!(registry.reserve_inbound_seq(&id, 5).is_none(), "held");
        drop(failed);
        registry
            .reserve_inbound_seq(&id, 5)
            .expect("released, so the resend is accepted")
            .commit();

        // An unknown session reserves nothing.
        assert!(registry.reserve_inbound_seq("ses_nope", 0).is_none());
    }

    #[test]
    fn approvals_are_scoped_to_one_deployment() {
        let browser = new_browser();
        let browsers = approvals(DEPLOYMENT_A, &browser);

        assert!(browsers.find(DEPLOYMENT_A, "brw_19CAqY3_VUp3r-nz-R9mxA").is_some());
        assert!(browsers.find(DEPLOYMENT_B, "brw_19CAqY3_VUp3r-nz-R9mxA").is_none());
        assert!(browsers.knows_deployment(DEPLOYMENT_A));
        assert!(!browsers.knows_deployment(DEPLOYMENT_B));
        assert_eq!(browsers.deployments(), vec![DEPLOYMENT_A.to_string()]);

        assert!(browsers.revoke_window("main").is_some());
        assert!(!browsers.knows_deployment(DEPLOYMENT_A));
    }

    #[test]
    fn the_connect_payload_binds_every_value_it_names() {
        let a = SecretKey::random(&mut OsRng).public_key();
        let b = SecretKey::random(&mut OsRng).public_key();
        let at = |role, deployment, challenge, browser_key, nonce: &[u8], x, y, generation| {
            connect_payload(role, deployment, challenge, browser_key, nonce, x, y, generation)
                .unwrap()
        };
        let base = at(ConnectRole::Browser, "https://a.test", "chl_1", "brw_1", b"nonce", &a, &b, 0);

        for other in [
            at(ConnectRole::Browser, "https://b.test", "chl_1", "brw_1", b"nonce", &a, &b, 0),
            at(ConnectRole::Browser, "https://a.test", "chl_2", "brw_1", b"nonce", &a, &b, 0),
            at(ConnectRole::Browser, "https://a.test", "chl_1", "brw_2", b"nonce", &a, &b, 0),
            at(ConnectRole::Browser, "https://a.test", "chl_1", "brw_1", b"nonc3", &a, &b, 0),
            at(ConnectRole::Browser, "https://a.test", "chl_1", "brw_1", b"nonce", &b, &a, 0),
            at(ConnectRole::Browser, "https://a.test", "chl_1", "brw_1", b"nonce", &a, &b, 1),
            // R-4 — and the role, so the two sides of one challenge never sign the same bytes.
            at(ConnectRole::Device, "https://a.test", "chl_1", "brw_1", b"nonce", &a, &b, 0),
        ] {
            assert_ne!(base, other);
        }
        // And it is not a command payload.
        assert!(base.starts_with(CONNECT_LABEL));
        assert!(base.starts_with(b"SITKRELAY-CONNECT-v1:browser"));
        assert!(
            at(ConnectRole::Device, "https://a.test", "chl_1", "brw_1", b"nonce", &a, &b, 0)
                .starts_with(b"SITKRELAY-CONNECT-v1:device")
        );
    }
}

#[cfg(test)]
mod window_approval_tests {
    use super::*;

    const A: &str = "https://a.example.com";

    /// One stored approval, whatever it is asked — so the registry's own filter is what is tested.
    struct Careless(std::sync::Mutex<Option<ApprovedBrowser>>);

    impl StoredBrowsers for Careless {
        fn find(&self, _deployment_id: &str, _browser_key_id: &str) -> Option<ApprovedBrowser> {
            self.0.lock().unwrap().clone()
        }
        fn knows_deployment(&self, deployment_id: &str) -> bool {
            self.0.lock().unwrap().as_ref().is_some_and(|b| b.deployment_id == deployment_id)
        }
        fn deployments(&self) -> Vec<String> {
            self.0.lock().unwrap().iter().map(|b| b.deployment_id.clone()).collect()
        }
    }

    /// An app feature's stored approval is read beside the windows' — found, known, listed — only
    /// for the key and origin it is, however the feature answers; a window cannot claim a stored
    /// key id, nor a feature store one a window holds; dropping it ends it at once. Without one,
    /// there are window approvals only (the default).
    #[test]
    fn a_stored_approval_is_read_beside_the_windows_and_cannot_share_their_keys() {
        let stored: &'static Careless = Box::leak(Box::new(Careless(std::sync::Mutex::new(Some(stored_entry("brw_s", "alice"))))));
        let browsers = ApprovedBrowsers::with_stored(stored);
        assert!(browsers.knows_deployment(A));
        assert_eq!(browsers.deployments(), vec![A.to_string()]);
        assert_eq!(browsers.find(A, "brw_s").map(|e| e.device_id).as_deref(), Some("dev_s"));
        assert!(browsers.find(A, "brw_other").is_none(), "only for the key it is");
        assert!(browsers.find("https://b.example.com", "brw_s").is_none(), "only for its origin");

        assert_eq!(browsers.approve_window(window("server-1", "brw_s", "dev_1")).err(), Some(WindowApprovalRefused::KeyInUse));
        browsers.approve_window(window("server-1", "brw_w", "dev_1")).unwrap();
        assert!(browsers.window_holds(A, "brw_w") && !browsers.window_holds(A, "brw_s"));
        assert_eq!(browsers.unless_window_holds(A, "brw_w", || "stored"), None);
        assert_eq!(browsers.unless_window_holds(A, "brw_new", || "stored"), Some("stored"));

        *stored.0.lock().unwrap() = None;
        assert!(browsers.find(A, "brw_s").is_none(), "dropped: refused at once");
        assert!(ApprovedBrowsers::new().find(A, "brw_s").is_none(), "no stored approvals by default");
    }

    /// Second security review M-A: a stored approval acts as a real server account or not at all —
    /// never as the app's own account (which holds the app's own screens' baseline and sees every
    /// conversation that records no account), never as an empty one, and never on the bundled
    /// origin, whatever the feature stored.
    #[test]
    fn a_stored_approval_never_acts_as_the_apps_own_account_or_on_its_bundled_origin() {
        let stored: &'static Careless = Box::leak(Box::new(Careless(std::sync::Mutex::new(None))));
        let browsers = ApprovedBrowsers::with_stored(stored);
        for principal in [crate::runtime::origins::LOCAL_ACCOUNT, "", "  "] {
            *stored.0.lock().unwrap() = Some(stored_entry("brw_s", principal));
            assert!(browsers.find(A, "brw_s").is_none(), "{principal:?}");
        }
        let mut bundled = stored_entry("brw_s", "alice");
        bundled.deployment_id = BUNDLED_ORIGIN.into();
        *stored.0.lock().unwrap() = Some(bundled);
        assert!(browsers.find(BUNDLED_ORIGIN, "brw_s").is_none(), "the bundled origin");
        assert!(!browsers.knows_deployment(BUNDLED_ORIGIN));
        assert!(browsers.deployments().is_empty());
        *stored.0.lock().unwrap() = Some(stored_entry("brw_s", "alice"));
        assert_eq!(browsers.find(A, "brw_s").map(|e| e.principal).as_deref(), Some("alice"));
    }

    fn stored_entry(key: &str, principal: &str) -> ApprovedBrowser {
        ApprovedBrowser { principal: principal.into(), ..entry(key, "dev_s") }
    }

    fn entry(key: &str, device: &str) -> ApprovedBrowser {
        let signing = SigningKey::from(&SecretKey::random(&mut OsRng));
        ApprovedBrowser {
            deployment_id: A.into(),
            browser_key_id: key.into(),
            identity_public: *signing.verifying_key(),
            pairing_id: "win_x".into(),
            device_id: device.into(),
            principal: crate::runtime::origins::LOCAL_ACCOUNT.into(),
        }
    }

    fn window(label: &str, key: &str, device: &str) -> WindowApproval {
        WindowApproval {
            label: label.into(),
            epoch: 1,
            entry: entry(key, device),
        }
    }

    #[test]
    fn a_window_approval_alone_makes_the_deployment_known_until_it_is_revoked() {
        let browsers = ApprovedBrowsers::new();
        assert!(!browsers.knows_deployment(A));
        browsers.approve_window(window("server-1", "brw_w", "dev_1")).unwrap();
        assert!(browsers.knows_deployment(A));
        assert_eq!(browsers.deployments(), vec![A.to_string()]);
        assert_eq!(browsers.revoke_window("server-1").map(|e| e.browser_key_id).as_deref(), Some("brw_w"));
        assert!(browsers.find(A, "brw_w").is_none());
        assert!(!browsers.knows_deployment(A));
    }

    #[test]
    fn a_new_document_replaces_its_windows_approval() {
        let browsers = ApprovedBrowsers::new();
        browsers.approve_window(window("main", "brw_old", "dev_1")).unwrap();
        let replaced = browsers.approve_window(window("main", "brw_new", "dev_1")).unwrap();
        assert_eq!(replaced.map(|e| e.browser_key_id).as_deref(), Some("brw_old"));
        assert!(browsers.find(A, "brw_old").is_none());
        assert_eq!(browsers.window_count(), 1);
    }

    /// A page picks its own key id. It must not pick another window's: that approval would answer
    /// for their key, and ending this window would close their sessions.
    #[test]
    fn a_window_cannot_take_a_key_id_someone_else_holds() {
        let browsers = ApprovedBrowsers::new();
        browsers.approve_window(window("server-2", "brw_other", "dev_1")).unwrap();
        browsers.approve_window(window("main", "brw_w", "dev_1")).unwrap();

        for taken in ["brw_other", "brw_w"] {
            assert_eq!(
                browsers.approve_window(window("server-1", taken, "dev_1")).map(|_| ()),
                Err(WindowApprovalRefused::KeyInUse),
                "{taken}"
            );
        }
        assert_eq!(browsers.window_count(), 2);
        // Its own key again is how a window re-attaches.
        assert!(browsers.approve_window(window("main", "brw_w", "dev_1")).is_ok());
    }

    #[test]
    fn an_older_document_cannot_replace_or_remove_a_newer_ones_approval() {
        let browsers = ApprovedBrowsers::new();
        let at = |epoch, key: &str| WindowApproval { epoch, ..window("main", key, "dev_1") };
        browsers.approve_window(at(5, "brw_new")).unwrap();

        assert_eq!(
            browsers.approve_window(at(4, "brw_old")).map(|_| ()),
            Err(WindowApprovalRefused::Superseded)
        );
        assert!(browsers.revoke_window_if("main", 4).is_none());
        assert!(browsers.find(A, "brw_new").is_some());
        assert!(browsers.revoke_window_if("main", 5).is_some());
    }
}
