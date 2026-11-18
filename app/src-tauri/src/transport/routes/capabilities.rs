//! `GET /v1/capabilities` (RLY-2-7, RLY-1-6).
//!
//! Sealed, because the runner and protocol surface of this machine is not something an onlooker on
//! the loopback interface gets for free.
//!
//! The body is `capabilities::capabilities()` — the twelve-entry feature table §3's command map
//! defines and `web/src/agent/transport/AgentTransport.ts` reads — plus the two facts only a
//! session knows: which server this connection speaks for and which `deviceId` that server issued
//! this machine. Both are taken from the session rather than from the request, so a page cannot
//! ask "what is my device id on server B" over a session opened for server A (D8).
//!
//! `capabilities.get` (§3.2) answers with the same table through the command path, minus those two
//! fields; the two are built from one function so they cannot disagree.

use super::super::envelope::CONTROL_CONVERSATION_ID;
use super::super::guard::Allowed;
use super::super::local::{sealed_response, LocalTransport, PROTOCOL_VERSIONS};
use super::Handled;

pub fn get(transport: &LocalTransport, allowed: &Allowed) -> Handled {
    let session = super::super::local::require_session(allowed)?;

    let mut body = serde_json::to_value(crate::capabilities::capabilities())
        .unwrap_or(serde_json::Value::Null);
    if let Some(object) = body.as_object_mut() {
        object.insert(
            "deploymentId".into(),
            serde_json::json!(session.deployment_id),
        );
        object.insert("deviceId".into(), serde_json::json!(session.device_id));
        // `capabilities()` already carries `protocolVersions`; this asserts rather than adds, so
        // that a build whose transport and capability table disagreed would be visible here
        // instead of in a browser's version negotiation.
        debug_assert_eq!(
            object.get("protocolVersions"),
            Some(&serde_json::json!(PROTOCOL_VERSIONS)),
        );
    }

    sealed_response(
        transport,
        session,
        CONTROL_CONVERSATION_ID,
        &allowed.origin,
        &body,
    )
}
