//! The credential an agent is handed, end to end (RLY-3-8).
//!
//! `src/runtime/mcp.rs`'s own tests cover the file shapes and the origin allow-list. This file
//! covers the two things they cannot, because both need a server to answer:
//!
//!  1. **What is in `mcp.json`.** The token a session is given must not be the app's login token,
//!     and it must carry only `issues:read issues:write comments:write`. The assertion is on the
//!     *request* the app sent to mint it as well as on the file, because "the server happened to
//!     answer with a narrow token" is not the same property as "the app asked for a narrow one".
//!  2. **What happens when the credential store refuses.** Design §7.2 removed the plaintext
//!     fallback, so the outcome has to be a refusal that names itself
//!     (`command.rejected { code: "secret_store_unavailable" }`) and leaves no file behind.
//!
//! The deployment is a real HTTP listener on `127.0.0.1` — the one origin
//! `mcp::reachable_base` lets a credential travel to over plain http — rather than a trait double,
//! because the request body is what is under test and a double would be asserting on itself.

use std::sync::{Arc, Mutex};

use simple_issue_tracker_relay_lib::runtime::context::{DeploymentFile, RuntimeContext};
use simple_issue_tracker_relay_lib::runtime::mcp;
use simple_issue_tracker_relay_lib::runtime::test_ctx::InMemoryRuntimeContext;
use simple_issue_tracker_relay_lib::storage::secrets::{SecretScope, NAME_LOGIN_TOKEN};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// The login credential. A JWT, which is the shape that *can* mint: the server refuses a mint
/// request authenticated by an API token outright (`authController.createMyApiToken`).
const LOGIN_JWT: &str = "eyJhbGciOiJub25lIn0.eyJzdWIiOiJ1MSJ9.sig";
/// What the fake deployment mints. Deliberately unlike the login token in every character.
const MINTED: &str = "itk_mintedid_mintedsecret";

// ---------------------------------------------------------------------------
// A deployment that answers `POST /api/auth/me/tokens`
// ---------------------------------------------------------------------------

/// The requests one fake deployment received, so a test can assert on what was *asked for*.
#[derive(Default)]
struct Recorded {
    /// `(path, authorization, body)` of every request.
    requests: Vec<(String, String, String)>,
}

struct FakeDeployment {
    base: String,
    recorded: Arc<Mutex<Recorded>>,
}

impl FakeDeployment {
    /// Binds an ephemeral loopback port and answers every request with a minted token.
    async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let port = listener.local_addr().expect("addr").port();
        let recorded = Arc::new(Mutex::new(Recorded::default()));
        let sink = Arc::clone(&recorded);

        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let sink = Arc::clone(&sink);
                tokio::spawn(async move {
                    // One request per connection is all `reqwest` sends here, and the bodies are
                    // small enough to arrive in one read on loopback.
                    let mut buf = vec![0u8; 8192];
                    let Ok(n) = socket.read(&mut buf).await else {
                        return;
                    };
                    let text = String::from_utf8_lossy(&buf[..n]).to_string();
                    let head = text.split("\r\n\r\n").next().unwrap_or_default();
                    let body = text.splitn(2, "\r\n\r\n").nth(1).unwrap_or_default();
                    let path = head
                        .lines()
                        .next()
                        .and_then(|line| line.split_whitespace().nth(1))
                        .unwrap_or_default()
                        .to_string();
                    let authorization = head
                        .lines()
                        .find(|l| l.to_ascii_lowercase().starts_with("authorization:"))
                        .map(|l| l[l.find(':').unwrap() + 1..].trim().to_string())
                        .unwrap_or_default();
                    sink.lock().expect("recorded").requests.push((
                        path,
                        authorization,
                        body.to_string(),
                    ));

                    let payload =
                        format!(r#"{{"success":true,"data":{{"token":"{MINTED}"}}}}"#);
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                        payload.len()
                    );
                    let _ = socket.write_all(response.as_bytes()).await;
                    let _ = socket.flush().await;
                });
            }
        });

        FakeDeployment {
            base: format!("http://127.0.0.1:{port}"),
            recorded,
        }
    }

    fn requests(&self) -> Vec<(String, String, String)> {
        self.recorded.lock().expect("recorded").requests.clone()
    }
}

/// Signs account `u1` in to `base` with a login token, where `logins::remember` files it.
fn sign_in(ctx: &InMemoryRuntimeContext, base: &str, token: &str) {
    simple_issue_tracker_relay_lib::runtime::vault::put(
        ctx,
        SecretScope::Deployment(base),
        &format!("{NAME_LOGIN_TOKEN}/u1"),
        token,
    )
    .expect("store the login token");
}

// ---------------------------------------------------------------------------
// 1. What a session is handed
// ---------------------------------------------------------------------------

/// The whole property, in one test: the agent's credential is **not** the app's login, and it was
/// asked for with exactly three scopes.
#[tokio::test]
async fn a_session_is_handed_a_minted_token_and_never_the_login_token() {
    let server = FakeDeployment::start().await;
    let ctx = InMemoryRuntimeContext::new();
    sign_in(&ctx, &server.base, LOGIN_JWT);

    let target = mcp::target(&ctx, &server.base, "u1")
        .await
        .expect("no store failure")
        .expect("a target");
    assert_eq!(target.token, MINTED);
    assert_ne!(target.token, LOGIN_JWT, "the login token must not travel");
    assert_eq!(target.url, format!("{}/api/mcp", server.base));

    // What was asked for. The login token authenticates the mint request — that is what it is for
    // — and the scopes in the body are the ceiling of what the agent can do.
    let requests = server.requests();
    assert_eq!(requests.len(), 1, "{requests:?}");
    let (path, authorization, body) = &requests[0];
    assert_eq!(path, "/api/auth/me/tokens");
    assert_eq!(authorization, &format!("Bearer {LOGIN_JWT}"));
    let asked: serde_json::Value = serde_json::from_str(body).expect("a JSON body");
    assert_eq!(
        asked["scopes"],
        serde_json::json!(["issues:read", "issues:write", "comments:write"]),
        "an agent must never be handed agents:admin, config:admin or issues:delete"
    );
    // A finite lifetime. A credential nobody revokes is one that outlives the machine.
    assert!(
        asked["expiresAt"].as_str().is_some_and(|s| !s.is_empty()),
        "{asked}"
    );

    // And neither lands in the file the CLI is pointed at: it names the relay's loopback proxy
    // (`mcp_proxy`), which attaches the credential per request.
    let dir = ctx.dir().join("session-1");
    tokio::fs::create_dir_all(&dir).await.expect("session dir");
    let proxy_url = "http://127.0.0.1:1/mcp/capability";
    let path = mcp::write_claude_config(&dir, proxy_url)
        .await
        .expect("write mcp.json");
    let written = tokio::fs::read_to_string(&path).await.expect("read it back");
    assert!(written.contains(proxy_url), "{written}");
    assert!(!written.contains(MINTED), "{written}");
    assert!(!written.contains(LOGIN_JWT), "{written}");
    owner_only(&path);
}

/// The second session reuses the first one's token rather than minting a second.
///
/// Minting per session would leave a trail of live credentials on the deployment, one per
/// conversation, none of which anything ever revokes.
#[tokio::test]
async fn a_stored_token_is_reused_rather_than_minted_again() {
    let server = FakeDeployment::start().await;
    let ctx = InMemoryRuntimeContext::new();
    sign_in(&ctx, &server.base, LOGIN_JWT);

    let first = mcp::target(&ctx, &server.base, "u1").await.expect("ok").expect("target");
    let second = mcp::target(&ctx, &server.base, "u1").await.expect("ok").expect("target");
    assert_eq!(first.token, second.token);
    assert_eq!(server.requests().len(), 1, "minted twice");
}

/// The credential the app was handed is adopted instead of a mint, and no request is sent.
///
/// This is the path the app actually takes: `/api/auth/me/tokens` is closed to every API token, so
/// a relay whose credential is an `itk_` token cannot mint. What makes that safe is the scope check
/// — the credential carries no more than an agent may hold. RLY-3-8's device-code grant took this
/// path; since RLY-4-10 it is the pairing approval's `agentToken` that does.
#[tokio::test]
async fn an_adopted_grant_is_used_without_asking_the_server_for_another() {
    let server = FakeDeployment::start().await;
    let ctx = InMemoryRuntimeContext::new();
    let granted = "itk_grantid_grantsecret";
    // As `auth::pairing::store_agent_token` leaves it: the row names the account (the token carries
    // no claims to read one out of), and the account's own entry is what `target` reads.
    simple_issue_tracker_relay_lib::runtime::logins::remember_as(
        &ctx,
        &server.base,
        granted,
        "u1".into(),
        "Al".into(),
        "al@x.test".into(),
    )
    .await
    .expect("remember");

    let adopted = mcp::adopt(
        &ctx,
        &server.base,
        "u1",
        granted,
        &mcp::TOKEN_SCOPES.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
        Some("2099-01-01T00:00:00Z"),
    )
    .await
    .expect("adopt");
    assert!(adopted);

    let target = mcp::target(&ctx, &server.base, "u1").await.expect("ok").expect("target");
    assert_eq!(target.token, granted);
    assert!(server.requests().is_empty(), "nothing had to be minted");

    // A grant carrying anything else is refused, whatever else is true about it.
    assert!(
        !mcp::adopt(
            &ctx,
            &server.base,
            "other",
            "itk_wide_secret",
            &["issues:read".to_string(), "config:admin".to_string()],
            None,
        )
        .await
        .expect("adopt"),
        "config:admin must not reach a model"
    );
}

/// RLY-4-10 — a cache miss re-files the credential instead of asking for a second one.
///
/// `clear_login_caches` deletes the `McpToken` file while the credential in the protected store
/// survives, so `target` can find the account's credential and no cache entry. It
/// used to mint at that point, which cannot work any more: the only credential the app holds is an
/// `itk_` token and the server refuses to mint from one. Re-adopting is the repair, and `adopt`
/// still checks the scopes rather than trusting what is stored.
#[tokio::test]
async fn a_lost_token_cache_is_rebuilt_from_the_stored_credential_without_minting() {
    let server = FakeDeployment::start().await;
    let ctx = InMemoryRuntimeContext::new();
    let granted = "itk_grantid_grantsecret";
    simple_issue_tracker_relay_lib::runtime::logins::remember_as(
        &ctx,
        &server.base,
        granted,
        "u1".into(),
        "Al".into(),
        "al@x.test".into(),
    )
    .await
    .expect("remember");

    // No `adopt` call at all — this is the state a deleted cache file leaves behind.
    assert!(!ctx
        .deployment_file(&server.base, DeploymentFile::McpToken)
        .exists());

    let target = mcp::target(&ctx, &server.base, "u1").await.expect("ok").expect("target");
    assert_eq!(target.token, granted);
    assert_eq!(target.url, format!("{}/api/mcp", server.base));
    assert!(server.requests().is_empty(), "nothing may be minted from an itk_ credential");

}

/// IST-75: two accounts paired to one server. Each is handed its own credential — the account that
/// paired later does not displace the earlier one, which is what the old "newest login" mirror did.
#[tokio::test]
async fn each_account_on_one_server_is_handed_its_own_credential() {
    let server = FakeDeployment::start().await;
    let ctx = InMemoryRuntimeContext::new();
    let scopes: Vec<String> = mcp::TOKEN_SCOPES.iter().map(|s| s.to_string()).collect();
    for (account, token) in [("alice", "itk_alice_secret"), ("bob", "itk_bob_secret")] {
        simple_issue_tracker_relay_lib::runtime::logins::remember_as(
            &ctx,
            &server.base,
            token,
            account.into(),
            String::new(),
            String::new(),
        )
        .await
        .expect("remember");
        assert!(mcp::adopt(&ctx, &server.base, account, token, &scopes, None)
            .await
            .expect("adopt"));
    }

    let alice = mcp::target(&ctx, &server.base, "alice").await.expect("ok").expect("target");
    let bob = mcp::target(&ctx, &server.base, "bob").await.expect("ok").expect("target");
    assert_eq!(alice.token, "itk_alice_secret", "Bob pairing later must not displace Alice");
    assert_eq!(bob.token, "itk_bob_secret");
    assert!(mcp::configured(&ctx, &server.base, "alice"));
    assert!(!mcp::configured(&ctx, &server.base, "carol"), "an account never paired here");
    assert!(server.requests().is_empty());
}

// ---------------------------------------------------------------------------
// 2. The credential store refusing
// ---------------------------------------------------------------------------

/// A store that will not hold the credential is a refusal with a code, and nothing is written.
///
/// The desktop app wrote the token into an owner-only file at this point. Design §7.2 removed that
/// branch, which is why [`mcp::adopt`] and [`mcp::target`] answer `Result` where the original
/// answered a bare `Option`.
#[tokio::test]
async fn a_refusing_credential_store_refuses_by_name_and_writes_no_config() {
    let server = FakeDeployment::start().await;
    let ctx = InMemoryRuntimeContext::new();
    sign_in(&ctx, &server.base, LOGIN_JWT);
    ctx.refuse_secrets();

    // The pairing path: the approval's `agentToken` being filed as this server's MCP credential.
    let err = match mcp::adopt(
        &ctx,
        &server.base,
        "u1",
        "itk_grantid_grantsecret",
        &mcp::TOKEN_SCOPES.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
        None,
    )
    .await
    {
        Err(e) => e,
        Ok(_) => panic!("the store refused, so nothing may be filed"),
    };
    // How it reaches a browser: `sessions::start` propagates this into its `Result<_, String>` and
    // the command core splits the code back out (`commands::coded_rejection`). A bare runtime
    // rejection would read as "try again", and retrying changes nothing until the keychain is
    // unlocked.
    let coded: String = err.into();
    assert!(
        coded.contains("secret_store_unavailable"),
        "the rejection must name itself: {coded}"
    );

    // A store that cannot even hand the login back leaves a session with no tools rather than with
    // somebody's credential — and asks the server for nothing.
    assert!(mcp::target(&ctx, &server.base, "u1").await.expect("ok").is_none());
    assert!(server.requests().is_empty(), "nothing was minted");

    // Nothing half-written.
    assert!(!ctx
        .deployment_file(&server.base, DeploymentFile::McpToken)
        .exists());
    let dir = ctx.dir().join("session-refused");
    tokio::fs::create_dir_all(&dir).await.expect("session dir");
    assert!(!dir.join("mcp.json").exists());
}

/// Signed out of a server is no MCP config at all, rather than the login token standing in for the
/// minted one.
#[tokio::test]
async fn no_login_means_no_config_and_no_request() {
    let server = FakeDeployment::start().await;
    let ctx = InMemoryRuntimeContext::new();

    assert!(mcp::target(&ctx, &server.base, "u1").await.expect("ok").is_none());
    assert!(!mcp::configured(&ctx, &server.base, "u1"));
    assert!(server.requests().is_empty());
}

// ---------------------------------------------------------------------------
// 3. One server never sees another's credential (D8)
// ---------------------------------------------------------------------------

/// Two deployments on one machine, one signed in. The other gets nothing — not the token, not the
/// file, not a `configured: true`.
#[tokio::test]
async fn a_second_server_never_sees_the_first_ones_token() {
    let a = FakeDeployment::start().await;
    let b = FakeDeployment::start().await;
    let ctx = InMemoryRuntimeContext::new();
    sign_in(&ctx, &a.base, LOGIN_JWT);

    let mine = mcp::target(&ctx, &a.base, "u1").await.expect("ok").expect("target");
    assert_eq!(mine.token, MINTED);
    assert!(mcp::configured(&ctx, &a.base, "u1"));

    assert!(mcp::target(&ctx, &b.base, "u1").await.expect("ok").is_none());
    assert!(!mcp::configured(&ctx, &b.base, "u1"));
    assert!(b.requests().is_empty(), "the other server was never called");
    assert!(!ctx.deployment_file(&b.base, DeploymentFile::McpToken).exists());
    // And the two files are not the same file.
    assert_ne!(
        ctx.deployment_file(&a.base, DeploymentFile::McpToken),
        ctx.deployment_file(&b.base, DeploymentFile::McpToken)
    );
}

/// Signing out takes the derived credential with it, on the server as well as here.
#[tokio::test]
async fn signing_out_revokes_the_minted_token_on_the_server() {
    let server = FakeDeployment::start().await;
    let ctx = InMemoryRuntimeContext::new();
    sign_in(&ctx, &server.base, LOGIN_JWT);
    mcp::target(&ctx, &server.base, "u1").await.expect("ok").expect("target");

    mcp::forget(&ctx, &server.base, "u1", LOGIN_JWT).await;

    let requests = server.requests();
    assert_eq!(requests.len(), 2, "{requests:?}");
    // The token **id**, not the secret, is what a revoke call names.
    assert_eq!(requests[1].0, "/api/auth/me/tokens/mintedid");
    assert!(!ctx
        .deployment_file(&server.base, DeploymentFile::McpToken)
        .exists());
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// `mcp.json` carries a bearer token into a child process, so it is the owner's and nobody else's.
#[cfg(unix)]
fn owner_only(path: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(path).expect("stat").permissions().mode();
    assert_eq!(mode & 0o777, 0o600, "{path:?} is {:o}", mode & 0o777);
}

/// Windows has no mode bits; `vault::restrict` sets an ACL there and the equivalent assertion
/// would be an `icacls` read, which is not what this file is about.
#[cfg(not(unix))]
fn owner_only(_path: &std::path::Path) {}
