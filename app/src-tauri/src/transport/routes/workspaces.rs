//! `GET /v1/workspaces` (RLY-3-2).
//!
//! The same body `workspace.list` answers with, on the read path. Both exist for the same reason
//! `capabilities` has both: a picker that only wants to know what it may choose from should not
//! have to mint a `commandId`, sign a frame and take a slot in the de-duplication store to find
//! out. The two are built from one function ([`crate::runtime::workspaces::Workspace::to_json`]),
//! so they cannot answer differently.
//!
//! Sealed, session-bound, and **path-free** — the three rules of this directory plus design §5's:
//! the answer says `hasRoot`, never where the root is. The deployment is `session.deployment_id`,
//! so a page cannot ask what another server's workspaces are (D8).

use super::super::envelope::CONTROL_CONVERSATION_ID;
use super::super::guard::Allowed;
use super::super::local::{sealed_response, LocalTransport};
use super::{context, Handled};
use crate::runtime::workspaces;

/// `GET /v1/workspaces`
pub async fn list(transport: &LocalTransport, allowed: &Allowed) -> Handled {
    let (session, core) = context(transport, allowed)?;

    let found = workspaces::load_all(core.ctx().as_ref(), &session.deployment_id)
        .await
        .map_err(|e| {
            eprintln!("[relay] workspace list failed: {e}");
            super::super::local::rejection(503, "storage-unavailable", &allowed.origin)
        })?;

    let body = serde_json::json!({
        "workspaces": found.iter().map(|w| w.to_json()).collect::<Vec<_>>(),
    });
    sealed_response(
        transport,
        session,
        CONTROL_CONVERSATION_ID,
        &allowed.origin,
        &body,
    )
}
