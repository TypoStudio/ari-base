//! A new agent token, when the server stopped accepting the one this app holds (IST-62).
//!
//! The agent token is the credential the MCP proxy forwards agent calls under. The app's own
//! traffic (lease, queue, revocation) is signed with the device key instead, so a token deleted on
//! the profile token screen — or lost to a revocation that swept too much — used to leave the app
//! looking connected while every agent tool answered `401` until the person paired again.
//!
//! The device key is still good in that state, and it is the authority the server accepts for a
//! replacement (`POST /api/agent/devices/:deviceId/agent-token`, `requireSelf`). A revoked device or
//! an owner who lost the org is refused there, and that state reaches the user through the lease as
//! `다시 인증 필요`, which is the right sentence for it.

use crate::crypto::device_identity::DeviceIdentity;
use crate::runtime::context::RuntimeContext;
use crate::runtime::{logins, mcp};

use super::enrollment;
use super::lease::device_auth_header;

/// The path a reissue is sent to, and therefore the path its signature covers.
pub fn reissue_path(device_id: &str) -> String {
    format!("/api/agent/devices/{device_id}/agent-token")
}

const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// Asks the server for a new agent token for `account`'s registration on `deployment_id` and files
/// it where the old one was. Per account (IST-75): each account connected to a server is its own
/// device there, signed for with that device's id. `Err` names why not, for the log; the caller's
/// answer to the agent does not depend on which reason it was.
pub async fn reissue(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    account: &str,
) -> Result<(), String> {
    let enrolled = {
        let storage = ctx.storage().map_err(|e| e.to_string())?;
        enrollment::enrollments_of(storage.conn(), deployment_id)
            .map_err(|e| e.to_string())?
            .into_iter()
            .find(|e| e.account_user_id == account)
    }
    .ok_or_else(|| "no registration for this account on this server".to_string())?;
    // One org per registration (D8), and it is the one the device id lives under.
    let org_id = enrolled
        .org_ids
        .first()
        .cloned()
        .ok_or_else(|| "registration names no org".to_string())?;
    let identity = DeviceIdentity::load_or_create(ctx.secrets()).map_err(|e| e.to_string())?;

    let path = reissue_path(&enrolled.device_id);
    let body = b"{}".to_vec();
    let authorization = device_auth_header(
        &identity,
        deployment_id,
        &enrolled.device_id,
        ctx.now_ms() as i64,
        "POST",
        &path,
        &body,
    )
    .map_err(|e| e.to_string())?;
    let base = super::pairing::HttpPairingApi::base(deployment_id).map_err(|e| e.to_string())?;
    let response = crate::http::builder()
        .timeout(TIMEOUT)
        .build()
        .map_err(|e| e.to_string())?
        .post(format!("{base}{path}"))
        .header("Authorization", authorization)
        .header("X-Org-Id", &org_id)
        .header("content-type", "application/json")
        .body(body)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(format!("HTTP {status}"));
    }
    let payload: serde_json::Value = response.json().await.map_err(|e| e.to_string())?;
    let token = payload
        .pointer("/data/agentToken")
        .and_then(|v| v.as_str())
        .filter(|t| !t.trim().is_empty())
        .ok_or_else(|| "no token in the reply".to_string())?
        .to_string();

    // Filed exactly as pairing files it (`pairing::store_agent_token`): the account's login slot
    // that `ctx.account_token` reads, then the MCP credential for the same account.
    let (name, email) = logins::find(ctx, deployment_id, account)
        .await
        .map(|l| (l.name, l.email))
        .unwrap_or_default();
    logins::remember_as(ctx, deployment_id, &token, account.to_string(), name, email)
        .await
        .map_err(|e| e.message())?;
    let scopes: Vec<String> = mcp::TOKEN_SCOPES.iter().map(|s| s.to_string()).collect();
    mcp::adopt(ctx, deployment_id, account, &token, &scopes, None)
        .await
        .map_err(|e| e.message())?;
    Ok(())
}
