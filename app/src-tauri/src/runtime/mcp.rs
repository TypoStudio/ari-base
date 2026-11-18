// Ported from desktop/src-tauri/src/mcp.rs @ 1b877a8
//
// Points a local agent back at this app's own MCP server.
//
// The API already exposes one at POST /api/mcp (JSON-RPC 2.0, Bearer auth), so an agent
// given this config can read and update the very issues and documents it is working on
// instead of being told about them second-hand in the prompt.
//
// The two transports take the same information in different shapes:
//   - ACP  : an McpServer entry in session/new, headers as a *list* of {name, value}
//   - Claude: --mcp-config, headers as an object
//
// Neither carries a credential any more: the URL an agent is given is a per-session capability on
// the relay's loopback proxy (`mcp_proxy`), which attaches the credential that is current at request
// time. [`target`] / [`job_target`] resolve that upstream credential; the config writers below only
// ever see the proxy URL. The Claude side is still written to a file and passed by path, because
// the capability is a secret too.
//
// Four things changed in the port. The last module to be moved, because it was the only one
// reaching into two modules that are not ported at all (inventory §1, §3):
//
//  - **`commands::stored_auth_token(app, base)` → `ctx.account_token(id, account)`** (inventory
//    §2(f), IST-75). `commands.rs` is the window layer and does not exist here. The desktop
//    resolved "the newest remembered login"; several accounts can be connected to one server now,
//    so every caller names the account it acts as.
//  - **`servers::is_picker_url` is gone.** There is no picker window in a tray app, and the check
//    it performed is subsumed: `tauri://localhost` fails [`reachable_base`]'s scheme allow-list
//    before the picker test would ever have run. The allow-list is unchanged.
//  - **The server is now the `deploymentId`** (D8), not a free-form origin the caller supplies, and
//    the minted token is filed under `DeploymentFile::McpToken` + `SecretScope::Deployment`, so one
//    server's sign-out cannot touch another's.
//  - **`vault::put` failing no longer writes the token into the file** (RLY-1-2 / design §7.2).
//    That was one of the six plaintext-fallback branches the inventory listed; it is a refusal now,
//    which is why [`target`] returns a `Result` where the original returned a bare `Option`.

use serde_json::{json, Value};

use crate::storage::secrets::SecretScope;

use super::context::{DeploymentFile, RuntimeContext};
use super::vault::{self, VaultError};

/// Name the agent sees for this server. Also the prefix of its tool names.
pub(crate) const SERVER_NAME: &str = "issue-tracker";

/// Credential-store name for a minted MCP token, under `SecretScope::Deployment`.
///
/// The account is part of the name because two people can be signed in to one server from one
/// machine; the server half of the desktop's `{base}|{account}` key is the scope now.
fn secret_name(account: &str) -> String {
    format!("mcp-token/{account}")
}

/// Why no MCP config could be produced. Distinguished from "this server has none configured",
/// which is an ordinary `Ok(None)`: design §3 — 조용히 실패시키지 않는다.
#[derive(Debug)]
pub enum McpError {
    /// The credential store would not hold the minted token. The desktop wrote it into an
    /// owner-only file at this point; there is no such branch any more.
    SecretStoreUnavailable(VaultError),
}

impl McpError {
    pub fn message(&self) -> String {
        match self {
            McpError::SecretStoreUnavailable(e) => e.message(),
        }
    }
}

impl std::fmt::Display for McpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message())
    }
}

impl std::error::Error for McpError {}

impl From<VaultError> for McpError {
    fn from(e: VaultError) -> Self {
        McpError::SecretStoreUnavailable(e)
    }
}

/// How it reaches a browser: as `command.rejected { code: "secret_store_unavailable" }`.
///
/// `sessions::start` propagates this with `?` into its `Result<_, String>`, and the command core
/// splits a coded rejection back out of that string (`commands::coded_rejection`). Without the
/// code the same failure arrived as a bare `runtime` rejection, which reads as "try again" — and
/// retrying changes nothing until the keychain is unlocked. That distinction is the whole reason
/// design §3 asks for a code.
impl From<McpError> for String {
    fn from(e: McpError) -> String {
        super::commands::coded_rejection(
            super::protocol::reject::SECRET_STORE_UNAVAILABLE,
            e.message(),
        )
    }
}

pub struct McpTarget {
    pub url: String,
    pub token: String,
}

/// A minted token and when it stops working.
///
/// The expiry is kept alongside so the app can re-mint before handing an agent a credential the
/// server will refuse. Nothing else reads it — the server is still the authority.
#[derive(serde::Serialize, serde::Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
struct StoredToken {
    /// Always empty now: the secret is in the credential store, keyed by account under this
    /// server's scope. Kept in the struct so the two older file shapes still parse.
    #[serde(default)]
    token: String,
    /// RFC 3339. Absent on entries written before tokens had an expiry, which were minted as
    /// `never` and so are treated as valid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    expires_at: Option<String>,
}

impl StoredToken {
    /// Slightly early on purpose: a token that dies mid-session is a broken agent, and
    /// re-minting is cheap.
    fn usable(&self) -> bool {
        let Some(raw) = &self.expires_at else {
            return true;
        };
        match chrono::DateTime::parse_from_rfc3339(raw) {
            Ok(at) => {
                at.with_timezone(&chrono::Utc) > chrono::Utc::now() + chrono::Duration::days(1)
            }
            // Unparseable means it was not written by this code. Re-mint rather than trust it.
            Err(_) => false,
        }
    }
}

/// Minted API tokens, one per account. The file is already per server (`DeploymentFile::McpToken`),
/// but the key keeps the `{base}|{account}` shape so the older file layouts still read.
type StoredTokens = std::collections::HashMap<String, StoredToken>;

/// Resolves `account`'s credential for `deployment_id` (an origin such as
/// `https://issue.example.com`) and points at its MCP endpoint.
///
/// The account is named by the caller (IST-75) — the conversation's, the session's — rather than
/// read off whichever login is newest: two accounts connected to one server must each get their
/// own credential, never the one that paired later.
///
/// `Ok(None)` while that account is not connected to that server, or when the origin is not one a
/// local agent could reach, in which case no MCP config is sent at all. `Err` only when the
/// protected store refused, which the caller reports rather than silently running without tools.
pub async fn target(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    account: &str,
) -> Result<Option<McpTarget>, McpError> {
    let Some(base) = reachable_base(deployment_id) else {
        return Ok(None);
    };
    // The login the agent will act as. Resolved first, because the minted token belongs to that
    // account and not merely to the server.
    let Some(jwt) = ctx.account_token(deployment_id, account) else {
        return Ok(None);
    };
    let key = token_key(&base, account);

    let stored = read_stored_tokens(ctx, deployment_id)
        .await
        .remove(&key)
        .filter(StoredToken::usable);
    let held = match &stored {
        Some(s) if !s.token.is_empty() => Some(s.token.clone()),
        Some(_) => vault::get(
            ctx,
            SecretScope::Deployment(deployment_id),
            &secret_name(account),
        )?,
        None => None,
    };
    let token = match held {
        Some(token) => token,
        // Nothing filed for this account. Since RLY-4-10 that is a *cache* miss rather than a first
        // run — `auth::pairing` adopts the credential the approval handed back, so the ordinary
        // state is an entry here. What can still empty it is `clear_login_caches` deleting the
        // `McpToken` file while the credential in the protected store survives, and re-adopting is
        // the repair: the stored credential **is** the narrow agent token, `adopt` re-checks that it
        // carries no more than `TOKEN_SCOPES`, and asking the server for a second one would fail
        // anyway (an `itk_` token may not reach `/api/auth/me/tokens`).
        None if is_api_token(&jwt) => {
            let scopes: Vec<String> = TOKEN_SCOPES.iter().map(|s| s.to_string()).collect();
            if !adopt(ctx, deployment_id, account, &jwt, &scopes, None).await? {
                return Ok(None);
            }
            jwt.clone()
        }
        // A JWT credential. No fallback to it: minting is how the token becomes *this account's*,
        // and handing the agent a JWT when minting fails would send whatever credential the app
        // happens to hold to an endpoint it may not belong to. Nothing in this app files a JWT any
        // more (`logins::remember` has no production caller since RLY-4-10), so this branch is the
        // one a future credential kind would arrive on rather than one the app reaches today.
        None => match mint_and_store(ctx, deployment_id, &base, account, &jwt).await? {
            Some(token) => token,
            None => return Ok(None),
        },
    };
    Ok(Some(McpTarget {
        url: format!("{base}/api/mcp"),
        token,
    }))
}

/// Whether a stored credential is an `itk_` API token rather than a JWT.
///
/// The only thing this decides is which of `target`'s two empty-cache branches runs, and the two
/// differ in exactly one way: an API token may not mint another one, so re-filing the credential is
/// the only repair available for it. `adopt` still checks the scopes.
fn is_api_token(token: &str) -> bool {
    token.starts_with("itk_")
}

/// How a minted token is filed: by server *and* account.
///
/// Keyed by origin alone, a second person signing into the same server was handed the first
/// person's token, and their agent then read and wrote issues as that person. The remembered
/// logins have always been keyed this way (`logins.rs`); this matches them.
fn token_key(base: &str, account: &str) -> String {
    format!("{base}|{account}")
}

/// The server origin an agent can actually reach, or None.
///
/// A local agent is a separate process on this machine: it has no reason to be handed a credential
/// over plain http to anywhere but a development server on this same machine, and a scheme that is
/// not http(s) is not somewhere it can make a request at all — which is also what retires
/// `servers::is_picker_url`, since `tauri://localhost` never gets past the match below.
pub(crate) fn reachable_base(server: &str) -> Option<String> {
    let trimmed = server.trim().trim_end_matches('/');
    let url = url::Url::parse(trimmed).ok()?;
    match url.scheme() {
        "https" => {}
        "http" => {
            let host = url.host_str()?;
            if !matches!(host, "localhost" | "127.0.0.1" | "::1" | "[::1]") {
                return None;
            }
        }
        _ => return None,
    }
    Some(trimmed.to_string())
}

/// How long a minted MCP token lives.
///
/// It used to be `never`. A credential that outlives every other thing on the machine is one
/// nobody revokes, and the app mints a fresh one whenever the stored map has no entry for
/// the server, so an expiry costs a re-mint and nothing else.
const TOKEN_LIFETIME_DAYS: i64 = 90;

/// What the agent needs, and no more. Without this the token carries whatever the server's
/// default is, which is wider than reading and writing the issues it was given.
///
/// Public because [`crate::auth::pairing`] asks the deployment to mint exactly this list at
/// approval time (RLY-4-10): the token it comes back with is the credential an agent is handed, so
/// the two must not drift. The server's own `AGENT_TOKEN_SCOPES` is the other copy.
/// Deliberately **not** `agents:admin` / `config:admin` / `issues:delete`, and deliberately not
/// `triggers:me` either — a personal trigger runs a prompt on its owner's laptop, and the relay
/// reaches that surface with its signed device credential (`auth::lease`), never with a token it
/// puts in front of a model.
pub const TOKEN_SCOPES: &[&str] = &["issues:read", "issues:write", "comments:write"];

/// Whether `token_scopes` is within what an agent may be handed.
///
/// Used by [`adopt`] to decide whether a login grant may double as the MCP credential. A grant
/// that carries anything else is not adopted — [`target`] mints a narrow token of its own instead.
pub fn within_agent_scopes(token_scopes: &[String]) -> bool {
    !token_scopes.is_empty()
        && token_scopes
            .iter()
            .all(|scope| TOKEN_SCOPES.contains(&scope.as_str()))
}

/// Mints a dedicated `itk_` API token for this server and files it under the server's scope.
///
/// The login JWT would also authenticate, but it dies with any `tokenVersion` bump — a
/// password change or a forced sign-out silently breaks every running agent's MCP access.
/// An API token of its own is independent of that.
async fn mint_and_store(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    base: &str,
    account: &str,
    jwt: &str,
) -> Result<Option<String>, McpError> {
    let expires_at =
        (chrono::Utc::now() + chrono::Duration::days(TOKEN_LIFETIME_DAYS)).to_rfc3339();
    let Some(minted) = mint_api_token(base, jwt, &expires_at).await else {
        return Ok(None);
    };
    // The secret goes to the credential store and the file keeps which account and until when,
    // which is what decides whether to re-mint. A store that will not take it is a refusal: the
    // desktop left the token in the file here, and design §7.2 removed that branch.
    vault::put(
        ctx,
        SecretScope::Deployment(deployment_id),
        &secret_name(account),
        &minted,
    )?;
    let mut tokens = read_stored_tokens(ctx, deployment_id).await;
    tokens.insert(
        token_key(base, account),
        StoredToken {
            token: String::new(),
            expires_at: Some(expires_at),
        },
    );
    write_stored_tokens(ctx, deployment_id, &tokens).await;
    Ok(Some(minted))
}

/// Files an already-scoped token as this account's MCP credential, without asking the server for
/// another one.
///
/// This is the path pairing takes (RLY-4-10, and RLY-3-8's device-code login before it). The
/// server's `POST /api/auth/me/tokens` refuses a request authenticated by an API token outright
/// (`authController.createMyApiToken`: `authType === "api_token"` → `TOKEN_ORIGIN_FORBIDDEN`, and
/// `config/scopePolicy.js` denies the whole `/api/auth/me/tokens` prefix to any token at any
/// scope), so a relay whose only credential *is* a device-flow token cannot mint a second one.
/// What it can do is prove the credential it holds carries no more than [`TOKEN_SCOPES`] — which
/// is the property minting was there to produce — and file that.
///
/// Refuses to adopt a grant that carries anything else: a wider credential must not become the
/// thing an agent is handed.
pub async fn adopt(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    account: &str,
    token: &str,
    token_scopes: &[String],
    expires_at: Option<&str>,
) -> Result<bool, McpError> {
    let Some(base) = reachable_base(deployment_id) else {
        return Ok(false);
    };
    if !within_agent_scopes(token_scopes) {
        return Ok(false);
    }
    vault::put(
        ctx,
        SecretScope::Deployment(deployment_id),
        &secret_name(account),
        token,
    )?;
    let mut tokens = read_stored_tokens(ctx, deployment_id).await;
    tokens.insert(
        token_key(&base, account),
        StoredToken {
            token: String::new(),
            expires_at: expires_at.map(str::to_string),
        },
    );
    write_stored_tokens(ctx, deployment_id, &tokens).await;
    Ok(true)
}

/// Whether a session of `account` on this server would get an MCP config at all.
///
/// What `settings.get` answers with (`mcp.configured`), for the asking browser's account. Deliberately
/// the same two questions [`target`] asks first and nothing more — is this an origin an agent may be
/// pointed at, and is there a login to act as — because the third (a minted token) is produced on
/// first use and answering "not configured" until a session has run would be a lie about a working
/// setup.
pub fn configured(ctx: &dyn RuntimeContext, deployment_id: &str, account: &str) -> bool {
    reachable_base(deployment_id).is_some() && ctx.account_token(deployment_id, account).is_some()
}

async fn write_stored_tokens(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    tokens: &StoredTokens,
) {
    let path = ctx.deployment_file(deployment_id, DeploymentFile::McpToken);
    if let Some(parent) = path.parent() {
        if tokio::fs::create_dir_all(parent).await.is_err() {
            return;
        }
    }
    let Ok(body) = serde_json::to_string_pretty(tokens) else {
        return;
    };
    if tokio::fs::write(&path, body.as_bytes()).await.is_ok() {
        vault::restrict(&path).await;
    }
}

/// The per-account map for one server, reading the two shapes this file has had before.
async fn read_stored_tokens(ctx: &dyn RuntimeContext, deployment_id: &str) -> StoredTokens {
    let path = ctx.deployment_file(deployment_id, DeploymentFile::McpToken);
    let Ok(text) = tokio::fs::read_to_string(&path).await else {
        return StoredTokens::new();
    };
    parse_stored_tokens(&text)
}

/// The three shapes this file has had: the current map of key to `{token, expiresAt}`, a bare
/// token string per origin, and before that a single `{server, token}` object. The older two
/// were minted as `never`, so they carry no expiry and stay usable — an upgrade keeps the token
/// it already has rather than minting a second one and orphaning the first.
fn parse_stored_tokens(text: &str) -> StoredTokens {
    if let Ok(map) = serde_json::from_str::<StoredTokens>(text) {
        return map;
    }
    // Before the flat map, not after: `{"server": "...", "token": "..."}` parses *fine* as a
    // map of string to string, so trying that first produced two junk entries keyed "server"
    // and "token" and left the real credential unmigrated — minted as `never`, and then
    // unreachable by `forget`, which is the orphan this code exists to avoid.
    if let Some((server, token)) = serde_json::from_str::<Value>(text).ok().and_then(|v| {
        let obj = v.as_object()?;
        if obj.len() != 2 {
            return None;
        }
        Some((
            obj.get("server")?.as_str()?.to_string(),
            obj.get("token")?.as_str()?.to_string(),
        ))
    }) {
        let mut map = StoredTokens::new();
        map.insert(
            server,
            StoredToken {
                token,
                expires_at: None,
            },
        );
        return map;
    }
    if let Ok(flat) = serde_json::from_str::<std::collections::HashMap<String, String>>(text) {
        return flat
            .into_iter()
            .map(|(server, token)| {
                (
                    server,
                    StoredToken {
                        token,
                        expires_at: None,
                    },
                )
            })
            .collect();
    }
    StoredTokens::new()
}

async fn mint_api_token(base: &str, jwt: &str, expires_at: &str) -> Option<String> {
    let client = crate::http::client();
    let res = client
        .post(format!("{base}/api/auth/me/tokens"))
        .bearer_auth(jwt)
        .json(&json!({
            "name": concat!(env!("BRAND_PRODUCT_NAME"), " (MCP)"),
            "expiresAt": expires_at,
            "scopes": TOKEN_SCOPES,
        }))
        .send()
        .await
        .ok()?;
    if !res.status().is_success() {
        eprintln!("MCP 토큰 발급 실패: HTTP {}", res.status());
        return None;
    }
    let body: Value = res.json().await.ok()?;
    body.get("data")?
        .get("token")?
        .as_str()
        .map(|s| s.to_string())
}

/// Points a personal-trigger job's session at the same endpoint under its own credential.
///
/// The shared `itk_` token of [`target`] would work just as well as authentication, and that is
/// exactly the problem: the server uses the token to tell "this write came from trigger job X"
/// apart from "the user did this by hand", and the chain-depth limit and the unattended-shell
/// rule are enforced on that distinction. No minting or storage here — the token is the server's
/// answer to the claim and dies with the job.
pub fn job_target(deployment_id: &str, token: &str) -> Option<McpTarget> {
    // Through the same gate `target` uses. The credential differs — minted by the server for one
    // trigger job rather than for this login — but where it may be sent does not: a job token
    // handed over plain http to an arbitrary host is the same leak the gate exists to stop.
    let base = reachable_base(deployment_id)?;
    Some(McpTarget {
        url: format!("{base}/api/mcp"),
        token: token.to_string(),
    })
}

/// ACP `McpServer`, HTTP variant, pointed at the session's proxy URL. `headers` is required by the
/// schema and empty: the proxy supplies the credential.
pub fn acp_entry(url: &str) -> Value {
    json!({
        "type": "http",
        "name": SERVER_NAME,
        "url": url,
        "headers": []
    })
}

/// Contents of the file handed to `--mcp-config`, pointed at the session's proxy URL.
pub fn claude_config(url: &str) -> Value {
    json!({
        "mcpServers": {
            SERVER_NAME: {
                "type": "http",
                "url": url
            }
        }
    })
}

/// An `--mcp-config` file naming no servers. Paired with `--strict-mcp-config` this is what
/// leaves a session with only the tools the caller hands it.
pub async fn write_empty_claude_config(
    dir: &std::path::Path,
) -> Result<std::path::PathBuf, String> {
    let path = dir.join("mcp-config.json");
    tokio::fs::write(&path, json!({ "mcpServers": {} }).to_string())
        .await
        .map_err(|e| format!("write {path:?}: {e}"))?;
    Ok(path)
}

/// Writes the Claude config next to the session transcript and returns its path.
/// Kept out of the command line so the capability URL is not visible in the process list.
pub async fn write_claude_config(
    dir: &std::path::Path,
    url: &str,
) -> Result<std::path::PathBuf, String> {
    let path = dir.join("mcp.json");
    let text = serde_json::to_string_pretty(&claude_config(url))
        .map_err(|e| format!("serialize mcp config: {e}"))?;
    tokio::fs::write(&path, text.as_bytes())
        .await
        .map_err(|e| format!("write {path:?}: {e}"))?;
    vault::restrict(&path).await;
    Ok(path)
}

/// Builds a private `CODEX_HOME` for an isolated session and returns its path.
///
/// Why a whole home rather than `-c mcp_servers={}`: codex MERGES `-c` overrides into the config
/// it already loaded, so an empty table removes nothing. Verified directly —
/// `codex -c 'mcp_servers={}' mcp list` prints the same servers as `codex mcp list`. A session
/// therefore still dialled every server in the user's config, and one of them being unreachable
/// (a stale `http://127.0.0.1:…/mcp`) took the whole app-server session down with a transport
/// error. `CODEX_HOME` is read before any config is loaded, so this is the only isolation codex
/// actually honours.
///
/// `auth.json` is symlinked back to the real home: the login lives there, and copying it would
/// leave a second copy of a credential to go stale or leak.
pub async fn write_codex_home(
    dir: &std::path::Path,
    url: Option<&str>,
) -> Result<std::path::PathBuf, String> {
    let home = dir.join("codex-home");
    tokio::fs::create_dir_all(&home)
        .await
        .map_err(|e| format!("create {home:?}: {e}"))?;

    // Only the server this session is attached to, or nothing at all. No bearer token: the URL is
    // the session's proxy capability and the proxy supplies the credential.
    let config = match url {
        Some(url) => format!("[mcp_servers.{SERVER_NAME}]\nurl = \"{url}\"\n"),
        None => String::new(),
    };
    let config_path = home.join("config.toml");
    tokio::fs::write(&config_path, config.as_bytes())
        .await
        .map_err(|e| format!("write {config_path:?}: {e}"))?;
    vault::restrict(&config_path).await;

    if let Some(real) = real_codex_home() {
        let auth = home.join("auth.json");
        // Recreated each launch: the user may have logged in again since.
        let _ = tokio::fs::remove_file(&auth).await;
        link_auth(&real.join("auth.json"), &auth).await;
        // Only matters where `link_auth` copies rather than links (Windows): that copy is a real
        // second credential on disk and needs the same protection as the original.
        vault::restrict(&auth).await;
    }
    Ok(home)
}

/// Give up the MCP token minted for one account of `deployment_id`, on the server as well as here.
///
/// Called when the user signs out of that server. Without it, signing out left a long-lived API
/// token working — the app forgot the login, the server did not, and nothing in the product
/// named the token well enough for the user to find and revoke it by hand.
pub async fn forget(ctx: &dyn RuntimeContext, deployment_id: &str, account: &str, jwt: &str) {
    let base = deployment_id.trim_end_matches('/');
    let key = token_key(base, account);
    let scope = SecretScope::Deployment(deployment_id);
    let mut tokens = read_stored_tokens(ctx, deployment_id).await;
    let Some(stored) = tokens.remove(&key) else {
        return;
    };
    let secret = if stored.token.is_empty() {
        vault::get(ctx, scope, &secret_name(account))
            .unwrap_or_default()
            .unwrap_or_default()
    } else {
        stored.token.clone()
    };

    // Nothing to ask for when the MCP credential *is* the credential this call would authenticate
    // with — since RLY-4-10 that is the ordinary case, because `auth::pairing` adopts the approval's
    // token rather than minting a second one. Revoking the device destroys it on the server
    // (`DELETE /api/agent/devices/:id`), and asking `/api/auth/me/tokens/:id` with it would be
    // refused by the scope policy and logged as a failure that is not one. The local deletion below
    // still runs.
    let adopted = secret == jwt;
    if let Some(id) = token_id_of(&secret).filter(|_| !adopted) {
        let client = crate::http::client();
        match client
            .delete(format!("{base}/api/auth/me/tokens/{id}"))
            .bearer_auth(jwt)
            .send()
            .await
        {
            Ok(res) if res.status().is_success() => {}
            // Reported, not retried. The local copy goes either way: keeping it would hand the
            // next sign-in a token belonging to the account that just left.
            Ok(res) => eprintln!("MCP 토큰 회수 실패: HTTP {}", res.status()),
            Err(e) => eprintln!("MCP 토큰 회수 실패: {e}"),
        }
    }

    if let Err(e) = vault::delete(ctx, scope, &secret_name(account)) {
        eprintln!("[relay] {e}");
    }

    let path = ctx.deployment_file(deployment_id, DeploymentFile::McpToken);
    if tokens.is_empty() {
        let _ = tokio::fs::remove_file(&path).await;
        return;
    }
    write_stored_tokens(ctx, deployment_id, &tokens).await;
}

/// `itk_<tokenId>_<secret>` — the id is what a revoke call names.
fn token_id_of(token: &str) -> Option<&str> {
    token
        .strip_prefix("itk_")?
        .split('_')
        .next()
        .filter(|s| !s.is_empty())
}

fn real_codex_home() -> Option<std::path::PathBuf> {
    if let Ok(v) = std::env::var("CODEX_HOME") {
        if !v.trim().is_empty() {
            return Some(std::path::PathBuf::from(v));
        }
    }
    std::env::var("HOME")
        .ok()
        .map(|h| std::path::PathBuf::from(h).join(".codex"))
}

#[cfg(unix)]
async fn link_auth(from: &std::path::Path, to: &std::path::Path) {
    let _ = tokio::fs::symlink(from, to).await;
}

/// Windows needs a privilege for symlinks that a normal user does not have, so the credential is
/// copied there. It is rewritten on every launch, which keeps it from drifting.
#[cfg(not(unix))]
async fn link_auth(from: &std::path::Path, to: &std::path::Path) {
    let _ = tokio::fs::copy(from, to).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::test_ctx::InMemoryRuntimeContext;

    #[test]
    fn a_local_agent_is_only_pointed_at_somewhere_it_can_reach() {
        assert_eq!(
            reachable_base("https://issue.example.com/").as_deref(),
            Some("https://issue.example.com")
        );
        // Development server on this machine.
        assert_eq!(
            reachable_base("http://127.0.0.1:4000").as_deref(),
            Some("http://127.0.0.1:4000")
        );
        // The desktop shell's picker URL. `servers::is_picker_url` is gone; the scheme allow-list
        // refuses it one step earlier, which is what makes dropping that call safe.
        assert_eq!(reachable_base("tauri://localhost"), None);
        // Credentials do not go over plain http to another host.
        assert_eq!(reachable_base("http://issue.example.com"), None);
        assert_eq!(reachable_base("http://192.168.1.5:4000"), None);
        assert_eq!(reachable_base("not a url"), None);
    }

    #[test]
    fn the_token_id_is_read_back_out_for_revoking() {
        assert_eq!(token_id_of("itk_abc123_secret"), Some("abc123"));
        assert_eq!(token_id_of("itk_abc123_sec_ret"), Some("abc123"));
        assert_eq!(token_id_of("itk__secret"), None);
        // A login JWT was never minted here and has no id to revoke.
        assert_eq!(token_id_of("eyJhbGciOi.x.y"), None);
    }

    #[test]
    fn a_token_is_filed_under_the_account_as_well_as_the_server() {
        // Two people on one server used to share one entry, so the second person's agent acted
        // as the first.
        assert_ne!(
            token_key("https://a.example.com", "alice@x.com"),
            token_key("https://a.example.com", "bob@x.com")
        );
        assert_eq!(
            token_key("https://a.example.com", "alice@x.com"),
            "https://a.example.com|alice@x.com"
        );
    }

    #[test]
    fn a_token_is_reminted_before_it_dies() {
        let fresh = |days: i64| StoredToken {
            token: "itk_x".into(),
            expires_at: Some((chrono::Utc::now() + chrono::Duration::days(days)).to_rfc3339()),
        };
        assert!(fresh(90).usable());
        assert!(fresh(2).usable());
        // Inside the last day, and already past it.
        assert!(!fresh(0).usable());
        assert!(!fresh(-1).usable());
        // Minted before expiries were recorded — those were `never`.
        assert!(StoredToken {
            token: "itk_x".into(),
            expires_at: None
        }
        .usable());
        // Not written by this code.
        assert!(!StoredToken {
            token: "itk_x".into(),
            expires_at: Some("어제".into())
        }
        .usable());
    }

    #[test]
    fn the_older_file_shapes_still_read() {
        // The current shape.
        let now = parse_stored_tokens(
            r#"{"https://a.example.com|me@x.com":{"token":"itk_new","expiresAt":null}}"#,
        );
        assert_eq!(now["https://a.example.com|me@x.com"].token, "itk_new");

        // One token string per origin.
        let flat = parse_stored_tokens(r#"{"https://a.example.com":"itk_old"}"#);
        assert_eq!(flat["https://a.example.com"].token, "itk_old");
        assert!(flat["https://a.example.com"].usable());

        // The oldest: a single {server, token} object. This one also parses as a map of string
        // to string, so getting the order wrong silently produced entries keyed "server" and
        // "token" and left the real credential behind — minted as `never` and unrevocable.
        let single =
            parse_stored_tokens(r#"{"server":"https://a.example.com","token":"itk_oldest"}"#);
        assert_eq!(single.len(), 1);
        assert_eq!(single["https://a.example.com"].token, "itk_oldest");
        assert!(!single.contains_key("server"));

        // Anything unreadable is no tokens, not a panic.
        assert!(parse_stored_tokens("not json").is_empty());
        assert!(parse_stored_tokens("{}").is_empty());
    }

    /// D8 at the credential-store layer: the minted token lives under this server's scope, so a
    /// second server on the same machine cannot read it even when it names the same account.
    #[tokio::test]
    async fn a_minted_token_is_scoped_to_its_own_server() {
        let ctx = InMemoryRuntimeContext::new();
        let a = "https://a.test";
        let b = "https://b.test";
        vault::put(
            &ctx,
            SecretScope::Deployment(a),
            &secret_name("alice"),
            "itk_a_secret",
        )
        .expect("put");

        assert_eq!(
            vault::get(&ctx, SecretScope::Deployment(a), &secret_name("alice")).expect("get"),
            Some("itk_a_secret".to_string())
        );
        assert_eq!(
            vault::get(&ctx, SecretScope::Deployment(b), &secret_name("alice")).expect("get"),
            None
        );
        // And the non-secret half sits in that server's own directory.
        assert_ne!(
            ctx.deployment_file(a, DeploymentFile::McpToken),
            ctx.deployment_file(b, DeploymentFile::McpToken)
        );
    }

    /// Signed out of a server means no MCP config at all, rather than the login JWT being sent
    /// somewhere in its place.
    #[tokio::test]
    async fn no_login_means_no_mcp_config_and_no_error() {
        let ctx = InMemoryRuntimeContext::new();
        let got = target(&ctx, "https://a.test", "alice").await.expect("no error");
        assert!(got.is_none());
        // An origin an agent could not reach is also a plain `None`.
        assert!(target(&ctx, "tauri://localhost", "alice").await.expect("ok").is_none());
    }
}
