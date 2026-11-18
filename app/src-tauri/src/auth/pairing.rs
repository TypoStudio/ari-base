//! The `sitk://pair` deep link, from the link to a registered browser (RLY-2-4).
//!
//! Design §6 steps 2–3, and the shape of the link is the security property:
//!
//! > 등록 식별자만 담은 `sitk://pair?...`로 앱을 연다. 장기 토큰, 명령, 로컬 경로는 URL에
//! > 넣지 않는다. 앱이 새 서버를 접속할 때는 정확한 주소를 네이티브에서 확인한다.
//!
//! So the link carries two values — the pairing id and the server it belongs to — and the app has
//! to go and ask that server for everything else. A URL is not a credential: it lands in shell
//! history, in `open` logs, and in whatever handler the OS decides owns the scheme. Nothing in it
//! is trusted beyond "somebody wants this pairing looked at".
//!
//! ## Pairing is the sign-in, and the browser is what authorises it (RLY-4-11)
//!
//! Until RLY-4-10 this module refused with `NeedsLogin` unless the app already held a credential
//! for the server, and obtaining one meant a second, separate sign-in: an RFC 8628 device-code flow
//! in `auth::login`, with its own browser page and its own code to type. The requirement was
//! circular — the app signed in so that it would be allowed to make the calls that pair it, and
//! pairing is already an authenticated act by the browser that started it.
//!
//! RLY-4-10 removed that sign-in by making the pairing id the *authorisation*, and that went too
//! far: the id travels in this deep link, so anyone the OS hands the link to could register their
//! own device and collect the agent token. RLY-4-11 keeps the sign-in removed and moves the
//! authority to where it already existed — the browser session that started the enrolment.
//!
//! So this app's calls still carry **no credential at all**, and what they can do with the pairing
//! id is correspondingly small:
//!
//!   - `GET …/pairings/:id` reads the public fields (the owner's address is masked; the real one
//!     arrives with the result);
//!   - `POST …/pairings/:id/proposals` files a proposal — *no device, no token*;
//!   - `GET …/pairings/:id/result` collects what a human approved, authenticated by a fresh
//!     `Relay-Pairing` signature from the key this app proposed, so nobody else can collect it.
//!
//! The token lands where the device-code grant's used to — [`logins::remember_as`], under the
//! account the result names, which `ctx.account_token`, `runtime::mcp` and `runtime::quickchat` read
//! (IST-75). A different account pairing a server that already has one adds a connection next to
//! it; the same account pairing again replaces its own.
//!
//! The order below is deliberate and is what the tests pin:
//!
//! 1. **The link parses and names a canonical origin.** Anything else stops here.
//! 2. **The server is one this app knows**, or the user accepts it in a native window first. A
//!    page on a server cannot add its own server.
//! 3. **The pairing is fetched and checked** — same deployment, not expired.
//! 4. **The user confirms the code** in a native window. Denied or unanswerable means nothing is
//!    signed and nothing is posted; design §8 forbids satisfying this remotely. The same code is
//!    confirmed a second time in the browser, and *that* confirmation is what authorises the
//!    registration — this window is what keeps the decision at the target machine.
//! 5. **Only then** does the identity key sign and the proposal get posted.
//! 6. **The result is polled** until the human finalises, declines this proposal, or the ticket runs
//!    out.
//! 7. **The credential and the rows are stored** — the token first, because an enrolment whose
//!    credential was never filed is a registration with no tools.
//!
//! Everything here is synchronous and blocking, like [`NativeUi`](crate::runtime::NativeUi): step
//! 4 puts an OS dialog up. Call it from a worker thread, never from the Tauri setup hook or an
//! event callback. [`HttpPairingApi`] enters the tokio runtime itself for the HTTP calls, and so
//! does the storage step, which is why it must not be called from inside one.

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use serde::{Deserialize, Serialize};

use crate::crypto::device_identity::{key_fingerprint, CryptoError, DeviceIdentity};
use crate::crypto::keys::{jwk_to_public, PublicJwk};
use crate::runtime::deployments::{canonical_origin, same_deployment};
use crate::runtime::{logins, mcp, NativeDecision, RuntimeContext, RuntimeError};
use crate::transport::ApprovedBrowsers;

use super::browser_approval::{self, RecordScope};
use super::confirm;
use super::enrollment::{self, Enrollment, EnrollmentError};

/// The deep-link scheme this app registers (D4).
pub const DEEP_LINK_SCHEME: &str = "sitk://";

/// The only action this module answers to.
pub const PAIR_ACTION: &str = "pair";

/// The protocol versions an enrolment announces. One list, and it is the transport's.
const PROTOCOL_VERSIONS: [u8; 1] = [crate::crypto::PROTOCOL_VERSION];

/// What a device with no name from the browser is called on the server's device list.
const DEFAULT_DEVICE_NAME: &str = env!("BRAND_PRODUCT_NAME");

// ---------------------------------------------------------------------------
// The link
// ---------------------------------------------------------------------------

/// The two values `sitk://pair?pairingId=…&deployment=…` carries, and nothing else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairLink {
    pub pairing_id: String,
    /// The raw `deployment` parameter, before canonicalisation.
    pub deployment: String,
}

/// Parses a `pair` deep link. `None` for any other action, a missing parameter, or a parameter
/// that is not the shape the protocol fixes.
///
/// Custom schemes have no authority, so `sitk://pair?x` parses with "pair" as the host in
/// some stacks and as the first path segment in others (see `lib.rs`). Both spellings are the same
/// link, so the string is taken apart directly and only the query goes through a parser.
pub fn parse_pair_link(url: &str) -> Option<PairLink> {
    let rest = url.strip_prefix(DEEP_LINK_SCHEME)?;
    let (path, query) = match rest.split_once('?') {
        Some((path, query)) => (path, query.split('#').next().unwrap_or_default()),
        None => (rest.split('#').next().unwrap_or_default(), ""),
    };
    let action = path.trim_matches('/').split('/').next().unwrap_or_default();
    if !action.eq_ignore_ascii_case(PAIR_ACTION) {
        return None;
    }

    let mut pairing_id = None;
    let mut deployment = None;
    for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
        match key.as_ref() {
            "pairingId" => pairing_id = Some(value.into_owned()),
            "deployment" => deployment = Some(value.into_owned()),
            // Anything else is ignored rather than refused: the link is not a command, and a
            // future parameter must not make today's build reject today's links.
            _ => {}
        }
    }

    let pairing_id = pairing_id?;
    // `pair_` + 22 base64url characters (desktop/protocol/README.md §1). Checked here so a link that
    // could not name a pairing never reaches the network.
    if !is_id(&pairing_id, "pair") {
        return None;
    }
    Some(PairLink {
        pairing_id,
        deployment: deployment?,
    })
}

fn is_id(value: &str, prefix: &str) -> bool {
    let Some(rest) = value.strip_prefix(prefix).and_then(|r| r.strip_prefix('_')) else {
        return false;
    };
    rest.len() == 22
        && rest
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

// ---------------------------------------------------------------------------
// The two server calls
// ---------------------------------------------------------------------------

/// The pairing's public fields, as `GET /api/agent/devices/pairings/:pairingId` answers them.
///
/// Public values only, and the route takes no credential (RLY-4-10) — the pairing id is what
/// authorises reading it. Nothing here is secret: the browser's public key is public, and the
/// account's name and email are what the native window has to show so the user can see which
/// account they are about to attach this computer to.
/// Since RLY-4-4 there is no `confirmCode` field: the server does not draw the code any more, both
/// ends derive it from the two public keys (`crypto::device_identity::sas_code`, condition C3).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingView {
    pub pairing_id: String,
    pub browser_key_id: String,
    pub browser_public_key: PublicJwk,
    /// ISO-8601. Compared, never inferred from the record having been deleted.
    pub expires_at: String,
    /// The server's own idea of which deployment this pairing belongs to. Checked against the
    /// `deployment` in the link (D8).
    #[serde(default)]
    pub deployment_origin: Option<String>,
    #[serde(default)]
    pub org_id: Option<String>,
    /// The account's display name and **masked** email, for the confirmation window's "which
    /// account" line (RLY-4-11, D3). There is no `user_id` here any more: in that product a
    /// `userId` *is* an e-mail address, and this route answers a caller with no credential. The real
    /// one comes back with [`PairingResult`], which only the proposer a human approved can collect.
    /// Optional because an older server sends neither.
    #[serde(default)]
    pub user_name: Option<String>,
    #[serde(default)]
    pub user_email: Option<String>,
    #[serde(default)]
    pub device_name: Option<String>,
}

/// What `POST /api/agent/devices/pairings/:pairingId/proposals` takes (RLY-4-11).
///
/// The same body the old `approve` took, and deliberately so — what changed is not what this app
/// says but what the server may do with it. The signature proves this machine holds the key it is
/// proposing and saw *this* pairing on *this* deployment with *this* browser key. It does not
/// authorise anything, and the route it goes to creates nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProposeRequest {
    pub device_public_key: PublicJwk,
    pub device_name: String,
    /// D2: the port the app actually bound, which is not always the default one.
    pub loopback_port: u16,
    pub protocol_versions: Vec<u8>,
    /// base64 of the 64-byte `r ‖ s` over the enrolment payload.
    pub device_signature: String,
}

/// What the proposal route answers with: the name the proposal was filed under, and nothing that
/// looks like a registration, because there is not one.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProposeResponse {
    #[serde(default)]
    pub device_key_id: Option<String>,
}

/// What `GET /api/agent/devices/pairings/:pairingId/result` answers (RLY-4-11).
///
/// `status` is one of `pending`, `declined`, `approved` and `collected`. The last three are
/// terminal; `declined` is what a proposal the human did not choose is told, and is therefore what a
/// stolen pairing id eventually hears.
///
/// The two optional browser-key echoes are checked rather than read (RLY-4-4, C3): if the server
/// names a browser key on the way back, it has to be the one the user just compared a code for.
/// Optional because an older server sends neither, and an absent field is not a mismatch.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingResult {
    pub status: String,
    /// Issued by this server and unique only under it (D8). Absent while `pending`.
    #[serde(default)]
    pub device_id: Option<String>,
    #[serde(default)]
    pub org_id: Option<String>,
    /// The account's real id, which in that product is its e-mail (RLY-4-11, D3). It is here rather
    /// than on the unauthenticated read because the party collecting this has proved it holds the
    /// key a human just approved.
    #[serde(default)]
    pub user_id: Option<String>,
    #[serde(default)]
    pub user_name: Option<String>,
    #[serde(default)]
    pub user_email: Option<String>,
    #[serde(default)]
    pub browser_key_id: Option<String>,
    #[serde(default)]
    pub browser_public_key: Option<PublicJwk>,
    /// The app's credential for this server, handed over exactly once.
    ///
    /// Scoped to `issues:read issues:write comments:write` and bound to `device_id`, so revoking
    /// the device revokes it. Optional because a deployment older than this ticket sends none; the
    /// pairing still completes, and the agent simply runs with no MCP tools until the server is
    /// updated — which is a better answer than refusing a registration the user just approved.
    #[serde(default)]
    pub agent_token: Option<String>,
}

/// The four `status` values, so the flow compares against one spelling of each.
pub const RESULT_PENDING: &str = "pending";
pub const RESULT_DECLINED: &str = "declined";
pub const RESULT_APPROVED: &str = "approved";
/// The result was already handed to this very proposal (RLY-4-12, N1). Terminal, and the only
/// status this app can be told about a credential that *was* issued to this machine.
pub const RESULT_COLLECTED: &str = "collected";

/// How often the result is asked for, and how long after the ticket's own expiry this stops asking.
/// The grace exists because the human's confirmation may land on the deadline; the server is the one
/// that decides, and it answers 410 once the ticket is genuinely gone.
const RESULT_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(1_000);
const RESULT_POLL_GRACE_MS: u64 = 5_000;

/// The three HTTP calls pairing makes, behind a trait so the flow can be tested without a server.
///
/// Not a general API client: these are the only requests this module may send, and keeping the
/// surface this small is what stops the deep-link handler from growing the ability to do anything
/// else. None of them carries an account credential — the first two carry nothing at all, and
/// `poll_result` carries a signature by the key this app just proposed, which is a credential for
/// exactly one thing.
pub trait PairingApi: Send + Sync {
    fn get_pairing(
        &self,
        deployment_id: &str,
        pairing_id: &str,
    ) -> Result<PairingView, PairingError>;

    fn propose(
        &self,
        deployment_id: &str,
        pairing_id: &str,
        request: &ProposeRequest,
    ) -> Result<ProposeResponse, PairingError>;

    /// `authorization` is the whole header value the caller built —
    /// `Relay-Pairing <deviceKeyId>.<tsMs>.<sig>` — because the signature covers the method and the
    /// path, which only this trait's implementation knows how to spell.
    fn poll_result(
        &self,
        deployment_id: &str,
        pairing_id: &str,
        authorization: &str,
    ) -> Result<PairingResult, PairingError>;

    /// Tells the server a human approved on this machine (RLY-5-23), so the browser can finalise
    /// without asking for a second click on the comparison that was just made here.
    ///
    /// Best effort by design: it records a timestamp and creates nothing, so a server that has not
    /// got the route yet, or a request that fails, costs the user one extra click and nothing else.
    fn confirm_proposal(
        &self,
        deployment_id: &str,
        pairing_id: &str,
        authorization: &str,
    ) -> Result<(), PairingError>;
}

/// How a server the user has just accepted in the native window gets into the list.
///
/// Behind a trait for one reason: the real one fetches that server's manifest, and a unit test of
/// the pairing flow must not reach the network. It is deliberately one method — a deep link may
/// cause a server to be *added*, and nothing else about the list.
pub trait DeploymentRegistrar: Send + Sync {
    fn register(&self, ctx: &dyn RuntimeContext, deployment_id: &str) -> Result<(), PairingError>;
}

/// The app's registrar: `runtime::deployments::add_deployment`, which is the one place a server
/// joins the list. It re-checks what the manifest says before writing the row — `relay.enabled`
/// (D6), the origin the server declares for itself, and the protocol versions — so a server added
/// through a deep link is held to exactly the same bar as one typed into the settings window.
///
/// Blocking, like the rest of this module: it enters the tokio runtime for the manifest fetch, so
/// it must not be called from inside one.
pub struct RuntimeRegistrar;

impl DeploymentRegistrar for RuntimeRegistrar {
    fn register(&self, ctx: &dyn RuntimeContext, deployment_id: &str) -> Result<(), PairingError> {
        // Empty label: `add_deployment` falls back to the host, which is what the user just read
        // in the confirmation window. Naming it is the settings window's job.
        tauri::async_runtime::block_on(crate::runtime::deployments::add_deployment(
            ctx,
            deployment_id,
            "",
        ))
        .map(|_| ())
        .map_err(|e| PairingError::ServerRejected(e.to_string()))
    }
}

// ---------------------------------------------------------------------------
// Outcome
// ---------------------------------------------------------------------------

/// A finished pairing, as the caller reports it to the tray and the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paired {
    pub deployment_id: String,
    pub device_id: String,
    pub browser_key_id: String,
    /// Whether this server already trusted a browser, i.e. whether the user answered the 새 브라우저
    /// 승인 window rather than the first-pairing one (design §7.2 second paragraph).
    pub additional_browser: bool,
    /// How far back this browser may read records — [`RecordScope::CurrentGeneration`] unless the
    /// user said 과거 기록 포함. The caller hands it to
    /// [`browser_approval::grant_records`](super::browser_approval::grant_records); it is not acted
    /// on here, because a server that cannot be reached must cost the browser its record keys and
    /// not its approval.
    pub record_scope: RecordScope,
    /// The account this computer now acts as on that server, from the pairing (RLY-4-10). Empty
    /// when the server named none, which makes it that server's single anonymous entry.
    pub account_user_id: String,
    /// The server handed over an agent credential and it was filed, so a conversation started now
    /// already has issue tools. `false` means the deployment predates RLY-4-10.
    pub mcp_configured: bool,
}

#[derive(Debug)]
pub enum PairingError {
    /// Not a `pair` link, or one without a usable pairing id or server address.
    BadLink,
    /// The user refused the server or the pairing.
    Denied,
    /// Nobody could be asked — a locked screen, no dialog. Not a denial, and never an approval.
    ConfirmUnavailable,
    /// The link's server and the pairing's server are not the same one (D8), or the server
    /// answered about a different pairing than the one asked for.
    DeploymentMismatch,
    /// The pairing ran out before the user answered. Design §6: a one-time enrolment, not a
    /// standing invitation.
    Expired,
    /// The loopback listener never bound, so there is no port to register. Enrolling without one
    /// would put a device on the server's list that no browser can reach.
    NoLoopback,
    /// The browser public key the server handed over is not a P-256 point, so the confirmation
    /// code cannot be derived from it (RLY-4-4). Refused rather than shown with a blank code.
    MalformedBrowserKey,
    /// The server named a different browser key on the way back than the one the user compared a
    /// code for (RLY-4-4, C3). Nothing is stored: design §7.2 — "서버가 보내 준 공개 키만으로 새
    /// 상대를 자동 신뢰하거나 키 변경을 자동 수락하지 않는다".
    KeySubstituted,
    /// The human approved a different computer on this pairing (RLY-4-11). Not an error in the
    /// server or in this app: somebody else's proposal was the one confirmed, and this one gets
    /// nothing. It is what a stolen pairing id ends up being told.
    NotChosen,
    /// The credential for this pairing was already handed over — to this proposal, once, and the
    /// answer never arrived here (RLY-4-12, N1). The collection is a one-time take, so there is
    /// nothing left to ask for: the only way forward is a new pairing. Reported as itself rather
    /// than left to time out as [`PairingError::Expired`], because "it ran out" and "it was issued
    /// and lost" are different things to be told and only one of them is true here.
    AlreadyCollected,
    /// The registration an app window asked for came back for another account than the one that
    /// window is signed in as (IST-86-4). The device was revoked again at once: a compromised page
    /// handing over somebody else's pairing id must not make this computer that person's device.
    AccountMismatch,
    /// The server refused. `status` is its HTTP status — 404 for a pairing that is not this
    /// user's, 409 consumed, 410 expired.
    Server { status: u16 },
    /// The request never got an answer.
    Transport(String),
    /// The server could not be added to the list: unreachable, relay disabled, a declared origin
    /// that is not the one in the link, or a protocol version this build does not speak.
    ServerRejected(String),
    Crypto(CryptoError),
    Storage(String),
    /// The protected store would not hold the credential the server just issued (design §7.2 — no
    /// plaintext fallback). The registration is refused rather than left half-made: an enrolment
    /// whose token was never filed is a device on the server's list whose agent has no tools.
    SecretStore(String),
}

impl std::fmt::Display for PairingError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PairingError::BadLink => write!(f, "연결 링크를 읽을 수 없습니다"),
            PairingError::Denied => write!(f, "사용자가 연결을 거부했습니다"),
            PairingError::ConfirmUnavailable => {
                write!(f, "대상 컴퓨터에서 확인이 필요합니다")
            }
            PairingError::DeploymentMismatch => write!(f, "링크의 서버와 등록 요청의 서버가 다릅니다"),
            PairingError::Expired => write!(f, "등록 요청이 만료되었습니다"),
            PairingError::NotChosen => write!(
                f,
                "브라우저에서 다른 기기가 승인되었습니다. 이 컴퓨터는 등록되지 않았습니다"
            ),
            PairingError::AlreadyCollected => write!(
                f,
                "이 등록의 자격 증명은 이미 발급되었고 이 컴퓨터에 도착하지 못했습니다. 다시 연결해 주세요"
            ),
            PairingError::MalformedBrowserKey => {
                write!(f, "브라우저 공개 키를 읽을 수 없습니다")
            }
            PairingError::KeySubstituted => write!(
                f,
                "확인한 코드의 브라우저 키와 서버가 등록한 키가 다릅니다. 연결을 취소했습니다"
            ),
            PairingError::NoLoopback => write!(f, "루프백 서버가 열려 있지 않습니다"),
            PairingError::AccountMismatch => write!(
                f,
                "등록된 계정이 이 창에 로그인한 계정과 달라 등록을 취소했습니다"
            ),
            PairingError::Server { status } => write!(f, "서버가 등록을 거부했습니다 ({status})"),
            PairingError::Transport(e) => write!(f, "서버에 연결할 수 없습니다: {e}"),
            PairingError::ServerRejected(e) => write!(f, "{e}"),
            PairingError::Crypto(e) => write!(f, "{e}"),
            PairingError::Storage(e) => write!(f, "{e}"),
            PairingError::SecretStore(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for PairingError {}

impl From<CryptoError> for PairingError {
    fn from(e: CryptoError) -> Self {
        PairingError::Crypto(e)
    }
}

impl From<RuntimeError> for PairingError {
    fn from(e: RuntimeError) -> Self {
        PairingError::Storage(e.to_string())
    }
}

impl From<EnrollmentError> for PairingError {
    fn from(e: EnrollmentError) -> Self {
        PairingError::Storage(e.to_string())
    }
}

// ---------------------------------------------------------------------------
// The flow
// ---------------------------------------------------------------------------

/// Handles one `sitk://pair` link. See the module comment for the order and why it is that
/// order. Blocking — see the module comment.
pub fn handle_pair_link(
    ctx: &dyn RuntimeContext,
    api: &dyn PairingApi,
    registrar: &dyn DeploymentRegistrar,
    browsers: &ApprovedBrowsers,
    loopback_port: Option<u16>,
    url: &str,
) -> Result<Paired, PairingError> {
    let link = parse_pair_link(url).ok_or(PairingError::BadLink)?;
    // The link's spelling of the address is never stored or compared raw: `https://a.test/` and
    // `https://a.test` have to be one server, or a second pairing would make a second set of rows.
    let deployment_id = canonical_origin(&link.deployment).ok_or(PairingError::BadLink)?;
    let port = loopback_port.ok_or(PairingError::NoLoopback)?;

    ensure_known_server(ctx, registrar, &deployment_id)?;

    // No credential is read or required (RLY-4-10): the pairing id in the link is what the server
    // authorises this call by. See the module header for why that is the right bar.
    let view = api.get_pairing(&deployment_id, &link.pairing_id)?;
    check_pairing(&view, &link, &deployment_id, ctx.now_ms())?;

    // The identity key is loaded *before* the window, because the confirmation code is derived from
    // it (C3) and because there is nothing worth asking a user about on a machine that cannot sign.
    let identity = DeviceIdentity::load_or_create(ctx.secrets())?;
    // A browser key that is not a P-256 point is refused here rather than at the registry rebuild:
    // the code the user is about to compare is a function of this key, so a key we cannot read is a
    // code we cannot derive.
    let browser_public =
        jwk_to_public(&view.browser_public_key).map_err(|_| PairingError::MalformedBrowserKey)?;
    let confirm_code = identity
        .sas_code(&deployment_id, &view.pairing_id, &browser_public)
        .map_err(CryptoError::Wire)?;

    // Design §7.2 second paragraph: a second browser pairs the same way, but the question the user
    // is asked is a different one, so the window is too. Read before the dialog and dropped again —
    // the storage mutex must not be held while an OS dialog is on screen.
    let existing = {
        let storage = ctx.storage()?;
        browser_approval::live_browser_ids(storage.conn(), &deployment_id)
            .map_err(|e| PairingError::Storage(e.to_string()))?
    };
    // **Another** browser, not merely "some browser is approved" (RLY-5-79).
    //
    // Re-pairing is ordinary: a pairing mints a new device registration, and the browser that does
    // it is usually one this computer already trusts. Reading "is anything approved" as "is this a
    // new browser" put the second window in front of the user asking whether to add a browser that
    // was **already in the list it printed** — the same `brw_` id appeared as 새 브라우저 키 and
    // under 이미 승인된 브라우저.
    let others: Vec<String> = existing
        .iter()
        .filter(|id| *id != &view.browser_key_id)
        .cloned()
        .collect();
    let additional_browser = !others.is_empty();
    let browser_fingerprint = key_fingerprint(&browser_public);
    let device_fingerprint = key_fingerprint(&identity.public_key());
    let question = if additional_browser {
        confirm::new_browser(
            &deployment_id,
            &view,
            &confirm_code,
            &browser_fingerprint,
            &device_fingerprint,
            // The browsers this one would be joining. Itself is not one of them.
            &others,
        )
    } else {
        confirm::browser_pairing(
            &deployment_id,
            &view,
            &confirm_code,
            &browser_fingerprint,
            &device_fingerprint,
        )
    };

    let signature = identity.sign_enrollment(
        &deployment_id,
        &view.pairing_id,
        &confirm_code,
        &view.browser_key_id,
        &browser_public,
    )?;

    let request = ProposeRequest {
        device_public_key: identity.public_jwk(),
        // This machine's own name, and only then what the server offered (RLY-5-47).
        //
        // The order used to be the other way round, which meant the name never came from here at
        // all: `view.device_name` is whatever the *browser* sent when it enrolled, and that is
        // `browserLabel()` — "Chrome · macOS". So the device row describing a computer was named
        // after the browser that paired with it, the picker offered `Chrome · macOS` as a machine,
        // and the name the user typed into this app's settings went nowhere.
        device_name: device_name_of(ctx, &view),
        loopback_port: port,
        protocol_versions: PROTOCOL_VERSIONS.to_vec(),
        // Standard base64, which is what the server's `Buffer.from(sig, "base64")` reads.
        device_signature: STANDARD.encode(signature),
    };
    // RLY-4-11 step 1: this files a proposal and settles nothing. The server may not create a device
    // or mint a token on the strength of a call that carries no account credential.
    //
    // **Before** the window below, and that order is the point (RLY-5-18). The code the user is
    // asked to compare is a function of both keys, so the browser cannot show it until this
    // proposal carries this app's key to it. Asking first meant the window said "브라우저 화면의
    // 코드와 같은지 확인하세요" while the browser was still showing nothing — the comparison the
    // whole scheme rests on was impossible to make, and the only way through was to approve blind.
    //
    // Nothing is given away by proposing first: this call creates no device, mints no token and
    // spends no quota, and the authority to create anything is the browser's authenticated
    // `finalize`. What the window below decides is whether *this computer* goes on to collect the
    // credential — see `wait_for_result`.
    let proposed = api.propose(&deployment_id, &view.pairing_id, &request)?;
    // The server's name for the proposal, if it gave one; otherwise this app's own, which is the
    // same value — `dk_` ‖ base64url(sha256(SEC1)) of a key both ends hold.
    let device_key_id = proposed
        .device_key_id
        .filter(|id| !id.trim().is_empty())
        .unwrap_or_else(|| identity.device_key_id());

    // Design §8: 대상 컴퓨터의 네이티브 확인이 필요한 동작은 원격 승인으로 우회하지 않는다. The
    // browser is showing the same code by now, so this is a comparison rather than an act of faith.
    match ctx.ui().confirm(question) {
        NativeDecision::Approved => {}
        NativeDecision::Denied => return Err(PairingError::Denied),
        NativeDecision::Unavailable => return Err(PairingError::ConfirmUnavailable),
    }

    // The scope question, and only for a browser joining a machine that already has records. A first
    // browser has no history to be granted, so asking would be a window with one honest answer.
    let record_scope = if additional_browser {
        let shared = {
            let storage = ctx.storage()?;
            crate::storage::records::shared_conversations(storage.conn(), &deployment_id)
                .map_err(|e| PairingError::Storage(e.to_string()))?
                .len()
        };
        if shared == 0 {
            RecordScope::CurrentGeneration
        } else {
            match ctx.ui().confirm(confirm::past_records(
                &deployment_id,
                &view.browser_key_id,
                shared,
            )) {
                NativeDecision::Approved => RecordScope::AllGenerations,
                // Denied and Unavailable both grant less. A window nobody could answer must not be
                // the way to get the whole history.
                NativeDecision::Denied | NativeDecision::Unavailable => {
                    RecordScope::CurrentGeneration
                }
            }
        }
    } else {
        RecordScope::CurrentGeneration
    };

    // The browser is looking at the same code and is about to be told this was approved here
    // (RLY-5-23), so it can finalise instead of asking for the same comparison twice. Best effort:
    // a server without the route, or a request that fails, costs one extra click in the browser and
    // nothing else, so it must not end a registration the user has already agreed to.
    match pairing_header(
        &identity,
        &deployment_id,
        &view.pairing_id,
        &device_key_id,
        ctx.now_ms(),
        "POST",
        &confirm_path(&view.pairing_id),
    )
    .and_then(|header| api.confirm_proposal(&deployment_id, &view.pairing_id, &header))
    {
        Ok(()) => {}
        Err(e) => eprintln!("[relay] 확인을 서버에 알리지 못했습니다(브라우저에서 한 번 더 눌러야 합니다): {e}"),
    }

    // RLY-4-11 step 2: wait for the human. The user is looking at two screens — this app's native
    // window, already answered, and the browser's confirmation, which is the one with authority
    // because the browser is the only authenticated party at a first pairing.
    let approved = wait_for_result(
        ctx,
        api,
        &deployment_id,
        &identity,
        &view,
        &device_key_id,
    )?;

    // C3's last clause. The key that goes into `approved_browsers` has to be the key the code on
    // screen was derived from — otherwise the user's comparison authorised one browser and the app
    // trusted another.
    ensure_displayed_key(
        &identity,
        &deployment_id,
        &view,
        &confirm_code,
        &approved,
    )?;

    let device_id = approved
        .device_id
        .clone()
        .ok_or(PairingError::Server { status: 500 })?;
    let account_user_id = approved.user_id.clone().unwrap_or_default();

    // The credential the result handed back, before the rows. This order is the one that fails
    // safely: a registration whose token was never filed would be a device on the server's list
    // whose agent silently has no tools, and design §3 forbids the silent half.
    let mcp_configured = store_agent_token(ctx, &deployment_id, &approved)?;

    let record = Enrollment {
        deployment_id: deployment_id.clone(),
        device_id: device_id.clone(),
        account_user_id: account_user_id.clone(),
        org_ids: approved
            .org_id
            .clone()
            .or_else(|| view.org_id.clone())
            .into_iter()
            .collect(),
        browser_key_id: view.browser_key_id.clone(),
        browser_public_jwk: view.browser_public_key.clone(),
        pairing_id: view.pairing_id.clone(),
        at: iso_now(ctx.now_ms()),
    };

    {
        let storage = ctx.storage()?;
        enrollment::record(storage.conn(), &record)?;
        // Rebuilt from the table rather than appended to in memory: the table is the durable copy,
        // and rebuilding is what makes "restart" and "just approved" produce the same registry.
        // The same rebuild drops an app window's approval whose device this pairing just replaced
        // (IST-86-4): the window attaches again under the new one.
        enrollment::rebuild_registry(storage.conn(), browsers)?;
    }

    Ok(Paired {
        deployment_id,
        device_id,
        browser_key_id: view.browser_key_id,
        additional_browser,
        record_scope,
        account_user_id,
        mcp_configured,
    })
}

// ---------------------------------------------------------------------------
// An app window's enrolment (IST-86-4)
// ---------------------------------------------------------------------------

/// What an app window's enrolment carries from the proposal to the collection.
#[derive(Debug, Clone)]
pub struct WindowProposal {
    pub deployment_id: String,
    pub view: PairingView,
    /// What the page finalises with. Handed back over IPC, never through the server.
    pub device_key_id: String,
    confirm_code: String,
}

/// What a finished app-window enrolment registered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowEnrolled {
    pub deployment_id: String,
    pub device_id: String,
    pub account_user_id: String,
    pub mcp_configured: bool,
}

/// Proposes this computer for a pairing an app window started (IST-86-4, review §4.1 step 3).
///
/// [`handle_pair_link`]'s proposal without its windows. The pairing id did not travel through a
/// deep link — the page that enrolled it handed it over IPC together with its public key — and the
/// server cannot have substituted a key on the way, because both keys move inside this process. So
/// there is no code to compare and nothing to ask: what has to hold is that the pairing the server
/// describes is the one the page described, on the window's own server, and that is checked here.
/// The caller has already decided the window may connect (`shell::agent_window`).
///
/// Blocking, like the rest of this module.
pub fn propose_for_window(
    ctx: &dyn RuntimeContext,
    api: &dyn PairingApi,
    deployment_id: &str,
    pairing_id: &str,
    browser_key_id: &str,
    browser_public_key: &PublicJwk,
    loopback_port: Option<u16>,
) -> Result<WindowProposal, PairingError> {
    let port = loopback_port.ok_or(PairingError::NoLoopback)?;
    if !is_id(pairing_id, "pair") {
        return Err(PairingError::BadLink);
    }
    let view = api.get_pairing(deployment_id, pairing_id)?;
    let link = PairLink {
        pairing_id: pairing_id.to_string(),
        deployment: deployment_id.to_string(),
    };
    check_pairing(&view, &link, deployment_id, ctx.now_ms())?;

    // The page's key, not the server's word for it.
    let offered = jwk_to_public(browser_public_key).map_err(|_| PairingError::MalformedBrowserKey)?;
    let listed =
        jwk_to_public(&view.browser_public_key).map_err(|_| PairingError::MalformedBrowserKey)?;
    if view.browser_key_id != browser_key_id || offered != listed {
        return Err(PairingError::KeySubstituted);
    }

    let identity = DeviceIdentity::load_or_create(ctx.secrets())?;
    let confirm_code = identity
        .sas_code(deployment_id, &view.pairing_id, &listed)
        .map_err(CryptoError::Wire)?;
    let signature = identity.sign_enrollment(
        deployment_id,
        &view.pairing_id,
        &confirm_code,
        &view.browser_key_id,
        &listed,
    )?;
    let request = ProposeRequest {
        device_public_key: identity.public_jwk(),
        device_name: device_name_of(ctx, &view),
        loopback_port: port,
        protocol_versions: PROTOCOL_VERSIONS.to_vec(),
        device_signature: STANDARD.encode(signature),
    };
    let proposed = api.propose(deployment_id, &view.pairing_id, &request)?;
    let device_key_id = proposed
        .device_key_id
        .filter(|id| !id.trim().is_empty())
        .unwrap_or_else(|| identity.device_key_id());
    Ok(WindowProposal {
        deployment_id: deployment_id.to_string(),
        view,
        device_key_id,
        confirm_code,
    })
}

/// Collects what the page's `finalize` registered, and files it (IST-86-4, review §4.1 step 4).
///
/// The one check that is new is the account. The page is signed in as `expected_account` — the
/// server said so when asked with the window's own token — and the registration has to be that
/// account's. A page that handed over another person's pairing id would otherwise make this
/// computer that person's device, running their personal triggers here; so a mismatch revokes the
/// device it just received, with this computer's own signature, and stores nothing.
///
/// Only the `enrollments` row is written (`enrollment::record_device`): the window's key is approved
/// in memory by the caller, for as long as its document lives.
pub fn collect_for_window(
    ctx: &dyn RuntimeContext,
    api: &dyn PairingApi,
    disconnect: &dyn super::disconnect::DisconnectApi,
    proposal: &WindowProposal,
    expected_account: &str,
) -> Result<WindowEnrolled, PairingError> {
    let deployment_id = proposal.deployment_id.as_str();
    let view = &proposal.view;
    let identity = DeviceIdentity::load_or_create(ctx.secrets())?;
    let approved = wait_for_result(ctx, api, deployment_id, &identity, view, &proposal.device_key_id)?;
    ensure_displayed_key(&identity, deployment_id, view, &proposal.confirm_code, &approved)?;

    let device_id = approved
        .device_id
        .clone()
        .ok_or(PairingError::Server { status: 500 })?;
    let account_user_id = approved.user_id.clone().unwrap_or_default();
    let org_id = approved.org_id.clone().or_else(|| view.org_id.clone());

    // The connection may have been ended while this was waiting for the page's finalize: what was
    // just issued goes back, the same way a registration for the wrong account does.
    let ended = !crate::runtime::deployments::auto_connect(ctx, deployment_id).unwrap_or(false);
    if account_user_id != expected_account || ended {
        let path = super::disconnect::revoke_path(&device_id);
        let ts_ms = i64::try_from(ctx.now_ms()).unwrap_or(i64::MAX);
        match super::lease::device_auth_header(
            &identity,
            deployment_id,
            &device_id,
            ts_ms,
            "DELETE",
            &path,
            &[],
        ) {
            Ok(authorization) => {
                let request = super::disconnect::RevokeRequest {
                    deployment_id: deployment_id.to_string(),
                    device_id: device_id.clone(),
                    org_id: org_id.clone().unwrap_or_default(),
                    authorization,
                };
                match tauri::async_runtime::block_on(disconnect.revoke_device(request)) {
                    Ok(true) => {}
                    Ok(false) => eprintln!("[relay] 다른 계정으로 등록된 기기를 서버가 회수하지 않았습니다"),
                    Err(e) => eprintln!("[relay] 다른 계정으로 등록된 기기를 회수하지 못했습니다: {e}"),
                }
            }
            Err(e) => eprintln!("[relay] 기기 회수 서명을 만들지 못했습니다: {e}"),
        }
        return Err(if ended { PairingError::Denied } else { PairingError::AccountMismatch });
    }

    let mcp_configured = store_agent_token(ctx, deployment_id, &approved)?;
    let record = Enrollment {
        deployment_id: deployment_id.to_string(),
        device_id: device_id.clone(),
        account_user_id: account_user_id.clone(),
        org_ids: org_id.into_iter().collect(),
        browser_key_id: view.browser_key_id.clone(),
        browser_public_jwk: view.browser_public_key.clone(),
        pairing_id: view.pairing_id.clone(),
        at: iso_now(ctx.now_ms()),
    };
    {
        let storage = ctx.storage()?;
        enrollment::record_device(storage.conn(), &record)?;
    }
    Ok(WindowEnrolled {
        deployment_id: deployment_id.to_string(),
        device_id,
        account_user_id,
        mcp_configured,
    })
}

/// The path `GET …/result` is sent to, and therefore the path its signature covers.
fn result_path(pairing_id: &str) -> String {
    format!("/api/agent/devices/pairings/{pairing_id}/result")
}

fn confirm_path(pairing_id: &str) -> String {
    format!("/api/agent/devices/pairings/{pairing_id}/confirm")
}

/// The whole `Authorization` value for one collection attempt:
/// `Relay-Pairing <deviceKeyId>.<tsMs>.<sig>`. Built per attempt, because the timestamp is inside
/// the signature — a captured header stops working within the minute.
fn poll_header(
    identity: &DeviceIdentity,
    deployment_id: &str,
    pairing_id: &str,
    device_key_id: &str,
    now_ms: u64,
) -> Result<String, PairingError> {
    pairing_header(identity, deployment_id, pairing_id, device_key_id, now_ms, "GET", &result_path(pairing_id))
}

/// The same credential for any one call: the signature covers the method and path too, so the
/// header built for the result poll cannot be replayed against the confirmation and back.
fn pairing_header(
    identity: &DeviceIdentity,
    deployment_id: &str,
    pairing_id: &str,
    device_key_id: &str,
    now_ms: u64,
    method: &str,
    path: &str,
) -> Result<String, PairingError> {
    let ts_ms = i64::try_from(now_ms).unwrap_or(i64::MAX);
    let signature =
        identity.sign_pairing_poll(deployment_id, pairing_id, device_key_id, ts_ms, method, path)?;
    Ok(format!(
        "Relay-Pairing {device_key_id}.{ts_ms}.{}",
        crate::crypto::keys::b64(&signature)
    ))
}

/// Polls until the human decides, or until the ticket is gone.
///
/// Four ways out and no fifth: the result this proposal was approved for,
/// [`PairingError::NotChosen`] when a different one was, [`PairingError::AlreadyCollected`] when it
/// was this proposal's but the answer carrying it never arrived, and [`PairingError::Expired`] when
/// nobody confirmed in time. A server refusal (410 once the ticket is genuinely spent) comes back as
/// itself.
fn wait_for_result(
    ctx: &dyn RuntimeContext,
    api: &dyn PairingApi,
    deployment_id: &str,
    identity: &DeviceIdentity,
    view: &PairingView,
    device_key_id: &str,
) -> Result<PairingResult, PairingError> {
    // Compared against the pairing's own expiry rather than counted in attempts: the window the user
    // has is the ticket's, and a clock that jumps must not shorten or lengthen it.
    let deadline = parse_iso_ms(&view.expires_at)
        .map(|ms| ms + RESULT_POLL_GRACE_MS)
        .ok_or(PairingError::Expired)?;
    loop {
        let header = poll_header(
            identity,
            deployment_id,
            &view.pairing_id,
            device_key_id,
            ctx.now_ms(),
        )?;
        let result = api.poll_result(deployment_id, &view.pairing_id, &header)?;
        match result.status.as_str() {
            RESULT_APPROVED => return Ok(result),
            RESULT_DECLINED => return Err(PairingError::NotChosen),
            // RLY-4-12 (N1). The take already succeeded once and its answer was lost on the way
            // here — the server has nothing left to hand over, so asking again for five minutes
            // would burn the pairing rate bucket and then report the wrong reason. Stopped here,
            // with the reason that is true.
            RESULT_COLLECTED => return Err(PairingError::AlreadyCollected),
            // `pending`, and anything a future server invents: keep asking until the ticket is gone
            // rather than guessing what an unknown word meant.
            _ => {}
        }
        // Checked after the attempt, so a confirmation landing on the deadline still counts.
        if ctx.now_ms() >= deadline {
            return Err(PairingError::Expired);
        }
        std::thread::sleep(RESULT_POLL_INTERVAL);
    }
}

/// Files the token the result carried as this app's credential for that server (RLY-4-11).
///
/// It goes exactly where the device-code grant used to go — [`logins::remember_as`], which writes
/// the account's own entry, the one `ctx.account_token` reads (IST-75) — so nothing downstream had
/// to learn about pairing: `runtime::mcp` and `runtime::quickchat` resolve that account's slot.
///
/// It is then offered to [`mcp::adopt`], which files it as the MCP credential **only if** it
/// carries no more than [`mcp::TOKEN_SCOPES`]. The scopes are not taken from the server's word for
/// them: the server does not send them, and a claim would be worth nothing anyway. They are the
/// list this app asked the deployment to mint, and `adopt`'s check is what keeps that assumption
/// from silently widening if the server ever sends something else.
///
/// A server that sent no token is not an error (see [`PairingResult::agent_token`]); a credential
/// store that will not hold one is, because the alternative is a plaintext fallback and design §7.2
/// removed those.
///
/// Blocking: it enters the tokio runtime for the two async storage calls, like the HTTP client
/// above, so `handle_pair_link` must not be called from inside a runtime.
fn store_agent_token(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    approved: &PairingResult,
) -> Result<bool, PairingError> {
    let Some(token) = approved.agent_token.as_deref().filter(|t| !t.trim().is_empty()) else {
        return Ok(false);
    };
    // `remember_as` rather than `remember`: an `itk_` token carries no claims at all, so there is
    // nothing to read an account out of and every login would be that server's anonymous entry —
    // sharing one minted MCP credential between two people. The result is what names the account,
    // and since RLY-4-11 it is the only place the real address arrives (D3).
    let account = approved.user_id.clone().unwrap_or_default();
    let name = approved.user_name.clone().unwrap_or_default();
    let email = approved.user_email.clone().unwrap_or_default();
    let scopes: Vec<String> = mcp::TOKEN_SCOPES.iter().map(|s| s.to_string()).collect();
    tauri::async_runtime::block_on(async move {
        logins::remember_as(ctx, deployment_id, token, account.clone(), name, email)
            .await
            .map_err(|e| PairingError::SecretStore(e.message()))?;
        mcp::adopt(ctx, deployment_id, &account, token, &scopes, None)
            .await
            .map_err(|e| PairingError::SecretStore(e.message()))
    })
}

/// The one function that decides whether the key about to be stored is the key the user approved
/// (RLY-4-4, C3).
///
/// Two things are checked, and both are "if the server said something, it has to be the same thing":
///
///  - the `browserKeyId` echoed by the result, because `approved_browsers` is keyed on it and a row
///    written under another id would answer for a key nobody compared;
///  - the `browserPublicKey` echoed by the result, by re-deriving the code from it. Comparing the
///    *code* rather than the JWK is deliberate — it is the value the user actually looked at, so a
///    future change to the JWK's spelling (coordinate padding, field order) cannot make this check
///    quietly pass on a key that would have shown a different number.
///
/// Separate from the flow so that the rule can be tested without a dialog, and so there is exactly
/// one place that decides it.
fn ensure_displayed_key(
    identity: &DeviceIdentity,
    deployment_id: &str,
    view: &PairingView,
    shown_code: &str,
    approved: &PairingResult,
) -> Result<(), PairingError> {
    if let Some(echoed) = &approved.browser_key_id {
        if echoed != &view.browser_key_id {
            return Err(PairingError::KeySubstituted);
        }
    }
    if let Some(echoed) = &approved.browser_public_key {
        let public = jwk_to_public(echoed).map_err(|_| PairingError::MalformedBrowserKey)?;
        let code = identity
            .sas_code(deployment_id, &view.pairing_id, &public)
            .map_err(CryptoError::Wire)?;
        if code != shown_code {
            return Err(PairingError::KeySubstituted);
        }
    }
    Ok(())
}

/// Step 2 — the server is registered, or the user accepts it here.
fn ensure_known_server(
    ctx: &dyn RuntimeContext,
    registrar: &dyn DeploymentRegistrar,
    deployment_id: &str,
) -> Result<(), PairingError> {
    // The lock is taken and dropped around each database access: a native dialog can be on screen
    // for minutes, and holding the storage mutex across it would stop the whole app.
    let known = {
        let storage = ctx.storage()?;
        enrollment::is_registered(storage.conn(), deployment_id)?
    };
    if known {
        return Ok(());
    }

    // Design §6 step 2: "앱이 새 서버를 접속할 때는 정확한 주소를 네이티브에서 확인한다". The page
    // that opened the link is served by this very server, so it must not be able to add it.
    match ctx.ui().confirm(confirm::new_server(deployment_id)) {
        NativeDecision::Approved => {}
        NativeDecision::Denied => return Err(PairingError::Denied),
        NativeDecision::Unavailable => return Err(PairingError::ConfirmUnavailable),
    }

    registrar.register(ctx, deployment_id)
}

/// Step 4 — what the server said has to be about the pairing that was asked for, on the server the
/// link named, and still live.
/// What this computer calls itself, for the server's device list and the browser's picker.
///
/// Three sources in order, and the order is the whole point: the name set in this app's settings
/// window, then whatever the server already had for this pairing, then a constant. Only the first
/// is about *this machine* — the second is the browser's own label, which is a reasonable last
/// resort and a poor first choice.
fn device_name_of(ctx: &dyn RuntimeContext, view: &PairingView) -> String {
    let own = crate::commands_settings::read_device_name(ctx);
    if !own.trim().is_empty() {
        return own.trim().to_string();
    }
    view.device_name
        .clone()
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| DEFAULT_DEVICE_NAME.to_string())
}

fn check_pairing(
    view: &PairingView,
    link: &PairLink,
    deployment_id: &str,
    now_ms: u64,
) -> Result<(), PairingError> {
    if view.pairing_id != link.pairing_id {
        return Err(PairingError::DeploymentMismatch);
    }
    if let Some(origin) = &view.deployment_origin {
        if !same_deployment(origin, deployment_id) {
            return Err(PairingError::DeploymentMismatch);
        }
    }
    // An unparseable timestamp is treated as expired. The alternative — ignoring it — would make a
    // malformed field the way around the one-time rule.
    let expires_at_ms = parse_iso_ms(&view.expires_at).ok_or(PairingError::Expired)?;
    if expires_at_ms <= now_ms {
        return Err(PairingError::Expired);
    }
    Ok(())
}

fn parse_iso_ms(text: &str) -> Option<u64> {
    let parsed = chrono::DateTime::parse_from_rfc3339(text.trim()).ok()?;
    u64::try_from(parsed.timestamp_millis()).ok()
}

fn iso_now(now_ms: u64) -> String {
    chrono::DateTime::from_timestamp_millis(now_ms as i64)
        .unwrap_or_else(chrono::Utc::now)
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

// ---------------------------------------------------------------------------
// The real API
// ---------------------------------------------------------------------------

/// [`PairingApi`] over HTTP against the deployment server.
///
/// The base is the `deploymentId` itself — the web origin the server declares — with the tracker's
/// API under `/api`, which is the same assumption `runtime::mcp` makes. `http` is only followed to
/// loopback: neither request carries a credential going out, but `approve` comes *back* carrying
/// one, and a token returned over plaintext to a machine on the network is the same leak.
pub struct HttpPairingApi;

impl HttpPairingApi {
    /// `pub(crate)` for `transport::remote` (RLY-2-11), which sends a signed heartbeat to the same
    /// servers and must follow the same rule about where this app may talk. One spelling of it.
    pub(crate) fn base(deployment_id: &str) -> Result<String, PairingError> {
        let trimmed = deployment_id.trim().trim_end_matches('/');
        let url = url::Url::parse(trimmed).map_err(|_| PairingError::BadLink)?;
        match url.scheme() {
            "https" => {}
            "http" => {
                let host = url.host_str().unwrap_or_default();
                if !matches!(host, "localhost" | "127.0.0.1" | "::1" | "[::1]") {
                    return Err(PairingError::BadLink);
                }
            }
            _ => return Err(PairingError::BadLink),
        }
        Ok(trimmed.to_string())
    }
}

impl PairingApi for HttpPairingApi {
    fn get_pairing(
        &self,
        deployment_id: &str,
        pairing_id: &str,
    ) -> Result<PairingView, PairingError> {
        let base = Self::base(deployment_id)?;
        let url = format!("{base}/api/agent/devices/pairings/{pairing_id}");
        tauri::async_runtime::block_on(async move {
            // No `Authorization`, and no `X-Org-Id` either (RLY-4-10): the server resolves both the
            // org and the account from the pairing record, so there is nothing here for a caller to
            // name and nothing for one to get wrong.
            let response = crate::http::client()
                .get(url)
                .send()
                .await
                .map_err(|e| PairingError::Transport(e.to_string()))?;
            envelope(response).await
        })
    }

    fn propose(
        &self,
        deployment_id: &str,
        pairing_id: &str,
        request: &ProposeRequest,
    ) -> Result<ProposeResponse, PairingError> {
        let base = Self::base(deployment_id)?;
        let url = format!("{base}/api/agent/devices/pairings/{pairing_id}/proposals");
        let body = request.clone();
        tauri::async_runtime::block_on(async move {
            let response = crate::http::client()
                .post(url)
                .json(&body)
                .send()
                .await
                .map_err(|e| PairingError::Transport(e.to_string()))?;
            envelope(response).await
        })
    }

    fn poll_result(
        &self,
        deployment_id: &str,
        pairing_id: &str,
        authorization: &str,
    ) -> Result<PairingResult, PairingError> {
        let base = Self::base(deployment_id)?;
        let url = format!("{base}{}", result_path(pairing_id));
        let authorization = authorization.to_string();
        tauri::async_runtime::block_on(async move {
            // The one request in this module that carries an `Authorization` header, and it is not
            // an account credential: a signature by the key this app proposed, over this pairing,
            // this method and this path, valid for a minute.
            let response = crate::http::client()
                .get(url)
                .header(reqwest::header::AUTHORIZATION, authorization)
                .send()
                .await
                .map_err(|e| PairingError::Transport(e.to_string()))?;
            envelope(response).await
        })
    }

    fn confirm_proposal(
        &self,
        deployment_id: &str,
        pairing_id: &str,
        authorization: &str,
    ) -> Result<(), PairingError> {
        let base = Self::base(deployment_id)?;
        let url = format!("{base}{}", confirm_path(pairing_id));
        let authorization = authorization.to_string();
        tauri::async_runtime::block_on(async move {
            let response = crate::http::client()
                .post(url)
                .header(reqwest::header::AUTHORIZATION, authorization)
                .send()
                .await
                .map_err(|e| PairingError::Transport(e.to_string()))?;
            envelope::<serde_json::Value>(response).await.map(|_| ())
        })
    }
}

/// Unwraps the tracker's `{ success, data, error }` envelope.
async fn envelope<T: serde::de::DeserializeOwned>(
    response: reqwest::Response,
) -> Result<T, PairingError> {
    let status = response.status().as_u16();
    if !response.status().is_success() {
        return Err(PairingError::Server { status });
    }
    let body: serde_json::Value = response
        .json()
        .await
        .map_err(|e| PairingError::Transport(e.to_string()))?;
    let data = body.get("data").cloned().unwrap_or(serde_json::Value::Null);
    serde_json::from_value(data).map_err(|e| PairingError::Transport(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::keys::{jwk_to_public, public_to_jwk};
    use crate::runtime::test_ctx::InMemoryRuntimeContext;
    use crate::runtime::NativeConfirmKind;
    use p256::ecdsa::{SigningKey, VerifyingKey};
    use p256::SecretKey;
    use rand_core::OsRng;
    use std::sync::Mutex;

    const DEPLOYMENT_A: &str = "https://issue.example-a.test";
    const DEPLOYMENT_B: &str = "https://issue.example-b.test";
    const PAIRING_ID: &str = "pair_eBDSuDrJ2V6vMAmsykyHJg";
    const BROWSER_KEY_ID: &str = "brw_19CAqY3_VUp3r-nz-R9mxA";
    const DEVICE_ID: &str = "dev_5BsJZSPshSbKBs11uZRzuQ";
    const PORT: u16 = 27411;

    fn browser_jwk() -> PublicJwk {
        public_to_jwk(&p256::PublicKey::from(
            SigningKey::from(&SecretKey::random(&mut OsRng)).verifying_key(),
        ))
    }

    fn view(now_ms: u64) -> PairingView {
        PairingView {
            pairing_id: PAIRING_ID.into(),
            browser_key_id: BROWSER_KEY_ID.into(),
            browser_public_key: browser_jwk(),
            expires_at: iso_now(now_ms + 5 * 60 * 1000),
            deployment_origin: Some(DEPLOYMENT_A.into()),
            org_id: Some("org_a".into()),
            user_name: Some("Alice".into()),
            // Masked, as RLY-4-11 (D3) sends it on the unauthenticated read.
            user_email: Some("al***@example.test".into()),
            device_name: Some("Chrome · macOS".into()),
        }
    }

    fn link(deployment: &str) -> String {
        format!(
            "sitk://pair?pairingId={PAIRING_ID}&deployment={}",
            url::form_urlencoded::byte_serialize(deployment.as_bytes()).collect::<String>()
        )
    }

    /// The three HTTP calls, answered from memory and recorded.
    struct FakeApi {
        view: Mutex<Result<PairingView, u16>>,
        proposals: Mutex<Vec<(String, ProposeRequest)>>,
        fetches: Mutex<Vec<String>>,
        /// Every `Authorization` header `poll_result` was called with, so a test can check that the
        /// collection credential is a signature by the proposed key over this pairing (RLY-4-11).
        polls: Mutex<Vec<String>>,
        /// Every `Authorization` header `confirm_proposal` was called with (RLY-5-23), so a test can
        /// check the app told the server before it started waiting.
        confirms: Mutex<Vec<String>>,
        /// Stands in for a server without the route.
        confirm_fails: Mutex<bool>,
        /// What the result echoes back, for the substitution cases (RLY-4-4, C3). `None` on either
        /// field means "echo the pairing's own value", which is what an honest server does.
        echo_key_id: Mutex<Option<String>>,
        echo_public_key: Mutex<Option<PublicJwk>>,
        /// The credential the result hands back. `None` stands in for a deployment older than
        /// RLY-4-10, which is a pairing that completes with no issue tools.
        agent_token: Mutex<Option<String>>,
        /// What `poll_result` answers, in order; the last entry repeats. This is how "the human has
        /// not decided yet" and "somebody else's proposal was chosen" are expressed.
        statuses: Mutex<Vec<String>>,
    }

    /// What the server mints, in the tests. Its shape is the real one's — `itk_<id>_<secret>` —
    /// because `logins::account_of` and `mcp` both care that it is not a JWT.
    const AGENT_TOKEN: &str = "itk_a1b2c3d4e5f6_secret";

    impl FakeApi {
        fn new(view: PairingView) -> FakeApi {
            FakeApi {
                view: Mutex::new(Ok(view)),
                proposals: Mutex::new(Vec::new()),
                fetches: Mutex::new(Vec::new()),
                polls: Mutex::new(Vec::new()),
                confirms: Mutex::new(Vec::new()),
                confirm_fails: Mutex::new(false),
                echo_key_id: Mutex::new(None),
                echo_public_key: Mutex::new(None),
                agent_token: Mutex::new(Some(AGENT_TOKEN.to_string())),
                statuses: Mutex::new(vec![RESULT_APPROVED.to_string()]),
            }
        }

        fn refusing(status: u16) -> FakeApi {
            let api = FakeApi::new(view(0));
            *api.view.lock().expect("lock") = Err(status);
            api
        }

        /// Makes the server answer the result with a different browser key than the one whose SAS
        /// the user just compared.
        fn substituting(view: PairingView, key_id: Option<&str>, public: Option<PublicJwk>) -> FakeApi {
            let api = FakeApi::new(view);
            *api.echo_key_id.lock().expect("lock") = key_id.map(str::to_string);
            *api.echo_public_key.lock().expect("lock") = public;
            api
        }

        /// What `poll_result` answers on each call; the last entry repeats for ever.
        fn answering(view: PairingView, statuses: &[&str]) -> FakeApi {
            let api = FakeApi::new(view);
            *api.statuses.lock().expect("lock") =
                statuses.iter().map(|s| (*s).to_string()).collect();
            api
        }

        fn proposals(&self) -> Vec<(String, ProposeRequest)> {
            self.proposals.lock().expect("lock").clone()
        }

        fn fetched(&self) -> Vec<String> {
            self.fetches.lock().expect("lock").clone()
        }

        fn polled(&self) -> Vec<String> {
            self.polls.lock().expect("lock").clone()
        }

        fn refuse_confirm(&self) {
            *self.confirm_fails.lock().expect("lock") = true;
        }

        fn confirmed(&self) -> Vec<String> {
            self.confirms.lock().expect("lock").clone()
        }
    }

    impl PairingApi for FakeApi {
        fn confirm_proposal(
            &self,
            _deployment_id: &str,
            _pairing_id: &str,
            authorization: &str,
        ) -> Result<(), PairingError> {
            self.confirms.lock().expect("lock").push(authorization.to_string());
            if *self.confirm_fails.lock().expect("lock") {
                return Err(PairingError::Server { status: 404 });
            }
            Ok(())
        }

        fn get_pairing(
            &self,
            deployment_id: &str,
            pairing_id: &str,
        ) -> Result<PairingView, PairingError> {
            self.fetches
                .lock()
                .expect("lock")
                .push(format!("{deployment_id}|{pairing_id}"));
            self.view
                .lock()
                .expect("lock")
                .as_ref()
                .map(Clone::clone)
                .map_err(|status| PairingError::Server { status: *status })
        }

        fn propose(
            &self,
            deployment_id: &str,
            _pairing_id: &str,
            request: &ProposeRequest,
        ) -> Result<ProposeResponse, PairingError> {
            self.proposals
                .lock()
                .expect("lock")
                .push((deployment_id.to_string(), request.clone()));
            // Nothing else: the real route files a row and answers with the name it filed it under.
            Ok(ProposeResponse {
                device_key_id: Some(device_key_id_of(&request.device_public_key)),
            })
        }

        fn poll_result(
            &self,
            _deployment_id: &str,
            _pairing_id: &str,
            authorization: &str,
        ) -> Result<PairingResult, PairingError> {
            self.polls
                .lock()
                .expect("lock")
                .push(authorization.to_string());
            let mut statuses = self.statuses.lock().expect("lock");
            let status = if statuses.len() > 1 {
                statuses.remove(0)
            } else {
                statuses.first().cloned().unwrap_or_default()
            };
            if status != RESULT_APPROVED {
                return Ok(PairingResult {
                    status,
                    ..PairingResult::default()
                });
            }
            Ok(PairingResult {
                status,
                device_id: Some(DEVICE_ID.to_string()),
                org_id: Some("org_a".to_string()),
                user_id: Some("u_alice".to_string()),
                user_name: Some("Alice".to_string()),
                user_email: Some("alice@example.test".to_string()),
                browser_key_id: Some(
                    self.echo_key_id
                        .lock()
                        .expect("lock")
                        .clone()
                        .unwrap_or_else(|| BROWSER_KEY_ID.to_string()),
                ),
                browser_public_key: self.echo_public_key.lock().expect("lock").clone(),
                agent_token: self.agent_token.lock().expect("lock").clone(),
            })
        }
    }

    /// The same name the server files a proposal under, computed the same way on both sides.
    fn device_key_id_of(jwk: &PublicJwk) -> String {
        crate::crypto::device_identity::device_key_id(&jwk_to_public(jwk).expect("p256"))
    }

    /// Stands in for `runtime::deployments::add_deployment`, which fetches the server's manifest.
    /// What the flow is being tested on is *when* a server is added, not how it is validated —
    /// that is `runtime::deployments`' own test.
    #[derive(Default)]
    struct FakeRegistrar {
        registered: Mutex<Vec<String>>,
    }

    impl DeploymentRegistrar for FakeRegistrar {
        fn register(
            &self,
            ctx: &dyn RuntimeContext,
            deployment_id: &str,
        ) -> Result<(), PairingError> {
            self.registered
                .lock()
                .expect("lock")
                .push(deployment_id.to_string());
            let storage = ctx.storage()?;
            enrollment::ensure_deployment(storage.conn(), deployment_id, "2026-09-12T00:00:00.000Z")?;
            Ok(())
        }
    }


    // ── An app window's enrolment (IST-86-4) ───────────────────────────────────────────────────

    /// Records the signed revocations a mismatched collection sends.
    #[derive(Default)]
    struct FakeDisconnect {
        revoked: Mutex<Vec<super::super::disconnect::RevokeRequest>>,
    }

    impl super::super::disconnect::DisconnectApi for FakeDisconnect {
        fn revoke_device<'a>(
            &'a self,
            request: super::super::disconnect::RevokeRequest,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<bool, String>> + Send + 'a>>
        {
            self.revoked.lock().expect("lock").push(request);
            Box::pin(async { Ok(true) })
        }
    }

    fn window_propose(
        ctx: &InMemoryRuntimeContext,
        api: &FakeApi,
        view: &PairingView,
    ) -> Result<WindowProposal, PairingError> {
        propose_for_window(
            ctx,
            api,
            DEPLOYMENT_A,
            PAIRING_ID,
            BROWSER_KEY_ID,
            &view.browser_public_key,
            Some(PORT),
        )
    }

    #[test]
    fn a_window_enrolment_asks_nothing_and_registers_the_device_alone() {
        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment(DEPLOYMENT_A);
        let view = view(ctx.now_ms());
        let api = FakeApi::new(view.clone());
        let disconnect = FakeDisconnect::default();

        let proposal = window_propose(&ctx, &api, &view).expect("propose");
        assert_eq!(api.proposals().len(), 1);
        assert_eq!(proposal.device_key_id, device_key_id_of(&api.proposals()[0].1.device_public_key));

        let enrolled = collect_for_window(&ctx, &api, &disconnect, &proposal, "u_alice").expect("collect");
        assert_eq!(enrolled.device_id, DEVICE_ID);
        assert_eq!(enrolled.account_user_id, "u_alice");
        assert!(enrolled.mcp_configured);
        assert!(ctx.ui_script().requests().is_empty(), "no native window for an app window");
        assert!(disconnect.revoked.lock().expect("lock").is_empty());

        let storage = ctx.storage().expect("storage");
        let devices = enrollment::load_enrollments(storage.conn()).expect("enrollments");
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].device_id, DEVICE_ID);
        assert!(
            enrollment::load_approved_browsers(storage.conn()).expect("browsers").is_empty(),
            "a window's key is never a stored approval"
        );
    }

    #[test]
    fn a_window_enrolment_refuses_a_pairing_listing_another_browser_key() {
        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment(DEPLOYMENT_A);
        let view = view(ctx.now_ms());
        let api = FakeApi::new(view.clone());
        // The page's own key is not the one the server holds for this pairing.
        let other = browser_jwk();
        let refused = propose_for_window(&ctx, &api, DEPLOYMENT_A, PAIRING_ID, BROWSER_KEY_ID, &other, Some(PORT));
        assert!(matches!(refused, Err(PairingError::KeySubstituted)), "{refused:?}");
        let refused = propose_for_window(
            &ctx, &api, DEPLOYMENT_A, PAIRING_ID, "brw_AAAAAAAAAAAAAAAAAAAAAA", &view.browser_public_key, Some(PORT),
        );
        assert!(matches!(refused, Err(PairingError::KeySubstituted)), "{refused:?}");
        let refused = propose_for_window(
            &ctx, &api, DEPLOYMENT_B, PAIRING_ID, BROWSER_KEY_ID, &view.browser_public_key, Some(PORT),
        );
        assert!(matches!(refused, Err(PairingError::DeploymentMismatch)), "{refused:?}");
        assert!(api.proposals().is_empty(), "nothing proposed");
    }

    #[test]
    fn a_window_enrolment_for_another_account_is_revoked_and_stores_nothing() {
        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment(DEPLOYMENT_A);
        let view = view(ctx.now_ms());
        let api = FakeApi::new(view.clone());
        let disconnect = FakeDisconnect::default();
        let proposal = window_propose(&ctx, &api, &view).expect("propose");

        let refused = collect_for_window(&ctx, &api, &disconnect, &proposal, "u_bob");
        assert!(matches!(refused, Err(PairingError::AccountMismatch)), "{refused:?}");
        let revoked = disconnect.revoked.lock().expect("lock").clone();
        assert_eq!(revoked.len(), 1);
        assert_eq!(revoked[0].device_id, DEVICE_ID);
        assert!(revoked[0].authorization.starts_with(&format!("Relay-Device {DEVICE_ID}.")));

        let storage = ctx.storage().expect("storage");
        assert!(enrollment::load_enrollments(storage.conn()).expect("enrollments").is_empty());
    }

    #[test]
    fn a_window_enrolment_ended_while_it_waited_gives_the_device_back() {
        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment(DEPLOYMENT_A);
        let view = view(ctx.now_ms());
        let api = FakeApi::new(view.clone());
        let disconnect = FakeDisconnect::default();
        let proposal = window_propose(&ctx, &api, &view).expect("propose");

        crate::runtime::deployments::set_auto_connect(&ctx, DEPLOYMENT_A, false).unwrap();

        let refused = collect_for_window(&ctx, &api, &disconnect, &proposal, "u_alice");
        assert!(matches!(refused, Err(PairingError::Denied)), "{refused:?}");
        assert_eq!(disconnect.revoked.lock().expect("lock").len(), 1);
        let storage = ctx.storage().expect("storage");
        assert!(enrollment::load_enrollments(storage.conn()).expect("enrollments").is_empty());
    }

    #[test]
    fn a_window_enrolment_reports_not_chosen_and_expiry_as_themselves() {
        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment(DEPLOYMENT_A);
        let view = view(ctx.now_ms());
        let api = FakeApi::answering(view.clone(), &[RESULT_DECLINED]);
        let disconnect = FakeDisconnect::default();
        let proposal = window_propose(&ctx, &api, &view).expect("propose");
        let refused = collect_for_window(&ctx, &api, &disconnect, &proposal, "u_alice");
        assert!(matches!(refused, Err(PairingError::NotChosen)), "{refused:?}");

        let mut expired = view.clone();
        expired.expires_at = iso_now(ctx.now_ms().saturating_sub(1));
        let api = FakeApi::new(expired.clone());
        let refused = window_propose(&ctx, &api, &expired);
        assert!(matches!(refused, Err(PairingError::Expired)), "{refused:?}");
    }

    // ── The link ───────────────────────────────────────────────────────────────────────────────

    #[test]
    fn a_pair_link_carries_the_pairing_id_and_the_server_and_nothing_else() {
        let parsed = parse_pair_link(&link(DEPLOYMENT_A)).expect("parse");
        assert_eq!(parsed.pairing_id, PAIRING_ID);
        assert_eq!(parsed.deployment, DEPLOYMENT_A);

        // Both spellings of a custom-scheme link, and an unknown extra parameter is ignored rather
        // than refused.
        assert!(parse_pair_link(&format!(
            "sitk:///pair?deployment=https%3A%2F%2Fa.test&pairingId={PAIRING_ID}&x=1"
        ))
        .is_some());
        assert!(parse_pair_link(&format!("sitk://PAIR?pairingId={PAIRING_ID}&deployment=https%3A%2F%2Fa.test")).is_some());

        for bad in [
            "sitk://pair",
            "sitk://pair?deployment=https%3A%2F%2Fa.test",
            &format!("sitk://pair?pairingId={PAIRING_ID}"),
            // Right length, wrong prefix: a `deviceId` in the `pairingId` slot is refused at the
            // parse step (desktop/protocol/README.md §1).
            "sitk://pair?pairingId=dev_19CAqY3_VUp3r-nz-R9mxA&deployment=https%3A%2F%2Fa.test",
            &format!("sitk://open?pairingId={PAIRING_ID}&deployment=https%3A%2F%2Fa.test"),
            &format!("sitk-relay://pair?pairingId={PAIRING_ID}&deployment=https%3A%2F%2Fa.test"),
        ] {
            assert!(parse_pair_link(bad).is_none(), "{bad} was accepted");
        }
    }

    // ── The happy path ─────────────────────────────────────────────────────────────────────────

    #[test]
    fn approving_registers_the_device_the_browser_and_rebuilds_the_registry() {
        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment(DEPLOYMENT_A);
        let view = view(ctx.now_ms());
        let api = FakeApi::new(view.clone());
        let browsers = ApprovedBrowsers::new();
        let registrar = FakeRegistrar::default();
        ctx.ui_script().push_decision(NativeDecision::Approved);

        let paired = handle_pair_link(&ctx, &api, &registrar, &browsers, Some(PORT), &link(DEPLOYMENT_A))
            .expect("pair");

        assert_eq!(paired.deployment_id, DEPLOYMENT_A);
        assert_eq!(paired.device_id, DEVICE_ID);
        assert_eq!(paired.browser_key_id, BROWSER_KEY_ID);

        // The window the user answered was the pairing one, carrying the code this app **derived**
        // from both public keys rather than one the server chose (RLY-4-4, C3).
        let identity = DeviceIdentity::load_or_create(ctx.secret_store()).expect("identity");
        let browser_public = jwk_to_public(&view.browser_public_key).expect("jwk");
        let expected_code = identity
            .sas_code(DEPLOYMENT_A, PAIRING_ID, &browser_public)
            .expect("code");
        let asked = ctx.ui_script().requests();
        assert_eq!(asked.len(), 1, "a registered server is not asked about again");
        assert_eq!(
            asked[0].kind,
            NativeConfirmKind::BrowserPairing {
                confirm_code: expected_code.clone()
            }
        );
        // Both fingerprints are on the window, which is the other half of condition C3.
        assert!(asked[0]
            .detail
            .contains(&crate::crypto::device_identity::key_fingerprint(&browser_public)));
        assert!(asked[0]
            .detail
            .contains(&crate::crypto::device_identity::key_fingerprint(&identity.public_key())));

        // What was posted: the app's own identity key, the port it really bound, and a signature
        // the server can check against this pairing (RLY-2-3 verifies the same bytes).
        let proposals = api.proposals();
        assert_eq!(proposals.len(), 1);
        let (deployment, request) = &proposals[0];
        assert_eq!(deployment, DEPLOYMENT_A);
        assert_eq!(request.loopback_port, PORT);
        assert_eq!(request.protocol_versions, vec![1]);
        // Nothing named this machine, so the server's hint stands in. What that hint *is* — the
        // browser's own label — is why the test below exists.
        assert_eq!(request.device_name, "Chrome · macOS");

        assert_eq!(request.device_public_key, identity.public_jwk());
        let signature = STANDARD
            .decode(&request.device_signature)
            .expect("base64 signature");
        assert_eq!(signature.len(), 64);
        let payload = crate::crypto::device_identity::enrollment_payload(
            DEPLOYMENT_A,
            PAIRING_ID,
            &expected_code,
            BROWSER_KEY_ID,
            &browser_public,
        )
        .expect("payload");
        ecdsa::signature::Verifier::verify(
            &identity.verifying_key(),
            &payload,
            &p256::ecdsa::Signature::from_slice(&signature).expect("r||s"),
        )
        .expect("the server will verify this signature");

        // The registry now answers for this browser, and it was rebuilt from the rows rather than
        // appended to: the same entry survives the next restart.
        let entry = browsers
            .find(DEPLOYMENT_A, BROWSER_KEY_ID)
            .expect("approved");
        assert_eq!(entry.device_id, DEVICE_ID);
        assert_eq!(entry.pairing_id, PAIRING_ID);
        assert_eq!(
            entry.identity_public,
            VerifyingKey::from(jwk_to_public(&view.browser_public_key).expect("jwk"))
        );

        let storage = ctx.storage().expect("storage");
        let reloaded = enrollment::load_approved_browsers(storage.conn()).expect("reload");
        assert_eq!(reloaded.len(), 1);
    }

    /// RLY-5-47. The name in this app's settings is the one that describes this computer, so it is
    /// the one the server's device list and the browser's target picker get.
    ///
    /// It used to lose to `view.device_name`, which is not a second opinion about the machine at
    /// all — it is `browserLabel()`, sent by the browser when it enrolled. So a device row standing
    /// for a computer was named after the browser that paired with it, and the name the user typed
    /// here never left the app.
    #[test]
    fn the_name_set_in_this_app_is_the_one_the_server_is_given() {
        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment(DEPLOYMENT_A);
        crate::commands_settings::tests_support::write_device_name(&ctx, "작업용 맥북");
        let api = FakeApi::new(view(ctx.now_ms()));
        let browsers = ApprovedBrowsers::new();
        let registrar = FakeRegistrar::default();
        ctx.ui_script().push_decision(NativeDecision::Approved);

        handle_pair_link(&ctx, &api, &registrar, &browsers, Some(PORT), &link(DEPLOYMENT_A))
            .expect("pair");

        let proposals = api.proposals();
        assert_eq!(proposals[0].1.device_name, "작업용 맥북");
    }

    /// RLY-5-23. The person compared the two codes here and said yes; the browser is looking at the
    /// same number and should not have to be asked again. That only works if the app tells the
    /// server, and tells it *before* it settles down to wait for the result.
    #[test]
    fn approving_here_is_reported_so_the_browser_need_not_ask_again() {
        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment(DEPLOYMENT_A);
        let api = FakeApi::new(view(ctx.now_ms()));
        let browsers = ApprovedBrowsers::new();
        let registrar = FakeRegistrar::default();
        ctx.ui_script().push_decision(NativeDecision::Approved);

        handle_pair_link(&ctx, &api, &registrar, &browsers, Some(PORT), &link(DEPLOYMENT_A))
            .expect("paired");

        let confirmed = api.confirmed();
        assert_eq!(confirmed.len(), 1, "told once");
        // The credential is the proposal's own key, signed for this call — not the result poll's
        // header replayed, which the signature's method and path would not match anyway.
        assert!(confirmed[0].starts_with("Relay-Pairing "), "{}", confirmed[0]);
        assert_ne!(confirmed[0], api.polled()[0], "a header of its own");
    }

    /// A server too old to have the route, or a request that fails, must not undo a registration
    /// the user already agreed to — it costs one more click in the browser and nothing else.
    #[test]
    fn a_server_that_cannot_take_the_confirmation_still_pairs() {
        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment(DEPLOYMENT_A);
        let api = FakeApi::new(view(ctx.now_ms()));
        api.refuse_confirm();
        let browsers = ApprovedBrowsers::new();
        let registrar = FakeRegistrar::default();
        ctx.ui_script().push_decision(NativeDecision::Approved);

        let paired = handle_pair_link(&ctx, &api, &registrar, &browsers, Some(PORT), &link(DEPLOYMENT_A));

        assert!(paired.is_ok(), "the pairing stands: {paired:?}");
    }

    // ── Refusals ───────────────────────────────────────────────────────────────────────────────

    /// The proposal now goes out before the window (RLY-5-18), so "posts nothing" is no longer the
    /// guarantee — "settles nothing" is. A proposal creates no device, mints no token and spends no
    /// quota; what a refusal has to stop is this computer *collecting* the credential and recording
    /// the browser, and that is what this asserts.
    ///
    /// The disclosure the old order prevented is bounded by `ensure_known_server`: an address this
    /// user has not already approved cannot be reached at all, so a proposal only ever names this
    /// device to a server the user said yes to.
    #[test]
    fn a_denied_confirmation_collects_nothing_and_stores_nothing() {
        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment(DEPLOYMENT_A);
        let api = FakeApi::new(view(ctx.now_ms()));
        let browsers = ApprovedBrowsers::new();
        let registrar = FakeRegistrar::default();
        ctx.ui_script().push_decision(NativeDecision::Denied);

        let refused = handle_pair_link(&ctx, &api, &registrar, &browsers, Some(PORT), &link(DEPLOYMENT_A));
        assert!(matches!(refused, Err(PairingError::Denied)));

        // The proposal is filed — and that is all it is. Nothing was collected on the strength of
        // it, which is the line a refusal has to hold.
        //
        // Its presence here is also what pins the order: a proposal exists by the time the window
        // is answered, which is the only way the browser can have the code on screen to compare
        // against. Ask first and this is empty.
        assert_eq!(
            api.proposals().len(),
            1,
            "the proposal goes out before the window, so both screens show the code"
        );
        assert!(api.polled().is_empty(), "no credential was collected");
        assert!(browsers.find(DEPLOYMENT_A, BROWSER_KEY_ID).is_none());
        let storage = ctx.storage().expect("storage");
        assert!(enrollment::load_approved_browsers(storage.conn())
            .expect("load")
            .is_empty());

        // And "nobody could be asked" is not an approval either.
        drop(storage);
        ctx.ui_script().push_decision(NativeDecision::Unavailable);
        assert!(matches!(
            handle_pair_link(&ctx, &api, &registrar, &browsers, Some(PORT), &link(DEPLOYMENT_A)),
            Err(PairingError::ConfirmUnavailable)
        ));
        assert!(api.polled().is_empty(), "still nothing collected");
        assert!(browsers.find(DEPLOYMENT_A, BROWSER_KEY_ID).is_none());
    }

    // ── A second browser on an already-paired machine (RLY-4-4, design §7.2) ────────────────────

    #[test]
    fn the_first_browser_is_asked_the_first_pairing_question_and_no_scope_question() {
        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment(DEPLOYMENT_A);
        let api = FakeApi::new(view(ctx.now_ms()));
        let browsers = ApprovedBrowsers::new();
        let registrar = FakeRegistrar::default();
        ctx.ui_script().push_decision(NativeDecision::Approved);

        let paired =
            handle_pair_link(&ctx, &api, &registrar, &browsers, Some(PORT), &link(DEPLOYMENT_A))
                .expect("pair");
        assert!(!paired.additional_browser);
        assert_eq!(paired.record_scope, RecordScope::CurrentGeneration);

        let asked = ctx.ui_script().requests();
        assert_eq!(asked.len(), 1, "a first browser is one question, not two");
        assert!(!asked[0].summary.contains("새 브라우저"));
    }

    #[test]
    fn a_second_browser_gets_the_new_browser_window_listing_the_first_one() {
        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment(DEPLOYMENT_A);
        let browsers = ApprovedBrowsers::new();
        let registrar = FakeRegistrar::default();

        // The first browser.
        let first = FakeApi::new(view(ctx.now_ms()));
        ctx.ui_script().push_decision(NativeDecision::Approved);
        handle_pair_link(&ctx, &first, &registrar, &browsers, Some(PORT), &link(DEPLOYMENT_A))
            .expect("first");

        // The second. Its own key and its own pairing, through the same deep link and the same SAS.
        const SECOND_KEY: &str = "brw_secondbrowser____a";
        let mut second_view = view(ctx.now_ms());
        second_view.browser_key_id = SECOND_KEY.into();
        second_view.browser_public_key = browser_jwk();
        let second = FakeApi::substituting(second_view, Some(SECOND_KEY), None);
        ctx.ui_script().push_decision(NativeDecision::Approved);

        let paired =
            handle_pair_link(&ctx, &second, &registrar, &browsers, Some(PORT), &link(DEPLOYMENT_A))
                .expect("second");
        assert!(paired.additional_browser);
        assert_eq!(paired.browser_key_id, SECOND_KEY);
        // No records are shared yet, so the scope question is not asked and the narrow scope stands.
        assert_eq!(paired.record_scope, RecordScope::CurrentGeneration);

        let asked = ctx.ui_script().requests();
        assert_eq!(asked.len(), 2);
        assert!(asked[1].summary.contains("새 브라우저 승인"));
        assert!(
            asked[1].detail.contains(BROWSER_KEY_ID),
            "the browsers already trusted have to be on the window"
        );

        // Both browsers are approved now — a second approval adds, it does not replace.
        assert!(browsers.find(DEPLOYMENT_A, BROWSER_KEY_ID).is_some());
        assert!(browsers.find(DEPLOYMENT_A, SECOND_KEY).is_some());
    }

    /// RLY-5-79. Re-pairing is ordinary — a pairing mints a new device registration and the browser
    /// doing it is usually one this computer already trusts. Asking "새 브라우저를 추가로
    /// 승인할까요?" then printed the very same `brw_` id under 이미 승인된 브라우저.
    #[test]
    fn the_same_browser_pairing_again_is_not_a_new_browser() {
        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment(DEPLOYMENT_A);
        let browsers = ApprovedBrowsers::new();
        let registrar = FakeRegistrar::default();

        let first = FakeApi::new(view(ctx.now_ms()));
        ctx.ui_script().push_decision(NativeDecision::Approved);
        handle_pair_link(&ctx, &first, &registrar, &browsers, Some(PORT), &link(DEPLOYMENT_A))
            .expect("first");

        // The same browser key, a new pairing ticket — what "이 컴퓨터 연결" does again.
        let again = FakeApi::new(view(ctx.now_ms()));
        ctx.ui_script().push_decision(NativeDecision::Approved);
        let paired =
            handle_pair_link(&ctx, &again, &registrar, &browsers, Some(PORT), &link(DEPLOYMENT_A))
                .expect("again");

        assert!(!paired.additional_browser, "it is the browser that is already here");
        let asked = ctx.ui_script().requests();
        assert_eq!(asked.len(), 2, "one question per pairing");
        assert!(
            !asked[1].summary.contains("새 브라우저"),
            "asked as the browser it is: {}",
            asked[1].summary
        );
        // Whatever the window says, it must not list this browser as one it would be joining.
        assert!(!asked[1].detail.contains("이미 승인된 브라우저"), "{}", asked[1].detail);
    }

    /// The negative control for the one above: a *different* browser still gets the second window,
    /// and the list on it still names the browser it is joining.
    #[test]
    fn a_third_browser_still_sees_the_others_but_never_itself() {
        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment(DEPLOYMENT_A);
        let browsers = ApprovedBrowsers::new();
        let registrar = FakeRegistrar::default();

        let first = FakeApi::new(view(ctx.now_ms()));
        ctx.ui_script().push_decision(NativeDecision::Approved);
        handle_pair_link(&ctx, &first, &registrar, &browsers, Some(PORT), &link(DEPLOYMENT_A))
            .expect("first");

        const SECOND_KEY: &str = "brw_secondbrowser____a";
        let mut second_view = view(ctx.now_ms());
        second_view.browser_key_id = SECOND_KEY.into();
        second_view.browser_public_key = browser_jwk();
        let second = FakeApi::substituting(second_view.clone(), Some(SECOND_KEY), None);
        ctx.ui_script().push_decision(NativeDecision::Approved);
        handle_pair_link(&ctx, &second, &registrar, &browsers, Some(PORT), &link(DEPLOYMENT_A))
            .expect("second");

        // The second browser again: the first is still another browser, so the window stays — but
        // this one is no longer listed as somebody it is joining.
        let again = FakeApi::substituting(second_view, Some(SECOND_KEY), None);
        ctx.ui_script().push_decision(NativeDecision::Approved);
        let paired =
            handle_pair_link(&ctx, &again, &registrar, &browsers, Some(PORT), &link(DEPLOYMENT_A))
                .expect("again");

        assert!(paired.additional_browser, "the first browser is still here");
        let asked = ctx.ui_script().requests();
        let last = asked.last().expect("a question");
        assert!(last.detail.contains(BROWSER_KEY_ID), "the other browser is named");
        assert!(
            !last.detail.contains(&format!("이미 승인된 브라우저 {SECOND_KEY}")),
            "and this one is not: {}",
            last.detail
        );
    }

    #[test]
    fn the_scope_question_only_grants_history_on_an_explicit_yes() {
        for (answer, expected) in [
            (NativeDecision::Approved, RecordScope::AllGenerations),
            (NativeDecision::Denied, RecordScope::CurrentGeneration),
            // Nobody could be asked: the narrow scope, never the broad one.
            (NativeDecision::Unavailable, RecordScope::CurrentGeneration),
        ] {
            let ctx = InMemoryRuntimeContext::new();
            ctx.register_deployment(DEPLOYMENT_A);
            let browsers = ApprovedBrowsers::new();
            let registrar = FakeRegistrar::default();

            let first = FakeApi::new(view(ctx.now_ms()));
            ctx.ui_script().push_decision(NativeDecision::Approved);
            handle_pair_link(&ctx, &first, &registrar, &browsers, Some(PORT), &link(DEPLOYMENT_A))
                .expect("first");

            // One shared conversation, so the scope question has something to be about.
            {
                let storage = ctx.storage().expect("storage");
                crate::storage::records::current_key(
                    &storage,
                    DEPLOYMENT_A,
                    "conv_1",
                    "2026-09-12T00:00:00.000Z",
                )
                .expect("record key");
            }

            const SECOND_KEY: &str = "brw_secondbrowser____a";
            let mut second_view = view(ctx.now_ms());
            second_view.browser_key_id = SECOND_KEY.into();
            second_view.browser_public_key = browser_jwk();
            let second = FakeApi::substituting(second_view, Some(SECOND_KEY), None);
            ctx.ui_script().push_decision(NativeDecision::Approved);
            ctx.ui_script().push_decision(answer);

            let paired = handle_pair_link(
                &ctx,
                &second,
                &registrar,
                &browsers,
                Some(PORT),
                &link(DEPLOYMENT_A),
            )
            .expect("second");
            assert_eq!(paired.record_scope, expected, "answer {answer:?}");
            let asked = ctx.ui_script().requests();
            assert_eq!(asked.len(), 3, "the scope is a window of its own");
            assert!(asked[2].detail.contains("공유 중인 대화  1개"));
        }
    }

    // ── The SAS and key substitution (RLY-4-4, C3) ─────────────────────────────────────────────

    #[test]
    fn a_server_substituted_browser_key_changes_the_code_the_user_would_compare() {
        // The browser derives its code from the key it holds; the app from the key it was handed. A
        // relay that swaps one produces two different numbers, which is the comparison design §7.2
        // asks the user to make.
        let ctx = InMemoryRuntimeContext::new();
        let identity = DeviceIdentity::load_or_create(ctx.secret_store()).expect("identity");
        let real = jwk_to_public(&browser_jwk()).expect("jwk");
        let substituted = jwk_to_public(&browser_jwk()).expect("jwk");

        let shown = identity
            .sas_code(DEPLOYMENT_A, PAIRING_ID, &substituted)
            .expect("code");
        let held_by_the_browser = identity
            .sas_code(DEPLOYMENT_A, PAIRING_ID, &real)
            .expect("code");
        assert_ne!(
            shown, held_by_the_browser,
            "a substituted key must not produce the code the browser shows"
        );
    }

    #[test]
    fn a_browser_key_the_app_did_not_show_a_code_for_is_not_stored() {
        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment(DEPLOYMENT_A);
        let browsers = ApprovedBrowsers::new();
        let registrar = FakeRegistrar::default();

        // The server confirms the approval, but names a *different* browser public key on the way
        // back than the one the confirmation window derived its code from.
        let api = FakeApi::substituting(view(ctx.now_ms()), None, Some(browser_jwk()));
        ctx.ui_script().push_decision(NativeDecision::Approved);

        let refused =
            handle_pair_link(&ctx, &api, &registrar, &browsers, Some(PORT), &link(DEPLOYMENT_A));
        assert!(
            matches!(refused, Err(PairingError::KeySubstituted)),
            "expected KeySubstituted, got {refused:?}"
        );
        assert!(browsers.find(DEPLOYMENT_A, BROWSER_KEY_ID).is_none());
        let storage = ctx.storage().expect("storage");
        assert!(
            enrollment::load_approved_browsers(storage.conn())
                .expect("load")
                .is_empty(),
            "nothing may be written for a key the user did not confirm"
        );
    }

    #[test]
    fn a_browser_key_id_the_app_did_not_show_is_not_stored_either() {
        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment(DEPLOYMENT_A);
        let browsers = ApprovedBrowsers::new();
        let registrar = FakeRegistrar::default();
        // `approved_browsers` is keyed on the id, so an echoed id that is not the one confirmed would
        // write a row answering for a key nobody compared.
        let api = FakeApi::substituting(view(ctx.now_ms()), Some("brw_someone_else_____a"), None);
        ctx.ui_script().push_decision(NativeDecision::Approved);

        assert!(matches!(
            handle_pair_link(&ctx, &api, &registrar, &browsers, Some(PORT), &link(DEPLOYMENT_A)),
            Err(PairingError::KeySubstituted)
        ));
        assert!(browsers.find(DEPLOYMENT_A, BROWSER_KEY_ID).is_none());
    }

    #[test]
    fn a_browser_key_that_is_not_a_p256_point_is_refused_before_the_user_is_asked() {
        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment(DEPLOYMENT_A);
        let mut broken = view(ctx.now_ms());
        broken.browser_public_key.x = "not-a-coordinate".into();
        let api = FakeApi::new(broken);
        let browsers = ApprovedBrowsers::new();
        let registrar = FakeRegistrar::default();
        ctx.ui_script().push_decision(NativeDecision::Approved);

        assert!(matches!(
            handle_pair_link(&ctx, &api, &registrar, &browsers, Some(PORT), &link(DEPLOYMENT_A)),
            Err(PairingError::MalformedBrowserKey)
        ));
        assert!(
            ctx.ui_script().requests().is_empty(),
            "a code that cannot be derived is not a window worth showing"
        );
        assert!(api.proposals().is_empty());
    }

    #[test]
    fn the_displayed_key_guard_accepts_an_honest_echo_and_an_absent_one() {
        let ctx = InMemoryRuntimeContext::new();
        let identity = DeviceIdentity::load_or_create(ctx.secret_store()).expect("identity");
        let view = view(ctx.now_ms());
        let public = jwk_to_public(&view.browser_public_key).expect("jwk");
        let code = identity
            .sas_code(DEPLOYMENT_A, PAIRING_ID, &public)
            .expect("code");

        // An older server that echoes neither field is not a mismatch.
        let silent = PairingResult {
            status: RESULT_APPROVED.into(),
            device_id: Some(DEVICE_ID.into()),
            ..PairingResult::default()
        };
        assert!(ensure_displayed_key(&identity, DEPLOYMENT_A, &view, &code, &silent).is_ok());

        let honest = PairingResult {
            status: RESULT_APPROVED.into(),
            device_id: Some(DEVICE_ID.into()),
            browser_key_id: Some(BROWSER_KEY_ID.into()),
            browser_public_key: Some(view.browser_public_key.clone()),
            ..PairingResult::default()
        };
        assert!(ensure_displayed_key(&identity, DEPLOYMENT_A, &view, &code, &honest).is_ok());

        // The same echo checked against a different code — the case a future refactor that moved the
        // code out from under the guard would produce.
        assert!(matches!(
            ensure_displayed_key(&identity, DEPLOYMENT_A, &view, "000000", &honest),
            Err(PairingError::KeySubstituted)
        ));
    }

    #[test]
    fn a_pairing_for_another_server_is_refused_before_the_user_is_asked() {
        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment(DEPLOYMENT_A);
        ctx.register_deployment(DEPLOYMENT_B);
        // The link says B; the pairing the server hands back belongs to A (D8).
        let api = FakeApi::new(view(ctx.now_ms()));
        let browsers = ApprovedBrowsers::new();
        let registrar = FakeRegistrar::default();
        ctx.ui_script().push_decision(NativeDecision::Approved);

        let refused = handle_pair_link(&ctx, &api, &registrar, &browsers, Some(PORT), &link(DEPLOYMENT_B));
        assert!(matches!(refused, Err(PairingError::DeploymentMismatch)));
        assert!(
            ctx.ui_script().requests().is_empty(),
            "the user is not shown a code for a pairing that is already refused"
        );
        assert!(api.proposals().is_empty());
    }

    #[test]
    fn an_expired_pairing_is_refused() {
        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment(DEPLOYMENT_A);
        let mut expired = view(ctx.now_ms());
        expired.expires_at = iso_now(ctx.now_ms() - 1000);
        let api = FakeApi::new(expired);
        let browsers = ApprovedBrowsers::new();
        let registrar = FakeRegistrar::default();
        ctx.ui_script().push_decision(NativeDecision::Approved);

        assert!(matches!(
            handle_pair_link(&ctx, &api, &registrar, &browsers, Some(PORT), &link(DEPLOYMENT_A)),
            Err(PairingError::Expired)
        ));
        assert!(api.proposals().is_empty());

        // A timestamp that cannot be read is treated the same way rather than ignored.
        let mut malformed = view(ctx.now_ms());
        malformed.expires_at = "soon".into();
        let api = FakeApi::new(malformed);
        assert!(matches!(
            handle_pair_link(&ctx, &api, &registrar, &browsers, Some(PORT), &link(DEPLOYMENT_A)),
            Err(PairingError::Expired)
        ));
    }

    #[test]
    fn a_server_nobody_registered_is_confirmed_first_and_then_added() {
        let ctx = InMemoryRuntimeContext::new();
        let api = FakeApi::new(view(ctx.now_ms()));
        let browsers = ApprovedBrowsers::new();
        let registrar = FakeRegistrar::default();
        // Two windows now: the address, then the code.
        ctx.ui_script().push_decision(NativeDecision::Approved);
        ctx.ui_script().push_decision(NativeDecision::Approved);

        handle_pair_link(&ctx, &api, &registrar, &browsers, Some(PORT), &link(DEPLOYMENT_A)).expect("pair");

        let asked = ctx.ui_script().requests();
        assert_eq!(asked.len(), 2);
        assert_eq!(asked[0].kind, NativeConfirmKind::NewServerAddress);
        assert!(asked[0].detail.contains(DEPLOYMENT_A));
        assert!(matches!(
            asked[1].kind,
            NativeConfirmKind::BrowserPairing { .. }
        ));

        assert_eq!(
            registrar.registered.lock().expect("lock").as_slice(),
            [DEPLOYMENT_A.to_string()],
            "the server joins the list through the one function that checks its manifest"
        );
        let storage = ctx.storage().expect("storage");
        assert!(enrollment::is_registered(storage.conn(), DEPLOYMENT_A).expect("query"));
    }

    #[test]
    fn a_refused_server_address_never_reaches_the_network() {
        let ctx = InMemoryRuntimeContext::new();
        let api = FakeApi::new(view(ctx.now_ms()));
        let browsers = ApprovedBrowsers::new();
        let registrar = FakeRegistrar::default();
        ctx.ui_script().push_decision(NativeDecision::Denied);

        assert!(matches!(
            handle_pair_link(&ctx, &api, &registrar, &browsers, Some(PORT), &link(DEPLOYMENT_A)),
            Err(PairingError::Denied)
        ));
        assert!(
            api.fetched().is_empty(),
            "a page on a server cannot make the app talk to that server"
        );
        assert!(registrar.registered.lock().expect("lock").is_empty());
        let storage = ctx.storage().expect("storage");
        assert!(!enrollment::is_registered(storage.conn(), DEPLOYMENT_A).expect("query"));
    }

    /// RLY-4-10's headline: the whole flow completes with **no credential anywhere** to begin with,
    /// and produces one.
    ///
    /// This test used to be `without_a_login_token_the_answer_is_re_authenticate` — the app refused
    /// to pair until a separate device-code sign-in had put a token in the store, which is the
    /// circularity the ticket removed. Nothing here stores a token first; the store is asserted
    /// empty before the link is handled, and the credential that exists afterwards is the one the
    /// approval handed back.
    #[test]
    fn pairing_needs_no_credential_and_leaves_one_behind() {
        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment(DEPLOYMENT_A);
        let api = FakeApi::new(view(ctx.now_ms()));
        let browsers = ApprovedBrowsers::new();
        let registrar = FakeRegistrar::default();
        ctx.ui_script().push_decision(NativeDecision::Approved);

        assert_eq!(ctx.account_token(DEPLOYMENT_A, "u_alice"), None, "nothing to sign in with");

        let paired = handle_pair_link(&ctx, &api, &registrar, &browsers, Some(PORT), &link(DEPLOYMENT_A))
            .expect("pair");
        assert!(paired.mcp_configured, "the approval's token was adopted");
        assert_eq!(paired.account_user_id, "u_alice");

        // Filed under the account the pairing named, where `ctx.account_token`, `runtime::mcp` and
        // `runtime::quickchat` resolve it without knowing that pairing produced it (IST-75).
        assert_eq!(ctx.account_token(DEPLOYMENT_A, "u_alice").as_deref(), Some(AGENT_TOKEN));
        // And under the account the pairing named, not as that server's anonymous entry — an `itk_`
        // token carries no claims, so `remember` alone would have lost the account.
        assert_eq!(
            crate::runtime::logins::token_of(&ctx, DEPLOYMENT_A, "u_alice").expect("token"),
            Some(AGENT_TOKEN.to_string())
        );
        // Another server sees none of it (D8).
        assert_eq!(ctx.account_token(DEPLOYMENT_B, "u_alice"), None);
    }

    /// RLY-4-11 — the proposal settles nothing, and the collection credential is a fresh signature
    /// by the key that was proposed.
    ///
    /// The defect this replaces (검토 D1) was that the app's *first* call registered the device and
    /// was handed the token, on nothing but possession of the pairing id. Here the same call posts a
    /// proposal, and what turns it into a registration is a separate answer from a human in the
    /// browser, which this app then collects by proving it holds the proposed key.
    #[test]
    fn a_proposal_settles_nothing_and_the_result_is_collected_with_the_proposed_key() {
        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment(DEPLOYMENT_A);
        let identity = DeviceIdentity::load_or_create(ctx.secret_store()).expect("identity");
        let api = FakeApi::new(view(ctx.now_ms()));
        let browsers = ApprovedBrowsers::new();
        let registrar = FakeRegistrar::default();
        ctx.ui_script().push_decision(NativeDecision::Approved);

        handle_pair_link(&ctx, &api, &registrar, &browsers, Some(PORT), &link(DEPLOYMENT_A))
            .expect("pair");

        // One proposal, and the token did not come back with it.
        assert_eq!(api.proposals().len(), 1);

        // The collection credential: `Relay-Pairing <deviceKeyId>.<tsMs>.<sig>`, and the signature
        // has to verify against the proposed key over *this* pairing, method and path. A caller
        // holding the pairing id and nothing else cannot build it.
        let polls = api.polled();
        assert_eq!(polls.len(), 1);
        let raw = polls[0]
            .strip_prefix("Relay-Pairing ")
            .expect("scheme");
        let mut parts = raw.splitn(3, '.');
        let key_id = parts.next().expect("key id");
        let ts_ms: i64 = parts.next().expect("ts").parse().expect("ts is a number");
        let signature = parts.next().expect("signature");
        assert_eq!(key_id, identity.device_key_id());
        // The fingerprint both screens show is the first 8 characters of the same name.
        assert!(
            key_id.starts_with(&format!(
                "dk_{}",
                crate::crypto::device_identity::key_fingerprint(&identity.public_key())
            )),
            "{key_id}"
        );

        let payload = crate::crypto::device_identity::pairpoll_payload(
            DEPLOYMENT_A,
            PAIRING_ID,
            key_id,
            ts_ms,
            "GET",
            &result_path(PAIRING_ID),
        )
        .expect("payload");
        let raw_sig = crate::crypto::keys::unb64(signature).expect("base64");
        let parsed = p256::ecdsa::Signature::from_slice(&raw_sig).expect("signature");
        let verifying = VerifyingKey::from(&identity.public_key());
        ecdsa::signature::Verifier::verify(&verifying, &payload, &parsed).expect("verifies");

        // The same bytes with one field changed do not verify — which is what keeps a captured
        // header from being replayed as a different request or onto another server.
        for wrong in [
            crate::crypto::device_identity::pairpoll_payload(
                DEPLOYMENT_B, PAIRING_ID, key_id, ts_ms, "GET", &result_path(PAIRING_ID)).expect("payload"),
            crate::crypto::device_identity::pairpoll_payload(
                DEPLOYMENT_A, PAIRING_ID, key_id, ts_ms, "POST", &result_path(PAIRING_ID)).expect("payload"),
            crate::crypto::device_identity::pairpoll_payload(
                DEPLOYMENT_A, PAIRING_ID, key_id, ts_ms + 1, "GET", &result_path(PAIRING_ID)).expect("payload"),
        ] {
            assert!(ecdsa::signature::Verifier::verify(&verifying, &wrong, &parsed).is_err());
        }
    }

    /// RLY-4-11 — the human approved somebody else's proposal, which is what a stolen pairing id
    /// ends up being told. Nothing is stored and no credential is filed.
    #[test]
    fn a_proposal_the_human_did_not_choose_registers_nothing() {
        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment(DEPLOYMENT_A);
        let api = FakeApi::answering(view(ctx.now_ms()), &[RESULT_DECLINED]);
        let browsers = ApprovedBrowsers::new();
        let registrar = FakeRegistrar::default();
        ctx.ui_script().push_decision(NativeDecision::Approved);

        assert!(matches!(
            handle_pair_link(&ctx, &api, &registrar, &browsers, Some(PORT), &link(DEPLOYMENT_A)),
            Err(PairingError::NotChosen)
        ));
        assert!(browsers.find(DEPLOYMENT_A, BROWSER_KEY_ID).is_none());
        assert_eq!(ctx.account_token(DEPLOYMENT_A, "u_alice"), None);
        let storage = ctx.storage().expect("storage");
        assert!(enrollment::load_approved_browsers(storage.conn())
            .expect("load")
            .is_empty());
    }

    /// RLY-4-12 (N1) — the response carrying the credential was lost in flight.
    ///
    /// The take on the server already succeeded, so every later poll is answered `collected`. Before
    /// this ticket that word fell into the catch-all branch and the app asked again every second
    /// until the ticket expired — five minutes of polling into the 120/min bucket D2 added, ending
    /// in `Expired`, which is the wrong sentence: the credential *was* issued, to this machine, and
    /// only the answer was lost. The status the api test pins
    /// (`relayPairingToken.test.js` — "the honest app collects only after the browser finalises, and
    /// only once") is the one scripted here, which is what makes the two halves meet.
    #[test]
    fn a_lost_result_response_is_terminal_not_a_timeout() {
        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment(DEPLOYMENT_A);
        // A ticket with minutes left on it: if this loops, it loops, and the assertion on the poll
        // count below is what says it did not.
        let api = FakeApi::answering(view(ctx.now_ms()), &[RESULT_COLLECTED]);
        let browsers = ApprovedBrowsers::new();
        let registrar = FakeRegistrar::default();
        ctx.ui_script().push_decision(NativeDecision::Approved);

        assert!(matches!(
            handle_pair_link(&ctx, &api, &registrar, &browsers, Some(PORT), &link(DEPLOYMENT_A)),
            Err(PairingError::AlreadyCollected)
        ));
        // Once. Not three hundred times, and not until the ticket ran out.
        assert_eq!(api.polled().len(), 1);
        // And nothing half-made: no credential, no approved browser, no enrolment row.
        assert_eq!(ctx.account_token(DEPLOYMENT_A, "u_alice"), None);
        assert!(browsers.find(DEPLOYMENT_A, BROWSER_KEY_ID).is_none());
        let storage = ctx.storage().expect("storage");
        assert!(enrollment::load_approved_browsers(storage.conn())
            .expect("load")
            .is_empty());
    }

    /// RLY-4-11 — the ticket ran out while the human was deciding. The window a user has is the
    /// pairing's own, and it is compared rather than counted in attempts.
    #[test]
    fn a_result_nobody_ever_confirms_ends_with_the_pairing_rather_than_looping() {
        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment(DEPLOYMENT_A);
        // Live enough to get past `check_pairing`, spent by the time the first poll is answered —
        // the grace window is what decides, and the poll after it is the last one.
        let mut short = view(ctx.now_ms());
        short.expires_at = iso_now(ctx.now_ms() + 1);
        let api = FakeApi::answering(short, &[RESULT_PENDING]);
        let browsers = ApprovedBrowsers::new();
        let registrar = FakeRegistrar::default();
        ctx.ui_script().push_decision(NativeDecision::Approved);

        assert!(matches!(
            handle_pair_link(&ctx, &api, &registrar, &browsers, Some(PORT), &link(DEPLOYMENT_A)),
            Err(PairingError::Expired)
        ));
        assert_eq!(ctx.account_token(DEPLOYMENT_A, "u_alice"), None);
    }

    /// A deployment older than RLY-4-10 sends no token. The registration still stands — refusing it
    /// would throw away a native approval the user just gave — and the agent runs with no tools.
    #[test]
    fn a_server_that_sends_no_credential_still_pairs_and_says_so() {
        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment(DEPLOYMENT_A);
        let api = FakeApi::new(view(ctx.now_ms()));
        *api.agent_token.lock().expect("lock") = None;
        let browsers = ApprovedBrowsers::new();
        let registrar = FakeRegistrar::default();
        ctx.ui_script().push_decision(NativeDecision::Approved);

        let paired = handle_pair_link(&ctx, &api, &registrar, &browsers, Some(PORT), &link(DEPLOYMENT_A))
            .expect("pair");
        assert!(!paired.mcp_configured);
        assert_eq!(ctx.account_token(DEPLOYMENT_A, "u_alice"), None);
        // The browser is approved regardless: the user answered the window, and that is what the
        // approval records.
        assert!(browsers.find(DEPLOYMENT_A, BROWSER_KEY_ID).is_some());
    }

    #[test]
    fn a_server_refusal_is_reported_with_its_status_and_nothing_is_stored() {
        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment(DEPLOYMENT_A);
        // 404: this pairing is not this user's, which is how the server answers a stranger.
        let api = FakeApi::refusing(404);
        let browsers = ApprovedBrowsers::new();
        let registrar = FakeRegistrar::default();

        assert!(matches!(
            handle_pair_link(&ctx, &api, &registrar, &browsers, Some(PORT), &link(DEPLOYMENT_A)),
            Err(PairingError::Server { status: 404 })
        ));
        assert!(ctx.ui_script().requests().is_empty());
    }

    #[test]
    fn without_a_loopback_port_there_is_nothing_to_register() {
        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment(DEPLOYMENT_A);
        let api = FakeApi::new(view(ctx.now_ms()));
        let browsers = ApprovedBrowsers::new();
        let registrar = FakeRegistrar::default();

        // A device on the server's list that no browser can reach is worse than no device.
        assert!(matches!(
            handle_pair_link(&ctx, &api, &registrar, &browsers, None, &link(DEPLOYMENT_A)),
            Err(PairingError::NoLoopback)
        ));
        assert!(api.fetched().is_empty());
    }

    #[test]
    fn the_http_client_will_not_send_a_token_to_a_plaintext_host_on_the_network() {
        assert!(HttpPairingApi::base("https://issue.example-a.test").is_ok());
        assert!(HttpPairingApi::base("http://localhost:5173").is_ok());
        assert!(HttpPairingApi::base("http://127.0.0.1:4000").is_ok());
        for bad in ["http://issue.example-a.test", "ftp://a.test", "not a url"] {
            assert!(HttpPairingApi::base(bad).is_err(), "{bad} was accepted");
        }
    }
}
