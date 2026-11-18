//! Canonical origin of a deployment server (RLY-1-4, D8).
//!
//! `desktop/src-tauri/src/servers.rs` has two functions the ported runtime depends on without
//! naming: `normalize` (`:48`) and `origin_of` (`:69`). `servers.rs` is not ported — it is the
//! window shell — but the rule it encodes is load bearing, because `logins.rs`, `mcp.rs` and
//! every `deployment_id` key are built on the assumption that one server spells its origin
//! exactly one way. Without it `https://x.test` and `https://x.test/` are two different servers,
//! with two directories, two keychain entries and two conversation histories.
//!
//! This is the smallest form of that rule: one function, no I/O, no state. RLY-1-6 builds the
//! server list, manifest fetch and duplicate rejection on top of it.
//!
//! The value itself comes from the server, not from the user: D8 fixes `deploymentId` as the
//! `relay.deploymentOrigin` the server declares in `/api/agent/manifest`. This function is what
//! turns that declaration into the one canonical spelling, and what checks that a string handed
//! in from anywhere else is the same server.

/// The ASCII origin of a web address, or `None` when it does not name one.
///
/// Normalises the four things that make the same server look like two: a trailing slash, a path,
/// host case, and an explicitly written default port (`:443` on https, `:80` on http). Those are
/// exactly what `Url::origin().ascii_serialization()` collapses, so the work here is deciding
/// what to refuse:
///
/// - Anything that is not `http`/`https`. A `file:` or `data:` URL has an *opaque* origin, which
///   serialises to the string `"null"` — and `"null" == "null"` would make every one of them the
///   same server.
/// - A host-less address (`https:///x`), which cannot identify anything.
///
/// A scheme is **not** inferred. `servers::normalize` prepends `https://` because a person types
/// the address there; a `deploymentId` is declared by a server and an incoming `Origin` header is
/// sent by a browser, and guessing at either would let `evil.test` be accepted as
/// `https://evil.test`.
pub fn canonical_origin(raw: &str) -> Option<String> {
    let url = url::Url::parse(raw.trim()).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    if url.host_str().unwrap_or_default().is_empty() {
        return None;
    }
    let origin = url.origin();
    // Belt and braces: a tuple origin is what the two checks above already guarantee, and an
    // opaque one must never reach a caller as the literal string "null".
    if !origin.is_tuple() {
        return None;
    }
    Some(origin.ascii_serialization())
}

/// Whether two spellings name the same deployment server.
///
/// Used wherever a caller-supplied origin is compared with a stored one — the loopback
/// transport's `Origin` header against the session's `deployment_id`, most of all. Comparing the
/// raw strings would make `https://a.test` and `https://a.test/` different servers — the 404 D8
/// asks for, applied to the wrong pair.
pub fn same_deployment(a: &str, b: &str) -> bool {
    match (canonical_origin(a), canonical_origin(b)) {
        (Some(a), Some(b)) => a == b,
        // An address that names no origin matches nothing, including another one like it.
        _ => false,
    }
}


// ---------------------------------------------------------------------------------------------
// RLY-1-6 — the server list itself: manifest fetch, `deploymentId` determination, persistence.
// ---------------------------------------------------------------------------------------------

use serde::{Deserialize, Serialize};

use crate::storage::secrets::{SecretScope, NAME_LOGIN_TOKEN};

use super::context::{DeploymentFile, RuntimeContext, RuntimeError};

/// Path the relay half of the manifest is served at, appended to a deployment's origin.
///
/// This one is **unauthenticated** (`agentRoutes.js` mounts it above `authMiddleware`), which is
/// what this app needs: it holds no credential for a server it has not paired with yet. The
/// authenticated `/api/agent/manifest` carries the same `relay` block for the browser, and reading
/// *that* one here is what made a first pairing die with `HTTP 401` right after the user approved.
pub const RELAY_MANIFEST_PATH: &str = "/api/agent/relay/manifest";

/// The pre-RLY-5-15 path, tried only when the one above is not there. Kept so this build still
/// pairs with a server that has not been updated yet — where it answers 401, the message says so.
pub const MANIFEST_PATH: &str = "/api/agent/manifest";

/// Relay protocol versions this build speaks. The server declares its own set in
/// `relay.protocolVersions`; the two have to intersect or the app cannot talk to it at all.
pub const SUPPORTED_PROTOCOL_VERSIONS: [u32; 1] = [crate::crypto::PROTOCOL_VERSION as u32];

/// How long a manifest fetch may take before the address is called unreachable. Long enough for a
/// cold Lambda, short enough that the settings window does not look frozen.
const FETCH_TIMEOUT_SECS: u64 = 10;

/// One registered deployment server, as the `deployments` table holds it.
///
/// `deployment_id` is **not** what the user typed: D8 fixes it as the `relay.deploymentOrigin` the
/// server declares. `label` is the user's name for it and is the only field they own.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeploymentRecord {
    pub deployment_id: String,
    pub label: String,
    /// RFC 3339, UTC, milliseconds. The column is TEXT and SQLite sorts it correctly as a string.
    pub added_at: String,
    /// Whether this server may relay commands from other computers (design §2, RLY-4). Stored
    /// here and nowhere else; nothing in Phase 1–3 reads it.
    pub remote_enabled: bool,
}

/// T1's deployment id: the app's own bundled page has no web origin, so it is given this fixed one.
/// Never a committed http(s) origin (`canonical_origin` refuses the scheme), so no server can be on it.
pub const BUNDLED_ORIGIN: &str = "app://bundled";

/// The one account of T1 and T2. Both surfaces are the app's own; T3 brings real accounts.
pub const LOCAL_ACCOUNT: &str = "local";

/// How far an origin is trusted (`deployments.trust_kind`, design §5.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustKind {
    /// T1: the app's own bundled page, filed under [`BUNDLED_ORIGIN`].
    Bundled,
    /// T2: the origin of the app's own running Standalone server.
    Standalone,
    /// Any other server. Not attached to before T3.
    Server,
}

impl TrustKind {
    /// The column's value.
    pub fn as_str(self) -> &'static str {
        match self {
            TrustKind::Bundled => "bundled",
            TrustKind::Standalone => "standalone",
            TrustKind::Server => "server",
        }
    }
}

/// The stored trust kind of `deployment_id`, or `None` when there is no row, the store cannot be
/// read, or the value is not one this build writes. Callers treat `None` as the least trust.
pub fn trust_kind_of(ctx: &dyn RuntimeContext, deployment_id: &str) -> Option<TrustKind> {
    let storage = ctx.storage().ok()?;
    let kind: String = storage
        .conn()
        .query_row(
            "SELECT trust_kind FROM deployments WHERE deployment_id = ?1",
            [deployment_id],
            |row| row.get(0),
        )
        .ok()?;
    [TrustKind::Bundled, TrustKind::Standalone, TrustKind::Server]
        .into_iter()
        .find(|k| k.as_str() == kind)
}

/// The row an attached window's conversations and commands hang off, made without asking anyone:
/// at T1 and T2 the app made both ends itself, so there is no manifest to read and no registration.
/// An existing row keeps its label and gets `kind`.
///
/// [`BUNDLED_ORIGIN`] is taken only as [`TrustKind::Bundled`] and only it is; it is not a web origin
/// and is never put through `canonical_origin`. Any other origin must already be canonical.
pub fn ensure_origin(
    ctx: &dyn RuntimeContext,
    origin: &str,
    kind: TrustKind,
    label: &str,
) -> Result<DeploymentRecord, DeploymentError> {
    let well_formed = match kind {
        TrustKind::Bundled => origin == BUNDLED_ORIGIN,
        TrustKind::Standalone | TrustKind::Server => {
            origin != BUNDLED_ORIGIN && canonical_origin(origin).as_deref() == Some(origin)
        }
    };
    if !well_formed {
        return Err(DeploymentError::InvalidUrl {
            typed: origin.to_string(),
        });
    }
    let label = if kind == TrustKind::Bundled {
        label.trim().to_string()
    } else {
        fallback_label(label, origin)
    };
    {
        let storage = ctx.storage()?;
        let conn = storage.conn();
        conn.execute(
            "INSERT OR IGNORE INTO deployments (deployment_id, label, added_at, remote_enabled, trust_kind)
             VALUES (?1, ?2, ?3, 0, ?4)",
            rusqlite::params![origin, label, now_iso(), kind.as_str()],
        )
        .map_err(sqlite("ensure deployment"))?;
        conn.execute(
            "UPDATE deployments SET trust_kind = ?2 WHERE deployment_id = ?1",
            rusqlite::params![origin, kind.as_str()],
        )
        .map_err(sqlite("set trust kind"))?;
    }
    get_deployment(ctx, origin)
}

/// Why a server could not be added, changed or removed.
///
/// Every variant carries what the settings screen has to show, because the useful half of most of
/// these is a pair of values — what was typed and what the server said — and a flattened string
/// would make the screen re-parse it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeploymentError {
    /// Not a web address at all. `canonical_origin` refused it.
    InvalidUrl { typed: String },
    /// The manifest could not be fetched: DNS, TLS, connection, timeout, or a non-2xx status.
    Unreachable { origin: String, reason: String },
    /// A response arrived but is not a manifest this app understands.
    ManifestUnreadable { origin: String, reason: String },
    /// `relay.enabled` is false — the server has `RELAY_AGENT_ENABLED` off (D6), so every relay
    /// endpoint on it answers 404 and registering would produce a server that can never connect.
    RelayDisabled { origin: String },
    /// `relay.deploymentOrigin` is null, which is what a server with no `FRONT_URL` reports. There
    /// is no `deploymentId` to file anything under, so there is nothing to add.
    NoDeploymentOrigin { origin: String },
    /// The address the user typed is not the one the server declares (D8). Both are kept: the
    /// user has to see them side by side to tell a typo from a proxy that rewrites the host.
    OriginMismatch { typed: String, declared: String },
    /// No overlap between the server's `relay.protocolVersions` and this build's.
    ProtocolMismatch {
        origin: String,
        declared: Vec<u32>,
        supported: Vec<u32>,
    },
    /// This origin is already in the list. Adding it twice would give one server two rows, two
    /// labels and — once the transports exist — two connections.
    AlreadyRegistered { deployment_id: String },
    /// No row for that id. A settings window that has fallen behind a removal lands here.
    NotRegistered { deployment_id: String },
    /// The protected store is unavailable or the database refused (design §7.2).
    Storage { message: String },
}

impl DeploymentError {
    /// A stable machine-readable tag. The UI branches on this, never on the message.
    pub fn code(&self) -> &'static str {
        match self {
            DeploymentError::InvalidUrl { .. } => "INVALID_URL",
            DeploymentError::Unreachable { .. } => "UNREACHABLE",
            DeploymentError::ManifestUnreadable { .. } => "MANIFEST_UNREADABLE",
            DeploymentError::RelayDisabled { .. } => "RELAY_DISABLED",
            DeploymentError::NoDeploymentOrigin { .. } => "NO_DEPLOYMENT_ORIGIN",
            DeploymentError::OriginMismatch { .. } => "ORIGIN_MISMATCH",
            DeploymentError::ProtocolMismatch { .. } => "PROTOCOL_MISMATCH",
            DeploymentError::AlreadyRegistered { .. } => "ALREADY_REGISTERED",
            DeploymentError::NotRegistered { .. } => "NOT_REGISTERED",
            DeploymentError::Storage { .. } => "STORAGE_UNAVAILABLE",
        }
    }
}

/// User-visible wording. Korean, because this is what the settings window shows (design §1).
impl std::fmt::Display for DeploymentError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DeploymentError::InvalidUrl { typed } => {
                write!(f, "서버 주소가 올바르지 않습니다: {typed}")
            }
            DeploymentError::Unreachable { origin, reason } => {
                write!(f, "{origin} 에 연결하지 못했습니다: {reason}")
            }
            DeploymentError::ManifestUnreadable { origin, reason } => {
                write!(f, "{origin} 의 서버 정보를 읽지 못했습니다: {reason}")
            }
            DeploymentError::RelayDisabled { origin } => write!(
                f,
                "{origin} 에서 릴레이 연결이 꺼져 있습니다. 서버 관리자에게 문의하세요"
            ),
            DeploymentError::NoDeploymentOrigin { origin } => write!(
                f,
                "{origin} 가 배포 주소를 알려주지 않았습니다. 서버 관리자에게 문의하세요"
            ),
            DeploymentError::OriginMismatch { typed, declared } => write!(
                f,
                "입력한 주소 {typed} 와 서버가 선언한 주소 {declared} 가 다릅니다"
            ),
            DeploymentError::ProtocolMismatch {
                origin,
                declared,
                supported,
            } => write!(
                f,
                "{origin} 의 연결 규격({declared:?})과 이 앱의 규격({supported:?})이 맞지 않습니다"
            ),
            DeploymentError::AlreadyRegistered { deployment_id } => {
                write!(f, "{deployment_id} 는 이미 등록된 서버입니다")
            }
            DeploymentError::NotRegistered { deployment_id } => {
                write!(f, "{deployment_id} 는 등록되지 않은 서버입니다")
            }
            DeploymentError::Storage { message } => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for DeploymentError {}

impl From<RuntimeError> for DeploymentError {
    fn from(e: RuntimeError) -> Self {
        DeploymentError::Storage {
            message: e.to_string(),
        }
    }
}

impl From<crate::storage::StorageError> for DeploymentError {
    fn from(e: crate::storage::StorageError) -> Self {
        DeploymentError::Storage {
            message: e.to_string(),
        }
    }
}

// ---------- the manifest ----------

/// Fetching `<origin>/api/agent/manifest`.
///
/// A trait rather than a bare `reqwest` call so the rules above it — which origin wins, which
/// versions are accepted, what counts as a duplicate — can be tested without a socket. The whole
/// surface is one method returning the response body, because everything else this module does
/// with a manifest is parsing, and parsing is worth testing on real bytes.
pub trait ManifestFetcher: Send + Sync {
    fn fetch<'a>(
        &'a self,
        origin: &'a str,
    ) -> futures::future::BoxFuture<'a, Result<String, String>>;
}

/// The real one.
pub struct HttpManifestFetcher {
    client: reqwest::Client,
}

impl HttpManifestFetcher {
    pub fn new() -> Self {
        HttpManifestFetcher {
            client: crate::http::builder()
                .timeout(std::time::Duration::from_secs(FETCH_TIMEOUT_SECS))
                .build()
                // Only fails when the TLS backend cannot be initialised, which is a broken build
                // rather than a runtime condition; the default client uses the same backend.
                .unwrap_or_default(),
        }
    }
}

/// Separates "this server has no such route" from every other failure, which is the only
/// distinction the fallback above needs.
enum ManifestFetchError {
    NotFound,
    Other(String),
}

impl std::fmt::Display for ManifestFetchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ManifestFetchError::NotFound => write!(f, "HTTP 404"),
            ManifestFetchError::Other(message) => write!(f, "{message}"),
        }
    }
}

impl HttpManifestFetcher {
    async fn get(&self, url: &str) -> Result<String, ManifestFetchError> {
        let response = self
            .client
            .get(url)
            .header("accept", "application/json")
            .send()
            .await
            .map_err(|e| ManifestFetchError::Other(e.to_string()))?;
        let status = response.status();
        if status == reqwest::StatusCode::NOT_FOUND {
            // The ordinary shape of `RELAY_AGENT_ENABLED=false` on an older server, of a server
            // without this route, and of an address that is a web server but not this product.
            return Err(ManifestFetchError::NotFound);
        }
        if !status.is_success() {
            return Err(ManifestFetchError::Other(format!("HTTP {}", status.as_u16())));
        }
        response
            .text()
            .await
            .map_err(|e| ManifestFetchError::Other(e.to_string()))
    }
}

impl Default for HttpManifestFetcher {
    fn default() -> Self {
        Self::new()
    }
}

impl ManifestFetcher for HttpManifestFetcher {
    fn fetch<'a>(
        &'a self,
        origin: &'a str,
    ) -> futures::future::BoxFuture<'a, Result<String, String>> {
        Box::pin(async move {
            // The unauthenticated path first; the old one only if this server does not have it yet.
            // Anything other than 404 on the first is the server's real answer and is reported as
            // such — falling back on, say, a 500 would replace it with a misleading 401.
            match self.get(&format!("{origin}{RELAY_MANIFEST_PATH}")).await {
                Err(ManifestFetchError::NotFound) => {}
                other => return other.map_err(|e| e.to_string()),
            }
            self.get(&format!("{origin}{MANIFEST_PATH}"))
                .await
                .map_err(|e| e.to_string())
        })
    }
}

/// The half of the manifest this app reads. Everything else the endpoint returns is for the agent
/// tooling, not for the relay.
///
/// Accepts the block at the top level **or** under `data`, because the api wraps every response in
/// `{ success, data }` (CLAUDE.md, api §Response envelope) and this parser was written against the
/// unwrapped object. Reading only the top level meant that even with a reachable manifest the app
/// reported `relay 정보가 없습니다` and no registration could ever start.
#[derive(Debug, Deserialize)]
struct Manifest {
    #[serde(default)]
    relay: Option<RelayBlock>,
    #[serde(default)]
    data: Option<ManifestData>,
}

#[derive(Debug, Deserialize)]
struct ManifestData {
    #[serde(default)]
    relay: Option<RelayBlock>,
}

impl Manifest {
    /// The `relay` block from wherever this server put it.
    fn relay(self) -> Option<RelayBlock> {
        self.relay.or_else(|| self.data.and_then(|data| data.relay))
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RelayBlock {
    #[serde(default)]
    enabled: bool,
    #[serde(default)]
    protocol_versions: Vec<u32>,
    /// Null on a server whose `FRONT_URL` is unset or not http(s) — see `api/src/config/relay.js`.
    #[serde(default)]
    deployment_origin: Option<String>,
}

// ---------- the list ----------

/// Registers a deployment server.
///
/// `entered_url` is whatever the user typed; `label` is their name for it (blank falls back to the
/// host). The server's own declaration decides the identity:
///
/// 1. the typed address is reduced to an origin — anything that is not one is refused outright;
/// 2. `<origin>/api/agent/manifest` is fetched;
/// 3. `relay.enabled` must be true (D6) and `relay.deploymentOrigin` must be a usable origin;
/// 4. that declared origin **is** the `deploymentId` (D8). It must equal the typed one — a
///    mismatch is reported with both values rather than silently filing the server under a name
///    the user never saw, because the browser refuses to pair when `location.origin` differs and
///    the user would have no way to connect the two facts;
/// 5. `relay.protocolVersions` must intersect this build's;
/// 6. the origin must not already be in the list.
pub async fn add_deployment(
    ctx: &dyn RuntimeContext,
    entered_url: &str,
    label: &str,
) -> Result<DeploymentRecord, DeploymentError> {
    add_deployment_with(ctx, &HttpManifestFetcher::new(), entered_url, label).await
}

/// [`add_deployment`] with the fetcher supplied. The tests' entry point.
pub async fn add_deployment_with(
    ctx: &dyn RuntimeContext,
    fetcher: &dyn ManifestFetcher,
    entered_url: &str,
    label: &str,
) -> Result<DeploymentRecord, DeploymentError> {
    let typed = canonical_origin(entered_url).ok_or_else(|| DeploymentError::InvalidUrl {
        typed: entered_url.trim().to_string(),
    })?;

    // Before the network call: a server already in the list is a question the app can answer by
    // itself, and asking the network first would make the duplicate take a round trip to reject.
    if list_deployments(ctx)?
        .iter()
        .any(|d| d.deployment_id == typed)
    {
        return Err(DeploymentError::AlreadyRegistered {
            deployment_id: typed,
        });
    }

    let declared = verify_manifest_with(fetcher, &typed).await?;

    let record = DeploymentRecord {
        label: fallback_label(label, &declared),
        deployment_id: declared,
        added_at: now_iso(),
        remote_enabled: false,
    };
    insert(ctx, &record)?;
    // Adding a server by hand is the way back after 삭제, which leaves no row to hold a toggle. An
    // app window never gets here while the opt-out stands: it is refused first.
    set_auto_connect(ctx, &record.deployment_id, true)?;
    Ok(record)
}

/// Steps 2–5 of [`add_deployment`] for an origin already reduced to one: the server's manifest says
/// the relay is on, declares exactly this origin and speaks a version this build does. Answers the
/// declared origin. Also what an app window is checked against before it may connect (IST-86-4).
pub async fn verify_manifest(typed: &str) -> Result<String, DeploymentError> {
    verify_manifest_with(&HttpManifestFetcher::new(), typed).await
}

/// [`verify_manifest`] with the fetcher supplied.
pub async fn verify_manifest_with(
    fetcher: &dyn ManifestFetcher,
    typed: &str,
) -> Result<String, DeploymentError> {
    let typed = typed.to_string();
    let body = fetcher
        .fetch(&typed)
        .await
        .map_err(|reason| DeploymentError::Unreachable {
            origin: typed.clone(),
            reason,
        })?;

    let manifest: Manifest =
        serde_json::from_str(&body).map_err(|e| DeploymentError::ManifestUnreadable {
            origin: typed.clone(),
            reason: e.to_string(),
        })?;
    let relay = manifest
        .relay()
        .ok_or_else(|| DeploymentError::ManifestUnreadable {
            origin: typed.clone(),
            reason: "relay 정보가 없습니다".to_string(),
        })?;

    if !relay.enabled {
        return Err(DeploymentError::RelayDisabled { origin: typed });
    }

    let declared = relay
        .deployment_origin
        .as_deref()
        .and_then(canonical_origin)
        .ok_or_else(|| DeploymentError::NoDeploymentOrigin {
            origin: typed.clone(),
        })?;
    if declared != typed {
        return Err(DeploymentError::OriginMismatch { typed, declared });
    }

    if !relay
        .protocol_versions
        .iter()
        .any(|v| SUPPORTED_PROTOCOL_VERSIONS.contains(v))
    {
        return Err(DeploymentError::ProtocolMismatch {
            origin: typed,
            declared: relay.protocol_versions,
            supported: SUPPORTED_PROTOCOL_VERSIONS.to_vec(),
        });
    }
    Ok(declared)
}

/// Every registered server, oldest first — the order the tray and the settings list show.
pub fn list_deployments(ctx: &dyn RuntimeContext) -> Result<Vec<DeploymentRecord>, DeploymentError> {
    let storage = ctx.storage()?;
    let mut stmt = storage
        .conn()
        .prepare(
            "SELECT deployment_id, label, added_at, remote_enabled
               FROM deployments
              ORDER BY added_at, deployment_id",
        )
        .map_err(sqlite("list deployments"))?;
    let rows = stmt
        .query_map([], |row| {
            Ok(DeploymentRecord {
                deployment_id: row.get(0)?,
                label: row.get(1)?,
                added_at: row.get(2)?,
                remote_enabled: row.get::<_, i64>(3)? != 0,
            })
        })
        .map_err(sqlite("list deployments"))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(sqlite("read deployment row"))?);
    }
    Ok(out)
}

/// One server, or `NotRegistered`.
pub fn get_deployment(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
) -> Result<DeploymentRecord, DeploymentError> {
    list_deployments(ctx)?
        .into_iter()
        .find(|d| d.deployment_id == deployment_id)
        .ok_or_else(|| DeploymentError::NotRegistered {
            deployment_id: deployment_id.to_string(),
        })
}

/// Renames a server. The label is the only thing about a registration the user owns — the id comes
/// from the server and never changes.
pub fn set_label(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    label: &str,
) -> Result<DeploymentRecord, DeploymentError> {
    let label = fallback_label(label, deployment_id);
    let changed = {
        let storage = ctx.storage()?;
        storage
            .conn()
            .execute(
                "UPDATE deployments SET label = ?2 WHERE deployment_id = ?1",
                rusqlite::params![deployment_id, label],
            )
            .map_err(sqlite("set label"))?
    };
    if changed == 0 {
        return Err(DeploymentError::NotRegistered {
            deployment_id: deployment_id.to_string(),
        });
    }
    get_deployment(ctx, deployment_id)
}

/// Records whether this server may relay commands from other computers.
///
/// Stored only. RLY-4 is what starts and stops the outbound polling loop this flag gates; until
/// then turning it on changes nothing that runs.
pub fn set_remote_enabled(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    enabled: bool,
) -> Result<DeploymentRecord, DeploymentError> {
    let changed = {
        let storage = ctx.storage()?;
        storage
            .conn()
            .execute(
                "UPDATE deployments SET remote_enabled = ?2 WHERE deployment_id = ?1",
                rusqlite::params![deployment_id, i64::from(enabled)],
            )
            .map_err(sqlite("set remote_enabled"))?
    };
    if changed == 0 {
        return Err(DeploymentError::NotRegistered {
            deployment_id: deployment_id.to_string(),
        });
    }
    get_deployment(ctx, deployment_id)
}

/// Whether this app's own windows may register this computer with the server on their own
/// (IST-86-4, U3). On unless the connection was ended — see [`set_auto_connect`].
pub fn auto_connect(ctx: &dyn RuntimeContext, deployment_id: &str) -> Result<bool, DeploymentError> {
    let storage = ctx.storage()?;
    let off: i64 = storage
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM window_auto_connect_off WHERE deployment_id = ?1",
            rusqlite::params![deployment_id],
            |row| row.get(0),
        )
        .map_err(sqlite("read auto_connect"))?;
    Ok(off == 0)
}

/// Turns [`auto_connect`] on or off.
///
/// Off: the settings window's 연결 해제 and 삭제, and the server revoking this computer's device.
/// On: the settings toggle, or the server being added to the list again ([`add_deployment`]).
/// Works for an origin that is not in the list, because 삭제 is one of the things that sets it.
pub fn set_auto_connect(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    enabled: bool,
) -> Result<(), DeploymentError> {
    let storage = ctx.storage()?;
    let conn = storage.conn();
    if enabled {
        conn.execute(
            "DELETE FROM window_auto_connect_off WHERE deployment_id = ?1",
            rusqlite::params![deployment_id],
        )
        .map_err(sqlite("clear auto_connect opt-out"))?;
    } else {
        conn.execute(
            "INSERT OR REPLACE INTO window_auto_connect_off (deployment_id, set_at)
             VALUES (?1, ?2)",
            rusqlite::params![deployment_id, now_iso()],
        )
        .map_err(sqlite("record auto_connect opt-out"))?;
    }
    Ok(())
}

/// Removes a server and everything derived from it (D8 — "로그아웃은 해당 서버의 작업·연결·파생
/// 자격 증명만 정리한다"). Three stores have to be cleared, and only one of them cascades:
///
/// 1. **SQLite.** Every server-scoped table carries `REFERENCES deployments(deployment_id) ON
///    DELETE CASCADE` and `PRAGMA foreign_keys` is on, so one `DELETE` takes the enrollment,
///    conversations, commands, events, permissions and outbox with it.
/// 2. **The credential store.** Keychain entries are not rows and nothing cascades to them. The
///    names under `SecretScope::Deployment` are `login-token` (a "newest login" mirror older builds
///    wrote; still swept), `login-token/<userId>` per account (what `RuntimeContext::account_token`
///    reads),
///    and `mcp-token/<account>` per account a token was minted for. The accounts are enumerable
///    from this server's `enrollments` rows, revoked ones included, which is why they are read
///    before the `DELETE` cascades them away.
/// 3. **The server's directory** under `<data>/deployments/<encoded id>/`: project mappings,
///    login and MCP metadata, session transcripts, job logs, templates. Removed wholesale.
///
/// Best-effort past the database: a keychain or filesystem failure is logged, not returned. The
/// row is already gone by then, so returning an error would leave the user with a server that
/// still appears removed and a button that says it failed.
pub async fn remove_deployment(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
) -> Result<(), DeploymentError> {
    // Read the account list first: the `DELETE` below cascades to the `enrollments` rows it is
    // read from.
    let accounts: Vec<String> = {
        let storage = ctx.storage()?;
        let mut stmt = storage
            .conn()
            .prepare("SELECT DISTINCT account_user_id FROM enrollments WHERE deployment_id = ?1")
            .map_err(sqlite("read accounts"))?;
        let rows = stmt
            .query_map(rusqlite::params![deployment_id], |row| row.get::<_, String>(0))
            .map_err(sqlite("read accounts"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sqlite("read accounts"))?;
        rows
    };

    let changed = {
        let storage = ctx.storage()?;
        storage
            .conn()
            .execute(
                "DELETE FROM deployments WHERE deployment_id = ?1",
                rusqlite::params![deployment_id],
            )
            .map_err(sqlite("remove deployment"))?
    };
    if changed == 0 {
        return Err(DeploymentError::NotRegistered {
            deployment_id: deployment_id.to_string(),
        });
    }

    let scope = SecretScope::Deployment(deployment_id);
    let mut names = vec![NAME_LOGIN_TOKEN.to_string()];
    for account in &accounts {
        names.push(format!("{NAME_LOGIN_TOKEN}/{account}"));
        names.push(format!("mcp-token/{account}"));
    }
    for name in names {
        if let Err(e) = ctx.secrets().delete(scope, &name) {
            eprintln!("[relay] 자격 증명 정리 실패 ({name}): {e}");
        }
    }

    let dir = deployment_dir_of(ctx, deployment_id);
    if dir.exists() {
        if let Err(e) = std::fs::remove_dir_all(&dir) {
            eprintln!("[relay] 서버 폴더 정리 실패 ({}): {e}", dir.display());
        }
    }

    Ok(())
}

// ---------- helpers ----------

fn insert(ctx: &dyn RuntimeContext, record: &DeploymentRecord) -> Result<(), DeploymentError> {
    let storage = ctx.storage()?;
    storage
        .conn()
        .execute(
            "INSERT INTO deployments (deployment_id, label, added_at, remote_enabled)
             VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![
                record.deployment_id,
                record.label,
                record.added_at,
                i64::from(record.remote_enabled)
            ],
        )
        // The early duplicate check above is a race away from being stale; the primary key is what
        // actually guarantees one row per server, so its rejection is translated rather than
        // reported as a database fault.
        .map_err(|e| match e {
            rusqlite::Error::SqliteFailure(err, _)
                if err.code == rusqlite::ErrorCode::ConstraintViolation =>
            {
                DeploymentError::AlreadyRegistered {
                    deployment_id: record.deployment_id.clone(),
                }
            }
            other => sqlite("add deployment")(other),
        })?;
    Ok(())
}

fn sqlite(context: &'static str) -> impl Fn(rusqlite::Error) -> DeploymentError {
    move |e| DeploymentError::Storage {
        message: format!("{context}: {e}"),
    }
}

/// `<data>/deployments/<encoded id>/`, derived from a file the runtime trait does name. The trait
/// hands out files rather than directories on purpose (see `runtime::config`).
fn deployment_dir_of(ctx: &dyn RuntimeContext, deployment_id: &str) -> std::path::PathBuf {
    ctx.deployment_file(deployment_id, DeploymentFile::Projects)
        .parent()
        .map(std::path::Path::to_path_buf)
        .unwrap_or_else(|| std::path::PathBuf::from("."))
}

/// The label to store. A blank one becomes the host, which is what the user would have typed.
fn fallback_label(label: &str, deployment_id: &str) -> String {
    let trimmed = label.trim();
    if !trimmed.is_empty() {
        return trimmed.to_string();
    }
    url::Url::parse(deployment_id)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_else(|| deployment_id.to_string())
}

fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_trailing_slash_path_case_and_default_port_are_the_same_server() {
        let canonical = "https://issue.example.com";
        for spelling in [
            "https://issue.example.com",
            "https://issue.example.com/",
            "https://issue.example.com/projects/DEV",
            "https://ISSUE.Example.COM",
            "https://issue.example.com:443",
            "https://issue.example.com:443/",
            "  https://issue.example.com/  ",
        ] {
            assert_eq!(
                canonical_origin(spelling).as_deref(),
                Some(canonical),
                "{spelling}"
            );
        }
        // http's default port collapses the same way, and the scheme stays part of the identity.
        assert_eq!(
            canonical_origin("http://localhost:80").as_deref(),
            Some("http://localhost")
        );
        assert_eq!(
            canonical_origin("http://localhost:5173/").as_deref(),
            Some("http://localhost:5173")
        );
    }

    #[test]
    fn a_different_scheme_host_or_port_is_a_different_server() {
        let a = canonical_origin("https://issue.example.com").unwrap();
        for other in [
            "http://issue.example.com",
            "https://issue.example.com:8443",
            "https://issue.example.com.evil.net",
            "https://evil.net/?x=https://issue.example.com",
        ] {
            assert_ne!(canonical_origin(other).unwrap(), a, "{other}");
        }
    }

    #[test]
    fn anything_that_is_not_a_web_origin_is_refused() {
        for bad in [
            "",
            "   ",
            "issue.example.com",          // no scheme — never inferred
            "file:///etc/passwd",         // opaque origin, would serialise to "null"
            "data:text/html,<b>x</b>",    // same
            "sitk://pair/abc",      // the app's own deep link is not a server
            "not a url",
            // An authority with nothing in it. (`https:///x` is *not* here: the WHATWG parser
            // tolerates extra slashes for special schemes, so that one really does name
            // `https://x` and accepting it is correct.)
            "https://",
            "https://:8443",
        ] {
            assert_eq!(canonical_origin(bad), None, "{bad:?} was accepted");
        }
    }

    #[test]
    fn same_deployment_compares_origins_not_strings() {
        assert!(same_deployment(
            "https://a.test/issues/1",
            "https://A.test:443"
        ));
        assert!(!same_deployment("https://a.test", "https://b.test"));
        // Two unparseable addresses are not "equal"; they name nothing.
        assert!(!same_deployment("nonsense", "nonsense"));
    }

    // ---- RLY-1-6: the server list ----

    use crate::runtime::test_ctx::InMemoryRuntimeContext;
    use crate::storage::secrets::SecretStore;
    use std::collections::BTreeMap;

    /// A one-shot HTTP server that answers each path with a fixed status and body, and records
    /// what was asked for. Real sockets rather than a double, because the thing under test *is*
    /// `HttpManifestFetcher`'s choice of path and its handling of the reply.
    fn stub_server(
        replies: Vec<(&'static str, u16, &'static str)>,
    ) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let origin = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorder = asked.clone();
        std::thread::spawn(move || {
            use std::io::{BufRead, BufReader, Write};
            for stream in listener.incoming() {
                let mut stream = match stream {
                    Ok(s) => s,
                    Err(_) => break,
                };
                let mut line = String::new();
                if BufReader::new(&stream).read_line(&mut line).is_err() {
                    continue;
                }
                let path = line.split_whitespace().nth(1).unwrap_or("").to_string();
                recorder.lock().unwrap().push(path.clone());
                let (status, body) = replies
                    .iter()
                    .find(|(p, _, _)| *p == path)
                    .map(|(_, s, b)| (*s, *b))
                    .unwrap_or((404, "{}"));
                let response = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes());
            }
        });
        (origin, asked)
    }

    const RELAY_BLOCK: &str = r#"{"relay":{"enabled":true,"protocolVersions":[1],"deploymentOrigin":"http://x"}}"#;

    /// What the server actually sends: the standard `{ success, data }` envelope. Reading only the
    /// top level made every real manifest look empty.
    const ENVELOPED_BLOCK: &str = r#"{"success":true,"data":{"relay":{"enabled":true,"protocolVersions":[1],"deploymentOrigin":"http://x"}}}"#;

    #[test]
    fn the_relay_block_is_read_through_the_response_envelope() {
        let wrapped: Manifest = serde_json::from_str(ENVELOPED_BLOCK).expect("parse");
        let bare: Manifest = serde_json::from_str(RELAY_BLOCK).expect("parse");

        for (name, manifest) in [("enveloped", wrapped), ("bare", bare)] {
            let relay = manifest.relay().unwrap_or_else(|| panic!("{name}: no relay block"));
            assert!(relay.enabled, "{name}");
            assert_eq!(relay.protocol_versions, vec![1], "{name}");
        }
    }

    #[tokio::test]
    async fn the_unauthenticated_path_is_the_one_asked_for() {
        let (origin, asked) = stub_server(vec![(RELAY_MANIFEST_PATH, 200, RELAY_BLOCK)]);

        let body = HttpManifestFetcher::new().fetch(&origin).await.expect("fetch");

        assert!(body.contains("protocolVersions"));
        // And the authenticated one is never touched when this answers.
        assert_eq!(asked.lock().unwrap().as_slice(), [RELAY_MANIFEST_PATH]);
    }

    /// T1 and T2 make their row from what the app knows, with no request: the test context has no
    /// network, and a manifest fetch would fail here.
    #[test]
    fn the_apps_own_origin_gets_a_row_without_any_request() {
        let ctx = InMemoryRuntimeContext::new();
        let kind_of = |id: &str| -> String {
            ctx.storage()
                .unwrap()
                .conn()
                .query_row("SELECT trust_kind FROM deployments WHERE deployment_id = ?1", [id], |r| r.get(0))
                .unwrap()
        };

        let bundled = ensure_origin(&ctx, BUNDLED_ORIGIN, TrustKind::Bundled, "Ari").unwrap();
        assert_eq!((bundled.deployment_id.as_str(), bundled.label.as_str()), (BUNDLED_ORIGIN, "Ari"));
        assert_eq!(kind_of(BUNDLED_ORIGIN), "bundled");

        let own = "http://127.0.0.1:20000";
        let standalone = ensure_origin(&ctx, own, TrustKind::Standalone, "단독버전").unwrap();
        assert_eq!(standalone.label, "단독버전");
        assert_eq!(kind_of(own), "standalone");

        // Again: one row, the label kept, the kind set.
        ctx.register_deployment("https://a.test");
        assert_eq!(kind_of("https://a.test"), "server", "a row from before has the default");
        let again = ensure_origin(&ctx, "https://a.test", TrustKind::Standalone, "other").unwrap();
        assert_eq!(again.label, "https://a.test");
        assert_eq!(kind_of("https://a.test"), "standalone");
        ensure_origin(&ctx, BUNDLED_ORIGIN, TrustKind::Bundled, "renamed").unwrap();
        assert_eq!(get_deployment(&ctx, BUNDLED_ORIGIN).unwrap().label, "Ari");
        assert_eq!(list_deployments(&ctx).unwrap().len(), 3);

        // The pseudo-origin is T1's alone, and nothing else is taken unless canonical.
        for (origin, kind) in [
            (BUNDLED_ORIGIN, TrustKind::Standalone),
            (BUNDLED_ORIGIN, TrustKind::Server),
            ("http://127.0.0.1:20000", TrustKind::Bundled),
            ("app://bundled/", TrustKind::Bundled),
            ("http://127.0.0.1:20000/", TrustKind::Standalone),
            ("HTTPS://A.TEST", TrustKind::Server),
            ("about:blank", TrustKind::Server),
            ("null", TrustKind::Standalone),
        ] {
            assert!(
                matches!(ensure_origin(&ctx, origin, kind, ""), Err(DeploymentError::InvalidUrl { .. })),
                "{origin} as {kind:?}"
            );
        }
        assert_eq!(list_deployments(&ctx).unwrap().len(), 3);
    }

    /// IST-86-4. 삭제 forgets the server but not that its connection was ended: a window still open
    /// on it must not register this computer again. Adding it back by hand is the way out.
    #[tokio::test]
    async fn the_auto_connect_opt_out_outlives_the_server_until_it_is_added_back() {
        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment("https://a.test");
        assert!(auto_connect(&ctx, "https://a.test").unwrap());

        set_auto_connect(&ctx, "https://a.test", false).unwrap();
        remove_deployment(&ctx, "https://a.test").await.unwrap();
        assert!(!auto_connect(&ctx, "https://a.test").unwrap(), "survives the row");

        let fetcher =
            InMemoryManifestFetcher::with("https://a.test", manifest(true, Some("https://a.test"), &[1]));
        add(&ctx, &fetcher, "https://a.test", "").await.unwrap();
        assert!(auto_connect(&ctx, "https://a.test").unwrap(), "added back on purpose");
    }

    #[tokio::test]
    async fn a_server_without_that_route_falls_back_to_the_old_manifest() {
        let (origin, asked) = stub_server(vec![(MANIFEST_PATH, 200, RELAY_BLOCK)]);

        let body = HttpManifestFetcher::new().fetch(&origin).await.expect("fetch");

        assert!(body.contains("protocolVersions"));
        assert_eq!(
            asked.lock().unwrap().as_slice(),
            [RELAY_MANIFEST_PATH, MANIFEST_PATH],
            "the new path is tried first, the old one only after a 404"
        );
    }

    #[tokio::test]
    async fn any_other_refusal_is_reported_rather_than_retried() {
        // Falling back on a 401 would replace the server's real answer with a misleading one — and
        // a 401 from the authenticated manifest is exactly the failure this whole route removes.
        let (origin, asked) = stub_server(vec![(RELAY_MANIFEST_PATH, 500, "{}")]);

        let error = HttpManifestFetcher::new().fetch(&origin).await.expect_err("should fail");

        assert_eq!(error, "HTTP 500");
        assert_eq!(asked.lock().unwrap().len(), 1, "no fallback on a non-404");
    }

    /// A manifest fetcher backed by a table of origin → response. Everything this module decides
    /// happens after the bytes arrive, so a socket would only add a port number to the test.
    #[derive(Default)]
    struct InMemoryManifestFetcher {
        responses: BTreeMap<String, Result<String, String>>,
    }

    impl InMemoryManifestFetcher {
        fn with(origin: &str, body: serde_json::Value) -> Self {
            let mut fetcher = InMemoryManifestFetcher::default();
            fetcher
                .responses
                .insert(origin.to_string(), Ok(body.to_string()));
            fetcher
        }

        fn raw(origin: &str, body: &str) -> Self {
            let mut fetcher = InMemoryManifestFetcher::default();
            fetcher
                .responses
                .insert(origin.to_string(), Ok(body.to_string()));
            fetcher
        }
    }

    impl ManifestFetcher for InMemoryManifestFetcher {
        fn fetch<'a>(
            &'a self,
            origin: &'a str,
        ) -> futures::future::BoxFuture<'a, Result<String, String>> {
            let answer = self
                .responses
                .get(origin)
                .cloned()
                .unwrap_or_else(|| Err("연결할 수 없습니다".to_string()));
            Box::pin(async move { answer })
        }
    }

    /// The manifest a working server returns, with the pieces a test wants to vary.
    fn manifest(enabled: bool, origin: Option<&str>, versions: &[u32]) -> serde_json::Value {
        serde_json::json!({
            "service": "issue-tracker-api",
            "schemaVersion": 1,
            "relay": {
                "enabled": enabled,
                "protocolVersions": versions,
                "deploymentOrigin": origin,
            }
        })
    }

    async fn add(
        ctx: &InMemoryRuntimeContext,
        fetcher: &InMemoryManifestFetcher,
        typed: &str,
        label: &str,
    ) -> Result<DeploymentRecord, DeploymentError> {
        add_deployment_with(ctx, fetcher, typed, label).await
    }

    #[tokio::test]
    async fn the_server_declared_origin_becomes_the_deployment_id() {
        let ctx = InMemoryRuntimeContext::new();
        let fetcher = InMemoryManifestFetcher::with(
            "https://issue.example.com",
            manifest(true, Some("https://issue.example.com/"), &[1]),
        );

        // Typed with a path and a trailing slash; both spellings reduce to the same origin.
        let record = add(&ctx, &fetcher, "https://issue.example.com/projects/DEV", "고객사 서버")
            .await
            .expect("add");

        assert_eq!(record.deployment_id, "https://issue.example.com");
        assert_eq!(record.label, "고객사 서버");
        assert!(!record.remote_enabled);
        assert!(record.added_at.ends_with('Z'), "{}", record.added_at);
        assert_eq!(list_deployments(&ctx).expect("list"), vec![record]);
    }

    #[tokio::test]
    async fn a_declared_origin_that_is_not_the_typed_one_is_refused_with_both() {
        let ctx = InMemoryRuntimeContext::new();
        let fetcher = InMemoryManifestFetcher::with(
            "https://issue.example.com",
            manifest(true, Some("https://tracker.example.com"), &[1]),
        );

        let err = add(&ctx, &fetcher, "https://issue.example.com", "")
            .await
            .expect_err("must refuse");
        assert_eq!(
            err,
            DeploymentError::OriginMismatch {
                typed: "https://issue.example.com".into(),
                declared: "https://tracker.example.com".into(),
            }
        );
        assert!(err.to_string().contains("https://tracker.example.com"));
        assert!(err.to_string().contains("https://issue.example.com"));
        assert!(list_deployments(&ctx).expect("list").is_empty());
    }

    #[tokio::test]
    async fn a_server_with_the_relay_switched_off_or_no_origin_is_not_added() {
        let ctx = InMemoryRuntimeContext::new();

        let off = InMemoryManifestFetcher::with(
            "https://a.test",
            manifest(false, Some("https://a.test"), &[1]),
        );
        assert_eq!(
            add(&ctx, &off, "https://a.test", "").await.expect_err("off"),
            DeploymentError::RelayDisabled {
                origin: "https://a.test".into()
            }
        );

        let no_origin = InMemoryManifestFetcher::with("https://a.test", manifest(true, None, &[1]));
        assert_eq!(
            add(&ctx, &no_origin, "https://a.test", "")
                .await
                .expect_err("null origin"),
            DeploymentError::NoDeploymentOrigin {
                origin: "https://a.test".into()
            }
        );

        assert!(list_deployments(&ctx).expect("list").is_empty());
    }

    #[tokio::test]
    async fn the_protocol_versions_have_to_intersect() {
        let ctx = InMemoryRuntimeContext::new();
        let fetcher = InMemoryManifestFetcher::with(
            "https://a.test",
            manifest(true, Some("https://a.test"), &[2, 3]),
        );

        assert_eq!(
            add(&ctx, &fetcher, "https://a.test", "").await.expect_err("v2"),
            DeploymentError::ProtocolMismatch {
                origin: "https://a.test".into(),
                declared: vec![2, 3],
                supported: vec![1],
            }
        );

        // A server that speaks several, one of which is ours, is fine.
        let both = InMemoryManifestFetcher::with(
            "https://a.test",
            manifest(true, Some("https://a.test"), &[1, 2]),
        );
        assert!(add(&ctx, &both, "https://a.test", "").await.is_ok());
    }

    #[tokio::test]
    async fn an_address_that_is_not_a_web_origin_never_reaches_the_network() {
        let ctx = InMemoryRuntimeContext::new();
        // Empty table: any fetch it did make would come back `Unreachable`, so an `InvalidUrl`
        // here proves the address was refused before the call.
        let fetcher = InMemoryManifestFetcher::default();

        for bad in ["issue.example.com", "file:///etc/passwd", "", "not a url"] {
            assert_eq!(
                add(&ctx, &fetcher, bad, "").await.expect_err(bad),
                DeploymentError::InvalidUrl {
                    typed: bad.trim().to_string()
                },
                "{bad}"
            );
        }
    }

    #[tokio::test]
    async fn an_unreachable_or_unreadable_server_is_told_apart() {
        let ctx = InMemoryRuntimeContext::new();

        let silent = InMemoryManifestFetcher::default();
        assert!(matches!(
            add(&ctx, &silent, "https://a.test", "").await.expect_err("down"),
            DeploymentError::Unreachable { .. }
        ));

        let html = InMemoryManifestFetcher::raw("https://a.test", "<!doctype html><h1>hi</h1>");
        assert!(matches!(
            add(&ctx, &html, "https://a.test", "").await.expect_err("html"),
            DeploymentError::ManifestUnreadable { .. }
        ));

        // JSON, but from something that is not this product.
        let other = InMemoryManifestFetcher::raw("https://a.test", r#"{"service":"something"}"#);
        assert!(matches!(
            add(&ctx, &other, "https://a.test", "")
                .await
                .expect_err("no relay block"),
            DeploymentError::ManifestUnreadable { .. }
        ));
    }

    #[tokio::test]
    async fn the_same_origin_cannot_be_registered_twice() {
        let ctx = InMemoryRuntimeContext::new();
        let fetcher = InMemoryManifestFetcher::with(
            "https://a.test",
            manifest(true, Some("https://a.test"), &[1]),
        );

        add(&ctx, &fetcher, "https://a.test", "첫 번째").await.expect("first");
        // A different spelling of the same server is the same server.
        let err = add(&ctx, &fetcher, "https://A.test:443/", "두 번째")
            .await
            .expect_err("duplicate");

        assert_eq!(
            err,
            DeploymentError::AlreadyRegistered {
                deployment_id: "https://a.test".into()
            }
        );
        assert_eq!(list_deployments(&ctx).expect("list").len(), 1);
        assert_eq!(list_deployments(&ctx).expect("list")[0].label, "첫 번째");
    }

    #[tokio::test]
    async fn a_blank_label_falls_back_to_the_host() {
        let ctx = InMemoryRuntimeContext::new();
        let fetcher = InMemoryManifestFetcher::with(
            "http://localhost:5173",
            manifest(true, Some("http://localhost:5173"), &[1]),
        );

        let record = add(&ctx, &fetcher, "http://localhost:5173", "   ")
            .await
            .expect("add");
        assert_eq!(record.label, "localhost");
    }

    #[tokio::test]
    async fn the_label_and_the_remote_flag_are_the_only_things_that_change() {
        let ctx = InMemoryRuntimeContext::new();
        let fetcher = InMemoryManifestFetcher::with(
            "https://a.test",
            manifest(true, Some("https://a.test"), &[1]),
        );
        let added = add(&ctx, &fetcher, "https://a.test", "처음").await.expect("add");

        let renamed = set_label(&ctx, "https://a.test", " 로컬 도커 ").expect("rename");
        assert_eq!(renamed.label, "로컬 도커");
        assert_eq!(renamed.deployment_id, added.deployment_id);
        assert_eq!(renamed.added_at, added.added_at);

        let remote = set_remote_enabled(&ctx, "https://a.test", true).expect("remote on");
        assert!(remote.remote_enabled);
        assert_eq!(remote.label, "로컬 도커");
        assert!(!set_remote_enabled(&ctx, "https://a.test", false)
            .expect("remote off")
            .remote_enabled);

        // A server that is not in the list is not silently created.
        for missing in [
            set_label(&ctx, "https://b.test", "x"),
            set_remote_enabled(&ctx, "https://b.test", true),
            get_deployment(&ctx, "https://b.test"),
        ] {
            assert_eq!(
                missing.expect_err("unknown server"),
                DeploymentError::NotRegistered {
                    deployment_id: "https://b.test".into()
                }
            );
        }
    }

    #[tokio::test]
    async fn removing_a_server_takes_its_rows_secrets_and_files_with_it() {
        let ctx = InMemoryRuntimeContext::new();
        let fetcher = InMemoryManifestFetcher::with(
            "https://a.test",
            manifest(true, Some("https://a.test"), &[1]),
        );
        add(&ctx, &fetcher, "https://a.test", "고객사 서버").await.expect("add");

        // A conversation event: the row the foreign key has to cascade from.
        ctx.emit(
            super::super::EventScope::Conversation {
                deployment_id: "https://a.test".into(),
                conversation_id: "c1".into(),
            },
            "message",
            serde_json::json!({ "text": "hi" }),
        );
        let events_before: i64 = ctx
            .storage()
            .expect("storage")
            .conn()
            .query_row("SELECT COUNT(*) FROM events", [], |row| row.get(0))
            .expect("count");
        assert_eq!(events_before, 1);

        // A connected account — the `enrollments` row the removal reads its accounts from — and the
        // credentials filed under it, the old `login-token` mirror included.
        ctx.storage()
            .expect("storage")
            .conn()
            .execute(
                "INSERT INTO enrollments
                     (deployment_id, device_id, account_user_id, org_ids_json, enrolled_at)
                 VALUES ('https://a.test', 'dev_a', 'u_a', '[]', '2026-09-12T00:00:00Z')",
                [],
            )
            .expect("enrol");
        let scope = SecretScope::Deployment("https://a.test");
        let accounts = vec!["u_a".to_string()];
        for name in [
            NAME_LOGIN_TOKEN.to_string(),
            format!("{NAME_LOGIN_TOKEN}/u_a"),
            "mcp-token/u_a".to_string(),
        ] {
            ctx.secret_store().put(scope, &name, "itk_x").expect("file");
        }
        let dir = super::deployment_dir_of(&ctx, "https://a.test");
        std::fs::create_dir_all(&dir).expect("server dir");
        std::fs::write(dir.join("mcp.json"), "{}").expect("a file in it");

        remove_deployment(&ctx, "https://a.test").await.expect("remove");

        assert!(list_deployments(&ctx).expect("list").is_empty());
        let events_after: i64 = ctx
            .storage()
            .expect("storage")
            .conn()
            .query_row("SELECT COUNT(*) FROM events", [], |row| row.get(0))
            .expect("count");
        assert_eq!(events_after, 0, "the foreign key cascade took the events");

        for name in [
            NAME_LOGIN_TOKEN.to_string(),
            format!("{NAME_LOGIN_TOKEN}/{}", accounts[0]),
            format!("mcp-token/{}", accounts[0]),
        ] {
            assert_eq!(
                ctx.secret_store().get(scope, &name).expect("get"),
                None,
                "{name} survived the removal"
            );
        }
        assert!(!dir.exists(), "the server directory survived the removal");

        // Removing it again is an error, not a second cascade.
        assert_eq!(
            remove_deployment(&ctx, "https://a.test")
                .await
                .expect_err("gone"),
            DeploymentError::NotRegistered {
                deployment_id: "https://a.test".into()
            }
        );
    }

    #[tokio::test]
    async fn another_servers_secrets_are_left_alone() {
        let ctx = InMemoryRuntimeContext::new();
        let fetcher = {
            let mut f = InMemoryManifestFetcher::default();
            for origin in ["https://a.test", "https://b.test"] {
                f.responses.insert(
                    origin.to_string(),
                    Ok(manifest(true, Some(origin), &[1]).to_string()),
                );
            }
            f
        };
        add(&ctx, &fetcher, "https://a.test", "a").await.expect("a");
        add(&ctx, &fetcher, "https://b.test", "b").await.expect("b");
        // The same anonymous account on both servers, credential and registration.
        for origin in ["https://a.test", "https://b.test"] {
            ctx.storage()
                .expect("storage")
                .conn()
                .execute(
                    "INSERT INTO enrollments
                         (deployment_id, device_id, account_user_id, org_ids_json, enrolled_at)
                     VALUES (?1, 'dev_x', '', '[]', '2026-09-12T00:00:00Z')",
                    rusqlite::params![origin],
                )
                .expect("enrol");
            ctx.secret_store()
                .put(SecretScope::Deployment(origin), &format!("{NAME_LOGIN_TOKEN}/"), "header.payload.sig")
                .expect("file");
        }

        remove_deployment(&ctx, "https://a.test").await.expect("remove a");

        assert_eq!(
            ctx.secret_store()
                .get(SecretScope::Deployment("https://b.test"), &format!("{NAME_LOGIN_TOKEN}/"))
                .expect("get"),
            Some("header.payload.sig".to_string())
        );
        assert_eq!(
            list_deployments(&ctx)
                .expect("list")
                .into_iter()
                .map(|d| d.deployment_id)
                .collect::<Vec<_>>(),
            vec!["https://b.test".to_string()]
        );
    }

    #[tokio::test]
    async fn without_the_protected_store_nothing_can_be_registered_or_listed() {
        let ctx = InMemoryRuntimeContext::without_storage();
        let fetcher = InMemoryManifestFetcher::with(
            "https://a.test",
            manifest(true, Some("https://a.test"), &[1]),
        );

        for err in [
            add(&ctx, &fetcher, "https://a.test", "").await.expect_err("add"),
            list_deployments(&ctx).expect_err("list"),
            set_label(&ctx, "https://a.test", "x").expect_err("label"),
        ] {
            assert!(matches!(err, DeploymentError::Storage { .. }), "{err:?}");
            assert_eq!(err.code(), "STORAGE_UNAVAILABLE");
        }
    }
}
