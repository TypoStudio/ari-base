//! Everything checked before a handler runs (RLY-2-5, design §6 step 5).
//!
//! > 앱은 짧은 연결 세션, 요청 순번, 정확한 Origin·Host, 콘텐츠 유형, 스키마·크기·빈도 … 를
//! > 검사한다. CORS 사전 요청에는 데이터를 반환하지 않으며 허용 origin만 응답한다.
//! > `null`·와일드카드 origin, 미등록 키, 만료 세션을 거부한다. GET으로 상태를 변경하지 않는다.
//!
//! The origin rules are carried over verbatim from the RLY-0-3 spike
//! (`desktop/spike/loopback/server/src/main.rs`), tests included: that code is the only place the
//! semantics were checked against real browsers, so rewriting them here would throw the evidence
//! away. What this file adds is the part the spike had no notion of — the **session binding**. An
//! origin being on the allow-list is not enough; once a request carries `X-Agent-Session`, the
//! origin must equal *that session's* `deploymentId`, so a page on server B cannot borrow a
//! session the browser opened for server A (D8).
//!
//! Every rejection is one stderr line with method, path, origin and host. No bodies, no ids, no
//! headers beyond those three — design §7.1 forbids plaintext business data in logs, and a
//! rejected request is exactly when it is tempting to dump one.

use std::collections::HashMap;
use std::sync::Mutex;

use hyper::header::{HeaderMap, HeaderValue};
use hyper::Method;

use crate::runtime::ids::{CommandId, ConversationId, PermissionId};

use super::session::{ApprovedBrowsers, ResolveError, Session, SessionRegistry, SESSION_HEADER};
use super::TransportHost;

/// Largest request body the transport reads. A whole command frame with room to spare, and
/// anything larger is a mistake or an attempt to make the app allocate.
pub const DEFAULT_MAX_BODY_BYTES: usize = 64 * 1024;

/// The cap on the one route that carries file bytes: `POST /v1/conversations/:id/attachments`
/// (RLY-3-5).
///
/// `attachment.put` sends a file in 256 KiB chunks, and a chunk is base64url inside a sealed JSON
/// frame — roughly 4/3 of the bytes, plus the envelope. 64 KiB cannot hold one.
///
/// It is a **separate route** rather than a bigger cap on `/commands`, because the command's type
/// is inside the ciphertext: the body has to be read before anything can be decrypted, so a cap
/// applied there would be a cap for every command, and design §6's size check would be loosened
/// for twenty-odd commands to make one of them work. The upload route can carry nothing else —
/// `envelope::PathExpectation::attachment_upload` refuses any other inner command on it after the
/// AEAD — so the raise is exactly as wide as the thing that needs it.
///
/// And it loosens nothing further. The frame is still signed, still sealed, still bound to the
/// session and still de-duplicated, and the per-chunk plaintext limit
/// ([`attachments::MAX_CHUNK_BYTES`](crate::runtime::attachments::MAX_CHUNK_BYTES)) is checked
/// after the AEAD opens it — a cap on ciphertext is not a cap on what it decodes to.
pub const ATTACHMENT_MAX_BODY_BYTES: usize = 1024 * 1024;

/// The token bucket's shape. Deliberately generous: this is loopback, the legitimate client is one
/// browser tab, and the limit exists to stop a runaway loop or a hostile page from spinning the
/// handshake, not to shape traffic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RateConfig {
    pub burst: u32,
    pub refill_per_sec: u32,
}

impl Default for RateConfig {
    fn default() -> Self {
        RateConfig {
            burst: 120,
            refill_per_sec: 30,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuardConfig {
    /// The port the listener actually bound. The `Host` header must name it exactly.
    pub port: u16,
    pub max_body_bytes: usize,
    pub rate: RateConfig,
}

impl GuardConfig {
    pub fn new(port: u16) -> GuardConfig {
        GuardConfig {
            port,
            max_body_bytes: DEFAULT_MAX_BODY_BYTES,
            rate: RateConfig::default(),
        }
    }
}

// ---------------------------------------------------------------------------
// Routes
// ---------------------------------------------------------------------------

/// The `/v1` surface. Every route is an arm here, so the guard's policy table stays the one place
/// a route's method, session requirement and storage requirement are written down.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    /// Pre-session liveness probe. The only route that answers without a session *and* without the
    /// protected store.
    Health,
    Capabilities,
    ConnectionsChallenge,
    ConnectionsOpen,
    /// `GET /v1/workspaces` — this server's project mappings, by `wks_` id (RLY-3-2).
    Workspaces,
    /// `GET /v1/conversations` — this server's conversations (RLY-2-7).
    Conversations,
    /// `GET /v1/conversations/:id` — the snapshot and its cursor (§4.3).
    Conversation { conversation_id: String },
    /// `GET /v1/conversations/:id/events?after=` — the cursor feed, long-polled.
    ConversationEvents { conversation_id: String },
    /// `GET /v1/conversations/:id/history?generation=&seq=` — older turns, one page (IST-26).
    ConversationHistory { conversation_id: String },
    ConversationCommands { conversation_id: String },
    /// `POST /v1/conversations/:id/attachments` — the chunked upload, and only it (RLY-3-5). The
    /// one route whose body may exceed [`DEFAULT_MAX_BODY_BYTES`].
    ConversationAttachments { conversation_id: String },
    /// `POST /v1/conversations/:id/permissions/:permissionId/respond`.
    PermissionRespond {
        conversation_id: String,
        permission_id: String,
    },
    /// `GET /v1/commands/:commandId` — what happened to one command (RLY-5-1).
    ///
    /// Not under `/v1/conversations/:id/` although the relay's twin is: the question is asked when
    /// a receipt was lost, and the asker holds the `commandId` — which is the key the app stores the
    /// row under (`(deploymentId, commandId)`, §3.4) and is the same on both paths. Routing it
    /// through a conversation would mean answering a question the caller cannot always frame: a
    /// control command's conversation is the reserved `"-"` (§2.3).
    CommandStatus { command_id: String },
    /// `POST /v1/feature/<path>` — a route of the app's feature (`local::FeatureRoutes`), named by
    /// the rest of the path. Only when the feature installed routes and knows this one; every other
    /// such path is a 404 like any unknown path. Answered without a session only where the feature
    /// says so.
    Feature { path: String },
}

/// What the guard has to know about a route before it lets a request reach it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteSpec {
    pub method: Method,
    pub needs_session: bool,
    pub needs_storage: bool,
    /// Whether a JSON request body is expected — and therefore whether `Content-Type` is checked.
    pub json_body: bool,
}

/// Matches a path (no query string) to a route. `None` is a 404.
///
/// Written as a match rather than a router crate: ten routes, and an unmatched path has to be
/// indistinguishable from a matched one the caller is not allowed to use.
///
/// The paths are the ones `protocol/README.md` and the dev plan write, spelled out
/// character for character, because the browser's `LocalRelayTransport` is written against that
/// document rather than against this file.
pub fn resolve_route(path: &str) -> Option<(Route, RouteSpec)> {
    let spec = |method: Method, needs_session: bool, needs_storage: bool, json_body: bool| RouteSpec {
        method,
        needs_session,
        needs_storage,
        json_body,
    };

    if let Some(rest) = feature_route(path) {
        return Some((Route::Feature { path: rest }, spec(Method::POST, false, true, true)));
    }
    match path {
        "/v1/health" => Some((Route::Health, spec(Method::GET, false, false, false))),
        "/v1/capabilities" => Some((Route::Capabilities, spec(Method::GET, true, true, false))),
        "/v1/connections/challenge" => Some((
            Route::ConnectionsChallenge,
            spec(Method::POST, false, true, true),
        )),
        "/v1/connections/open" => Some((
            Route::ConnectionsOpen,
            spec(Method::POST, false, true, true),
        )),
        "/v1/workspaces" => Some((Route::Workspaces, spec(Method::GET, true, true, false))),
        "/v1/conversations" => Some((Route::Conversations, spec(Method::GET, true, true, false))),
        _ => command_status_route(path)
            .map(|route| (route, spec(Method::GET, true, true, false)))
            .or_else(|| {
                conversation_route(path).map(|(route, method, json_body)| {
                    (route, spec(method, true, true, json_body))
                })
            }),
    }
}

/// The rest of a `/v1/feature/…` path: one or more segments of lowercase letters, digits and `-`,
/// so a feature's routes cannot be spelled two ways or escape their prefix.
fn feature_route(path: &str) -> Option<String> {
    let rest = path.strip_prefix("/v1/feature/")?;
    let well_formed = !rest.is_empty()
        && rest.split('/').all(|segment| {
            !segment.is_empty() && segment.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        });
    well_formed.then(|| rest.to_string())
}

/// `GET /v1/commands/:commandId` (RLY-5-1).
///
/// A command id that is not a `cmd_` id (protocol/README.md §1) is a 404 rather than a match —
/// a `/` in it would be half of one key and another key, and a malformed one is no key at all. The
/// same rule as the conversation and permission ids below (plan P3 §1.8, decode site 1).
fn command_status_route(path: &str) -> Option<Route> {
    let command_id = CommandId::parse(path.strip_prefix("/v1/commands/")?).ok()?;
    Some(Route::CommandStatus {
        command_id: command_id.into(),
    })
}

/// The `/v1/conversations/:conversationId/…` family.
///
/// Split out because it is the only part of the table with path parameters, and because a
/// conversation id that contains a `/` has to be a 404 rather than a match with a truncated id —
/// every one of these routes is checked against the envelope or the store using that string.
fn conversation_route(path: &str) -> Option<(Route, Method, bool)> {
    let rest = path.strip_prefix("/v1/conversations/")?;
    let (conversation_id, tail) = match rest.split_once('/') {
        Some((id, tail)) => (id, tail),
        None => (rest, ""),
    };
    let conversation_id: String = ConversationId::parse(conversation_id).ok()?.into();

    match tail {
        // `GET /v1/conversations/:id`
        "" => Some((Route::Conversation { conversation_id }, Method::GET, false)),
        "events" => Some((
            Route::ConversationEvents { conversation_id },
            Method::GET,
            false,
        )),
        "history" => Some((
            Route::ConversationHistory { conversation_id },
            Method::GET,
            false,
        )),
        "commands" => Some((
            Route::ConversationCommands { conversation_id },
            Method::POST,
            true,
        )),
        "attachments" => Some((
            Route::ConversationAttachments { conversation_id },
            Method::POST,
            true,
        )),
        _ => {
            // `permissions/:permissionId/respond`
            let rest = tail.strip_prefix("permissions/")?;
            let permission_id = PermissionId::parse(rest.strip_suffix("/respond")?).ok()?;
            Some((
                Route::PermissionRespond {
                    conversation_id,
                    permission_id: permission_id.into(),
                },
                Method::POST,
                true,
            ))
        }
    }
}

// ---------------------------------------------------------------------------
// Origin — carried over from the RLY-0-3 spike
// ---------------------------------------------------------------------------

/// Decide whether a request `Origin` header may be answered.
///
/// Models the per-deployment allow-list of D8: the loopback session is bound to the deployment
/// origin, so only an exact serialized-origin match is accepted. Everything else (missing header,
/// the opaque `null` origin, a `*` entry in the allow-list, a different scheme, host or port) is
/// rejected.
pub fn origin_allowed(origin: Option<&str>, allow_list: &[String]) -> bool {
    let origin = match origin {
        Some(value) => value.trim(),
        // No Origin header at all: a same-origin or non-CORS request. The real app still refuses,
        // because a browser connection always carries one.
        None => return false,
    };

    // The opaque origin serializes to `null` (sandboxed iframe, `file://`, some redirects). It is
    // not attributable to a deployment, so it never matches — not even when someone puts the
    // literal string in the allow-list.
    if origin.is_empty() || origin.eq_ignore_ascii_case("null") {
        return false;
    }

    // Wildcards are meaningless for a credentialed loopback API and must never be treated as
    // "allow anything", so `*` entries are skipped rather than expanded.
    allow_list
        .iter()
        .filter(|entry| entry.as_str() != "*")
        .any(|entry| entry == origin)
}

/// Normalize an allow-list entry supplied by configuration or by a window approval.
/// Only a trailing slash is forgiven; case and port are compared verbatim because a browser always
/// sends the lowercase serialized origin with an explicit port.
pub fn normalize_allow_entry(raw: &str) -> String {
    raw.trim().trim_end_matches('/').to_string()
}

/// The single-value form: the origin must be exactly this deployment's. Used once a session exists,
/// where there is no list left — there is one right answer.
pub fn origin_is(origin: Option<&str>, deployment_id: &str) -> bool {
    origin_allowed(origin, std::slice::from_ref(&normalize_allow_entry(deployment_id)))
}

/// An origin that could belong to *some* deployment: present, non-empty, not `null`, not `*`.
///
/// Not an authorisation — [`origin_allowed`] is. This is only what `/v1/health` needs, because a
/// page has to be able to discover that the app is running before its window has attached, and
/// `{ok:true}` carries no business data (design §7.1).
pub fn origin_is_wellformed(origin: Option<&str>) -> bool {
    match origin {
        Some(value) => {
            let value = value.trim();
            !value.is_empty() && !value.eq_ignore_ascii_case("null") && value != "*"
        }
        None => false,
    }
}

// ---------------------------------------------------------------------------
// Host
// ---------------------------------------------------------------------------

/// The three spellings of "this loopback listener, on this port".
///
/// Exact, and the port is part of it. A `Host` the app did not bind is how a DNS-rebinding page
/// reaches a loopback server: the browser resolves an attacker-controlled name to `127.0.0.1` and
/// sends `Host: evil.example`. Refusing anything else is what makes that request unanswerable.
pub fn host_allowed(host: Option<&str>, port: u16) -> bool {
    let host = match host {
        Some(value) => value.trim(),
        None => return false,
    };
    host == format!("127.0.0.1:{port}")
        || host == format!("[::1]:{port}")
        || host == format!("localhost:{port}")
}

// ---------------------------------------------------------------------------
// Rate
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
struct Bucket {
    tokens: f64,
    last_ms: u64,
}

/// Above this many tracked keys, buckets that have sat idle long enough to have refilled
/// completely are dropped. A fully refilled bucket is indistinguishable from a fresh one, so
/// forgetting it changes no answer — it only stops the map growing with the id of every session
/// that ever existed.
const MAX_TRACKED_KEYS: usize = 256;

/// One token bucket per session (or per origin, before a session exists).
pub struct RateLimiter {
    config: RateConfig,
    buckets: Mutex<HashMap<String, Bucket>>,
}

impl RateLimiter {
    pub fn new(config: RateConfig) -> RateLimiter {
        RateLimiter {
            config,
            buckets: Mutex::new(HashMap::new()),
        }
    }

    /// How long an empty bucket takes to refill to its burst.
    fn full_refill_ms(&self) -> u64 {
        let per_sec = self.config.refill_per_sec.max(1) as u64;
        (self.config.burst as u64 * 1000).div_ceil(per_sec)
    }

    /// Takes one token. `false` means the caller is over its allowance.
    pub fn take(&self, key: &str, now_ms: u64) -> bool {
        let mut buckets = self.buckets.lock().expect("rate limiter lock");
        if buckets.len() >= MAX_TRACKED_KEYS && !buckets.contains_key(key) {
            let idle = self.full_refill_ms();
            buckets.retain(|_, bucket| now_ms.saturating_sub(bucket.last_ms) < idle);
        }
        let bucket = buckets.entry(key.to_string()).or_insert(Bucket {
            tokens: self.config.burst as f64,
            last_ms: now_ms,
        });

        let elapsed_ms = now_ms.saturating_sub(bucket.last_ms) as f64;
        bucket.tokens = (bucket.tokens + elapsed_ms * self.config.refill_per_sec as f64 / 1000.0)
            .min(self.config.burst as f64);
        bucket.last_ms = now_ms;

        if bucket.tokens < 1.0 {
            return false;
        }
        bucket.tokens -= 1.0;
        true
    }

    /// How many keys are currently tracked. For the eviction test.
    pub fn tracked_keys(&self) -> usize {
        self.buckets.lock().expect("rate limiter lock").len()
    }
}

// ---------------------------------------------------------------------------
// The guard
// ---------------------------------------------------------------------------

/// A refusal. The body is always empty — the status is the whole answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rejection {
    pub status: u16,
    /// For the stderr line only. Never sent.
    pub reason: &'static str,
    /// The origin to echo in `Access-Control-Allow-Origin`, when the origin itself was acceptable
    /// and the browser should be able to read the status. `None` for an origin the app refuses to
    /// acknowledge at all.
    pub origin: Option<String>,
}

/// A CORS preflight that may be answered. Carries no data (design §6 step 5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preflight {
    pub origin: String,
    pub allow_headers: String,
    /// Chromium's Private Network Access check, which only looks at the preflight.
    pub private_network: bool,
}

/// A request that may reach its handler.
#[derive(Debug, Clone)]
pub struct Allowed {
    pub route: Route,
    pub origin: String,
    /// `None` only on the routes whose `RouteSpec::needs_session` is false.
    pub session: Option<Session>,
    /// The cap this request's body is read under.
    pub max_body_bytes: usize,
}

#[derive(Debug, Clone)]
pub enum Decision {
    Reject(Rejection),
    Preflight(Preflight),
    Allow(Box<Allowed>),
}

pub struct Guard {
    config: GuardConfig,
    rate: RateLimiter,
    /// The app feature's `/v1/feature/` routes, once installed (`LocalTransport::set_feature_routes`).
    /// Unset — the default — every such path is a 404, as before the seam.
    feature_routes: std::sync::OnceLock<std::sync::Arc<dyn super::local::FeatureRoutes>>,
}

impl Guard {
    pub fn new(config: GuardConfig) -> Guard {
        let rate = RateLimiter::new(config.rate);
        Guard { config, rate, feature_routes: std::sync::OnceLock::new() }
    }

    /// Installs the app feature's routes. Once; a second call is ignored.
    pub(crate) fn set_feature_routes(&self, routes: std::sync::Arc<dyn super::local::FeatureRoutes>) {
        let _ = self.feature_routes.set(routes);
    }

    /// The app feature's routes, when it installed any.
    pub(crate) fn feature_routes(&self) -> Option<&std::sync::Arc<dyn super::local::FeatureRoutes>> {
        self.feature_routes.get()
    }

    pub fn config(&self) -> &GuardConfig {
        &self.config
    }

    pub fn rate(&self) -> &RateLimiter {
        &self.rate
    }

    /// Runs every check in the order the comments give, and returns what the caller may do next.
    ///
    /// The order is the security property, same as the protocol's §5: `Host` before `Origin`
    /// because a rebinding request is not ours to authorise; the session binding before the route
    /// because a borrowed session must not reveal which routes exist; the storage check last
    /// because 503 is an app state, not a refusal of the caller.
    pub fn check(
        &self,
        method: &Method,
        path: &str,
        headers: &HeaderMap,
        sessions: &SessionRegistry,
        browsers: &ApprovedBrowsers,
        host: &dyn TransportHost,
    ) -> Decision {
        let now_ms = host.now_ms();
        let origin_header = header(headers, "origin");
        let host_header = header(headers, "host");

        // 1. Host. Before anything else: a request that did not address this listener by a name it
        //    bound is not a request to this app.
        if !host_allowed(host_header, self.config.port) {
            return reject(403, "host-mismatch", None);
        }

        // 2. A usable Origin at all. `null`, `*`, empty and absent all end here.
        if !origin_is_wellformed(origin_header) {
            return reject(403, "origin-rejected", None);
        }
        let origin = normalize_allow_entry(origin_header.unwrap_or_default());

        // 3. The route, so the origin rule can make its one exception for `/v1/health`.
        let (route, spec) = match resolve_route(path) {
            Some(found) => found,
            // Unknown paths are 404 with no CORS echo: until the origin is authorised the app says
            // nothing about its surface, not even "that path is not here".
            None => return reject(404, "unknown-route", None),
        };
        // A feature path the feature does not have — or every one, when it installed no routes — is
        // an unknown path, answered as one.
        if let Route::Feature { path } = &route {
            if !self.feature_routes.get().is_some_and(|routes| routes.knows(path)) {
                return reject(404, "unknown-route", None);
            }
        }

        // 4. The session, and the binding that is the whole point of D8.
        let session = match header(headers, SESSION_HEADER) {
            Some(session_id) => match sessions.resolve(session_id, now_ms) {
                Ok(session) => {
                    // A valid session used from another server's page. This is the case an
                    // allow-list alone would let through, because B may be approved too.
                    if !origin_is(origin_header, &session.deployment_id) {
                        return reject(403, "origin-not-session-deployment", None);
                    }
                    // The approval is re-read on every request rather than trusted from the
                    // handshake. Design §7.2: "브라우저·기기 연결 해제 시 해당 키의 새 연결과 명령을
                    // 거부하고 세션을 종료한다" — checking here is what makes the end of a window's
                    // approval (a new commit, the window closing) take effect on the next request
                    // instead of whenever the session happens to idle out, and it needs nobody to
                    // remember to close anything.
                    let Some(approved) = browsers.find(&session.deployment_id, &session.browser_key_id) else {
                        return reject(403, "browser-key-revoked", Some(origin));
                    };
                    // So is whether this app still answers that deployment at all — a Standalone
                    // origin only while its child runs — so a stopped child's session ends on its
                    // next request, here and through the window relay alike, whether or not
                    // anything has revoked it yet (P2 verify T-2).
                    if !host.deployment_live(&session.deployment_id) {
                        return reject(403, "deployment-not-live", Some(origin));
                    }
                    // And the account the approval names, while its own connection stands (T3,
                    // security review L2): the window relay asks this per frame
                    // (`agent_window::frame_allowed`), and a session that came through a window
                    // must not outlive its account on the socket either.
                    if !host.account_live(&session.deployment_id, &approved.principal) {
                        return reject(403, "account-not-live", Some(origin));
                    }
                    Some(session)
                }
                Err(e) => {
                    // The 401 is only visible to an approved deployment; to anyone else this is
                    // still just an origin the app does not answer.
                    if !browsers.knows_deployment(&origin) {
                        return reject(403, "origin-rejected", None);
                    }
                    return reject(401, resolve_reason(&e), Some(origin));
                }
            },
            None => None,
        };

        // 6. Frequency, keyed by session when there is one so one tab cannot spend another's
        //    allowance, and by origin before that.
        let rate_key = session
            .as_ref()
            .map(|s| s.id.clone())
            .unwrap_or_else(|| format!("origin:{origin}"));
        if !self.rate.take(&rate_key, now_ms) {
            return reject(429, "rate-limited", Some(origin));
        }

        // 5. Pre-session origins must be a deployment an app window attached for. `/v1/health` is
        //    the documented exception — see `origin_is_wellformed`. (The preflight exemption for
        //    `/v1/pairings/complete` went with the route in P2.)
        //    So is the *preflight* of a route the app feature installed **and marked**
        //    (`FeatureRoutes::preflight_before_approval`): such a route can be the call a page makes
        //    while the approval it asks about is still being recorded (a first approval outside an
        //    app window), and a refused preflight turns the answer into an opaque network error.
        //    Unmarked, a route's preflight is refused here like any other — it would tell every
        //    website the route exists. The request itself is still judged here.
        let preflight_of_feature = *method == Method::OPTIONS
            && matches!(&route, Route::Feature { path }
                if self.feature_routes.get().is_some_and(|routes| routes.preflight_before_approval(path)));
        if session.is_none()
            && route != Route::Health
            && !preflight_of_feature
            && (!browsers.knows_deployment(&origin) || !host.deployment_live(&origin))
        {
            return reject(403, "origin-rejected", None);
        }

        // 7. Preflight. `OPTIONS` matches no route's method, so it is answered before the method
        //    table.
        //
        //    A preflight carries no data and grants nothing: refusing one does not stop the request,
        //    it only turns whatever the request would have been told into an **opaque network
        //    error**, which the page cannot read or act on. The 503 below already says this in as
        //    many words. It applies just as much to a page whose deployment this app does not know
        //    *yet*: a refused preflight would hide the status its retry looks at.
        //
        //    The request itself is still judged by rule 5; all this decides is that the answer is
        //    legible. Rate limiting stays ahead of it, so preflights cannot be used to skip it.
        if method == Method::OPTIONS {
            return Decision::Preflight(Preflight {
                origin,
                allow_headers: header(headers, "access-control-request-headers")
                    .unwrap_or("content-type, x-agent-session")
                    .to_string(),
                private_network: header(headers, "access-control-request-private-network")
                    == Some("true"),
            });
        }

        // 7.5 RLY-5-4: 연결 일시 중지. A paused server answers every session-bound request with an
        //     empty 503 — design §8, "연결 일시 중지는 신규 요청을 차단하되 실행 중 작업을 임의로
        //     끊지 않는다": the request is refused, the CLI behind it keeps running.
        //
        //     After the preflight so the browser can actually *read* the 503 (a refused preflight
        //     turns it into an opaque network error), and keyed on the session's own deployment
        //     rather than the origin, because the session binding is what makes the two the same
        //     thing (step 4). `/v1/health` carries no session and keeps answering, which is how a
        //     page tells a paused app from an app that is not there.
        if let Some(session) = session.as_ref() {
            if host.is_paused(&session.deployment_id) {
                return reject(503, "connection-paused", Some(origin));
            }
        }

        // 8. Method. `GET` on a route that changes state lands here, which is how "GET으로 상태를
        //    변경하지 않는다" is enforced: the mutating routes are `POST`-only and no `GET` ever
        //    reaches their handler. The read-only handlers never look at a request body.
        if *method != spec.method {
            return reject(405, "method-not-allowed", Some(origin));
        }

        // 9. A route that needs a session and did not get one.
        if spec.needs_session && session.is_none() {
            return reject(401, "session-required", Some(origin));
        }

        // 10. Content type, before the body is read.
        if spec.json_body && !is_json(headers) {
            return reject(415, "content-type-not-json", Some(origin));
        }

        // 11. Declared size, under this route's own cap (RLY-3-5). The body is *also* read under a
        //     hard limit (`Limited`), because a chunked request declares no length at all.
        let max_body_bytes = self.max_body_bytes(&route);
        if let Some(length) = content_length(headers) {
            if length > max_body_bytes as u64 {
                return reject(413, "body-too-large", Some(origin));
            }
        }

        // 12. The protected store. Last, because this is the app failing rather than the caller.
        if spec.needs_storage && !host.storage_ready() {
            return reject(503, "storage-unavailable", Some(origin));
        }

        Decision::Allow(Box::new(Allowed {
            route,
            origin,
            session,
            max_body_bytes,
        }))
    }

    /// This route's body ceiling.
    ///
    /// One route is different, and only one: the attachment upload, which carries file chunks and
    /// nothing else. `/commands` keeps `config.max_body_bytes` along with every other route — see
    /// [`ATTACHMENT_MAX_BODY_BYTES`] for why the upload is its own path rather than a raise on the
    /// command surface.
    fn max_body_bytes(&self, route: &Route) -> usize {
        match route {
            Route::ConversationAttachments { .. } => {
                ATTACHMENT_MAX_BODY_BYTES.max(self.config.max_body_bytes)
            }
            _ => self.config.max_body_bytes,
        }
    }
}

fn reject(status: u16, reason: &'static str, origin: Option<String>) -> Decision {
    Decision::Reject(Rejection {
        status,
        reason,
        origin,
    })
}

fn resolve_reason(error: &ResolveError) -> &'static str {
    error.reason()
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value: &HeaderValue| value.to_str().ok())
}

fn content_length(headers: &HeaderMap) -> Option<u64> {
    header(headers, "content-length")?.trim().parse().ok()
}

/// `application/json`, with or without parameters. Nothing else: the transport speaks one media
/// type, and accepting `text/plain` would also accept a form the browser can send without a
/// preflight.
fn is_json(headers: &HeaderMap) -> bool {
    match header(headers, "content-type") {
        Some(value) => value
            .split(';')
            .next()
            .map(|media| media.trim().eq_ignore_ascii_case("application/json"))
            .unwrap_or(false),
        None => false,
    }
}

/// One stderr line per refusal. Method, path, origin and host — nothing else ever goes in here.
pub fn log_rejection(method: &Method, path: &str, headers: &HeaderMap, rejection: &Rejection) {
    eprintln!("{}", rejection_line(method, path, headers, rejection));
}

/// The line [`log_rejection`] writes, apart so a test can read it.
fn rejection_line(method: &Method, path: &str, headers: &HeaderMap, rejection: &Rejection) -> String {
    format!(
        "[relay] {} {} | Origin={} | Host={} -> {} {}",
        method,
        path,
        header(headers, "origin").unwrap_or("-"),
        header(headers, "host").unwrap_or("-"),
        rejection.status,
        rejection.reason
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `/v1/feature/` path resolves only to a well-formed one, and the guard answers it — and its
    /// preflight — like an unknown path until the app feature installs routes that know it.
    #[test]
    fn a_feature_path_is_unknown_until_the_feature_installs_it() {
        struct One;
        impl super::super::local::FeatureRoutes for One {
            fn knows(&self, path: &str) -> bool {
                path == "approvals/finish"
            }
            fn handle(&self, _request: super::super::local::FeatureRouteRequest<'_>) -> super::super::local::FeatureRouteAnswer {
                unreachable!("not reached in this test")
            }
        }
        for bad in ["/v1/feature/", "/v1/feature//finish", "/v1/feature/Approvals/finish", "/v1/feature/a/../b", "/v1/feature/a/", "/v1/feature/a_b"] {
            assert!(resolve_route(bad).is_none(), "{bad}");
        }
        assert_eq!(
            resolve_route("/v1/feature/approvals/finish").map(|(route, _)| route),
            Some(Route::Feature { path: "approvals/finish".into() })
        );
        let guard = Guard::new(GuardConfig::new(4100));
        assert!(guard.feature_routes().is_none(), "none by default");
        guard.set_feature_routes(std::sync::Arc::new(One));
        assert!(guard.feature_routes().is_some_and(|r| r.knows("approvals/finish") && !r.knows("approvals/other")));
    }

    fn list(entries: &[&str]) -> Vec<String> {
        entries.iter().map(|e| normalize_allow_entry(e)).collect()
    }

    /// Design §7.1 — no key and no envelope bytes in a log line. A refusal is the line the loopback
    /// path writes about a request, so it is built from the request's method, path, origin and host
    /// only, whatever else the request carried. (Replaces the remote loop's log test, which went with
    /// the remote transport in P1.)
    #[test]
    fn a_refusal_line_carries_no_session_key_or_body() {
        let session = "c2Vzc2lvbi1rZXktdGhhdC1tdXN0LW5ldmVyLWJlLWxvZ2dlZC1hbnl3aGVyZQ";
        let mut headers = HeaderMap::new();
        headers.insert("origin", "https://issue.example-a.test".parse().unwrap());
        headers.insert("host", "127.0.0.1:47600".parse().unwrap());
        headers.insert(super::super::session::SESSION_HEADER, session.parse().unwrap());
        headers.insert("authorization", format!("Bearer {session}").parse().unwrap());
        headers.insert("sec-websocket-protocol", session.parse().unwrap());
        let rejection = Rejection { status: 401, reason: "unknown-session", origin: None };

        let line = rejection_line(&Method::POST, "/v1/conversations/conv_x/commands", &headers, &rejection);

        assert!(line.contains("https://issue.example-a.test") && line.contains("127.0.0.1:47600"), "{line}");
        assert!(!line.contains(session), "a log line carried the session: {line}");
        // A base64url run that long is either ciphertext or a key; neither belongs in a log.
        let longest = line
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
            .map(str::len)
            .max()
            .unwrap_or(0);
        assert!(longest <= 48, "a log line carried a {longest}-character opaque run: {line}");
    }

    // ---- the five origin tests carried over from the RLY-0-3 spike ----

    #[test]
    fn exact_origin_matches() {
        let allow = list(&["https://issue.example.com", "http://localhost:5173"]);
        assert!(origin_allowed(Some("https://issue.example.com"), &allow));
        assert!(origin_allowed(Some("http://localhost:5173"), &allow));
        // A trailing slash in the allow-list entry is forgiven, browsers never send one.
        assert!(origin_allowed(Some("https://a.example"), &list(&["https://a.example/"])));
    }

    #[test]
    fn missing_and_null_origins_are_rejected() {
        let allow = list(&["https://issue.example.com", "null"]);
        assert!(!origin_allowed(None, &allow));
        assert!(!origin_allowed(Some(""), &allow));
        // `null` stays rejected even when someone puts it in the allow-list.
        assert!(!origin_allowed(Some("null"), &allow));
        assert!(!origin_allowed(Some("NULL"), &allow));
    }

    #[test]
    fn wildcard_entry_allows_nothing() {
        let allow = list(&["*"]);
        assert!(!origin_allowed(Some("https://evil.example"), &allow));
        assert!(!origin_allowed(Some("*"), &allow));
        // A `*` next to a real entry must not widen that entry.
        let mixed = list(&["*", "https://issue.example.com"]);
        assert!(origin_allowed(Some("https://issue.example.com"), &mixed));
        assert!(!origin_allowed(Some("https://evil.example"), &mixed));
    }

    #[test]
    fn scheme_host_and_port_must_all_match() {
        let allow = list(&["https://issue.example.com", "http://localhost:5173"]);
        assert!(!origin_allowed(Some("http://issue.example.com"), &allow)); // scheme
        assert!(!origin_allowed(Some("https://issue.example.com:8443"), &allow)); // port
        assert!(!origin_allowed(Some("https://evil.issue.example.com"), &allow)); // host
        assert!(!origin_allowed(Some("http://localhost:5174"), &allow)); // port
        assert!(!origin_allowed(Some("http://localhost"), &allow)); // implied port
    }

    /// The spike's fifth test covered its `--origin` parsing, which has no counterpart here. The
    /// equivalent check is the single-value form the session binding uses: one right answer, no
    /// list that a `*` or a second entry could widen.
    #[test]
    fn single_value_origin_binding_is_exact() {
        assert!(origin_is(Some("https://a.test"), "https://a.test"));
        assert!(origin_is(Some("https://a.test"), "https://a.test/"));
        assert!(!origin_is(Some("https://a.test"), "https://b.test"));
        assert!(!origin_is(Some("null"), "null"));
        assert!(!origin_is(None, "https://a.test"));
        assert!(!origin_is(Some("*"), "*"));
    }

    // ---- host ----

    #[test]
    fn only_the_three_loopback_spellings_of_the_bound_port_are_answered() {
        assert!(host_allowed(Some("127.0.0.1:27411"), 27411));
        assert!(host_allowed(Some("[::1]:27411"), 27411));
        assert!(host_allowed(Some("localhost:27411"), 27411));

        assert!(!host_allowed(None, 27411));
        assert!(!host_allowed(Some("127.0.0.1"), 27411), "no port");
        assert!(!host_allowed(Some("127.0.0.1:27412"), 27411), "another port");
        assert!(!host_allowed(Some("127.0.0.2:27411"), 27411));
        assert!(!host_allowed(Some("evil.example:27411"), 27411), "DNS rebinding");
        assert!(!host_allowed(Some("0.0.0.0:27411"), 27411));
    }

    // ---- routes ----

    #[test]
    fn the_route_table_is_the_whole_surface() {
        assert_eq!(resolve_route("/v1/health").unwrap().0, Route::Health);
        assert_eq!(resolve_route("/v1/capabilities").unwrap().0, Route::Capabilities);
        assert_eq!(
            resolve_route("/v1/connections/challenge").unwrap().0,
            Route::ConnectionsChallenge
        );
        assert_eq!(
            resolve_route("/v1/conversations/conv_1/commands").unwrap().0,
            Route::ConversationCommands {
                conversation_id: "conv_1".into()
            }
        );

        // RLY-2-7's four.
        assert_eq!(resolve_route("/v1/conversations").unwrap().0, Route::Conversations);
        assert_eq!(
            resolve_route("/v1/conversations/conv_1").unwrap().0,
            Route::Conversation {
                conversation_id: "conv_1".into()
            }
        );
        assert_eq!(
            resolve_route("/v1/conversations/conv_1/events").unwrap().0,
            Route::ConversationEvents {
                conversation_id: "conv_1".into()
            }
        );
        assert_eq!(
            resolve_route("/v1/conversations/conv_1/history").unwrap().0,
            Route::ConversationHistory {
                conversation_id: "conv_1".into()
            }
        );
        assert_eq!(
            resolve_route("/v1/conversations/conv_1/permissions/perm_1/respond")
                .unwrap()
                .0,
            Route::PermissionRespond {
                conversation_id: "conv_1".into(),
                permission_id: "perm_1".into(),
            }
        );

        assert_eq!(resolve_route("/v1/workspaces").unwrap().0, Route::Workspaces);

        for unknown in [
            "/",
            "/v1",
            "/v1/workspaces/",
            "/v1/workspaces/wks_1",
            "/v1/health/",
            "/v1/HEALTH",
            "/v2/health",
            "/v1/conversations/",
            "/v1/conversations//commands",
            "/v1/conversations/a/b/commands",
            "/v1/conversations/conv_1/commands/extra",
            "/v1/conversations/conv_1/events/extra",
            "/v1/conversations/conv_1/permissions/perm_1",
            "/v1/conversations/conv_1/permissions//respond",
            "/v1/conversations/conv_1/permissions/a/b/respond",
            // P2: removed with pairing; it must stay a 404.
            "/v1/pairings/complete",
        ] {
            assert!(resolve_route(unknown).is_none(), "{unknown} must be a 404");
        }
    }

    #[test]
    fn every_mutating_route_is_post_only_and_needs_the_store() {
        for path in [
            "/v1/connections/challenge",
            "/v1/connections/open",
            "/v1/conversations/conv_1/commands",
            "/v1/conversations/conv_1/permissions/perm_1/respond",
        ] {
            let (_, spec) = resolve_route(path).expect(path);
            assert_eq!(spec.method, Method::POST, "{path}");
            assert!(spec.json_body, "{path}");
            assert!(spec.needs_storage, "{path}");
        }

        let (_, health) = resolve_route("/v1/health").unwrap();
        assert_eq!(health.method, Method::GET);
        assert!(!health.needs_storage && !health.needs_session && !health.json_body);

        // The reads. Health is the only route that answers without the store, and every read is a
        // `GET` with no body — "GET으로 상태를 변경하지 않는다" is a property of the table, not of
        // the handlers.
        for path in [
            "/v1/capabilities",
            "/v1/workspaces",
            "/v1/conversations",
            "/v1/conversations/conv_1",
            "/v1/conversations/conv_1/events",
        ] {
            let (_, spec) = resolve_route(path).expect(path);
            assert_eq!(spec.method, Method::GET, "{path}");
            assert!(spec.needs_session, "{path}");
            assert!(spec.needs_storage, "{path}");
            assert!(!spec.json_body, "{path}");
        }
    }

    // ---- rate ----

    #[test]
    fn the_bucket_empties_and_refills() {
        let limiter = RateLimiter::new(RateConfig {
            burst: 3,
            refill_per_sec: 1,
        });

        assert!(limiter.take("k", 0));
        assert!(limiter.take("k", 0));
        assert!(limiter.take("k", 0));
        assert!(!limiter.take("k", 0), "burst spent");
        // Another key has its own allowance.
        assert!(limiter.take("other", 0));

        assert!(limiter.take("k", 1_000), "one second buys one token");
        assert!(!limiter.take("k", 1_000));
        // And it never fills past the burst.
        assert!(limiter.take("k", 1_000_000));
        assert!(limiter.take("k", 1_000_000));
        assert!(limiter.take("k", 1_000_000));
        assert!(!limiter.take("k", 1_000_000));

    }

    #[test]
    fn idle_buckets_are_forgotten_once_the_map_grows() {
        let limiter = RateLimiter::new(RateConfig {
            burst: 10,
            refill_per_sec: 10,
        });

        // One bucket per distinct key, up to the eviction threshold.
        for key in 0..MAX_TRACKED_KEYS {
            assert!(limiter.take(&format!("k{key}"), 0));
        }
        assert_eq!(limiter.tracked_keys(), MAX_TRACKED_KEYS);

        // A new key long after every one of those refilled: they are all indistinguishable from
        // fresh, so they go.
        assert!(limiter.take("late", 60_000));
        assert_eq!(limiter.tracked_keys(), 1);

        // A key that is still spending its allowance is never evicted.
        for key in 0..MAX_TRACKED_KEYS {
            assert!(limiter.take(&format!("k{key}"), 60_000));
        }
        assert!(limiter.take("later", 60_000));
        assert_eq!(limiter.tracked_keys(), MAX_TRACKED_KEYS + 2);
    }

    // ---- content type ----

    #[test]
    fn only_application_json_counts_as_json() {
        let with = |value: &str| {
            let mut headers = HeaderMap::new();
            headers.insert("content-type", HeaderValue::from_str(value).unwrap());
            is_json(&headers)
        };

        assert!(with("application/json"));
        assert!(with("application/json; charset=utf-8"));
        assert!(with("APPLICATION/JSON"));
        assert!(!with("text/plain"));
        assert!(!with("application/x-www-form-urlencoded"));
        assert!(!with("multipart/form-data"));
        assert!(!is_json(&HeaderMap::new()), "a missing header is not json");
    }
}
