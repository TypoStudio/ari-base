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
//! Every other server is refused with `not_trusted` until T3. There is no registration, no manifest,
//! no account lookup and no lease: the app made both surfaces itself. The account is
//! `origins::LOCAL_ACCOUNT`, the device id is this install's own ([`local_device_id`]).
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
    /// A server window on an origin that is not the app's own running Standalone server (T2). Every
    /// other server waits for T3.
    NotTrusted,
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
            Refusal::NotTrusted => "not_trusted",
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

/// Who may attach, from four facts the window system reported: the window, the document stamped at
/// the gate (`window_login::agent_document`), whether that window's committed document is a bundled
/// page now (`window_login::on_bundled_page`), and whether the origin is the app's own Standalone
/// server, running now (`standalone::is_live_origin`). Anything this does not name is refused.
///
/// The caller has already required `window_login::agent_document(label) == Some(document)`.
pub fn decide(
    label: &str,
    document: &(String, u64),
    bundled_now: bool,
    own_standalone: bool,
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
    // The T3 seam: a `trust_kind = 'server'` lookup goes here.
    #[cfg(feature = "standalone")]
    if own_standalone {
        return Ok(Trust::Standalone);
    }
    // Without the module the flag means nothing: there is no T2 to give.
    #[cfg(not(feature = "standalone"))]
    let _ = own_standalone;
    Err(Refusal::NotTrusted)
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
/// before and after the approval goes in (`install_if_current`).
pub fn attach_window(
    transport: &transport::local::LocalTransport,
    ctx: &dyn RuntimeContext,
    label: &str,
    document: &(String, u64),
    trust: Trust,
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
    let device_id = local_device_id(&device_public_jwk).ok_or(Refusal::Unavailable)?;
    let origin = document.0.clone();

    // The row conversations and commands hang off. `ensure_origin` takes the pseudo-origin only as
    // `Bundled` and a web origin only as anything else, so a trust that does not fit the document
    // stops here.
    let (kind, shown_as) = match trust {
        Trust::Bundled => (origins::TrustKind::Bundled, env!("BRAND_PRODUCT_NAME")),
        #[cfg(feature = "standalone")]
        Trust::Standalone => (origins::TrustKind::Standalone, crate::standalone::entry_label()),
    };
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
        // The app made both surfaces itself, so the window acts as the app's own account.
        principal: origins::LOCAL_ACCOUNT.to_string(),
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
/// on a bundled page, for T2 the origin is still the running Standalone server's), and the window's
/// approval is this document's — its origin and its epoch.
pub fn frame_allowed(
    transport: &transport::local::LocalTransport,
    label: &str,
    document: &(String, u64),
    bundled_now: bool,
    own_standalone: bool,
) -> Result<(), Refusal> {
    if window_login::agent_document(label).as_ref() != Some(document) {
        return Err(Refusal::DocumentChanged);
    }
    decide(label, document, bundled_now, own_standalone)?;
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
/// gate — which must still be the window's.
fn trust_of(app: &AppHandle, label: &str, document: &(String, u64)) -> Result<Trust, Refusal> {
    if window_login::agent_document(label).as_ref() != Some(document) {
        return Err(Refusal::DocumentChanged);
    }
    decide(
        label,
        document,
        window_login::on_bundled_page(label),
        own_standalone(app, &document.0),
    )
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentWindowStatus {
    /// `ready` (attach) or `unavailable` (see `reason`).
    pub state: &'static str,
    pub reason: Option<&'static str>,
}

/// Whether this window may have the agent.
#[tauri::command]
pub async fn agent_window_status(
    app: AppHandle,
    window: tauri::WebviewWindow,
    document: CommittedDocument,
) -> Result<AgentWindowStatus, String> {
    let answer = trust_of(&app, window.label(), &document.pair())
        .and_then(|_| runtime(&app))
        .and_then(|_| loopback(&app));
    Ok(match answer {
        Ok(_) => AgentWindowStatus { state: "ready", reason: None },
        Err(refusal) => AgentWindowStatus {
            state: "unavailable",
            reason: Some(refusal.code()),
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
    let attached = trust_of(&app, &label, &document).and_then(|trust| {
        let ctx = runtime(&app)?;
        let transport = loopback(&app)?;
        let pairing = attach_window(
            &transport,
            ctx.as_ref(),
            &label,
            &document,
            trust,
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
    );
    if let Err(refusal) = allowed {
        return refuse(refusal);
    }
    transport::local::relay_from_window(transport, &document.0, &method, &path, &headers, body).await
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
    for entry in transport.browsers.revoke_windows_for(origin) {
        transport
            .sessions
            .revoke_browser(&entry.deployment_id, &entry.browser_key_id);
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
                decide(label, &doc(origin), *bundled_now, *own),
                *expected,
                "{label} on {origin:?}, bundled {bundled_now}, own {own}"
            );
        }
        // The feature's window holds a small chat, and so does each further one; a label of its
        // pattern the app never makes is no window of the app's.
        let f = crate::feature::app();
        let windows = std::iter::once(f.label.to_string()).chain((2..=f.max_windows).map(|n| f.window_label(n)));
        for label in windows {
            assert_eq!(decide(&label, &doc(BUNDLED), true, false), Ok(Trust::Bundled), "{label}");
            assert_eq!(decide(&label, &doc(BUNDLED), false, false), Err(Refusal::NotServerWindow), "{label}");
            assert_eq!(decide(&label, &doc(OWN), false, true), Err(Refusal::NotServerWindow), "{label}");
        }
        for label in [f.window_label(f.max_windows + 1), format!("{}-x", f.label)] {
            assert_eq!(decide(&label, &doc(BUNDLED), true, false), Err(Refusal::NotServerWindow), "{label}");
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
            // Every other server waits for T3, whatever the other facts say.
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
                decide(label, &doc(origin), *bundled_now, *own),
                *expected,
                "{label} on {origin:?}, bundled {bundled_now}, own {own}"
            );
        }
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
                        let decided = decide(label, &(origin.to_string(), 7), bundled_now, own);
                        assert!(decided.is_err(), "{label} on {origin:?}, bundled {bundled_now}, own {own}: {decided:?}");
                    }
                }
            }
        }
        match Trust::Bundled {
            Trust::Bundled => {}
        }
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
        // `packages/agent-client/src/relay/appWindow.ts` maps these; it reads `not_trusted` as
        // `unknown` until P5 adds it.
        let codes: Vec<&str> = [
            Refusal::NotServerWindow,
            Refusal::InsecureOrigin,
            Refusal::Unavailable,
            Refusal::DocumentChanged,
            Refusal::NotAttached,
            Refusal::BadKey,
            Refusal::NotTrusted,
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
