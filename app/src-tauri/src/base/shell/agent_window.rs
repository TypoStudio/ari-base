//! The app window's agent connection: which window gets this computer's agent, and the relay its
//! page reaches it through.
//!
//! **Who** (design §5.1, security review §4.2). Two levels, decided by [`decide`] from what the
//! window system reported and nothing a page or a server says:
//!
//! - **T1** — the app's own bundled page in the app's feature's window, the agent, settings or chat
//!   window, or (with the `servers` module) a server window. The window's
//!   committed document must be a bundled page (`window_login::on_bundled_page`, asked positively;
//!   a window with no server document, `about:blank` or a `blob:` is not one). Filed under the fixed
//!   pseudo-origin `origins::BUNDLED_ORIGIN`.
//! - **T2** — a server window on the origin of the app's own Standalone server while it is running
//!   (`standalone::is_live_origin`), over https or loopback http. Only in a build with the
//!   `standalone` module: without it [`Trust`] has no such level and the branch is not compiled.
//!
//! For T1 and T2 there is no registration, no manifest, no account lookup and no lease: the app made
//! both surfaces itself. The account is `origins::LOCAL_ACCOUNT`, the device id is this install's
//! own ([`local_device_id`]).
//!
//! - **T3** — any other server window, over https or loopback http, only as the app's feature says
//!   (`feature::AppFeature::server_trust`, `shell::server_trust`): its rules decide whether the
//!   window's account is connected, connect it (`agent_window_enroll`, after asking the person here),
//!   and name the account and the device id the window attaches as. Without a provider every other
//!   server is refused with `not_trusted`.
//!
//! **The approval** is the public key the committed document made, in memory, bound to the window
//! label, that document's epoch and its origin (`ApprovedBrowsers::approve_window`). Everything the
//! page receives from here is a public value; what opens a session is the private half that never
//! leaves the document. A new commit, the window closing or the page signing out ends it
//! (`window_login::on_document_gone`), and every relayed frame asks [`frame_allowed`] again.
//!
//! **Which document** a call speaks for is stamped at the gate (`window_login::passes_gate`,
//! `window_login::agent_document`): the committed server document's own origin, or — for these
//! commands only — one of the app's own pages while the window's committed document is a bundled
//! page.
//!
//! The loopback is reached over IPC (`agent_loopback_frame`), not over the socket: an https page in
//! WKWebView cannot fetch `http://127.0.0.1` at all (mixed content). The frames are the sealed ones
//! the page would have sent; the request is given the document's origin and served by the loopback's
//! own handler, so the guard, the session binding and the relay protocol are unchanged.

use std::sync::Arc;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde::Serialize;
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager, Url};

use crate::crypto::keys::{jwk_to_public, PublicJwk};
use crate::runtime::{origins, RuntimeContext, SharedRuntime};
use crate::transport::{
    self, ApprovedBrowser, ApprovedBrowsers, LocalTransportHandle, WindowApproval,
    WindowApprovalRefused,
};

use super::server_trust::{ServerGrant, ServerStep, ServerTrust, ServerWindow};
use super::window_login::CommittedDocument;
use super::window_login;

/// Why a window is not given the agent. The strings are the page's (`agent/relay/appWindow.ts`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// Not a window that takes the agent, or a bundled-page document in one that is not on a
    /// bundled page now.
    NotServerWindow,
    /// Plain http to anything but this machine, or no web origin at all.
    InsecureOrigin,
    /// The loopback listener or the protected store is not there.
    Unavailable,
    /// The window's document changed while the request was being answered.
    DocumentChanged,
    /// A relayed frame from a window that holds no approval for its current document.
    NotAttached,
    /// A key that is not a P-256 point, or an id that is not one.
    BadKey,
    /// An enrolment request that is not a JSON object, or is larger than the base hands on
    /// (`agent_window_enroll`).
    BadRequest,
    /// A server window on an origin that is not the app's own running Standalone server (T2), in an
    /// app whose feature trusts no other server (T3).
    NotTrusted,
    /// The feature's own reason for a server window it does not (yet) trust (`shell::server_trust`).
    Refused(&'static str),
}

impl Refusal {
    pub fn code(self) -> &'static str {
        match self {
            Refusal::NotServerWindow => "not_server_window",
            Refusal::InsecureOrigin => "insecure_origin",
            Refusal::Unavailable => "unavailable",
            Refusal::DocumentChanged => "document_changed",
            Refusal::NotAttached => "not_attached",
            Refusal::BadKey => "bad_key",
            Refusal::BadRequest => "bad_request",
            Refusal::NotTrusted => "not_trusted",
            Refusal::Refused(code) => code,
        }
    }
}

fn refuse<T>(refusal: Refusal) -> Result<T, String> {
    Err(refusal.code().to_string())
}

/// https, or plain http to this machine. A server on the LAN over http is left out: anyone on the network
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
    if window_login::agent_document(label).as_ref() != Some(&document) {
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
    if window_login::agent_document(label) != Some(document) {
        browsers.revoke_window_if(label, epoch);
        return Err(Refusal::DocumentChanged);
    }
    Ok(replaced)
}

// ---------------------------------------------------------------------------
// The trust decision (T1, T2)
// ---------------------------------------------------------------------------

/// How far a window that may attach is trusted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trust {
    /// T1: the app's own bundled page, filed under `origins::BUNDLED_ORIGIN`.
    Bundled,
    /// T2: a server window on the origin of the app's own running Standalone server.
    #[cfg(feature = "standalone")]
    Standalone,
    /// T3: a server window whose account's connection the feature holds (`shell::server_trust`).
    #[cfg(feature = "servers")]
    Server,
}

/// The windows a bundled page takes the agent in: the agent, settings and chat windows (the chat
/// window is the small chat the feature's page opens), the feature's windows, and the server windows
/// with that module. Not the runner guide, the confirmation or log window, and not an external window,
/// whatever page they show.
fn takes_the_agent(label: &str) -> bool {
    use super::app_windows::AppWindow;
    is_server_window(label) || matches!(AppWindow::from_label(label), Some(AppWindow::Agent | AppWindow::Settings | AppWindow::App | AppWindow::Chat))
}

/// A window that shows servers. None without the `servers` module, so no web origin is ever a
/// window's document that could be trusted.
fn is_server_window(_label: &str) -> bool {
    #[cfg(feature = "servers")]
    return super::servers::is_server_window(_label);
    #[cfg(not(feature = "servers"))]
    false
}

/// Who may attach, from five facts the window system and the feature reported: the window, the
/// document stamped at the gate (`window_login::agent_document`), whether that window's committed
/// document is a bundled page now (`window_login::on_bundled_page`), whether the origin is the app's
/// own Standalone server, running now (`standalone::is_live_origin`), and whether the feature holds
/// a connection of the window's account to that server (`ServerTrust::holds`). Anything this does
/// not name is refused.
///
/// The caller has already required `window_login::agent_document(label) == Some(document)`.
pub fn decide(
    label: &str,
    document: &(String, u64),
    bundled_now: bool,
    own_standalone: bool,
    server_holds: bool,
) -> Result<Trust, Refusal> {
    let origin = document.0.as_str();
    if origin == origins::BUNDLED_ORIGIN {
        return if bundled_now && takes_the_agent(label) {
            Ok(Trust::Bundled)
        } else {
            Err(Refusal::NotServerWindow)
        };
    }
    if !is_server_window(label) {
        return Err(Refusal::NotServerWindow);
    }
    if !secure_origin(origin) {
        return Err(Refusal::InsecureOrigin);
    }
    #[cfg(feature = "standalone")]
    if own_standalone {
        return Ok(Trust::Standalone);
    }
    // Without the module the flag means nothing: there is no T2 to give.
    #[cfg(not(feature = "standalone"))]
    let _ = own_standalone;
    // T3: only for a window that is a server window (above), so the flag means nothing without the
    // `servers` module.
    #[cfg(feature = "servers")]
    if server_holds {
        return Ok(Trust::Server);
    }
    #[cfg(not(feature = "servers"))]
    let _ = server_holds;
    Err(Refusal::NotTrusted)
}

/// The app's feature's rules for other servers' windows, if it has any.
fn provider() -> Option<&'static dyn ServerTrust> {
    crate::feature::server_trust()
}

/// Whether the feature holds the connection the window `label`'s current approval was made for: the
/// per-frame half of T3, from memory.
fn server_holds(server: Option<&dyn ServerTrust>, transport: &transport::local::LocalTransport, label: &str, origin: &str) -> bool {
    let Some(server) = server else {
        return false;
    };
    transport
        .browsers
        .window_approval(label)
        .is_some_and(|w| w.entry.deployment_id == origin && server.holds(origin, &w.entry.principal))
}

/// Whether `origin` is the app's own Standalone server, running now (`standalone::is_live_origin`).
/// Always `false` in a build without the module, which is what keeps [`decide`] from T2 there.
fn own_standalone(_app: &AppHandle, _origin: &str) -> bool {
    #[cfg(feature = "standalone")]
    return crate::standalone::is_live_origin(_app, _origin);
    #[cfg(not(feature = "standalone"))]
    false
}

/// This install's device id: `dev_` and 22 base64url characters of SHA-256 over the device
/// identity's public key. Stable, and made here rather than by a server.
pub fn local_device_id(device_public: &PublicJwk) -> Option<String> {
    let public = jwk_to_public(device_public).ok()?;
    let digest = Sha256::digest(crate::crypto::keys::public_sec1(&public));
    Some(format!("dev_{}", &URL_SAFE_NO_PAD.encode(digest)[..22]))
}

/// Approves the key `document` made in `label`, at the level `decide` gave it, and answers what the
/// page connects with. The document must still be the window's (`window_login::agent_document`),
/// before and after the approval goes in (`install_if_current`). `grant` is what the feature
/// established for a T3 window — its account and the device id its server knows — and nothing for
/// T1 and T2, which take this install's own.
#[allow(clippy::too_many_arguments)]
pub fn attach_window(
    transport: &transport::local::LocalTransport,
    ctx: &dyn RuntimeContext,
    label: &str,
    document: &(String, u64),
    trust: Trust,
    grant: Option<&ServerGrant>,
    browser_key_id: &str,
    browser_public_key: &PublicJwk,
) -> Result<WindowPairing, Refusal> {
    if window_login::agent_document(label).as_ref() != Some(document) {
        return Err(Refusal::DocumentChanged);
    }
    if !browser_key_id.starts_with("brw_") || browser_key_id.len() > 64 {
        return Err(Refusal::BadKey);
    }
    let public = jwk_to_public(browser_public_key).map_err(|_| Refusal::BadKey)?;
    let device_public_jwk = transport.device_public_jwk().ok_or(Refusal::Unavailable)?;
    let (device_id, principal) = match grant {
        // A server account named like no account, or like the app's own, would read the app's own
        // conversations (`conversations::seen_by`) and hold its grants (security review M3).
        Some(grant) if !server_principal_ok(&grant.principal) => return Err(Refusal::NotTrusted),
        Some(grant) => (grant.device_id.clone(), grant.principal.clone()),
        None => (
            local_device_id(&device_public_jwk).ok_or(Refusal::Unavailable)?,
            origins::LOCAL_ACCOUNT.to_string(),
        ),
    };
    let origin = document.0.clone();

    // The row conversations and commands hang off. `ensure_origin` takes the pseudo-origin only as
    // `Bundled` and a web origin only as anything else, so a trust that does not fit the document
    // stops here.
    let (kind, shown_as) = match trust {
        Trust::Bundled => (origins::TrustKind::Bundled, env!("BRAND_PRODUCT_NAME")),
        #[cfg(feature = "standalone")]
        Trust::Standalone => (origins::TrustKind::Standalone, crate::standalone::entry_label()),
        // The host is the name the user picked it by; they may rename it in the settings window.
        #[cfg(feature = "servers")]
        Trust::Server => (origins::TrustKind::Server, ""),
    };
    // A T3 window attaches as its grant's account, and the others as the app's own: one without the
    // other is a caller that did not ask the feature, or a feature that answered for another window.
    #[cfg(feature = "servers")]
    let consistent = matches!(trust, Trust::Server) == grant.is_some();
    #[cfg(not(feature = "servers"))]
    let consistent = grant.is_none();
    if !consistent {
        return Err(Refusal::NotTrusted);
    }
    match origins::ensure_origin(ctx, &origin, kind, shown_as) {
        Ok(_) => {}
        Err(origins::OriginError::InvalidUrl { .. }) => return Err(Refusal::NotTrusted),
        Err(e) => {
            eprintln!("[relay] 앱 창: {origin} 을 기록하지 못했습니다: {e}");
            return Err(Refusal::Unavailable);
        }
    }

    let pairing_id = random_pairing_id();
    let entry = ApprovedBrowser {
        deployment_id: origin.clone(),
        browser_key_id: browser_key_id.to_string(),
        identity_public: p256::ecdsa::VerifyingKey::from(&public),
        pairing_id: pairing_id.clone(),
        device_id: device_id.clone(),
        principal,
    };
    if let Some(replaced) = install_if_current(&transport.browsers, label, document.clone(), entry)? {
        transport
            .sessions
            .revoke_browser(&replaced.deployment_id, &replaced.browser_key_id);
    }
    eprintln!("[relay] 앱 창 {label} 에 {origin} 의 에이전트를 연결했습니다 ({trust:?})");
    Ok(WindowPairing {
        deployment_id: origin,
        device_id,
        loopback_port: transport.guard.config().port,
        device_public_jwk,
        browser_key_id: browser_key_id.to_string(),
        pairing_id,
    })
}

/// Whether one relayed frame from `label` may go through, asked again on every frame: the stamped
/// document is still the window's, it would still be given the agent now (for T1 the window is still
/// on a bundled page, for T2 the origin is still the running Standalone server's, for T3 the feature
/// `server` still holds the connection of the account the window attached as), and the window's
/// approval is this document's — its origin and its epoch.
pub fn frame_allowed(
    transport: &transport::local::LocalTransport,
    label: &str,
    document: &(String, u64),
    bundled_now: bool,
    own_standalone: bool,
    server: Option<&dyn ServerTrust>,
) -> Result<(), Refusal> {
    if window_login::agent_document(label).as_ref() != Some(document) {
        return Err(Refusal::DocumentChanged);
    }
    let holds = server_holds(server, transport, label, &document.0);
    decide(label, document, bundled_now, own_standalone, holds)?;
    let attached = transport
        .browsers
        .window_approval(label)
        .is_some_and(|w| w.epoch == document.1 && w.entry.deployment_id == document.0);
    if !attached {
        return Err(Refusal::NotAttached);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// The commands
// ---------------------------------------------------------------------------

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

/// [`decide`] on what the window system says about `label` now, for the document stamped at the
/// gate — which must still be the window's. T1 and T2 only: a T3 window comes back `NotTrusted`, and
/// the callers ask the feature ([`by_the_feature`]).
fn trust_of(app: &AppHandle, label: &str, document: &(String, u64)) -> Result<Trust, Refusal> {
    if window_login::agent_document(label).as_ref() != Some(document) {
        return Err(Refusal::DocumentChanged);
    }
    decide(
        label,
        document,
        window_login::on_bundled_page(label),
        own_standalone(app, &document.0),
        false,
    )
}

/// The feature that decides a window [`trust_of`] refused `not_trusted` — a server window on a
/// secure origin that is not the app's own — or that refusal when there is none.
fn by_the_feature(refused: Refusal) -> Result<&'static dyn ServerTrust, Refusal> {
    match (refused, provider()) {
        (Refusal::NotTrusted, Some(server)) => Ok(server),
        _ => Err(refused),
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentWindowStatus {
    /// `ready` (attach), `needs_enrollment` (a T3 window whose account this computer is not
    /// connected to yet: `agent_window_enroll` first) or `unavailable` (see `reason`).
    pub state: &'static str,
    pub reason: Option<&'static str>,
    /// How far the window is trusted when it may attach: `bundled` (T1), `standalone` (T2) or
    /// `server` (T3, the feature's) — what a page needs to offer only the actions its level has.
    pub level: Option<&'static str>,
}

impl Trust {
    /// The level's name, as `agent_window_status` reports it.
    pub fn level(self) -> &'static str {
        match self {
            Trust::Bundled => "bundled",
            #[cfg(feature = "standalone")]
            Trust::Standalone => "standalone",
            #[cfg(feature = "servers")]
            Trust::Server => "server",
        }
    }
}

/// Whether this window may have the agent.
#[tauri::command]
pub async fn agent_window_status(
    app: AppHandle,
    window: tauri::WebviewWindow,
    document: CommittedDocument,
) -> Result<AgentWindowStatus, String> {
    let label = window.label();
    let document = document.pair();
    let state = match trust_of(&app, label, &document) {
        Ok(trust) => Ok(("ready", trust.level())),
        Err(refused) => match by_the_feature(refused) {
            Ok(server) => server
                .status(ServerWindow { app: &app, label, document: &document })
                .await
                .map(|step| match step {
                    ServerStep::Attach => "ready",
                    ServerStep::Enroll => "needs_enrollment",
                })
                .map_err(Refusal::Refused)
                .and_then(|state| Ok((state, server_trust_level()?.level()))),
            Err(refusal) => Err(refusal),
        },
    };
    let answer = state.and_then(|state| {
        runtime(&app)?;
        loopback(&app)?;
        Ok(state)
    });
    Ok(match answer {
        Ok((state, level)) => AgentWindowStatus { state, reason: None, level: Some(level) },
        Err(refusal) => AgentWindowStatus {
            state: "unavailable",
            reason: Some(refusal.code()),
            level: None,
        },
    })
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
    let label = window.label().to_string();
    let document = document.pair();
    let decided = match trust_of(&app, &label, &document) {
        Ok(trust) => Ok((trust, None)),
        Err(refused) => match by_the_feature(refused) {
            Ok(server) => server
                .attach(ServerWindow { app: &app, label: &label, document: &document })
                .await
                .map_err(Refusal::Refused)
                .and_then(|grant| Ok((server_trust_level()?, Some(grant)))),
            Err(refusal) => Err(refusal),
        },
    };
    let attached = decided.and_then(|(trust, grant)| {
        let ctx = runtime(&app)?;
        let transport = loopback(&app)?;
        let pairing = attach_window(
            &transport,
            ctx.as_ref(),
            &label,
            &document,
            trust,
            grant.as_ref(),
            &browser_key_id,
            &browser_public_key,
        )?;
        if let Err(e) = crate::commands_settings::refresh(&app, ctx.as_ref()) {
            eprintln!("[relay] 서버 목록을 갱신하지 못했습니다: {}", e.message);
        }
        Ok(pairing)
    });
    attached.or_else(refuse)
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
    let document = document.pair();
    let transport = loopback(&app).map_err(|r| r.code().to_string())?;
    // Only a window whose current document holds an approval, and would still be given the agent:
    // the relay is for the agent this module attached, not a general way for a page to reach the port.
    let allowed = frame_allowed(
        &transport,
        &label,
        &document,
        window_login::on_bundled_page(&label),
        own_standalone(&app, &document.0),
        provider(),
    );
    if let Err(refusal) = allowed {
        return refuse(refusal);
    }
    transport::local::relay_from_window(transport, &document.0, &method, &path, &headers, body).await
}

/// The level a window the feature granted attaches at: T3, which exists only with the `servers`
/// module — and without it no window ever reaches the feature (`decide` refuses it first).
fn server_trust_level() -> Result<Trust, Refusal> {
    #[cfg(feature = "servers")]
    return Ok(Trust::Server);
    #[cfg(not(feature = "servers"))]
    Err(Refusal::NotTrusted)
}

/// The most a page may hand the feature to connect its account with (`agent_window_enroll`), as
/// JSON. A registration needs a few ids and a public key; the base reads none of it.
pub const ENROLL_REQUEST_LIMIT: usize = 16 * 1024;

/// Connects this computer to the account of a T3 window, with what the window's page sends for the
/// feature's own registration: one JSON object of at most [`ENROLL_REQUEST_LIMIT`] bytes, which the
/// base does not read and the feature checks field by field (the page is a remote one). Answers
/// what the feature answers. Only for a window the feature decides ([`by_the_feature`]): T1 and T2
/// have nothing to register, and are refused `not_trusted` here.
#[cfg(feature = "servers")]
#[tauri::command]
pub async fn agent_window_enroll(
    app: AppHandle,
    window: tauri::WebviewWindow,
    document: CommittedDocument,
    request: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let label = window.label().to_string();
    let document = document.pair();
    let server = match trust_of(&app, &label, &document) {
        Ok(_) => Err(Refusal::NotTrusted),
        Err(refused) => by_the_feature(refused),
    };
    let server = match server {
        Ok(server) => server,
        Err(refusal) => return refuse(refusal),
    };
    if !enroll_request_fits(&request) {
        return refuse(Refusal::BadRequest);
    }
    // One registration of an origin at a time, and none for a while after the feature refused one
    // (security review L3): a page cannot keep a confirmation window of the feature's up, or
    // hammer its server, by calling again and again.
    let ticket = match enroll_gate().begin(&document.0, std::time::Instant::now()) {
        Ok(ticket) => ticket,
        Err(code) => return refuse(Refusal::Refused(code)),
    };
    let answer = server
        .enroll(ServerWindow { app: &app, label: &label, document: &document }, request)
        .await;
    if answer.is_err() {
        enroll_gate().refused(&document.0, std::time::Instant::now());
    }
    drop(ticket);
    answer.or_else(|code| refuse(Refusal::Refused(code)))
}

/// How long an origin's registration is not tried again after the feature refused one.
pub const ENROLL_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(10);

/// `agent_window_enroll`'s limit per origin: one in flight, and [`ENROLL_COOLDOWN`] after a
/// refusal. The page's request is parsed by the IPC layer before any command sees it; what the base
/// bounds is what it hands on ([`ENROLL_REQUEST_LIMIT`]) and how often.
#[derive(Default)]
pub struct EnrollGate {
    state: std::sync::Mutex<(std::collections::HashSet<String>, std::collections::HashMap<String, std::time::Instant>)>,
}

/// One origin's registration in flight; dropping it lets the origin register again.
pub struct EnrollTicket<'a> {
    gate: &'a EnrollGate,
    origin: String,
}

impl Drop for EnrollTicket<'_> {
    fn drop(&mut self) {
        if let Ok(mut s) = self.gate.state.lock() {
            s.0.remove(&self.origin);
        }
    }
}

impl EnrollGate {
    /// `Err("enroll_busy")` while one of the origin's is in flight, `Err("enroll_cooling_down")`
    /// inside the cooldown after a refusal; a lock that cannot be taken refuses (fail closed).
    pub fn begin(&self, origin: &str, now: std::time::Instant) -> Result<EnrollTicket<'_>, &'static str> {
        let mut s = self.state.lock().map_err(|_| "enroll_busy")?;
        if s.1.get(origin).is_some_and(|at| now.saturating_duration_since(*at) < ENROLL_COOLDOWN) {
            return Err("enroll_cooling_down");
        }
        if !s.0.insert(origin.to_string()) {
            return Err("enroll_busy");
        }
        Ok(EnrollTicket { gate: self, origin: origin.to_string() })
    }

    /// The feature refused the origin's registration at `now`.
    pub fn refused(&self, origin: &str, now: std::time::Instant) {
        if let Ok(mut s) = self.state.lock() {
            s.1.insert(origin.to_string(), now);
        }
    }
}

#[cfg(feature = "servers")]
fn enroll_gate() -> &'static EnrollGate {
    static GATE: std::sync::OnceLock<EnrollGate> = std::sync::OnceLock::new();
    GATE.get_or_init(EnrollGate::default)
}

/// Whether a page's enrolment request is the shape the base hands on: a JSON object, no larger than
/// [`ENROLL_REQUEST_LIMIT`] once written.
pub fn enroll_request_fits(request: &serde_json::Value) -> bool {
    request.is_object() && serde_json::to_vec(request).is_ok_and(|bytes| bytes.len() <= ENROLL_REQUEST_LIMIT)
}

/// The page's own "connect again" (a person's click): the feature may ask the person again, or turn
/// a connection it ended back on. Answers whether anything changed. Nothing for T1 and T2.
#[cfg(feature = "servers")]
#[tauri::command]
pub async fn agent_window_retry(
    app: AppHandle,
    window: tauri::WebviewWindow,
    document: CommittedDocument,
) -> Result<bool, String> {
    let label = window.label().to_string();
    let document = document.pair();
    let server = match trust_of(&app, &label, &document) {
        Ok(_) => return Ok(false),
        Err(refused) => by_the_feature(refused),
    };
    let Ok(server) = server else {
        return Ok(false);
    };
    Ok(server
        .retry(ServerWindow { app: &app, label: &label, document: &document })
        .await
        .unwrap_or(false))
}

// ---------------------------------------------------------------------------
// Endings
// ---------------------------------------------------------------------------

/// Whether a feature's T3 grant names an account a window may act as (`origins::server_principal_ok`).
pub use crate::runtime::origins::server_principal_ok;

/// Drops `label`'s approval and closes its sessions. What `window_login::on_document_gone` calls.
pub fn end_window(transport: &transport::local::LocalTransport, label: &str) {
    if let Some(entry) = transport.browsers.revoke_window(label) {
        let closed = transport
            .sessions
            .revoke_browser(&entry.deployment_id, &entry.browser_key_id);
        eprintln!("[relay] 앱 창 {label} 의 에이전트 연결을 닫았습니다 (세션 {closed}개)");
    }
}

/// Drops every window approval on one server, and ends its grants: it was removed from the picker
/// (U8 — the registration itself stays; removing it is the settings window's).
pub fn end_origin(app: &AppHandle, origin: &str) {
    if let Ok(transport) = loopback(app) {
        end_origin_on(&transport, origin);
    }
}

/// Drops the window approvals of one account on one origin, and their sessions, and ends what this
/// computer granted that account there (S-01, `Elevations::end_account`): that account's connection
/// ended (T3). The origin's other accounts keep theirs.
pub fn end_principal_on(transport: &transport::local::LocalTransport, origin: &str, principal: &str) {
    if let Some(core) = transport.core() {
        core.elevations().end_account(origin, Some(principal));
    }
    for entry in transport.browsers.revoke_windows_of(origin, principal) {
        transport
            .sessions
            .revoke_browser(&entry.deployment_id, &entry.browser_key_id);
    }
}

/// [`end_origin`] on a transport in hand: every window approval of `origin` and its sessions, and
/// what this computer granted the origin's pages (S-01, `Elevations::end_origin`) — the person took
/// the server off the list, or removed it (second security review L1).
pub fn end_origin_on(transport: &transport::local::LocalTransport, origin: &str) {
    if let Some(core) = transport.core() {
        core.elevations().end_origin(origin);
    }
    for entry in transport.browsers.revoke_windows_for(origin) {
        transport
            .sessions
            .revoke_browser(&entry.deployment_id, &entry.browser_key_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Security review L3: one registration per origin at a time, and none inside the cooldown
    /// after a refusal; another origin is not held up.
    #[test]
    fn an_origins_registration_is_one_at_a_time_and_cools_down_after_a_refusal() {
        let gate = EnrollGate::default();
        let t0 = std::time::Instant::now();
        let first = gate.begin("https://a.example.com", t0).expect("free");
        assert_eq!(gate.begin("https://a.example.com", t0).err(), Some("enroll_busy"));
        assert!(gate.begin("https://b.example.com", t0).is_ok(), "another origin");
        drop(first);
        assert!(gate.begin("https://a.example.com", t0).is_ok(), "released");
        gate.refused("https://a.example.com", t0);
        assert_eq!(gate.begin("https://a.example.com", t0 + std::time::Duration::from_secs(1)).err(), Some("enroll_cooling_down"));
        assert!(gate.begin("https://a.example.com", t0 + ENROLL_COOLDOWN).is_ok());
    }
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
            principal: origins::LOCAL_ACCOUNT.into(),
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

    /// What [`decide`] gives the facts of T2: the level itself with the `standalone` module, and
    /// without it the refusal every other server gets.
    #[cfg(feature = "standalone")]
    const T2: Result<Trust, Refusal> = Ok(Trust::Standalone);
    #[cfg(all(feature = "servers", not(feature = "standalone")))]
    const T2: Result<Trust, Refusal> = Err(Refusal::NotTrusted);

    /// T1 only for the pseudo-origin, on a bundled page, in a window that takes the agent; T2 only
    /// for a server window on the running Standalone server's origin over a secure address, and only
    /// with the module; every other combination is a refusal. The app's own windows here; the server
    /// windows' rows below, with that module.
    #[test]
    fn the_decision_is_bundled_standalone_or_a_refusal() {
        use origins::BUNDLED_ORIGIN as BUNDLED;
        const OWN: &str = "http://127.0.0.1:20000";
        let doc = |origin: &str| (origin.to_string(), 7);
        let cases: &[(&str, &str, bool, bool, Result<Trust, Refusal>)] = &[
            // T1.
            ("settings", BUNDLED, true, false, Ok(Trust::Bundled)),
            ("agent", BUNDLED, true, true, Ok(Trust::Bundled)),
            // The small chat window the feature's page opens.
            ("chat", BUNDLED, true, false, Ok(Trust::Bundled)),
            ("chat", BUNDLED, false, false, Err(Refusal::NotServerWindow)),
            ("chat", OWN, false, true, Err(Refusal::NotServerWindow)),
            // The runner guide does not take the agent.
            ("guide", BUNDLED, true, false, Err(Refusal::NotServerWindow)),
            ("agent", BUNDLED, false, true, Err(Refusal::NotServerWindow)),
            ("confirm", BUNDLED, true, false, Err(Refusal::NotServerWindow)),
            ("logs", BUNDLED, true, false, Err(Refusal::NotServerWindow)),
            ("ext-1", BUNDLED, true, false, Err(Refusal::NotServerWindow)),
            ("t-unknown", BUNDLED, true, false, Err(Refusal::NotServerWindow)),
            ("", BUNDLED, true, false, Err(Refusal::NotServerWindow)),
            // No app window is a server window, whatever its document.
            ("settings", OWN, false, true, Err(Refusal::NotServerWindow)),
            ("agent", "https://issue.example.com", true, true, Err(Refusal::NotServerWindow)),
            ("ext-1", OWN, false, true, Err(Refusal::NotServerWindow)),
            ("confirm", OWN, false, true, Err(Refusal::NotServerWindow)),
            ("logs", OWN, false, true, Err(Refusal::NotServerWindow)),
        ];
        for (label, origin, bundled_now, own, expected) in cases {
            assert_eq!(
                decide(label, &doc(origin), *bundled_now, *own, false),
                *expected,
                "{label} on {origin:?}, bundled {bundled_now}, own {own}"
            );
        }
        // The feature's window holds a small chat, and so does each further one; a label of its
        // pattern the app never makes is no window of the app's.
        let f = crate::feature::app();
        let windows = std::iter::once(f.label.to_string()).chain((2..=f.max_windows).map(|n| f.window_label(n)));
        for label in windows {
            assert_eq!(decide(&label, &doc(BUNDLED), true, false, false), Ok(Trust::Bundled), "{label}");
            assert_eq!(decide(&label, &doc(BUNDLED), false, false, false), Err(Refusal::NotServerWindow), "{label}");
            assert_eq!(decide(&label, &doc(OWN), false, true, false), Err(Refusal::NotServerWindow), "{label}");
        }
        for label in [f.window_label(f.max_windows + 1), format!("{}-x", f.label)] {
            assert_eq!(decide(&label, &doc(BUNDLED), true, false, false), Err(Refusal::NotServerWindow), "{label}");
        }
    }

    /// The same decision in the windows that show servers.
    #[cfg(feature = "servers")]
    #[test]
    fn the_decision_in_a_server_window_is_bundled_standalone_or_a_refusal() {
        use origins::BUNDLED_ORIGIN as BUNDLED;
        const OWN: &str = "http://127.0.0.1:20000";
        let doc = |origin: &str| (origin.to_string(), 7);
        let cases: &[(&str, &str, bool, bool, Result<Trust, Refusal>)] = &[
            // T1.
            ("main", BUNDLED, true, false, Ok(Trust::Bundled)),
            ("server-3", BUNDLED, true, false, Ok(Trust::Bundled)),
            ("main", BUNDLED, true, true, Ok(Trust::Bundled)),
            ("main", BUNDLED, false, false, Err(Refusal::NotServerWindow)),
            ("main", BUNDLED, false, true, Err(Refusal::NotServerWindow)),
            // T2.
            ("main", OWN, false, true, T2),
            ("server-3", OWN, false, true, T2),
            ("server-3", OWN, true, true, T2),
            ("main", OWN, false, false, Err(Refusal::NotTrusted)),
            // Every other server is the feature's (T3): refused until it holds the window's
            // connection, whatever the other facts say.
            ("main", "https://issue.example.com", false, false, Err(Refusal::NotTrusted)),
            ("main", "https://issue.example.com", true, false, Err(Refusal::NotTrusted)),
            ("main", "http://127.0.0.1:20001", false, false, Err(Refusal::NotTrusted)),
            ("main", "http://10.0.0.5:4000", false, true, Err(Refusal::InsecureOrigin)),
            // Documents that are no server's and not the pseudo-origin.
            ("main", "tauri://localhost", true, true, Err(Refusal::InsecureOrigin)),
            ("main", "null", true, true, Err(Refusal::InsecureOrigin)),
            ("main", "", true, true, Err(Refusal::InsecureOrigin)),
            ("main", "app://bundled/", true, true, Err(Refusal::InsecureOrigin)),
            ("main", "APP://BUNDLED", true, true, Err(Refusal::InsecureOrigin)),
        ];
        for (label, origin, bundled_now, own, expected) in cases {
            assert_eq!(
                decide(label, &doc(origin), *bundled_now, *own, false),
                *expected,
                "{label} on {origin:?}, bundled {bundled_now}, own {own}"
            );
        }
    }

    /// T3: the feature's word that it holds the window's connection makes a server window on a
    /// secure origin trusted — and nothing else: not an insecure origin, not an app window, not the
    /// bundled pseudo-origin in a window that is no longer on a bundled page. The app's own Standalone
    /// stays T2 whatever the feature says.
    #[cfg(feature = "servers")]
    #[test]
    fn the_features_word_trusts_a_secure_server_window_and_nothing_else() {
        use origins::BUNDLED_ORIGIN as BUNDLED;
        let doc = |origin: &str| (origin.to_string(), 7);
        let cases: &[(&str, &str, bool, bool, Result<Trust, Refusal>)] = &[
            ("main", "https://issue.example.com", false, false, Ok(Trust::Server)),
            ("server-4", "http://localhost:5173", false, false, Ok(Trust::Server)),
            ("server-4", "http://127.0.0.1:4000", false, false, Ok(Trust::Server)),
            ("main", "http://10.0.0.5:4000", false, false, Err(Refusal::InsecureOrigin)),
            ("main", "http://issue.local", false, false, Err(Refusal::InsecureOrigin)),
            ("main", "tauri://localhost", false, false, Err(Refusal::InsecureOrigin)),
            ("settings", "https://issue.example.com", false, false, Err(Refusal::NotServerWindow)),
            ("agent", "https://issue.example.com", false, false, Err(Refusal::NotServerWindow)),
            ("ext-1", "https://issue.example.com", false, false, Err(Refusal::NotServerWindow)),
            ("main", BUNDLED, false, false, Err(Refusal::NotServerWindow)),
            ("main", BUNDLED, true, false, Ok(Trust::Bundled)),
        ];
        for (label, origin, bundled_now, own, expected) in cases {
            assert_eq!(
                decide(label, &doc(origin), *bundled_now, *own, true),
                *expected,
                "{label} on {origin:?}, bundled {bundled_now}, own {own}"
            );
        }
        #[cfg(feature = "standalone")]
        assert_eq!(decide("main", &doc("http://127.0.0.1:20000"), false, true, true), Ok(Trust::Standalone));
    }

    /// Without the `standalone` module there is no T2 at all: no window, document, origin or flag
    /// gets anything but T1 — and that only for the pseudo-origin. `Trust` has one level then, which
    /// the match below holds at compile time.
    #[cfg(not(feature = "standalone"))]
    #[test]
    fn without_the_module_nothing_but_the_bundled_origin_is_ever_trusted() {
        let labels = ["main", "server-1", "server-3", "settings", crate::feature::app().label, "agent", "logs", "confirm", "ext-1", "t-x", ""];
        let origins = [
            "http://127.0.0.1:20000",
            "http://localhost:5173",
            "http://[::1]:4000",
            "https://issue.example.com",
            "http://10.0.0.5:4000",
            "tauri://localhost",
            "app://bundled/",
            "APP://BUNDLED",
            "null",
            "",
        ];
        for label in labels {
            for origin in origins {
                for bundled_now in [false, true] {
                    for own in [false, true] {
                        let decided = decide(label, &(origin.to_string(), 7), bundled_now, own, false);
                        assert!(decided.is_err(), "{label} on {origin:?}, bundled {bundled_now}, own {own}: {decided:?}");
                    }
                }
            }
        }
        #[cfg(not(feature = "servers"))]
        match Trust::Bundled {
            Trust::Bundled => {}
        }
    }

    /// Without the `servers` module there is no server window, so no word of the app's feature makes
    /// any window trusted (T3): `Trust::Server` does not exist in that build.
    #[cfg(not(feature = "servers"))]
    #[test]
    fn without_server_windows_the_features_word_trusts_nothing() {
        for origin in ["https://issue.example.com", "http://127.0.0.1:4000", "http://localhost:5173"] {
            for label in ["main", "server-1", "agent", "settings", crate::feature::app().label] {
                for bundled_now in [false, true] {
                    for own in [false, true] {
                        let decided = decide(label, &(origin.to_string(), 7), bundled_now, own, true);
                        assert!(decided.is_err(), "{label} on {origin}: {decided:?}");
                    }
                }
            }
        }
    }

    /// What `agent_window_enroll` hands the feature: a JSON object, no larger than the limit.
    #[test]
    fn an_enrolment_request_is_one_bounded_object() {
        assert!(enroll_request_fits(&serde_json::json!({ "registration": "r_1", "key": { "kty": "EC" } })));
        assert!(enroll_request_fits(&serde_json::json!({})));
        for not_an_object in [serde_json::json!([]), serde_json::json!("r_1"), serde_json::json!(7), serde_json::Value::Null] {
            assert!(!enroll_request_fits(&not_an_object), "{not_an_object}");
        }
        let just = "x".repeat(ENROLL_REQUEST_LIMIT - r#"{"a":""}"#.len());
        assert!(enroll_request_fits(&serde_json::json!({ "a": just })));
        assert!(!enroll_request_fits(&serde_json::json!({ "a": format!("{just}x") })));
    }

    #[test]
    fn the_device_id_is_this_installs_own_and_stable() {
        let key = |sk: &SecretKey| crate::crypto::keys::public_to_jwk(&sk.public_key());
        let (one, two) = (SecretKey::random(&mut OsRng), SecretKey::random(&mut OsRng));
        let id = local_device_id(&key(&one)).unwrap();
        assert!(id.starts_with("dev_") && id.len() == 26, "{id}");
        assert!(id[4..].chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
        assert_eq!(local_device_id(&key(&one)), Some(id.clone()));
        assert_ne!(local_device_id(&key(&two)), Some(id));
    }

    #[test]
    fn an_approval_is_not_left_for_a_document_that_moved_on_meanwhile() {
        let browsers = ApprovedBrowsers::new();
        let label = "server-aw-race";
        window_login::record_commit(label, &Url::parse(A).unwrap(), false);
        let read = window_login::current_document(label).unwrap();
        // The page reloads between the checks and the install.
        window_login::record_commit(label, &Url::parse(A).unwrap(), false);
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
    fn a_page_cannot_attach_under_a_key_id_another_window_holds() {
        let browsers = ApprovedBrowsers::new();
        let other = "server-aw-key-other";
        window_login::record_commit(other, &Url::parse(A).unwrap(), false);
        let theirs = window_login::current_document(other).unwrap();
        assert!(install_if_current(&browsers, other, theirs, entry("brw_taken")).is_ok());

        let label = "server-aw-key";
        window_login::record_commit(label, &Url::parse(A).unwrap(), false);
        let doc = window_login::current_document(label).unwrap();
        assert_eq!(
            install_if_current(&browsers, label, doc, entry("brw_taken")).map(|_| ()),
            Err(Refusal::BadKey)
        );
        assert_eq!(browsers.window_count(), 1);
        assert!(browsers.window_approval(label).is_none());
        window_login::forget_window(label);
        window_login::forget_window(other);
    }

    #[test]
    fn the_reason_codes_are_the_ones_the_page_knows() {
        // `APP_WINDOW_REASONS` in `packages/agent-client/src/relay/appWindow.ts` lists the base's; a
        // feature's own code (`Refused`) reads `unknown` there.
        let codes: Vec<&str> = [
            Refusal::NotServerWindow,
            Refusal::InsecureOrigin,
            Refusal::Unavailable,
            Refusal::DocumentChanged,
            Refusal::NotAttached,
            Refusal::BadKey,
            Refusal::BadRequest,
            Refusal::NotTrusted,
            Refusal::Refused("needs_enrollment"),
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
