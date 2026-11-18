//! The app window's agent connection (IST-86-4): a server window uses this computer's agent without
//! pairing.
//!
//! An external browser pairs: a deep link, two codes compared by a person, an approval stored in
//! `approved_browsers`. A server window does not, because what that ceremony protects against — the
//! server swapping the two public keys it relays — cannot happen here: the page hands its public key
//! to this process over IPC. What stands in for the person's comparison is that they chose the
//! server on this app's own picker and signed in to it (design-browser-desktop-agent §10).
//!
//! The approval is the **public key the committed document made**, in memory, bound to the window
//! label, that document's epoch and its origin (`ApprovedBrowsers::approve_window`). Everything the
//! page receives from here is a public value; what opens a session is the private half that never
//! leaves the document. A new commit, the window closing or the page signing out ends it
//! (`window_login::on_document_gone`).
//!
//! Who gets one (review §2.1): a server window (O1), asking from its committed document (O2, the
//! `window_login` gate), on an origin the user connected to on the picker (O3), over https or
//! loopback http (O4), whose server has the relay on and declares that origin (O5), signed in as an
//! account the server confirms (O6). Anything else is answered with a reason code the page shows.
//!
//! Registering this computer, when the account has no device on that server yet, follows RLY-4-11:
//! the page makes the two calls that carry a person's credential (enroll, finalize) and this app
//! makes the device-signed ones (propose, collect). The app never writes with the window's token —
//! it reads `GET /api/auth/me` with it, once, to learn which account the window is.
//!
//! The loopback is reached over IPC (`agent_loopback_frame`), not over the socket: an https page in
//! WKWebView cannot fetch `http://127.0.0.1` at all (mixed content). The frames are the sealed ones
//! the page would have sent; the request is given the committed origin and served by the loopback's
//! own handler, so the guard, the session binding and the relay protocol are unchanged.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager, Url};
use tokio::sync::watch;

use crate::auth::{self, enrollment, pairing};
use crate::crypto::keys::{jwk_to_public, PublicJwk};
use crate::runtime::{deployments, NativeDecision, RuntimeContext, SharedRuntime};
use crate::transport::{
    self, ApprovedBrowser, ApprovedBrowsers, LocalTransportHandle, WindowApproval,
    WindowApprovalRefused,
};

use super::window_login::CommittedDocument;
use super::{servers, window_login};

/// Why a window is not given the agent. The strings are the page's (`agent/relay/appWindow.ts`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// Not a server window, or a window with no server document committed.
    NotServerWindow,
    /// Plain http to anything but this machine (O4).
    InsecureOrigin,
    /// An address the user has not connected to on the picker (O3).
    NotConfirmed,
    /// `RELAY_AGENT_ENABLED` is off on that server (O5, U11).
    RelayDisabled,
    /// The server declares another origin than the page is on (O5).
    OriginMismatch,
    /// The server speaks no relay version this build does.
    ProtocolMismatch,
    /// The server's manifest could not be read.
    Unreachable,
    /// No login in this window, or one the server does not accept (O6).
    NotSignedIn,
    /// The user disconnected this server in the settings window (U3).
    AutoConnectOff,
    /// The loopback listener or the protected store is not there.
    Unavailable,
    /// The window's document changed while the request was being answered.
    DocumentChanged,
    /// Another window of the same server is registering this computer right now.
    Busy,
    /// Registering failed; the detail is in the log.
    EnrollFailed,
    /// Attach was asked before there is a registration to attach to.
    NeedsEnrollment,
    /// The person said no to connecting this computer to that account (H1). Stays until they ask
    /// again from the page's connect action.
    EnrollDeclined,
    /// A relayed frame from a window that holds no approval for its current document.
    NotAttached,
    /// A key that is not a P-256 point, or an id that is not one.
    BadKey,
}

impl Refusal {
    pub fn code(self) -> &'static str {
        match self {
            Refusal::NotServerWindow => "not_server_window",
            Refusal::InsecureOrigin => "insecure_origin",
            Refusal::NotConfirmed => "not_confirmed",
            Refusal::RelayDisabled => "relay_disabled",
            Refusal::OriginMismatch => "origin_mismatch",
            Refusal::ProtocolMismatch => "protocol_mismatch",
            Refusal::Unreachable => "unreachable",
            Refusal::NotSignedIn => "not_signed_in",
            Refusal::AutoConnectOff => "auto_connect_off",
            Refusal::Unavailable => "unavailable",
            Refusal::DocumentChanged => "document_changed",
            Refusal::Busy => "busy",
            Refusal::EnrollFailed => "enroll_failed",
            Refusal::NeedsEnrollment => "needs_enrollment",
            Refusal::EnrollDeclined => "enroll_declined",
            Refusal::NotAttached => "not_attached",
            Refusal::BadKey => "bad_key",
        }
    }
}

fn refuse<T>(refusal: Refusal) -> Result<T, String> {
    Err(refusal.code().to_string())
}

/// O4: https, or plain http to this machine. The same rule the app's own calls to a server follow
/// (`HttpPairingApi::base`). A server on the LAN over http is left out: anyone on the network
/// could put script into its pages, and that script would be handed this computer's agent.
pub fn secure_origin(origin: &str) -> bool {
    let Ok(url) = Url::parse(origin) else {
        return false;
    };
    match url.scheme() {
        "https" => true,
        "http" => matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")),
        _ => false,
    }
}

/// O1, O2 and O4 from what the window system reported: the window's committed document, if it is a
/// server's and may be given the agent at all.
pub fn gate(label: &str, document: Option<(String, u64)>) -> Result<(String, u64), Refusal> {
    if !servers::is_server_window(label) {
        return Err(Refusal::NotServerWindow);
    }
    let (origin, epoch) = document.ok_or(Refusal::NotServerWindow)?;
    if !secure_origin(&origin) {
        return Err(Refusal::InsecureOrigin);
    }
    Ok((origin, epoch))
}

/// Installs a window's approval, unless its document has moved on since `(origin, epoch)` was read.
///
/// Checked before, so a document that is already gone touches nothing, and again after, so no
/// ordering of this and a commit can leave an approval standing for a document that is gone: a
/// commit moves the epoch before it revokes, so either the revocation finds the approval or the
/// second check finds the new epoch and takes it back. Only its own — a newer document's approval
/// is neither replaced nor removed here.
fn install_if_current(
    browsers: &ApprovedBrowsers,
    label: &str,
    document: (String, u64),
    entry: ApprovedBrowser,
) -> Result<Option<ApprovedBrowser>, Refusal> {
    if window_login::current_document(label).as_ref() != Some(&document) {
        return Err(Refusal::DocumentChanged);
    }
    let epoch = document.1;
    let replaced = browsers
        .approve_window(WindowApproval {
            label: label.to_string(),
            epoch,
            entry,
        })
        .map_err(|refused| match refused {
            WindowApprovalRefused::KeyInUse => Refusal::BadKey,
            WindowApprovalRefused::Superseded => Refusal::DocumentChanged,
        })?;
    if window_login::current_document(label) != Some(document) {
        browsers.revoke_window_if(label, epoch);
        return Err(Refusal::DocumentChanged);
    }
    Ok(replaced)
}

// ---------------------------------------------------------------------------
// Process-wide state
// ---------------------------------------------------------------------------

/// The manifest answer per origin, for a minute: every window load asks, and the answer is a flag.
fn manifest_cache() -> &'static Mutex<HashMap<String, (Instant, Result<(), Refusal>)>> {
    static CACHE: OnceLock<Mutex<HashMap<String, (Instant, Result<(), Refusal>)>>> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

const MANIFEST_TTL: Duration = Duration::from_secs(60);

/// Which account a token is, keyed by `origin ‖ sha256(token)` so the token itself is not kept.
fn account_cache() -> &'static Mutex<AccountCache> {
    static CACHE: OnceLock<Mutex<AccountCache>> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

/// The person's answers to the first-registration question, so nothing asks twice on its own.
///
/// A "no" stands for the life of the process: the page re-attaches by itself and each reload starts
/// over, and none of that may put the question back. Only the page's connect action clears it, and
/// not within [`RETRY_COOLDOWN`], since a page can call that too. A "yes" stands for
/// [`APPROVAL_TTL`] so a registration that failed after the answer is retried without asking again.
fn answers() -> &'static Mutex<HashMap<(String, String), (bool, Instant)>> {
    static ANSWERS: OnceLock<Mutex<HashMap<(String, String), (bool, Instant)>>> = OnceLock::new();
    ANSWERS.get_or_init(Default::default)
}

const RETRY_COOLDOWN: Duration = Duration::from_secs(15);
/// A pairing ticket lives five minutes; a "yes" is about the attempt it was given for.
const APPROVAL_TTL: Duration = Duration::from_secs(5 * 60);

fn note_answer(origin: &str, account: &str, approved: bool, now: Instant) {
    if let Ok(mut map) = answers().lock() {
        map.insert((origin.to_string(), account.to_string()), (approved, now));
    }
}

fn forget_answer(origin: &str, account: &str) {
    if let Ok(mut map) = answers().lock() {
        map.remove(&(origin.to_string(), account.to_string()));
    }
}

fn declined(origin: &str, account: &str) -> bool {
    answers()
        .lock()
        .ok()
        .and_then(|map| map.get(&(origin.to_string(), account.to_string())).copied())
        .is_some_and(|(approved, _)| !approved)
}

fn recently_approved(origin: &str, account: &str, now: Instant) -> bool {
    answers()
        .lock()
        .ok()
        .and_then(|map| map.get(&(origin.to_string(), account.to_string())).copied())
        .is_some_and(|(approved, at)| approved && now.duration_since(at) < APPROVAL_TTL)
}

/// Drops the "no"s of `origin` old enough to be asked again. Answers whether any went.
fn clear_declined(origin: &str, now: Instant) -> bool {
    let Ok(mut map) = answers().lock() else {
        return false;
    };
    let before = map.len();
    map.retain(|(o, _), (approved, at)| {
        o != origin || *approved || now.duration_since(*at) < RETRY_COOLDOWN
    });
    map.len() != before
}

/// Asks the person, in the app's own window, whether this computer may be connected to this
/// account on this server. Blocking: run it off the runtime.
fn ask_to_enroll(
    ctx: &dyn RuntimeContext,
    origin: &str,
    account: &str,
    shown_as: &str,
) -> Result<(), Refusal> {
    if recently_approved(origin, account, Instant::now()) {
        return Ok(());
    }
    match ctx.ui().confirm(auth::confirm::window_enrollment(origin, shown_as)) {
        NativeDecision::Approved => {
            note_answer(origin, account, true, Instant::now());
            Ok(())
        }
        NativeDecision::Denied => {
            note_answer(origin, account, false, Instant::now());
            Err(Refusal::EnrollDeclined)
        }
        // Nobody could be asked, which is not a "no": it is asked again next time.
        NativeDecision::Unavailable => Err(Refusal::EnrollFailed),
    }
}

/// How long the server's answer about a token stands: a token it has since refused is asked about
/// again, rather than being taken for that account until the app quits.
const ACCOUNT_TTL: Duration = Duration::from_secs(5 * 60);
/// A page chooses the tokens it saves, so the number remembered cannot be left to it.
const ACCOUNT_CACHE_MAX: usize = 128;

#[derive(Default)]
struct AccountCache {
    entries: HashMap<String, (Instant, Account)>,
}

impl AccountCache {
    fn get(&self, key: &str, now: Instant) -> Option<Account> {
        let (at, account) = self.entries.get(key)?;
        (now.duration_since(*at) < ACCOUNT_TTL).then(|| account.clone())
    }

    fn put(&mut self, key: String, account: Account, now: Instant) {
        self.entries.retain(|_, (at, _)| now.duration_since(*at) < ACCOUNT_TTL);
        if self.entries.len() >= ACCOUNT_CACHE_MAX && !self.entries.contains_key(&key) {
            let oldest = self
                .entries
                .iter()
                .min_by_key(|(_, (at, _))| *at)
                .map(|(key, _)| key.clone());
            if let Some(oldest) = oldest {
                self.entries.remove(&oldest);
            }
        }
        self.entries.insert(key, (now, account));
    }
}

/// One registration in flight per server: the account it is for, and where its outcome lands.
struct Pending {
    account: String,
    done: watch::Receiver<Option<Result<(), String>>>,
}

fn pending() -> &'static Mutex<HashMap<String, Pending>> {
    static PENDING: OnceLock<Mutex<HashMap<String, Pending>>> = OnceLock::new();
    PENDING.get_or_init(Default::default)
}

/// How long `attach` waits for a registration it found in flight. The pairing's own lifetime is
/// five minutes; past that the collection has ended one way or the other.
const ENROLL_WAIT: Duration = Duration::from_secs(6 * 60);

// ---------------------------------------------------------------------------
// The checks
// ---------------------------------------------------------------------------

/// A window that has passed O1–O6.
struct Checked {
    label: String,
    document: (String, u64),
    account: String,
    /// How the first-registration question names the account.
    account_shown_as: String,
}

impl Checked {
    fn origin(&self) -> &str {
        &self.document.0
    }
}

fn runtime(app: &AppHandle) -> Result<SharedRuntime, Refusal> {
    app.try_state::<SharedRuntime>()
        .map(|state| state.inner().clone())
        .ok_or(Refusal::Unavailable)
}

fn loopback(app: &AppHandle) -> Result<Arc<transport::local::LocalTransport>, Refusal> {
    app.try_state::<LocalTransportHandle>()
        .map(|handle| Arc::clone(handle.transport()))
        .ok_or(Refusal::Unavailable)
}

async fn manifest_ok(origin: &str) -> Result<(), Refusal> {
    if let Ok(cache) = manifest_cache().lock() {
        if let Some((at, answer)) = cache.get(origin) {
            if at.elapsed() < MANIFEST_TTL {
                return *answer;
            }
        }
    }
    let answer = match deployments::verify_manifest(origin).await {
        Ok(_) => Ok(()),
        Err(deployments::DeploymentError::RelayDisabled { .. }) => Err(Refusal::RelayDisabled),
        Err(
            deployments::DeploymentError::OriginMismatch { .. }
            | deployments::DeploymentError::NoDeploymentOrigin { .. },
        ) => Err(Refusal::OriginMismatch),
        Err(deployments::DeploymentError::ProtocolMismatch { .. }) => Err(Refusal::ProtocolMismatch),
        Err(e) => {
            eprintln!("[relay] 앱 창: {origin} 의 manifest 를 읽지 못했습니다: {e}");
            Err(Refusal::Unreachable)
        }
    };
    if let Ok(mut cache) = manifest_cache().lock() {
        cache.insert(origin.to_string(), (Instant::now(), answer));
    }
    answer
}

#[derive(Deserialize)]
struct MeEnvelope {
    data: Option<MeData>,
}

#[derive(Deserialize)]
struct MeData {
    user: Option<MeUser>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MeUser {
    user_id: Option<String>,
    name: Option<String>,
    email: Option<String>,
}

/// Who a token is, in the server's words.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Account {
    user_id: String,
    name: Option<String>,
    email: Option<String>,
}

impl Account {
    /// The name and address for the native question, else the id. These come from the server, and
    /// the window lays its text out by tabs and newlines, so neither gets through, and a long value
    /// cannot push the rest of the question out of view.
    fn shown_as(&self) -> String {
        let clean = |value: &str| -> String {
            value.chars().filter(|c| !c.is_control()).take(120).collect::<String>().trim().to_string()
        };
        let named = [self.name.as_deref(), self.email.as_deref()]
            .into_iter()
            .flatten()
            .map(clean)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");
        if named.is_empty() {
            clean(&self.user_id)
        } else {
            named
        }
    }
}

/// O6: which account the window's token is, in the server's own words.
///
/// The token's claims are not read: a JWT's `sub` is the page's to write, and a page that could
/// name any account here could attach this window to another person's registration (IST-75 keeps
/// one per account). This is the one call the app makes with a person's credential, a read, sent
/// only to the origin the token was saved under.
async fn account_of(origin: &str, token: &str) -> Result<Account, Refusal> {
    let key = format!("{origin}\u{0}{}", URL_SAFE_NO_PAD.encode(Sha256::digest(token.as_bytes())));
    let cached = account_cache().lock().ok().and_then(|c| c.get(&key, Instant::now()));
    if let Some(account) = cached {
        return Ok(account);
    }
    let base = pairing::HttpPairingApi::base(origin).map_err(|_| Refusal::InsecureOrigin)?;
    let client = crate::http::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|_| Refusal::Unavailable)?;
    let response = client
        .get(format!("{base}/api/auth/me"))
        .bearer_auth(token)
        .header("accept", "application/json")
        .send()
        .await
        .map_err(|_| Refusal::Unreachable)?;
    if !response.status().is_success() {
        return Err(Refusal::NotSignedIn);
    }
    let me: MeEnvelope = response.json().await.map_err(|_| Refusal::NotSignedIn)?;
    let user = me.data.and_then(|d| d.user).ok_or(Refusal::NotSignedIn)?;
    let account = Account {
        user_id: user
            .user_id
            .filter(|id| !id.trim().is_empty())
            .ok_or(Refusal::NotSignedIn)?,
        name: user.name,
        email: user.email,
    };
    if let Ok(mut cache) = account_cache().lock() {
        cache.put(key, account.clone(), Instant::now());
    }
    Ok(account)
}

/// O1–O6 for the document that passed the gate. Refused at once if it has already been replaced:
/// the window's login, read below, is the window's now and not that document's.
async fn check(app: &AppHandle, label: &str, document: &CommittedDocument) -> Result<Checked, Refusal> {
    let document = gate(label, Some(document.pair()))?;
    if window_login::current_document(label).as_ref() != Some(&document) {
        return Err(Refusal::DocumentChanged);
    }
    let origin = document.0.clone();
    let confirmed = servers::load(app)
        .await
        .map(|list| servers::is_confirmed_origin(&list, &origin))
        .unwrap_or(false);
    if !confirmed {
        return Err(Refusal::NotConfirmed);
    }
    loopback(app)?;
    manifest_ok(&origin).await?;
    let token = window_login::window_token_record(label)
        .filter(|record| record.origin == origin)
        .map(|record| record.token)
        .ok_or(Refusal::NotSignedIn)?;
    let account = account_of(&origin, &token).await?;
    Ok(Checked {
        label: label.to_string(),
        document,
        account_shown_as: account.shown_as(),
        account: account.user_id,
    })
}

/// The live registration of `(origin, account)`, if this computer has one.
fn enrolled(ctx: &dyn RuntimeContext, origin: &str, account: &str) -> Option<auth::EnrolledDevice> {
    let storage = ctx.storage().ok()?;
    enrollment::enrollments_of(storage.conn(), origin)
        .ok()?
        .into_iter()
        .find(|row| row.account_user_id == account)
}

/// What a checked window has to do next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NextStep {
    Attach,
    Enroll,
}

/// The one decision about whether this `(server, account)` attaches, may register, or may not. A
/// registration only ever starts past this point, so anything further a new registration must
/// satisfy belongs right after it in `agent_window_enroll`.
fn next_step(ctx: &dyn RuntimeContext, origin: &str, account: &str) -> Result<NextStep, Refusal> {
    if enrolled(ctx, origin, account).is_some() {
        return Ok(NextStep::Attach);
    }
    // Asked whether or not the server is in the list: 삭제 leaves the opt-out with no row beside it.
    if !deployments::auto_connect(ctx, origin).unwrap_or(false) {
        return Err(Refusal::AutoConnectOff);
    }
    if declined(origin, account) {
        return Err(Refusal::EnrollDeclined);
    }
    Ok(NextStep::Enroll)
}

fn is_registered(ctx: &dyn RuntimeContext, origin: &str) -> bool {
    ctx.storage()
        .ok()
        .and_then(|storage| enrollment::is_registered(storage.conn(), origin).ok())
        .unwrap_or(false)
}

// ---------------------------------------------------------------------------
// The commands
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentWindowStatus {
    /// `ready` (attach), `needs_enrollment` (enroll first) or `unavailable` (see `reason`).
    pub state: &'static str,
    pub reason: Option<&'static str>,
}

/// Whether this window may have the agent, and what it has to do to get it.
#[tauri::command]
pub async fn agent_window_status(
    app: AppHandle,
    window: tauri::WebviewWindow,
    document: CommittedDocument,
) -> Result<AgentWindowStatus, String> {
    let unavailable = |refusal: Refusal| AgentWindowStatus {
        state: "unavailable",
        reason: Some(refusal.code()),
    };
    let checked = match check(&app, window.label(), &document).await {
        Ok(checked) => checked,
        Err(refusal) => return Ok(unavailable(refusal)),
    };
    let ctx = match runtime(&app) {
        Ok(ctx) => ctx,
        Err(refusal) => return Ok(unavailable(refusal)),
    };
    Ok(match next_step(ctx.as_ref(), checked.origin(), &checked.account) {
        Ok(NextStep::Attach) => AgentWindowStatus { state: "ready", reason: None },
        Ok(NextStep::Enroll) => AgentWindowStatus { state: "needs_enrollment", reason: None },
        Err(refusal) => unavailable(refusal),
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EnrollAnswer {
    pub device_key_id: String,
}

/// Runs a blocking call on a thread of its own and awaits it. The pairing calls enter the runtime
/// themselves (`tauri::async_runtime::block_on`), which a tokio worker must not do.
async fn off_runtime<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, Refusal> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    rx.await.map_err(|_| Refusal::EnrollFailed)
}

/// Proposes this computer for the pairing the page just enrolled, and collects the result in the
/// background once the page has finalised it (review §4.1 steps 3–4).
#[tauri::command]
pub async fn agent_window_enroll(
    app: AppHandle,
    window: tauri::WebviewWindow,
    document: CommittedDocument,
    pairing_id: String,
    browser_key_id: String,
    browser_public_key: PublicJwk,
) -> Result<EnrollAnswer, String> {
    let checked = match check(&app, window.label(), &document).await {
        Ok(checked) => checked,
        Err(refusal) => return refuse(refusal),
    };
    let ctx = runtime(&app).map_err(|r| r.code().to_string())?;
    let origin = checked.origin().to_string();
    // Already registered for this account: a second registration would replace the device the
    // account's other browsers are paired with (the server revokes the old one on finalize).
    match next_step(ctx.as_ref(), &origin, &checked.account) {
        Ok(NextStep::Enroll) => {}
        Ok(NextStep::Attach) => return refuse(Refusal::Busy),
        Err(refusal) => return refuse(refusal),
    }

    // One at a time per server, claimed before anything is sent.
    let (done_tx, done_rx) = watch::channel(None);
    {
        let mut map = pending().lock().map_err(|_| Refusal::Unavailable.code().to_string())?;
        if map.contains_key(&origin) {
            return refuse(Refusal::Busy);
        }
        map.insert(
            origin.clone(),
            Pending {
                account: checked.account.clone(),
                done: done_rx,
            },
        );
    }
    let release = |origin: &str| {
        if let Ok(mut map) = pending().lock() {
            map.remove(origin);
        }
    };

    // The person decides, in the app's own window, before anything is written or sent. Inside the
    // slot claimed above, so a server has one question at a time however many windows ask.
    // Not for the app's own Standalone server: the app made that account itself, so there is no
    // person on the other end to confirm (`standalone::is_own_origin`).
    let answer = if crate::standalone::is_own_origin(&app, &origin) {
        Ok(Ok(()))
    } else {
        let ctx = ctx.clone();
        let (origin, account, shown_as) =
            (origin.clone(), checked.account.clone(), checked.account_shown_as.clone());
        off_runtime(move || ask_to_enroll(ctx.as_ref(), &origin, &account, &shown_as)).await
    };
    if let Err(refusal) = answer.and_then(|asked| asked) {
        release(&origin);
        return refuse(refusal);
    }
    // The answer can take minutes. It was about the account shown, and a window that navigated or
    // saved another login since is no longer the one that was asked about.
    if window_login::current_document(&checked.label).as_ref() != Some(&checked.document) {
        release(&origin);
        return refuse(Refusal::DocumentChanged);
    }
    let registered = is_registered(ctx.as_ref(), &origin);

    // Picking the server on this app's picker is the user's choice the native "새 서버" window
    // stands for elsewhere (`pairing::ensure_known_server`), so the server is added without one.
    if !registered {
        let label = if crate::standalone::is_own_origin(&app, &origin) {
            crate::standalone::entry_label()
        } else {
            ""
        };
        match deployments::add_deployment(ctx.as_ref(), &origin, label).await {
            Ok(_) | Err(deployments::DeploymentError::AlreadyRegistered { .. }) => {
                if let Err(e) = crate::commands_settings::refresh(&app, ctx.as_ref()) {
                    eprintln!("[relay] 서버 목록을 갱신하지 못했습니다: {}", e.message);
                }
            }
            Err(e) => {
                eprintln!("[relay] 앱 창: {origin} 을 서버 목록에 넣지 못했습니다: {e}");
                release(&origin);
                return refuse(Refusal::EnrollFailed);
            }
        }
    }

    let port = app.try_state::<LocalTransportHandle>().map(|h| h.port());
    let proposal = {
        let ctx = ctx.clone();
        let origin = origin.clone();
        off_runtime(move || {
            pairing::propose_for_window(
                ctx.as_ref(),
                &auth::HttpPairingApi,
                &origin,
                &pairing_id,
                &browser_key_id,
                &browser_public_key,
                port,
            )
        })
        .await
    };
    let proposal = match proposal {
        Ok(Ok(proposal)) => proposal,
        Ok(Err(e)) => {
            eprintln!("[relay] 앱 창 등록 제안 실패 ({origin}): {e}");
            release(&origin);
            return refuse(Refusal::EnrollFailed);
        }
        Err(refusal) => {
            release(&origin);
            return refuse(refusal);
        }
    };
    let answer = EnrollAnswer {
        device_key_id: proposal.device_key_id.clone(),
    };

    let account = checked.account.clone();
    std::thread::spawn(move || {
        let outcome = pairing::collect_for_window(
            ctx.as_ref(),
            &auth::HttpPairingApi,
            &auth::HttpDisconnectApi,
            &proposal,
            &account,
        );
        let result = match outcome {
            Ok(enrolled) => {
                eprintln!(
                    "[relay] 앱 창에서 {} 에 {} 계정으로 등록했습니다 ({}, mcp {})",
                    enrolled.deployment_id,
                    enrolled.account_user_id,
                    enrolled.device_id,
                    if enrolled.mcp_configured { "configured" } else { "none" }
                );
                crate::start_lease_for(&app, ctx.as_ref(), &enrolled.deployment_id, &enrolled.account_user_id);
                forget_answer(&enrolled.deployment_id, &enrolled.account_user_id);
                Ok(())
            }
            Err(e) => {
                eprintln!("[relay] 앱 창 등록 실패 ({}): {e}", proposal.deployment_id);
                Err(Refusal::EnrollFailed.code().to_string())
            }
        };
        release(&proposal.deployment_id);
        let _ = done_tx.send(Some(result));
    });
    Ok(answer)
}

/// The page's connect action, after the person said no: the question may be asked again. Synchronous
/// so it answers for the document in the window now. Answers whether anything was cleared.
#[tauri::command]
pub fn agent_window_retry(window: tauri::WebviewWindow) -> bool {
    window_login::current_document(window.label())
        .is_some_and(|(origin, _)| clear_declined(&origin, Instant::now()))
}

/// What a page connects with — the shape `agent/relay/pairing.ts` keeps as `PairedDevice`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowPairing {
    pub deployment_id: String,
    pub device_id: String,
    pub loopback_port: u16,
    pub device_public_jwk: PublicJwk,
    pub browser_key_id: String,
    pub pairing_id: String,
}

/// Waits for a registration of `origin` that is in flight for `account`, if there is one.
async fn wait_for_pending(origin: &str, account: &str) -> Result<(), Refusal> {
    let receiver = pending()
        .lock()
        .ok()
        .and_then(|map| map.get(origin).filter(|p| p.account == account).map(|p| p.done.clone()));
    let Some(mut receiver) = receiver else {
        return Ok(());
    };
    let waited = tokio::time::timeout(ENROLL_WAIT, receiver.wait_for(|v| v.is_some())).await;
    match waited {
        Ok(Ok(value)) => match value.as_ref() {
            Some(Ok(())) => Ok(()),
            _ => Err(Refusal::EnrollFailed),
        },
        _ => Err(Refusal::EnrollFailed),
    }
}

fn random_pairing_id() -> String {
    use rand_core::RngCore;
    let mut raw = [0u8; 16];
    rand_core::OsRng.fill_bytes(&mut raw);
    format!("win_{}", URL_SAFE_NO_PAD.encode(raw))
}

/// Approves the key the calling document made, for as long as that document lives, and answers
/// what the page connects with.
#[tauri::command]
pub async fn agent_window_attach(
    app: AppHandle,
    window: tauri::WebviewWindow,
    document: CommittedDocument,
    browser_key_id: String,
    browser_public_key: PublicJwk,
) -> Result<WindowPairing, String> {
    let checked = match check(&app, window.label(), &document).await {
        Ok(checked) => checked,
        Err(refusal) => return refuse(refusal),
    };
    let origin = checked.origin().to_string();
    if let Err(refusal) = wait_for_pending(&origin, &checked.account).await {
        return refuse(refusal);
    }
    let ctx = runtime(&app).map_err(|r| r.code().to_string())?;
    let Some(device) = enrolled(ctx.as_ref(), &origin, &checked.account) else {
        return refuse(Refusal::NeedsEnrollment);
    };
    if !browser_key_id.starts_with("brw_") || browser_key_id.len() > 64 {
        return refuse(Refusal::BadKey);
    }
    let Ok(public) = jwk_to_public(&browser_public_key) else {
        return refuse(Refusal::BadKey);
    };
    let transport = loopback(&app).map_err(|r| r.code().to_string())?;
    let Some(device_public_jwk) = transport.device_public_jwk() else {
        return refuse(Refusal::Unavailable);
    };
    let port = transport.guard.config().port;

    let pairing_id = random_pairing_id();
    let entry = ApprovedBrowser {
        deployment_id: origin.clone(),
        browser_key_id: browser_key_id.clone(),
        identity_public: p256::ecdsa::VerifyingKey::from(&public),
        pairing_id: pairing_id.clone(),
        device_id: device.device_id.clone(),
        account_user_id: checked.account.clone(),
    };
    match install_if_current(&transport.browsers, &checked.label, checked.document.clone(), entry) {
        Ok(Some(replaced)) => {
            transport
                .sessions
                .revoke_browser(&replaced.deployment_id, &replaced.browser_key_id);
        }
        Ok(None) => {}
        Err(refusal) => return refuse(refusal),
    }
    eprintln!(
        "[relay] 앱 창 {} 에 {origin} 의 에이전트를 연결했습니다 ({})",
        checked.label, device.device_id
    );
    Ok(WindowPairing {
        deployment_id: origin,
        device_id: device.device_id,
        loopback_port: port,
        device_public_jwk,
        browser_key_id,
        pairing_id,
    })
}

/// One loopback request from an attached window, served in process (see the module header).
#[tauri::command]
pub async fn agent_loopback_frame(
    app: AppHandle,
    window: tauri::WebviewWindow,
    document: CommittedDocument,
    path: String,
    method: String,
    headers: Vec<(String, String)>,
    body: Option<String>,
) -> Result<transport::local::RelayedResponse, String> {
    let label = window.label().to_string();
    let (origin, epoch) = match gate(&label, Some(document.pair())) {
        Ok(document) => document,
        Err(refusal) => return refuse(refusal),
    };
    let transport = loopback(&app).map_err(|r| r.code().to_string())?;
    // Only a window whose current document holds an approval: the relay is for the agent this
    // module attached, not a general way for a page to reach the port.
    let attached = transport
        .browsers
        .window_approval(&label)
        .is_some_and(|w| w.epoch == epoch && w.entry.deployment_id == origin);
    if !attached {
        return refuse(Refusal::NotAttached);
    }
    transport::local::relay_from_window(transport, &origin, &method, &path, &headers, body).await
}

// ---------------------------------------------------------------------------
// Endings
// ---------------------------------------------------------------------------

/// Drops `label`'s approval and closes its sessions. What `window_login::on_document_gone` calls.
pub fn end_window(transport: &transport::local::LocalTransport, label: &str) {
    if let Some(entry) = transport.browsers.revoke_window(label) {
        let closed = transport
            .sessions
            .revoke_browser(&entry.deployment_id, &entry.browser_key_id);
        eprintln!("[relay] 앱 창 {label} 의 에이전트 연결을 닫았습니다 (세션 {closed}개)");
    }
}

/// Drops every window approval on one server: it was removed from the picker (U8 — the
/// registration itself stays; removing it is the settings window's).
pub fn end_origin(app: &AppHandle, origin: &str) {
    if let Ok(transport) = loopback(app) {
        end_origin_on(&transport, origin);
    }
}

/// [`end_origin`] on a transport in hand: every window approval of `origin` and its sessions.
pub fn end_origin_on(transport: &transport::local::LocalTransport, origin: &str) {
    for entry in transport.browsers.revoke_windows_for(origin, None) {
        transport
            .sessions
            .revoke_browser(&entry.deployment_id, &entry.browser_key_id);
    }
    if let Ok(mut cache) = manifest_cache().lock() {
        cache.remove(origin);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use p256::ecdsa::SigningKey;
    use p256::SecretKey;
    use rand_core::OsRng;

    const A: &str = "https://a.example.com";

    fn entry(key: &str) -> ApprovedBrowser {
        ApprovedBrowser {
            deployment_id: A.into(),
            browser_key_id: key.into(),
            identity_public: *SigningKey::from(&SecretKey::random(&mut OsRng)).verifying_key(),
            pairing_id: random_pairing_id(),
            device_id: "dev_1".into(),
            account_user_id: "alice".into(),
        }
    }

    #[test]
    fn only_https_and_this_machine_over_http_are_secure() {
        assert!(secure_origin("https://issue.example.com"));
        assert!(secure_origin("http://127.0.0.1:4000"));
        assert!(secure_origin("http://localhost:5173"));
        assert!(secure_origin("http://[::1]:4000"));
        assert!(!secure_origin("http://192.168.0.10:4000"), "LAN over http");
        assert!(!secure_origin("http://issue.local"));
        assert!(!secure_origin("http://localhost.evil.com"));
        assert!(!secure_origin("tauri://localhost"));
    }

    #[test]
    fn only_a_server_windows_committed_server_document_passes_the_gate() {
        let doc = Some((A.to_string(), 7));
        assert_eq!(gate("main", doc.clone()), Ok((A.to_string(), 7)));
        assert_eq!(gate("server-3", doc.clone()), Ok((A.to_string(), 7)));
        for label in ["ext-1", "settings", "logs", "confirm"] {
            assert_eq!(gate(label, doc.clone()), Err(Refusal::NotServerWindow), "{label}");
        }
        assert_eq!(gate("main", None), Err(Refusal::NotServerWindow), "the picker");
        assert_eq!(
            gate("main", Some(("http://10.0.0.5:4000".into(), 1))),
            Err(Refusal::InsecureOrigin)
        );
    }

    #[test]
    fn an_approval_is_not_left_for_a_document_that_moved_on_meanwhile() {
        let browsers = ApprovedBrowsers::new();
        let label = "server-aw-race";
        window_login::note_commit(label, &Url::parse(A).unwrap(), false);
        let read = window_login::current_document(label).unwrap();
        // The page reloads between the checks and the install.
        window_login::note_commit(label, &Url::parse(A).unwrap(), false);
        assert_eq!(
            install_if_current(&browsers, label, read, entry("brw_old")).map(|_| ()),
            Err(Refusal::DocumentChanged)
        );
        assert_eq!(browsers.window_count(), 0);

        let current = window_login::current_document(label).unwrap();
        assert!(install_if_current(&browsers, label, current, entry("brw_new")).is_ok());
        assert!(browsers.find(A, "brw_new").is_some());

        // A late install from the document before must leave the current one's approval alone.
        let stale = (A.to_string(), 1);
        assert_eq!(
            install_if_current(&browsers, label, stale, entry("brw_late")).map(|_| ()),
            Err(Refusal::DocumentChanged)
        );
        assert!(browsers.find(A, "brw_new").is_some());
        assert!(browsers.find(A, "brw_late").is_none());
        window_login::forget_window(label);
    }

    #[test]
    fn a_page_cannot_attach_under_a_key_id_a_paired_browser_holds() {
        let browsers = ApprovedBrowsers::with_entries(vec![entry("brw_paired")]);
        let label = "server-aw-key";
        window_login::note_commit(label, &Url::parse(A).unwrap(), false);
        let doc = window_login::current_document(label).unwrap();
        assert_eq!(
            install_if_current(&browsers, label, doc, entry("brw_paired")).map(|_| ()),
            Err(Refusal::BadKey)
        );
        assert_eq!(browsers.window_count(), 0);
        window_login::forget_window(label);
    }

    /// One account's existing registration attaches whatever the opt-out says; only a *new* one is
    /// held back by it — and a registration is never asked for twice.
    #[test]
    fn the_next_step_follows_the_registration_and_the_opt_out() {
        use crate::auth::enrollment::{record_device, Enrollment};
        use crate::crypto::keys::public_to_jwk;
        use crate::runtime::test_ctx::InMemoryRuntimeContext;

        let ctx = InMemoryRuntimeContext::new();
        assert_eq!(next_step(&ctx, A, "alice"), Ok(NextStep::Enroll), "an origin never heard of");

        ctx.register_deployment(A);
        {
            let storage = ctx.storage().unwrap();
            record_device(
                storage.conn(),
                &Enrollment {
                    deployment_id: A.into(),
                    device_id: "dev_1".into(),
                    account_user_id: "alice".into(),
                    org_ids: vec!["org_1".into()],
                    browser_key_id: "brw_x".into(),
                    browser_public_jwk: public_to_jwk(&SecretKey::random(&mut OsRng).public_key()),
                    pairing_id: "pair_x".into(),
                    at: "2026-11-09T00:00:00Z".into(),
                },
            )
            .unwrap();
        }
        assert_eq!(next_step(&ctx, A, "alice"), Ok(NextStep::Attach));
        assert_eq!(next_step(&ctx, A, "bob"), Ok(NextStep::Enroll));

        deployments::set_auto_connect(&ctx, A, false).unwrap();
        assert_eq!(next_step(&ctx, A, "alice"), Ok(NextStep::Attach), "not a new registration");
        assert_eq!(next_step(&ctx, A, "bob"), Err(Refusal::AutoConnectOff));
    }

    /// 삭제 leaves no `deployments` row and the window must still be refused.
    #[test]
    fn the_opt_out_holds_for_a_server_no_longer_in_the_list() {
        use crate::runtime::test_ctx::InMemoryRuntimeContext;
        let ctx = InMemoryRuntimeContext::new();
        deployments::set_auto_connect(&ctx, A, false).unwrap();
        assert_eq!(next_step(&ctx, A, "alice"), Err(Refusal::AutoConnectOff));
        deployments::set_auto_connect(&ctx, A, true).unwrap();
        assert_eq!(next_step(&ctx, A, "alice"), Ok(NextStep::Enroll));
    }

    const ORIGIN_YES: &str = "https://ask-yes.example.com";
    const ORIGIN_NO: &str = "https://ask-no.example.com";
    const ORIGIN_RETRY: &str = "https://ask-retry.example.com";
    const ORIGIN_NOBODY: &str = "https://ask-nobody.example.com";

    fn ctx_with(origin: &str) -> crate::runtime::test_ctx::InMemoryRuntimeContext {
        let ctx = crate::runtime::test_ctx::InMemoryRuntimeContext::new();
        ctx.register_deployment(origin);
        ctx
    }

    #[test]
    fn a_new_pair_needs_a_yes_and_the_question_names_the_server_and_the_account() {
        let ctx = ctx_with(ORIGIN_YES);
        ctx.ui_script().push_decision(NativeDecision::Approved);
        assert_eq!(ask_to_enroll(&ctx, ORIGIN_YES, "alice", "Alice · a@x.test"), Ok(()));

        let asked = ctx.ui_script().requests();
        assert_eq!(asked.len(), 1);
        assert_eq!(asked[0].kind, crate::runtime::NativeConfirmKind::WindowEnrollment);
        assert_eq!(asked[0].deployment_id, ORIGIN_YES);
        assert!(asked[0].summary.contains(ORIGIN_YES) && asked[0].summary.contains("Alice · a@x.test"));

        // A registration that failed after the answer is retried without asking again.
        assert_eq!(ask_to_enroll(&ctx, ORIGIN_YES, "alice", "Alice"), Ok(()));
        assert_eq!(ctx.ui_script().requests().len(), 1);
        // Another account on the same server is its own question.
        ctx.ui_script().push_decision(NativeDecision::Approved);
        assert_eq!(ask_to_enroll(&ctx, ORIGIN_YES, "bob", "Bob"), Ok(()));
        assert_eq!(ctx.ui_script().requests().len(), 2);
    }

    #[test]
    fn a_no_stores_nothing_and_nothing_asks_again_by_itself() {
        let ctx = ctx_with(ORIGIN_NO);
        assert_eq!(next_step(&ctx, ORIGIN_NO, "alice"), Ok(NextStep::Enroll));
        ctx.ui_script().push_decision(NativeDecision::Denied);
        assert_eq!(ask_to_enroll(&ctx, ORIGIN_NO, "alice", "Alice"), Err(Refusal::EnrollDeclined));

        let storage = ctx.storage().unwrap();
        assert!(enrollment::load_enrollments(storage.conn()).unwrap().is_empty());
        drop(storage);
        // Every automatic road goes through this: the page's status, its re-attach, a reload.
        for _ in 0..5 {
            assert_eq!(next_step(&ctx, ORIGIN_NO, "alice"), Err(Refusal::EnrollDeclined));
        }
        assert_eq!(ctx.ui_script().requests().len(), 1, "asked once");
        assert_eq!(next_step(&ctx, ORIGIN_NO, "bob"), Ok(NextStep::Enroll), "only that account");
    }

    #[test]
    fn the_connect_action_asks_again_but_not_in_a_tight_loop() {
        let ctx = ctx_with(ORIGIN_RETRY);
        ctx.ui_script().push_decision(NativeDecision::Denied);
        let _ = ask_to_enroll(&ctx, ORIGIN_RETRY, "alice", "Alice");
        let at = Instant::now();

        assert!(!clear_declined(ORIGIN_RETRY, at), "a page cannot re-raise it at once");
        assert_eq!(next_step(&ctx, ORIGIN_RETRY, "alice"), Err(Refusal::EnrollDeclined));

        assert!(clear_declined(ORIGIN_RETRY, at + RETRY_COOLDOWN + Duration::from_secs(1)));
        assert_eq!(next_step(&ctx, ORIGIN_RETRY, "alice"), Ok(NextStep::Enroll));
    }

    #[test]
    fn nobody_to_ask_is_not_a_no() {
        let ctx = ctx_with(ORIGIN_NOBODY);
        ctx.ui_script().push_decision(NativeDecision::Unavailable);
        assert_eq!(ask_to_enroll(&ctx, ORIGIN_NOBODY, "alice", "Alice"), Err(Refusal::EnrollFailed));
        assert_eq!(next_step(&ctx, ORIGIN_NOBODY, "alice"), Ok(NextStep::Enroll));
    }

    #[test]
    fn the_account_line_cannot_add_rows_to_the_question() {
        let forged = Account {
            user_id: "alice".into(),
            name: Some("Alice\n서버\thttps://evil.test".into()),
            email: Some("a@x.test".into()),
        };
        let shown = forged.shown_as();
        assert!(!shown.chars().any(char::is_control), "{shown}");
        let bare = Account { user_id: "u@x.test".into(), name: Some("  ".into()), email: None };
        assert_eq!(bare.shown_as(), "u@x.test");
    }

    #[test]
    fn the_account_cache_forgets_on_time_and_stays_bounded() {
        let mut cache = AccountCache::default();
        let start = Instant::now();
        let alice = Account { user_id: "alice".into(), name: None, email: None };
        cache.put("k".into(), alice.clone(), start);
        assert_eq!(cache.get("k", start + ACCOUNT_TTL / 2), Some(alice.clone()));
        assert_eq!(cache.get("k", start + ACCOUNT_TTL), None, "asked about again");

        let mut cache = AccountCache::default();
        for i in 0..ACCOUNT_CACHE_MAX + 10 {
            cache.put(format!("k{i}"), alice.clone(), start + Duration::from_millis(i as u64));
        }
        assert_eq!(cache.entries.len(), ACCOUNT_CACHE_MAX);
        assert!(cache.entries.contains_key(&format!("k{}", ACCOUNT_CACHE_MAX + 9)), "newest stays");
        assert!(!cache.entries.contains_key("k0"), "oldest goes");
    }

    #[test]
    fn the_reason_codes_are_the_ones_the_page_knows() {
        // `web/src/agent/relay/appWindow.ts` maps exactly these.
        let codes: Vec<&str> = [
            Refusal::NotServerWindow,
            Refusal::InsecureOrigin,
            Refusal::NotConfirmed,
            Refusal::RelayDisabled,
            Refusal::OriginMismatch,
            Refusal::ProtocolMismatch,
            Refusal::Unreachable,
            Refusal::NotSignedIn,
            Refusal::AutoConnectOff,
            Refusal::Unavailable,
            Refusal::DocumentChanged,
            Refusal::Busy,
            Refusal::EnrollFailed,
            Refusal::NeedsEnrollment,
            Refusal::EnrollDeclined,
            Refusal::NotAttached,
            Refusal::BadKey,
        ]
        .iter()
        .map(|r| r.code())
        .collect();
        let mut unique = codes.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), codes.len());
    }
}
