//! Ending this computer's registration on one server (RLY-4-10), and what it replaced.
//!
//! ## What used to be here
//!
//! `auth::login` — an RFC 8628 device-code flow that signed this app in to a deployment so that
//! [`pairing`](super::pairing) would be allowed to make the two calls that pair it. That was
//! circular, and RLY-4-10 removed it: pairing is already an authenticated act by the browser, the
//! pairing id authorises the two calls on its own, and `approve` hands back the narrow `itk_`
//! credential the login used to produce. There is no second sign-in and no `device_code` anywhere
//! in this crate.
//!
//! ## What a sign-out therefore means now
//!
//! It stopped being "give up an account" and became **연결 해제** — one account's registration of
//! this computer on that server ends. The credential is the pairing now, so the two are the same
//! act. Several accounts can be connected to one server (IST-75), each its own device there, so a
//! disconnect names the account and revokes **that account's** device; the server's other accounts
//! keep theirs.
//!
//! One call does it: `DELETE /api/agent/devices/:deviceId`, which revokes the device row *and* the
//! agent token minted with it. It is authenticated the way every other call this app makes to a
//! server is — by a signature over the request with the identity key
//! ([`lease::device_auth_header`](super::lease::device_auth_header)) — and for the same reason the
//! heartbeat is: the app holds no human credential, and the one credential it does hold is denied
//! this surface by the server's scope policy. A device may revoke only itself; the server checks
//! that against the record the signature authenticated, not against the URL.
//!
//! The local teardown runs whatever the server said. A deployment that cannot be reached must not
//! leave this computer holding a credential the user has just disconnected — and [`LogoutOutcome`]
//! reports the difference rather than claiming a clean sign-out (design §3: 조용히 실패시키지
//! 않는다). [`Lifecycle`](super::lifecycle::Lifecycle) is what runs everything around it: the
//! sessions, the jobs, the loops, the caches.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde::Serialize;

use crate::crypto::device_identity::DeviceIdentity;
use crate::runtime::context::RuntimeContext;
use crate::runtime::{mcp, vault};
use crate::storage::secrets::{SecretScope, NAME_LOGIN_TOKEN};

use super::enrollment;
use super::lease::device_auth_header;
use super::lifecycle::AccountLogout;

type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// What signing out actually managed to do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LogoutOutcome {
    /// The local copies are gone. Always true — the teardown is unconditional.
    pub cleared: bool,
    /// The server was asked to end the registration and agreed, which also destroyed the agent
    /// token. `false` means the device is still listed on the deployment and the user has to remove
    /// it there — which the window says rather than reporting a clean sign-out.
    pub revoked: bool,
}

/// One signed revocation, built by the caller and sent by the implementation.
///
/// The same shape as [`HeartbeatRequest`](super::lease::HeartbeatRequest) and for the same reason:
/// the signature is built where the identity key is, so a test double never has to hold one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevokeRequest {
    pub deployment_id: String,
    pub device_id: String,
    /// The org the device enrolled for. A lookup hint, not part of the credential — `deviceId` is
    /// only unique under its org's partition (D8).
    pub org_id: String,
    /// `Relay-Device <deviceId>.<tsMs>.<sig>`.
    pub authorization: String,
}

/// The one request this module may send.
pub trait DisconnectApi: Send + Sync {
    /// `Ok(true)` when the server ended the registration. `Ok(false)` for a server that refused or
    /// never had the device; `Err` when it could not be reached at all. All three lead to the same
    /// local teardown — they differ only in what the window is told.
    fn revoke_device<'a>(&'a self, request: RevokeRequest) -> BoxFuture<'a, Result<bool, String>>;
}

/// The [`AccountLogout`] the app is built with.
///
/// The identity key is loaded on demand rather than held: a build whose protected store refused has
/// no key and no registration either, and in that case the honest outcome is "cleared here, nothing
/// to revoke there" rather than a constructor that could not run.
pub struct DeviceLogout {
    ctx: Arc<dyn RuntimeContext>,
    api: Arc<dyn DisconnectApi>,
}

impl DeviceLogout {
    pub fn new(ctx: Arc<dyn RuntimeContext>, api: Arc<dyn DisconnectApi>) -> DeviceLogout {
        DeviceLogout { ctx, api }
    }

    /// Asks the server to end one account's registration of this computer, signed as that account's
    /// device (IST-75). `false` covers every way that could not happen — no enrolment row for that
    /// account, no identity key, an unreachable server — because the local teardown runs regardless
    /// and the caller only needs to know whether to point the user at the deployment's own device
    /// list.
    async fn revoke_on_server(&self, deployment_id: &str, user_id: &str) -> bool {
        let enrolled = {
            let Ok(storage) = self.ctx.storage() else {
                return false;
            };
            match enrollment::enrollments_of(storage.conn(), deployment_id) {
                Ok(rows) => rows.into_iter().find(|e| e.account_user_id == user_id),
                Err(e) => {
                    eprintln!("[relay] 등록 정보를 읽지 못했습니다: {e}");
                    None
                }
            }
        };
        let Some(enrolled) = enrolled else {
            return false;
        };
        // One org per registration (D8), and it is the one the device id lives under.
        let Some(org_id) = enrolled.org_ids.first().cloned() else {
            return false;
        };
        let identity = match DeviceIdentity::load_or_create(self.ctx.secrets()) {
            Ok(identity) => identity,
            Err(e) => {
                eprintln!("[relay] 연결 해제 서명을 만들지 못했습니다: {e}");
                return false;
            }
        };

        let path = revoke_path(&enrolled.device_id);
        let ts_ms = self.ctx.now_ms() as i64;
        // No body, so the payload's sixth field is `sha256("")` — the six-field layout is fixed and
        // a body-less request hashes the empty string rather than omitting it (RLY-4-1 결함 5).
        let authorization = match device_auth_header(
            &identity,
            deployment_id,
            &enrolled.device_id,
            ts_ms,
            "DELETE",
            &path,
            &[],
        ) {
            Ok(header) => header,
            Err(e) => {
                eprintln!("[relay] 연결 해제 서명을 만들지 못했습니다: {e}");
                return false;
            }
        };

        match self
            .api
            .revoke_device(RevokeRequest {
                deployment_id: deployment_id.to_string(),
                device_id: enrolled.device_id.clone(),
                org_id,
                authorization,
            })
            .await
        {
            Ok(revoked) => revoked,
            Err(e) => {
                eprintln!("[relay] 서버에 연결 해제를 알리지 못했습니다: {e}");
                false
            }
        }
    }
}

impl AccountLogout for DeviceLogout {
    fn logout_account<'a>(
        &'a self,
        deployment_id: &'a str,
        user_id: &'a str,
    ) -> BoxFuture<'a, bool> {
        Box::pin(async move {
            let scope = SecretScope::Deployment(deployment_id);
            let name = format!("{NAME_LOGIN_TOKEN}/{user_id}");
            let token = vault::get(self.ctx.as_ref(), scope, &name)
                .ok()
                .flatten()
                .unwrap_or_default();

            // The derived credential first, because `mcp::forget` needs a working token to revoke
            // with and deleting the login token is what takes that token away.
            if !token.is_empty() {
                mcp::forget(self.ctx.as_ref(), deployment_id, user_id, &token).await;
            }

            // Then the server. Deliberately after the MCP credential and before the local copies:
            // revoking the device destroys the agent token on the server, so anything that still
            // needed it had to have run already.
            let revoked = self.revoke_on_server(deployment_id, user_id).await;

            if let Err(e) = vault::delete(self.ctx.as_ref(), scope, &name) {
                eprintln!("[relay] {e}");
            }
            revoked
        })
    }
}

/// The path a revocation is sent to, and therefore the path its signature covers.
pub fn revoke_path(device_id: &str) -> String {
    format!("/api/agent/devices/{device_id}")
}

/// The real client. One request, spelled out.
pub struct HttpDisconnectApi;

/// How long the call may take. The same order as the heartbeat's: a sign-out the user is watching
/// must not hang on a server that has stopped answering, and the local teardown is what actually
/// matters.
const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

impl DisconnectApi for HttpDisconnectApi {
    fn revoke_device<'a>(&'a self, request: RevokeRequest) -> BoxFuture<'a, Result<bool, String>> {
        Box::pin(async move {
            // The same allow-list every other outbound call follows — one spelling of "where may
            // this app talk" (`crate::http::secure_base`).
            let base = crate::http::secure_base(&request.deployment_id)
                .ok_or_else(|| format!("{} 에 보낼 수 없는 주소입니다", request.deployment_id))?;
            let client = crate::http::builder()
                .timeout(TIMEOUT)
                .build()
                .map_err(|e| e.to_string())?;
            let response = client
                .delete(format!("{base}{}", revoke_path(&request.device_id)))
                .header("Authorization", &request.authorization)
                .header("X-Org-Id", &request.org_id)
                .send()
                .await
                .map_err(|e| e.to_string())?;
            // 410 is a device this server already revoked, which is the state the caller wanted.
            // Everything else is a refusal the user has to finish on the deployment itself.
            let status = response.status().as_u16();
            Ok(response.status().is_success() || status == 410)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::enrollment::Enrollment;
    use crate::crypto::keys::public_to_jwk;
    use crate::runtime::test_ctx::InMemoryRuntimeContext;
    use crate::storage::secrets::{SecretScope, NAME_LOGIN_TOKEN};
    use p256::ecdsa::SigningKey;
    use p256::SecretKey;
    use rand_core::OsRng;
    use std::sync::Mutex;

    const A: &str = "https://issue.example-a.test";
    const DEVICE: &str = "dev_5BsJZSPshSbKBs11uZRzuQ";

    struct FakeApi {
        calls: Mutex<Vec<RevokeRequest>>,
        answer: Mutex<Result<bool, String>>,
    }

    impl FakeApi {
        fn new(answer: Result<bool, String>) -> Arc<FakeApi> {
            Arc::new(FakeApi {
                calls: Mutex::new(Vec::new()),
                answer: Mutex::new(answer),
            })
        }
    }

    impl DisconnectApi for FakeApi {
        fn revoke_device<'a>(&'a self, request: RevokeRequest) -> BoxFuture<'a, Result<bool, String>> {
            Box::pin(async move {
                self.calls.lock().unwrap().push(request);
                self.answer.lock().unwrap().clone()
            })
        }
    }

    fn enrol(ctx: &InMemoryRuntimeContext) {
        let storage = ctx.storage().expect("storage");
        enrollment::ensure_deployment(storage.conn(), A, "2026-09-12T00:00:00Z").expect("deployment");
        enrollment::record(
            storage.conn(),
            &Enrollment {
                deployment_id: A.into(),
                device_id: DEVICE.into(),
                account_user_id: "u_alice".into(),
                org_ids: vec!["org_a".into()],
                browser_key_id: "brw_19CAqY3_VUp3r-nz-R9mxA".into(),
                browser_public_jwk: public_to_jwk(&p256::PublicKey::from(
                    SigningKey::from(&SecretKey::random(&mut OsRng)).verifying_key(),
                )),
                pairing_id: "pair_eBDSuDrJ2V6vMAmsykyHJg".into(),
                at: "2026-09-12T00:00:00Z".into(),
            },
        )
        .expect("enrolment");
    }

    async fn with_token(ctx: &InMemoryRuntimeContext) {
        ctx.secrets()
            .put(SecretScope::Deployment(A), &format!("{NAME_LOGIN_TOKEN}/u_alice"), "itk_abc_secret")
            .expect("file");
    }

    #[tokio::test]
    async fn signing_out_revokes_this_device_on_the_server_and_clears_the_credential() {
        let ctx = Arc::new(InMemoryRuntimeContext::new());
        enrol(ctx.as_ref());
        with_token(ctx.as_ref()).await;

        let api = FakeApi::new(Ok(true));
        let out = DeviceLogout::new(ctx.clone(), api.clone())
            .logout_account(A, "u_alice")
            .await;
        assert!(out, "the server ended the registration");

        let calls = api.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].device_id, DEVICE);
        assert_eq!(calls[0].org_id, "org_a");
        // Signed as this device, not carrying a bearer token: the app has no human credential for
        // the server and its agent token is denied this surface.
        assert!(
            calls[0].authorization.starts_with(&format!("Relay-Device {DEVICE}.")),
            "{}",
            calls[0].authorization
        );

        // And nothing is left here to act with.
        assert_eq!(ctx.account_token(A, "u_alice"), None);
        assert_eq!(
            ctx.secrets()
                .get(SecretScope::Deployment(A), &format!("{NAME_LOGIN_TOKEN}/u_alice"))
                .expect("secrets"),
            None
        );
    }

    #[tokio::test]
    async fn a_server_that_will_not_answer_still_clears_the_local_copies() {
        let ctx = Arc::new(InMemoryRuntimeContext::new());
        enrol(ctx.as_ref());
        with_token(ctx.as_ref()).await;

        let api = FakeApi::new(Err("connection refused".into()));
        let out = DeviceLogout::new(ctx.clone(), api)
            .logout_account(A, "u_alice")
            .await;
        // Reported as "not revoked" rather than as a failed sign-out — the window points the user
        // at the deployment's device list, and the credential is gone from here either way.
        assert!(!out);
        assert_eq!(ctx.account_token(A, "u_alice"), None);
    }

    #[tokio::test]
    async fn with_no_enrolment_there_is_nothing_to_revoke_and_nothing_is_sent() {
        let ctx = Arc::new(InMemoryRuntimeContext::new());
        with_token(ctx.as_ref()).await;

        let api = FakeApi::new(Ok(true));
        let out = DeviceLogout::new(ctx.clone(), api.clone())
            .logout_account(A, "u_alice")
            .await;
        assert!(!out);
        assert!(api.calls.lock().unwrap().is_empty());
        assert_eq!(ctx.account_token(A, "u_alice"), None);
    }

    /// IST-75: with two accounts on one server, the revocation is signed as the device of the
    /// account being disconnected — not the server's first registration — and the other account's
    /// credential stays.
    #[tokio::test]
    async fn signing_out_one_of_two_accounts_revokes_that_accounts_device() {
        let ctx = Arc::new(InMemoryRuntimeContext::new());
        enrol(ctx.as_ref());
        {
            let storage = ctx.storage().expect("storage");
            enrollment::record(
                storage.conn(),
                &Enrollment {
                    deployment_id: A.into(),
                    device_id: "dev_bob".into(),
                    account_user_id: "u_bob".into(),
                    org_ids: vec!["org_b".into()],
                    browser_key_id: "brw_bob".into(),
                    browser_public_jwk: public_to_jwk(&p256::PublicKey::from(
                        SigningKey::from(&SecretKey::random(&mut OsRng)).verifying_key(),
                    )),
                    pairing_id: "pair_bob".into(),
                    at: "2026-09-12T00:00:01Z".into(),
                },
            )
            .expect("bob");
        }
        with_token(ctx.as_ref()).await;
        ctx.secrets()
            .put(SecretScope::Deployment(A), &format!("{NAME_LOGIN_TOKEN}/u_bob"), "itk_bob_secret")
            .expect("file bob");

        let api = FakeApi::new(Ok(true));
        assert!(DeviceLogout::new(ctx.clone(), api.clone()).logout_account(A, "u_bob").await);

        let calls = api.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].device_id, "dev_bob", "Bob's device, not the server's first one");
        assert_eq!(calls[0].org_id, "org_b");
        assert!(calls[0].authorization.starts_with("Relay-Device dev_bob."));

        assert_eq!(ctx.account_token(A, "u_bob"), None);
        assert_eq!(ctx.account_token(A, "u_alice").as_deref(), Some("itk_abc_secret"));
    }
}
