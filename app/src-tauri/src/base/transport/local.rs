//! The loopback listener and the `/v1` routes (RLY-2-5, decision D2, design §6).
//!
//! Binds `127.0.0.1` — and `::1` when configured — on port 27411, falling back to an OS-assigned
//! port when that one is taken. **Never `0.0.0.0`**: design §6 is explicit that the API is not
//! opened on a LAN address, and a bind is the one place that rule can be broken silently.
//!
//! The chosen port is reported through [`LocalTransportInfo`]. App windows do not need it: their
//! pages reach these routes over IPC (`relay_from_window`), not over the socket.

use std::convert::Infallible;
use std::io;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener as StdTcpListener};
use std::sync::{Arc, Mutex, OnceLock};

use http_body_util::{BodyExt, Full, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::header::{HeaderValue, CACHE_CONTROL, CONTENT_TYPE, VARY};
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use tokio::net::TcpListener;
use tokio::sync::watch;

use crate::crypto::frame::Frame;
use crate::crypto::keys::PublicJwk;
use crate::runtime::commands::CommandCore;

use super::envelope::{self, EnvelopeError};
use super::guard::{
    host_allowed, log_rejection, Allowed, Decision, Guard, GuardConfig, RateConfig, Rejection, Route,
};
use super::session::{
    ApprovedBrowsers, ChallengeRequest, OpenRequest, Session, SessionRegistry,
    DEFAULT_IDLE_TIMEOUT_MS,
};
use super::{routes, TransportHost, DEFAULT_MAX_BODY_BYTES};

/// D2's proposed port. One fixed default so the browser knows where to look without scanning —
/// design §6: "브라우저에서 포트 범위나 LAN 기기를 탐색하지 않는다".
pub const DEFAULT_PORT: u16 = 27411;

/// The protocol versions this build speaks. §7: advertised as a list, and the two sides take the
/// highest value in the intersection. No downgrade, no plaintext fallback.
pub const PROTOCOL_VERSIONS: [u8; 1] = [crate::crypto::PROTOCOL_VERSION];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalTransportConfig {
    /// The port to try first. `0` asks the OS for one straight away, which is what the tests do.
    pub port: u16,
    /// Also bind `[::1]` on the same port. Off by default: a machine whose browser reaches
    /// `127.0.0.1` needs nothing else, and every bound socket is another thing to get wrong.
    pub bind_v6: bool,
    pub max_body_bytes: usize,
    pub idle_timeout_ms: u64,
    /// How long `GET /v1/conversations/:id/events?after=` holds an empty request open (RLY-2-7).
    /// Configurable for one reason: a test cannot wait 25 seconds to find out that nothing
    /// happened.
    pub long_poll_ms: u64,
    pub rate: RateConfig,
}

impl Default for LocalTransportConfig {
    fn default() -> Self {
        LocalTransportConfig {
            port: DEFAULT_PORT,
            bind_v6: false,
            max_body_bytes: DEFAULT_MAX_BODY_BYTES,
            idle_timeout_ms: DEFAULT_IDLE_TIMEOUT_MS,
            long_poll_ms: routes::conversations::LONG_POLL.as_millis() as u64,
            rate: RateConfig::default(),
        }
    }
}

/// Where the listener ended up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalTransportInfo {
    pub port: u16,
    /// Every address actually bound. Kept so a caller — and a test — can check that none of them
    /// is a wildcard.
    pub addrs: Vec<SocketAddr>,
}

impl LocalTransportInfo {
    /// True when every bound address is a loopback address. The invariant design §6 states.
    pub fn is_loopback_only(&self) -> bool {
        self.addrs.iter().all(|addr| addr.ip().is_loopback())
    }
}

/// One request to an app feature's route (`POST /v1/feature/<path>`), after every guard check.
pub struct FeatureRouteRequest<'a> {
    /// The rest of the path after `/v1/feature/`.
    pub path: &'a str,
    /// The page origin the guard admitted: the deployment the request is for (D8).
    pub origin: &'a str,
    /// The session, when the request carried one. A route that needs one refuses without it.
    pub session: Option<&'a Session>,
    pub body: &'a [u8],
    /// This machine's long-term identity public key, when the credential store gave one.
    pub device_public_jwk: Option<PublicJwk>,
}

/// A feature route's answer. `body` is JSON for a 2xx; a refusal carries none, and `reason` is the
/// log's word for it. `echo` says whether the page may read a refusal (CORS echo) — only a refusal
/// that tells it nothing about which keys are approved.
pub struct FeatureRouteAnswer {
    pub status: u16,
    pub body: Option<serde_json::Value>,
    pub reason: &'static str,
    pub echo: bool,
}

/// An app feature's loopback routes (`/v1/feature/<path>`) — a seam that is off unless the app
/// installs routes (`LocalTransport::set_feature_routes`); the base installs none. Each request
/// reaches it only after the guard's checks — `Host`, `Origin`, the pre-session allow-list (the
/// origin is a deployment with an approved key, and live), rate, method `POST`, JSON, size, the
/// store — except that the **preflight** of a route that says so
/// ([`preflight_before_approval`](Self::preflight_before_approval)) is answered before the
/// allow-list. What a route may answer without a session is the feature's decision: a page that is
/// not an app window has to be able to ask this computer something before it holds a session.
/// Reopens design Q9 (security review S-70).
pub trait FeatureRoutes: Send + Sync {
    /// Whether `path` (after `/v1/feature/`) is one of the feature's routes. Every other is a 404.
    fn knows(&self, path: &str) -> bool;
    fn handle(&self, request: FeatureRouteRequest<'_>) -> FeatureRouteAnswer;
    /// Whether the CORS preflight of `path` is answered to an origin nobody approved a key for yet —
    /// the call a page makes while the approval it asks about is still being recorded, whose refusal
    /// it must be able to read. Such a preflight tells any website that the app runs and has this
    /// route. `false` by default: a route's preflight is held to the pre-session allow-list like
    /// every other request (second security review L8).
    fn preflight_before_approval(&self, path: &str) -> bool {
        let _ = path;
        false
    }
}

/// Why [`LocalTransport::run_relayed`] did not run a frame: a per-request rule of the guard, or the
/// envelope itself.
#[derive(Debug)]
pub enum RelayRefused {
    /// The app is still starting: no command core yet.
    NoCore,
    /// `deployment-not-live` on the loopback.
    DeploymentNotLive,
    /// `browser-key-revoked`.
    BrowserKeyRevoked,
    /// `account-not-live`.
    AccountNotLive,
    /// `rate-limited`.
    RateLimited,
    Envelope(EnvelopeError),
}

/// Everything a request is served from.
pub struct LocalTransport {
    pub host: Arc<dyn TransportHost>,
    pub browsers: Arc<ApprovedBrowsers>,
    pub sessions: SessionRegistry,
    pub guard: Guard,
    /// This machine's long-term identity public key, which an app window's attach answer hands
    /// back (`shell::agent_window::WindowPairing.devicePublicJwk`).
    ///
    /// Set after `start`, not taken as an argument: the key comes from the OS credential store,
    /// which the transport has no business opening, and a machine whose protected store refused
    /// has no identity to publish.
    device_public_jwk: Mutex<Option<PublicJwk>>,
    /// The shared command core (RLY-2-6) — §5 steps 5 and 7–9, and execution.
    ///
    /// A `OnceLock` set after `start` rather than a constructor argument, for the same reason as
    /// `device_public_jwk`: the core needs the `RuntimeContext`, which the app builds after it
    /// binds the listener, and a transport that cannot be started without one would be a transport
    /// no test could stand up on its own. Unset, the command route answers §3.4's acceptance
    /// without executing anything, which is what this file did before the core existed.
    core: OnceLock<Arc<CommandCore>>,
    /// See [`LocalTransportConfig::long_poll_ms`].
    pub(crate) long_poll: std::time::Duration,
}

impl LocalTransport {
    /// The attached command core (RLY-2-6), or `None` while the app is still starting.
    ///
    /// The `/v1` read routes go through it rather than through their own store handle: one
    /// `RuntimeContext`, one schema, one event log.
    pub(crate) fn core(&self) -> Option<&Arc<CommandCore>> {
        self.core.get()
    }

    /// The attached command core, for an app feature that reads what the core holds (its scope, its
    /// dedupe) while relaying frames it received elsewhere. Run a relayed frame with
    /// [`run_relayed`](Self::run_relayed), not `envelope::run_command` on this core: only the former
    /// holds the frame to the guard's per-request rules (security review S-70).
    pub fn command_core(&self) -> Option<Arc<CommandCore>> {
        self.core.get().cloned()
    }

    /// Runs a frame an app feature received elsewhere — a server's relay, say — through the command
    /// core, under the rules the guard holds every session-bound loopback request to (second security
    /// review L8): the session's origin is still served (`TransportHost::deployment_live`), the
    /// sender's key still has an approval there, that approval's account still connected
    /// (`TransportHost::account_live`), and the session within its rate. Then the same decoder and
    /// gates a loopback frame gets (`envelope::run_command` — signature, `seq`, scope, ...).
    pub async fn run_relayed(
        &self,
        frame: &Frame,
        session: &Session,
        path: envelope::PathExpectation<'_>,
    ) -> Result<serde_json::Value, RelayRefused> {
        let core = self.core.get().ok_or(RelayRefused::NoCore)?;
        if !self.host.deployment_live(&session.deployment_id) {
            return Err(RelayRefused::DeploymentNotLive);
        }
        let approved = self
            .browsers
            .find(&session.deployment_id, &session.browser_key_id)
            .ok_or(RelayRefused::BrowserKeyRevoked)?;
        if !self.host.account_live(&session.deployment_id, &approved.principal) {
            return Err(RelayRefused::AccountNotLive);
        }
        let now_ms = self.host.now_ms();
        if !self.guard.rate().take(&format!("relayed:{}", session.id), now_ms) {
            return Err(RelayRefused::RateLimited);
        }
        envelope::run_command(frame, session, now_ms, core, path).await.map_err(RelayRefused::Envelope)
    }

    /// Installs the app feature's `/v1/feature/` routes ([`FeatureRoutes`]). Once; a second call is
    /// ignored. Never called by the base: without it every such path is a 404.
    pub fn set_feature_routes(&self, routes: Arc<dyn FeatureRoutes>) {
        self.guard.set_feature_routes(routes);
    }

    /// Publishes this machine's identity public key. Idempotent; called once at startup.
    pub fn set_device_public_jwk(&self, jwk: PublicJwk) {
        *self.device_public_jwk.lock().expect("device key lock") = Some(jwk);
    }

    /// Hands the handshake the key it signs `/v1/connections/challenge` with (RLY-4-1 결함 4).
    ///
    /// Separate from [`set_device_public_jwk`](LocalTransport::set_device_public_jwk) only because
    /// the two are read by different things — the public half goes to a window's attach answer,
    /// the private half never leaves this process. Both come from the same `DeviceIdentity`, and an
    /// app that has one has both.
    pub fn set_device_identity(&self, signing: p256::ecdsa::SigningKey) {
        self.sessions.set_device_identity(signing);
    }

    pub(crate) fn device_public_jwk(&self) -> Option<PublicJwk> {
        self.device_public_jwk
            .lock()
            .expect("device key lock")
            .clone()
    }
}

/// The app's handle on a running listener: the port, and the way to stop it.
///
/// Dropping the handle also stops the listener — the accept loops watch the shutdown channel and
/// a dropped sender closes it. That is what makes a test's listener go away with its test.
pub struct LocalTransportHandle {
    info: LocalTransportInfo,
    shutdown: watch::Sender<bool>,
    transport: Arc<LocalTransport>,
}

impl LocalTransportHandle {
    pub fn info(&self) -> &LocalTransportInfo {
        &self.info
    }

    pub fn port(&self) -> u16 {
        self.info.port
    }

    pub fn transport(&self) -> &Arc<LocalTransport> {
        &self.transport
    }

    /// Hands the transport the shared command core (RLY-2-6). Once only — a second core would be
    /// a second de-duplication store for the same `(deploymentId, commandId)` pairs.
    ///
    /// Returns `false` if one was already attached.
    pub fn attach_core(&self, core: Arc<CommandCore>) -> bool {
        self.transport.core.set(core).is_ok()
    }

    /// Stops accepting new connections. In-flight ones finish.
    pub fn shutdown(&self) {
        let _ = self.shutdown.send(true);
    }
}

/// Binds the loopback sockets, falling back to an OS-assigned port on conflict.
///
/// Synchronous `std` listeners on purpose: the port has to be known before the app can tell anyone
/// about it, and an async bind would make [`LocalTransportInfo`] arrive later than anything that
/// reads it.
pub fn bind(config: &LocalTransportConfig) -> io::Result<(Vec<StdTcpListener>, LocalTransportInfo)> {
    let v4 = match StdTcpListener::bind((Ipv4Addr::LOCALHOST, config.port)) {
        Ok(listener) => listener,
        Err(e) if e.kind() == io::ErrorKind::AddrInUse && config.port != 0 => {
            // Another process — very likely a second copy of this app, or the desktop app's dev
            // server — owns the default port. Taking any free port is better than not starting:
            // nothing relies on the number being a constant.
            eprintln!("[relay] port {} is taken, asking the OS for another", config.port);
            StdTcpListener::bind((Ipv4Addr::LOCALHOST, 0))?
        }
        Err(e) => return Err(e),
    };
    let port = v4.local_addr()?.port();

    let mut listeners = vec![v4];
    if config.bind_v6 {
        match StdTcpListener::bind((Ipv6Addr::LOCALHOST, port)) {
            Ok(listener) => listeners.push(listener),
            // Not fatal: a machine with IPv6 switched off still serves every browser that resolves
            // `localhost` to `127.0.0.1`.
            Err(e) => eprintln!("[relay] cannot also bind [::1]:{port}: {e}"),
        }
    }

    let addrs = listeners
        .iter()
        .map(|listener| listener.local_addr())
        .collect::<io::Result<Vec<SocketAddr>>>()?;
    let info = LocalTransportInfo { port, addrs };

    // The bind calls above name a loopback address explicitly, so this can only fire if someone
    // edits them. It is here because "never 0.0.0.0" is a security property, not a preference.
    assert!(
        info.is_loopback_only(),
        "the loopback transport bound a non-loopback address: {:?}",
        info.addrs
    );
    Ok((listeners, info))
}

/// Binds and starts serving. Must be called from inside a tokio runtime — the listeners register
/// with its reactor and the accept loops are spawned onto it.
pub fn start(
    config: LocalTransportConfig,
    host: Arc<dyn TransportHost>,
    browsers: Arc<ApprovedBrowsers>,
) -> io::Result<LocalTransportHandle> {
    let (listeners, info) = bind(&config)?;

    let transport = Arc::new(LocalTransport {
        host,
        browsers,
        sessions: SessionRegistry::with_idle_timeout(config.idle_timeout_ms),
        guard: Guard::new(GuardConfig {
            port: info.port,
            max_body_bytes: config.max_body_bytes,
            rate: config.rate,
        }),
        device_public_jwk: Mutex::new(None),
        core: OnceLock::new(),
        long_poll: std::time::Duration::from_millis(config.long_poll_ms),
    });

    let (shutdown, _) = watch::channel(false);
    for listener in listeners {
        listener.set_nonblocking(true)?;
        let listener = TcpListener::from_std(listener)?;
        let transport = Arc::clone(&transport);
        let signal = shutdown.subscribe();
        tokio::spawn(accept_loop(listener, transport, signal));
    }

    eprintln!(
        "[relay] loopback transport listening on {:?}",
        info.addrs
    );
    Ok(LocalTransportHandle {
        info,
        shutdown,
        transport,
    })
}

async fn accept_loop(
    listener: TcpListener,
    transport: Arc<LocalTransport>,
    mut shutdown: watch::Receiver<bool>,
) {
    loop {
        tokio::select! {
            // Also fires when the sender is dropped, which is how a handle going out of scope
            // takes its listener with it.
            _ = shutdown.changed() => return,
            accepted = listener.accept() => {
                let stream = match accepted {
                    Ok((stream, _peer)) => stream,
                    Err(e) => {
                        eprintln!("[relay] accept failed: {e}");
                        continue;
                    }
                };
                let transport = Arc::clone(&transport);
                tokio::spawn(async move {
                    let service = service_fn(move |req| handle(req, Arc::clone(&transport)));
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(TokioIo::new(stream), service)
                        .await;
                });
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Request handling
// ---------------------------------------------------------------------------

async fn handle(
    request: Request<Incoming>,
    transport: Arc<LocalTransport>,
) -> Result<Response<Full<Bytes>>, Infallible> {
    Ok(serve(request, transport).await)
}

/// One `/v1` request, from the guard to the handler. Generic over the body so the app windows' IPC
/// relay (`relay_from_window`) goes through exactly the code a socket request does.
async fn serve<B>(request: Request<B>, transport: Arc<LocalTransport>) -> Response<Full<Bytes>>
where
    B: hyper::body::Body<Data = Bytes>,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    let (parts, body) = request.into_parts();
    let path = parts.uri.path().to_string();

    // RFC 9112 §3.2.2: in absolute-form (`GET http://host/path`), the target's own authority is
    // what names the server and a `Host` header sent beside it must be ignored. The guard is handed
    // headers only, so it would check the `Host` and answer a request addressed to somebody else —
    // and that `Host` check is the whole DNS-rebinding defence (RLY-2-12).
    if let Some(authority) = parts.uri.authority() {
        if !host_allowed(Some(authority.as_str()), transport.guard.config().port) {
            let rejection = Rejection {
                status: 403,
                reason: "host-mismatch",
                origin: None,
            };
            log_rejection(&parts.method, &path, &parts.headers, &rejection);
            return reject_response(&rejection);
        }
    }

    let decision = transport.guard.check(
        &parts.method,
        &path,
        &parts.headers,
        &transport.sessions,
        &transport.browsers,
        transport.host.as_ref(),
    );

    let allowed = match decision {
        Decision::Reject(rejection) => {
            log_rejection(&parts.method, &path, &parts.headers, &rejection);
            return reject_response(&rejection);
        }
        Decision::Preflight(preflight) => {
            let mut response = Response::builder()
                .status(StatusCode::NO_CONTENT)
                .header("access-control-allow-methods", "GET, POST, OPTIONS")
                .header("access-control-allow-headers", preflight.allow_headers.as_str())
                .header("access-control-max-age", "600");
            if preflight.private_network {
                // Chromium's Private Network Access check only looks at the preflight.
                response = response.header("access-control-allow-private-network", "true");
            }
            // Empty body: design §6 step 5 — "CORS 사전 요청에는 데이터를 반환하지 않는다".
            return finish(response, Some(&preflight.origin), Bytes::new());
        }
        Decision::Allow(allowed) => *allowed,
    };

    // A body is read only for the routes that declare one. A `GET` never reaches a body, which is
    // the other half of "GET으로 상태를 변경하지 않는다".
    let body_bytes = if parts.method == Method::POST {
        match Limited::new(body, allowed.max_body_bytes).collect().await {
            Ok(collected) => collected.to_bytes(),
            Err(_) => {
                // A chunked body that declared no length and then ran past the cap.
                let rejection = Rejection {
                    status: 413,
                    reason: "body-too-large",
                    origin: Some(allowed.origin.clone()),
                };
                log_rejection(&parts.method, &path, &parts.headers, &rejection);
                return reject_response(&rejection);
            }
        }
    } else {
        Bytes::new()
    };

    let response = match &allowed.route {
        Route::Health => Ok(json_response(
            StatusCode::OK,
            &allowed.origin,
            // Liveness, plus one bit about the caller and nobody else (RLY-5-52).
            //
            // `knowsYou` is whether this app holds a window approval for **the origin that asked**.
            // A page cannot ask about any other origin — the browser sets `Origin`, and the answer
            // is scoped to it — and it learns nothing it could not already learn by attempting a
            // handshake. What it buys is the difference between the two states that look identical
            // from outside: an app that is restarting (knows you, session momentarily dead) and an
            // app that holds no approval for that origin (running, and will refuse every handshake).
            &serde_json::json!({
                "ok": true,
                "knowsYou": transport.browsers.knows_deployment(&allowed.origin),
            }),
        )),
        Route::Capabilities => routes::capabilities::get(&transport, &allowed),
        Route::ConnectionsChallenge => challenge(&transport, &allowed, &body_bytes),
        Route::ConnectionsOpen => open(&transport, &allowed, &body_bytes),
        // RLY-5-1. Reads the `commands` table and nothing else; the ack-loss rule that uses it
        // lives in the browser (`agent/relay/transportShared.ts`).
        Route::CommandStatus { command_id } => {
            let command_id = command_id.clone();
            routes::commands::status(&transport, &allowed, &command_id)
        }
        Route::Feature { path } => feature_route(&transport, &allowed, path, &body_bytes),
        Route::Workspaces => routes::workspaces::list(&transport, &allowed).await,
        Route::Conversations => routes::conversations::list(&transport, &allowed).await,
        Route::Conversation { conversation_id } => {
            let conversation_id = conversation_id.clone();
            routes::conversations::snapshot(&transport, &allowed, &conversation_id).await
        }
        Route::ConversationEvents { conversation_id } => {
            let conversation_id = conversation_id.clone();
            routes::conversations::events(
                &transport,
                &allowed,
                &conversation_id,
                parts.uri.query(),
            )
            .await
        }
        Route::ConversationHistory { conversation_id } => {
            let conversation_id = conversation_id.clone();
            routes::conversations::history(&transport, &allowed, &conversation_id, parts.uri.query())
        }
        Route::ConversationCommands { conversation_id } => {
            let conversation_id = conversation_id.clone();
            command(&transport, &allowed, &conversation_id, &body_bytes, false).await
        }
        // RLY-3-5. The same frame, the same core, the same checks — a separate path only because
        // its body cap is higher, and `attachment_upload` is what keeps that raise from applying
        // to anything but a file chunk.
        Route::ConversationAttachments { conversation_id } => {
            let conversation_id = conversation_id.clone();
            command(&transport, &allowed, &conversation_id, &body_bytes, true).await
        }
        Route::PermissionRespond {
            conversation_id,
            permission_id,
        } => {
            let (conversation_id, permission_id) =
                (conversation_id.clone(), permission_id.clone());
            routes::permissions::respond(
                &transport,
                &allowed,
                &conversation_id,
                &permission_id,
                &body_bytes,
            )
            .await
        }
    };

    if let Err(rejection) = &response {
        log_rejection(&parts.method, &path, &parts.headers, rejection);
    }
    response.unwrap_or_else(|rejection| reject_response(&rejection))
}

pub(crate) type Handled = Result<Response<Full<Bytes>>, Rejection>;

/// `POST /v1/feature/<path>`: the feature's answer, or a 404 with no echo for a path it does not
/// have — the same answer an unknown `/v1` path gets.
fn feature_route(transport: &LocalTransport, allowed: &Allowed, path: &str, body: &Bytes) -> Handled {
    let Some(routes) = transport.guard.feature_routes().filter(|routes| routes.knows(path)) else {
        return Err(Rejection { status: 404, reason: "unknown-route", origin: None });
    };
    let answer = routes.handle(FeatureRouteRequest {
        path,
        origin: &allowed.origin,
        session: allowed.session.as_ref(),
        body,
        device_public_jwk: transport.device_public_jwk(),
    });
    match (answer.status, answer.body) {
        (200..=299, Some(body)) => Ok(json_response(
            StatusCode::from_u16(answer.status).unwrap_or(StatusCode::OK),
            &allowed.origin,
            &body,
        )),
        (status, _) => Err(Rejection {
            status: if (200..=299).contains(&status) { 500 } else { status },
            reason: answer.reason,
            origin: answer.echo.then(|| allowed.origin.clone()),
        }),
    }
}

fn challenge(transport: &LocalTransport, allowed: &Allowed, body: &Bytes) -> Handled {
    let request: ChallengeRequest = parse_json(body, allowed)?;
    match transport.sessions.challenge(
        &request,
        &allowed.origin,
        &transport.browsers,
        transport.host.now_ms(),
    ) {
        Ok(response) => Ok(json_response(
            StatusCode::OK,
            &allowed.origin,
            &serde_json::to_value(response).unwrap_or(serde_json::Value::Null),
        )),
        Err(e) => Err(Rejection {
            status: e.status(),
            reason: e.reason(),
            // A refused handshake gets no CORS echo: the caller has not proved it is the
            // deployment it claims to be. The one exception is 409, exactly as in `open` below —
            // `key-generation-not-ahead` is the refusal the browser has to *read* to answer with
            // a higher generation (결함 7), and without the echo `fetch` reports it as an opaque
            // network error, so the retry never fires and the connection ends at `연결 실패 (단계:
            // connecting)` (RLY-5-40). A 409 says nothing about approved keys: it is only reached
            // once the key was found.
            origin: (e.status() == 409).then(|| allowed.origin.clone()),
        }),
    }
}

fn open(transport: &LocalTransport, allowed: &Allowed, body: &Bytes) -> Handled {
    let request: OpenRequest = parse_json(body, allowed)?;
    let opened = transport.sessions.open(
        &request,
        &allowed.origin,
        &transport.browsers,
        transport.host.now_ms(),
    );
    // RLY-5-6 — 재연결 성공률 on the loopback side. A browser opens a session on every load and
    // after every interruption, so this *is* the reconnection, and the origin is the deployment
    // the session binds to (D8), which is what the counters are keyed by.
    crate::metrics::of(&allowed.origin).record_session_open(opened.is_ok());
    match opened {
        Ok(response) => Ok(json_response(
            StatusCode::OK,
            &allowed.origin,
            &serde_json::to_value(response).unwrap_or(serde_json::Value::Null),
        )),
        Err(e) => Err(Rejection {
            status: e.status(),
            reason: e.reason(),
            // 409 is echoed: a browser that has to start a new challenge needs to read the status.
            origin: (e.status() == 409).then(|| allowed.origin.clone()),
        }),
    }
}

/// `POST /v1/conversations/:conversationId/commands` — the frame intake.
/// `POST /v1/conversations/:id/commands`, and — with `attachment_upload` — the upload route
/// beside it. One function because the two differ in exactly one thing: which inner commands the
/// path will accept (`envelope::PathExpectation`).
async fn command(
    transport: &LocalTransport,
    allowed: &Allowed,
    conversation_id: &str,
    body: &Bytes,
    attachment_upload: bool,
) -> Handled {
    let session = require_session(allowed)?;
    let frame: Frame = parse_json(body, allowed)?;

    // The URL and the envelope must agree. They are two statements of the same fact and only the
    // envelope's is authenticated, so a disagreement means the request was assembled by something
    // that could not sign the version it wanted.
    if frame.envelope.conversation_id != conversation_id {
        return Err(rejection(403, "path-conversation-mismatch", &allowed.origin));
    }

    // The outer counter, claimed but not yet recorded: a repeat of an accepted `seq` is a replayed
    // frame, and this stops one before any crypto runs. The counter is only *moved* once the frame
    // has verified (below) — README §5 puts the signature before every state change, and a forged
    // `seq = u64::MAX` that moved it here would shut the session down for good (결함 2). The
    // reservation is held for the life of the frame so a second, *different* frame at the same `seq`
    // is refused rather than also let through (R-1); every `return` below it gives the value back.
    let Some(reservation) = transport
        .sessions
        .reserve_inbound_seq(&session.id, frame.envelope.seq)
    else {
        return Err(rejection(403, EnvelopeError::ReplayedSeq.reason(), &allowed.origin));
    };

    let host = transport.host.as_ref();

    // RLY-2-6. With a core attached, §5 steps 5 and 7–9 and the execution itself all happen in
    // `envelope::run_command`, and the response carries the real outcome — a `command.completed`,
    // or the `command.rejected` that says why not.
    let accepted = match transport.core.get() {
        Some(core) => match envelope::run_command(
            &frame,
            session,
            host.now_ms(),
            core,
            envelope::PathExpectation {
                // This computer's own browser (RLY-5-55).
                local: true,
                attachment_upload,
                ..envelope::PathExpectation::default()
            },
        )
        .await {
            Ok(event) => event,
            Err(e) => return Err(rejection(e.status(), e.reason(), &allowed.origin)),
        },
        // No core: the app is still starting, or this is a transport test standing on its own. The
        // frame is still verified and de-duplicated through the host's `commands` table, and the
        // answer is §4.2's acceptance — "수락이지 실행 완료가 아니다" — with nothing executed.
        None => {
            let command_conversation = frame.envelope.conversation_id.clone();
            let client_request_id = frame.binding.client_request_id.clone();
            let mut dedupe = |deployment_id: &str, command_id: &str| {
                host.command_seen(
                    deployment_id,
                    command_id,
                    &command_conversation,
                    &client_request_id,
                )
            };
            match envelope::open_command(&frame, session, host.now_ms(), &mut dedupe) {
                Ok(_inner) => serde_json::json!({
                    "type": "command.accepted",
                    "commandId": frame.binding.command_id,
                    "clientRequestId": frame.binding.client_request_id,
                    "duplicate": false,
                }),
                Err(EnvelopeError::Frame(crate::crypto::frame::FrameError::AlreadySeen)) => {
                    serde_json::json!({
                        "type": "command.accepted",
                        "commandId": frame.binding.command_id,
                        "clientRequestId": frame.binding.client_request_id,
                        "duplicate": true,
                    })
                }
                Err(e) => return Err(rejection(e.status(), e.reason(), &allowed.origin)),
            }
        }
    };

    // Verified — every path to here ran `verify_and_open` and got `Ok` (a §3.4 duplicate answer
    // included: that frame's signature checked out too). Now the counter may move.
    reservation.commit();

    sealed_response(
        transport,
        session,
        &frame.envelope.conversation_id,
        &allowed.origin,
        &accepted,
    )
}

// ---------------------------------------------------------------------------
// The app windows' relay (IST-86-4)
// ---------------------------------------------------------------------------

/// What one relayed request answered: the status, the content type and the body as text (every
/// `/v1` answer is JSON or empty).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayedResponse {
    pub status: u16,
    pub content_type: Option<String>,
    pub body: String,
}

/// The request headers a page may set on a relayed request. Everything that decides who is asking —
/// `Origin`, `Host` — is the app's, and anything else is not part of the `/v1` surface.
const RELAYED_HEADERS: [&str; 2] = ["content-type", super::session::SESSION_HEADER];

/// Serves one `/v1` request an app window handed over IPC instead of sending it to the port
/// (IST-86-4).
///
/// A page on an https server cannot reach `http://127.0.0.1` from WKWebView at all — mixed content
/// is blocked before anything leaves the page — so the window passes the request it would have sent,
/// already sealed, and this runs it through [`serve`]: the same guard, the same routes, the same
/// session binding. `origin` is the window's **committed** origin, decided by the caller from what
/// the window system reported, never by the page; `Host` is this listener's own name, as it would
/// have been on the socket.
pub async fn relay_from_window(
    transport: Arc<LocalTransport>,
    origin: &str,
    method: &str,
    path: &str,
    headers: &[(String, String)],
    body: Option<String>,
) -> Result<RelayedResponse, String> {
    let method = match method.to_ascii_uppercase().as_str() {
        "GET" => Method::GET,
        "POST" => Method::POST,
        _ => return Err("지원하지 않는 요청 방식입니다".to_string()),
    };
    // A path and a query on this listener, nothing that names another one.
    if !path.starts_with("/v1/") || path.contains("://") || path.contains('#') {
        return Err("잘못된 경로입니다".to_string());
    }
    let port = transport.guard.config().port;
    let body = Bytes::from(body.unwrap_or_default());
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header(hyper::header::HOST, format!("127.0.0.1:{port}"))
        .header(hyper::header::ORIGIN, origin)
        .header(hyper::header::CONTENT_LENGTH, body.len());
    for (name, value) in headers {
        let name = name.to_ascii_lowercase();
        if RELAYED_HEADERS.contains(&name.as_str()) {
            builder = builder.header(name, value);
        }
    }
    let request = builder
        .body(Full::new(body))
        .map_err(|e| format!("요청을 만들 수 없습니다: {e}"))?;

    let response = serve(request, transport).await;
    let status = response.status().as_u16();
    let content_type = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let bytes = response
        .into_body()
        .collect()
        .await
        .map(|collected| collected.to_bytes())
        .unwrap_or_default();
    Ok(RelayedResponse {
        status,
        content_type,
        body: String::from_utf8_lossy(&bytes).into_owned(),
    })
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

pub(crate) fn require_session<'a>(allowed: &'a Allowed) -> Result<&'a Session, Rejection> {
    // The guard refuses a session-bearing route without one, so this is a programming error rather
    // than a caller's.
    allowed
        .session
        .as_ref()
        .ok_or_else(|| rejection(401, "session-required", &allowed.origin))
}

pub(crate) fn parse_json<T: serde::de::DeserializeOwned>(
    body: &Bytes,
    allowed: &Allowed,
) -> Result<T, Rejection> {
    serde_json::from_slice(body).map_err(|_| rejection(400, "body-not-json", &allowed.origin))
}

pub(crate) fn sealed_response(
    transport: &LocalTransport,
    session: &Session,
    conversation_id: &str,
    origin: &str,
    body: &serde_json::Value,
) -> Handled {
    let seq = transport
        .sessions
        .next_outbound_seq(&session.id)
        .ok_or_else(|| rejection(500, "outbound-seq-unavailable", origin))?;
    let sealed = envelope::seal_json(
        session,
        seq,
        conversation_id,
        transport.host.now_ms(),
        body,
    )
    .map_err(|e| rejection(e.status(), e.reason(), origin))?;

    Ok(json_response(
        StatusCode::OK,
        origin,
        &serde_json::to_value(sealed).unwrap_or(serde_json::Value::Null),
    ))
}

pub(crate) fn rejection(status: u16, reason: &'static str, origin: &str) -> Rejection {
    Rejection {
        status,
        reason,
        origin: Some(origin.to_string()),
    }
}

pub(crate) fn reject_response(rejection: &Rejection) -> Response<Full<Bytes>> {
    let status =
        StatusCode::from_u16(rejection.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    finish(
        Response::builder().status(status),
        rejection.origin.as_deref(),
        Bytes::new(),
    )
}

fn json_response(
    status: StatusCode,
    origin: &str,
    value: &serde_json::Value,
) -> Response<Full<Bytes>> {
    let body = serde_json::to_vec(value).unwrap_or_else(|_| b"null".to_vec());
    finish(
        Response::builder()
            .status(status)
            .header(CONTENT_TYPE, "application/json"),
        Some(origin),
        Bytes::from(body),
    )
}

/// Adds the headers every answer carries and builds the response.
///
/// `Access-Control-Allow-Origin` echoes the one authorised origin, never `*`: the whole surface is
/// credentialed by a session header, and a wildcard would make it readable by any page.
fn finish(
    mut builder: hyper::http::response::Builder,
    origin: Option<&str>,
    body: Bytes,
) -> Response<Full<Bytes>> {
    if let Some(origin) = origin {
        if let Ok(value) = HeaderValue::from_str(origin) {
            builder = builder.header("access-control-allow-origin", value);
        }
    }
    builder = builder
        // Always, even when no origin was echoed: a cache in front of this must not serve one
        // origin's answer to another.
        .header(VARY, "Origin")
        .header(CACHE_CONTROL, "no-store");

    builder
        .body(Full::new(body))
        .unwrap_or_else(|_| Response::new(Full::new(Bytes::new())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binding_never_lands_on_a_wildcard_address() {
        let (listeners, info) = bind(&LocalTransportConfig {
            port: 0,
            bind_v6: true,
            ..LocalTransportConfig::default()
        })
        .expect("bind");

        assert!(info.port > 0);
        assert!(info.is_loopback_only(), "{:?}", info.addrs);
        for addr in &info.addrs {
            assert!(!addr.ip().is_unspecified(), "0.0.0.0 / :: was bound: {addr}");
            assert_eq!(addr.port(), info.port, "both families use one port");
        }
        drop(listeners);
    }

    #[test]
    fn a_taken_port_falls_back_to_one_the_os_picks() {
        let (held, first) = bind(&LocalTransportConfig {
            port: 0,
            ..LocalTransportConfig::default()
        })
        .expect("first bind");

        let (second_listeners, second) = bind(&LocalTransportConfig {
            port: first.port,
            ..LocalTransportConfig::default()
        })
        .expect("fallback bind");

        assert_ne!(second.port, first.port, "the busy port was not reused");
        assert!(second.is_loopback_only());
        drop(held);
        drop(second_listeners);
    }
}
