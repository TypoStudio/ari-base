// Ported from desktop/src-tauri/src/logins.rs @ 1b877a8
//
// Remembered logins, one per account per deployment server. This is the *tracker* JWT store —
// runner logins live in `runners.rs`, which is app-wide (inventory §1, the correction note).
//
// Three things changed in the port, each forced by a decision:
//
//  - **D8.** `origin` is now `deployment_id`, and it is no longer a string the user typed and
//    `servers::normalize` cleaned up: it is the `relay.deploymentOrigin` the server declares in its
//    manifest. The file splits per server (`DeploymentFile::Logins`), so signing out of one server
//    cannot touch another's rows.
//  - **RLY-1-2 / design §7.2.** `StoredLogin.token` is gone. The desktop kept it as a plaintext
//    fallback for when the keychain refused; here a refusal is a refusal, and the file holds only
//    the non-secret half (which account, what it is called, when).
//  - **IST-75.** Several accounts can be connected to one server at once, so there is no "the
//    newest login" any more. Each account's token is filed under its own name only, and
//    `ctx.account_token(id, account)` reads it; the bare `login-token` mirror the desktop's
//    `commands::stored_auth_token` resolved to is no longer written (a sign-out deletes any
//    leftover one).

use serde::{Deserialize, Serialize};

use crate::storage::secrets::{SecretScope, NAME_LOGIN_TOKEN};

use super::context::{DeploymentFile, RuntimeContext};
use super::vault::{self, VaultError};

/// The same 30 days the server gives a token.
///
/// Per-server in principle (each deployment mirrors its own policy), so it is read through
/// [`ttl_ms`] rather than used directly; today every server answers the same.
const TTL_MS: i64 = 30 * 24 * 60 * 60 * 1000;

fn ttl_ms(_deployment_id: &str) -> i64 {
    TTL_MS
}

/// Where one account's JWT is filed in the credential store, under
/// `SecretScope::Deployment(deployment_id)`.
///
/// The desktop spelled this `login:{origin}|{userId}` in one flat namespace; the origin half is
/// now the scope, so only the account is left in the name.
fn secret_name(user_id: &str) -> String {
    format!("{NAME_LOGIN_TOKEN}/{user_id}")
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct StoredLogin {
    /// The server this login belongs to (D8). Was `origin`.
    pub deployment_id: String,
    /// The account, from the token's own `sub` claim. Empty when the token carried none, which
    /// makes it its server's single anonymous entry rather than one account among several.
    #[serde(default)]
    pub user_id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub email: String,
    /// Epoch millis.
    pub saved_at: i64,
}

impl StoredLogin {
    fn expired(&self, now: i64) -> bool {
        now - self.saved_at > ttl_ms(&self.deployment_id)
    }

    /// What the picker shows. Falls back through the claims the token happened to carry.
    pub fn label(&self) -> String {
        for candidate in [&self.name, &self.email, &self.user_id] {
            if !candidate.trim().is_empty() {
                return candidate.clone();
            }
        }
        String::new()
    }
}

/// What a login looks like to the picker — everything but the token itself.
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct LoginSummary {
    pub user_id: String,
    pub label: String,
    pub email: String,
    pub saved_at: i64,
}

impl From<&StoredLogin> for LoginSummary {
    fn from(login: &StoredLogin) -> Self {
        LoginSummary {
            user_id: login.user_id.clone(),
            label: login.label(),
            email: login.email.clone(),
            saved_at: login.saved_at,
        }
    }
}

#[derive(Serialize, Deserialize, Default)]
struct LoginsFile {
    #[serde(default)]
    schema_version: u32,
    #[serde(default)]
    logins: Vec<StoredLogin>,
}

/// Every unexpired row for this server, newest first. The tokens are not here — see
/// [`token_of`], which is the only way to a credential.
async fn read(ctx: &dyn RuntimeContext, deployment_id: &str) -> Vec<StoredLogin> {
    let path = ctx.deployment_file(deployment_id, DeploymentFile::Logins);
    let Ok(text) = tokio::fs::read_to_string(&path).await else {
        return Vec::new();
    };
    let file: LoginsFile = serde_json::from_str(&text).unwrap_or_default();
    let now = chrono::Utc::now().timestamp_millis();
    let mut out: Vec<StoredLogin> = file
        .logins
        .into_iter()
        .filter(|l| l.deployment_id == deployment_id && !l.expired(now))
        .collect();
    out.sort_by(|a, b| b.saved_at.cmp(&a.saved_at));
    out
}

async fn write(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    logins: Vec<StoredLogin>,
) -> Result<(), String> {
    let path = ctx.deployment_file(deployment_id, DeploymentFile::Logins);
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| format!("create {parent:?}: {e}"))?;
    }
    let file = LoginsFile {
        schema_version: 1,
        logins,
    };
    let text = serde_json::to_string_pretty(&file).map_err(|e| format!("serialize logins: {e}"))?;
    let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    tokio::fs::write(&tmp, text.as_bytes())
        .await
        .map_err(|e| format!("write {tmp:?}: {e}"))?;
    // Owner-only before the rename, not after: permissions travel with the inode, and a rename
    // that fails would otherwise leave a world-readable temp file behind. The file no longer
    // carries a token, but it still names every account this machine signs in as.
    vault::restrict(&tmp).await;
    tokio::fs::rename(&tmp, &path)
        .await
        .map_err(|e| format!("rename {tmp:?} -> {path:?}: {e}"))?;
    Ok(())
}

/// File this token under its server, replacing whatever that account had before.
///
/// Refuses rather than falling back when the credential store will not take the secret
/// (design §7.2). The desktop wrote it into the owner-only file at this point.
pub async fn remember(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    token: &str,
) -> Result<(), VaultError> {
    let (user_id, name, email) = identity(token);
    remember_as(ctx, deployment_id, token, user_id, name, email).await
}

/// The same, for a credential that does not carry its own claims.
///
/// The credential pairing hands over (RLY-4-10) is an `itk_…` API token rather than a JWT, and
/// [`identity`] can read nothing out of one — every row would be the server's single anonymous
/// entry, so two accounts on one server would overwrite each other. `auth::pairing` passes the
/// account the pairing named instead; nothing has to be asked for.
///
/// This is the only way a credential is filed now: [`remember`] above has no production caller
/// since the device-code login was removed, and is kept because a future JWT credential would use
/// it and because the two differ only in where the claims come from.
pub async fn remember_as(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    token: &str,
    user_id: String,
    name: String,
    email: String,
) -> Result<(), VaultError> {
    let scope = SecretScope::Deployment(deployment_id);
    // The secret first: a row pointing at a credential that was never stored is worse than no row.
    // Under the account's own name only — `ctx.account_token` reads it there (IST-75).
    vault::put(ctx, scope, &secret_name(&user_id), token)?;

    let entry = StoredLogin {
        deployment_id: deployment_id.to_string(),
        user_id,
        name,
        email,
        saved_at: chrono::Utc::now().timestamp_millis(),
    };
    let mut logins = read(ctx, deployment_id).await;
    logins.retain(|login| login.user_id != entry.user_id);
    logins.push(entry);
    if let Err(e) = write(ctx, deployment_id, logins).await {
        eprintln!("[relay] 로그인 기록 저장 실패: {e}");
    }
    Ok(())
}

/// Drop an account's entry. Called when the user signs out of it.
///
/// Only this server's rows are touched (D8: "로그아웃은 해당 서버 것만 정리").
pub async fn forget(ctx: &dyn RuntimeContext, deployment_id: &str, user_id: &str) {
    let mut logins = read(ctx, deployment_id).await;
    let before = logins.len();
    logins.retain(|login| login.user_id != user_id);
    if logins.len() != before {
        if let Err(e) = write(ctx, deployment_id, logins.clone()).await {
            eprintln!("[relay] 로그인 기록 정리 실패: {e}");
        }
    }
    let scope = SecretScope::Deployment(deployment_id);
    // After the file, so a failed write does not leave an entry pointing at a secret that is
    // already gone. Unconditional: signing out has to remove the credential even if the file
    // never had a row for it.
    if let Err(e) = vault::delete(ctx, scope, &secret_name(user_id)) {
        eprintln!("[relay] {e}");
    }
}

/// Every remembered login for a server, most recent first.
///
/// A row whose secret the store will not hand back is dropped: it names an account but cannot
/// sign in as one, so it is not offered.
pub async fn for_deployment(ctx: &dyn RuntimeContext, deployment_id: &str) -> Vec<StoredLogin> {
    let scope = SecretScope::Deployment(deployment_id);
    read(ctx, deployment_id)
        .await
        .into_iter()
        .filter(|login| {
            matches!(
                vault::get(ctx, scope, &secret_name(&login.user_id)),
                Ok(Some(_))
            )
        })
        .collect()
}

/// Every remembered row for a server, read synchronously and without checking the credential
/// store — what the settings window labels an account with (IST-75). Not a way to a credential:
/// see [`token_of`].
pub fn remembered(ctx: &dyn RuntimeContext, deployment_id: &str) -> Vec<StoredLogin> {
    let path = ctx.deployment_file(deployment_id, DeploymentFile::Logins);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    let file: LoginsFile = serde_json::from_str(&text).unwrap_or_default();
    file.logins
        .into_iter()
        .filter(|l| l.deployment_id == deployment_id)
        .collect()
}

/// A named account's login.
pub async fn find(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    user_id: &str,
) -> Option<StoredLogin> {
    for_deployment(ctx, deployment_id)
        .await
        .into_iter()
        .find(|login| login.user_id == user_id)
}

/// One account's JWT. The only path to a stored credential.
pub fn token_of(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    user_id: &str,
) -> Result<Option<String>, VaultError> {
    vault::get(
        ctx,
        SecretScope::Deployment(deployment_id),
        &secret_name(user_id),
    )
}

/// The account a token belongs to, for matching it against a remembered entry.
pub fn user_id_of(token: &str) -> String {
    identity(token).0
}

/// Which *remembered* account a token belongs to, on one server.
///
/// [`user_id_of`] reads the token's own `sub` claim, which only a JWT has. The pairing credential
/// (RLY-4-10) is an `itk_…` API token carrying no claims at all, so every such registration would
/// answer `""` — one anonymous account per server, shared by everybody who signed in. Anything
/// keyed on the account (the minted MCP credential, above all) would then be handed to whoever
/// asked second. So the stored rows are consulted first, and the claim is only the fallback.
pub async fn account_of(ctx: &dyn RuntimeContext, deployment_id: &str, token: &str) -> String {
    for login in for_deployment(ctx, deployment_id).await {
        if matches!(
            token_of(ctx, deployment_id, &login.user_id),
            Ok(Some(stored)) if stored == token
        ) {
            return login.user_id;
        }
    }
    user_id_of(token)
}

/// Who a token belongs to, read straight out of its own payload.
///
/// Not verified, and it does not need to be: the server checks the signature on every request, and
/// what is wanted here is only a name to put beside the entry in the picker. A token that does not
/// look like a JWT simply has no name.
fn identity(token: &str) -> (String, String, String) {
    use base64::Engine;

    let empty = (String::new(), String::new(), String::new());
    let Some(payload) = token.split('.').nth(1) else {
        return empty;
    };
    let Ok(bytes) = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(payload) else {
        return empty;
    };
    let Ok(claims) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return empty;
    };
    let claim = |key: &str| {
        claims
            .get(key)
            .and_then(|value| value.as_str())
            .unwrap_or_default()
            .to_string()
    };
    (claim("sub"), claim("name"), claim("email"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::test_ctx::InMemoryRuntimeContext;

    const A: &str = "https://a.test";
    const B: &str = "https://b.test";

    /// `{"sub":"u1","name":"Al","email":"al@x.test"}` as an unsigned JWT-shaped string.
    fn token_for(sub: &str) -> String {
        use base64::Engine;
        let claims = serde_json::json!({ "sub": sub, "name": "Al", "email": "al@x.test" });
        let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(serde_json::to_vec(&claims).unwrap());
        format!("eyJhbGciOiJub25lIn0.{payload}.sig")
    }

    #[tokio::test]
    async fn a_token_is_stored_per_deployment_and_is_invisible_to_another() {
        let ctx = InMemoryRuntimeContext::new();
        let token = token_for("u1");
        remember(&ctx, A, &token).await.expect("remember");

        // Under this server's scope, by account, and nowhere else.
        assert_eq!(
            token_of(&ctx, A, "u1").expect("token"),
            Some(token.clone()),
            "the account's own entry"
        );
        assert_eq!(ctx.account_token(A, "u1").as_deref(), Some(token.as_str()));
        assert_eq!(
            ctx.secrets().get(SecretScope::Deployment(A), NAME_LOGIN_TOKEN).unwrap(),
            None,
            "no bare mirror any more (IST-75)"
        );

        // Another server sees nothing, even naming the same account.
        assert_eq!(token_of(&ctx, B, "u1").expect("token"), None);
        assert_eq!(ctx.account_token(B, "u1"), None);
        assert!(for_deployment(&ctx, B).await.is_empty());

        // And the non-secret half is filed under that server only.
        let listed = for_deployment(&ctx, A).await;
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].user_id, "u1");
        assert_eq!(listed[0].deployment_id, A);
        assert!(!ctx.deployment_file(B, DeploymentFile::Logins).exists());
    }

    #[tokio::test]
    async fn signing_out_of_one_account_leaves_the_other_account_and_server_alone() {
        let ctx = InMemoryRuntimeContext::new();
        let (one, two) = (token_for("u1"), token_for("u2"));
        remember(&ctx, A, &one).await.expect("remember");
        remember(&ctx, B, &one).await.expect("remember");
        remember(&ctx, A, &two).await.expect("remember");
        // Both accounts on A hold their own credential; the later one did not displace the first.
        assert_eq!(ctx.account_token(A, "u1").as_deref(), Some(one.as_str()));
        assert_eq!(ctx.account_token(A, "u2").as_deref(), Some(two.as_str()));

        forget(&ctx, A, "u2").await;
        assert_eq!(token_of(&ctx, A, "u2").expect("token"), None);
        assert_eq!(ctx.account_token(A, "u2"), None);
        assert_eq!(ctx.account_token(A, "u1").as_deref(), Some(one.as_str()));
        assert_eq!(find(&ctx, A, "u1").await.map(|l| l.user_id), Some("u1".into()));
        // The other server is untouched.
        assert_eq!(ctx.account_token(B, "u1").as_deref(), Some(one.as_str()));

        forget(&ctx, A, "u1").await;
        assert_eq!(ctx.account_token(A, "u1"), None, "no login left to act as");
        assert_eq!(ctx.account_token(B, "u1").as_deref(), Some(one.as_str()));
    }

    /// RLY-3-8/RLY-4-10: a credential with no claims is still filed under the account that owns it.
    ///
    /// `user_id_of` answers `""` for an `itk_…` token, so a second registration on the same
    /// server would have shared the first one's anonymous entry — and with it the minted MCP
    /// credential, which is the one thing that must never be shared between accounts.
    #[tokio::test]
    async fn a_claimless_credential_is_matched_to_its_remembered_account() {
        let ctx = InMemoryRuntimeContext::new();
        remember_as(
            &ctx,
            A,
            "itk_alice_secret",
            "alice".into(),
            "Al".into(),
            "al@x.test".into(),
        )
        .await
        .expect("remember");
        remember_as(
            &ctx,
            A,
            "itk_bob_secret",
            "bob".into(),
            "Bo".into(),
            "bo@x.test".into(),
        )
        .await
        .expect("remember");

        assert_eq!(account_of(&ctx, A, "itk_alice_secret").await, "alice");
        assert_eq!(account_of(&ctx, A, "itk_bob_secret").await, "bob");
        // The claim is the fallback, for a JWT that was never remembered here.
        assert_eq!(account_of(&ctx, A, &token_for("carol")).await, "carol");
        // And a token this server never saw is nobody's.
        assert_eq!(account_of(&ctx, A, "itk_unknown_secret").await, "");
        // Another server's rows are not consulted (D8).
        assert_eq!(account_of(&ctx, B, "itk_alice_secret").await, "");
    }

    #[test]
    fn the_account_is_read_out_of_the_token_and_a_non_jwt_has_none() {
        assert_eq!(user_id_of(&token_for("alice")), "alice");
        assert_eq!(user_id_of("itk_abc_def"), "");
        assert_eq!(user_id_of(""), "");
    }

    #[tokio::test]
    async fn an_expired_row_is_not_offered() {
        let ctx = InMemoryRuntimeContext::new();
        remember(&ctx, A, &token_for("u1")).await.expect("remember");

        // Backdate the row past the server's 30 days.
        let path = ctx.deployment_file(A, DeploymentFile::Logins);
        let mut file: LoginsFile =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        file.logins[0].saved_at = chrono::Utc::now().timestamp_millis() - ttl_ms(A) - 1;
        std::fs::write(&path, serde_json::to_string(&file).unwrap()).unwrap();

        assert!(for_deployment(&ctx, A).await.is_empty());
    }
}
