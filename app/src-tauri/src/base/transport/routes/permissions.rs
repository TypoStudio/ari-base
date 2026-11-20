//! `POST /v1/conversations/:id/permissions/:permissionId/respond` (RLY-2-7).
//!
//! ## It is a command frame, not a plain body
//!
//! `permission.respond` is a §3.2 command with a `commandId`, an `expectedRevision` of `null` and a
//! signature, and everything §3.4 says about a command applies to it: it is de-duplicated on
//! `(deploymentId, commandId)`, its outcome is recorded, and a resend is answered from the record
//! rather than run again. So this route takes the same frame `POST /…/commands` takes and hands it
//! to the same core; what it adds is the path.
//!
//! Having the route at all — rather than telling the browser to post the command to `/…/commands`
//! — is what the dev plan asks for, and it earns its place twice: the URL is checked against the
//! signed plaintext (§2.2's rule, one more field), and a prompt of another server's conversation is
//! refused with a 404 before any of it is opened.
//!
//! ## What decides the answer
//!
//! Not this file. `CommandCore` runs design §8's re-verification and the first-answer-wins claim
//! (`runtime::permissions::PermissionTable::decide`) in front of the execution, records
//! `permission.decided` for every attached tab, and only then lets `RuntimeBackend` map the opaque
//! id back to the CLI's own request id. This route's whole job is to get the frame there with the
//! URL checked.

use hyper::body::Bytes;

use super::super::envelope::{self, PathExpectation};
use super::super::guard::Allowed;
use super::super::local::{parse_json, rejection, sealed_response, LocalTransport};
use super::{context, not_found, Handled};
use crate::crypto::frame::Frame;
use crate::runtime::conversations;

pub async fn respond(
    transport: &LocalTransport,
    allowed: &Allowed,
    conversation_id: &str,
    permission_id: &str,
    body: &Bytes,
) -> Handled {
    let (session, core) = context(transport, allowed)?;
    let frame: Frame = parse_json(body, allowed)?;

    // §2.2 — the URL and the envelope are two statements of one fact and only the envelope's is
    // authenticated, so a disagreement means the request was assembled by something that could not
    // sign the version it wanted. The `permissionId` half of the same check runs after the frame
    // opens, in `envelope::run_command`, because that value is inside the ciphertext.
    if frame.envelope.conversation_id != conversation_id {
        return Err(rejection(403, "path-conversation-mismatch", &allowed.origin));
    }

    // D8, before anything is opened: a prompt on a conversation this server does not have is 404,
    // never a decrypted refusal that would confirm the id names something. Unlike `/…/commands`
    // this route can afford the check — `conversation.start` is the one request that legitimately
    // names a conversation with no row yet, and it is not this one.
    if !conversations::exists(core.ctx().as_ref(), &session.deployment_id, conversation_id)
        .unwrap_or(false)
    {
        return Err(not_found(allowed));
    }

    // The outer counter, claimed but not yet recorded: a repeat of an accepted `seq` is a replayed
    // frame, and this stops one before any crypto runs. It is committed after the frame verifies —
    // README §5 puts the signature before every state change (결함 2) — and held as a reservation
    // in between so a second, different frame at the same `seq` is refused too (R-1).
    let Some(reservation) = transport
        .sessions
        .reserve_inbound_seq(&session.id, frame.envelope.seq)
    else {
        return Err(rejection(
            403,
            envelope::EnvelopeError::ReplayedSeq.reason(),
            &allowed.origin,
        ));
    };

    let event = envelope::run_command(
        &frame,
        session,
        transport.host.now_ms(),
        core,
        PathExpectation {
            permission_id: Some(permission_id),
            ..PathExpectation::default()
        },
    )
    .await
    .map_err(|e| rejection(e.status(), e.reason(), &allowed.origin))?;

    // Verified: `run_command` only answers once `verify_and_open` has.
    reservation.commit();

    sealed_response(
        transport,
        session,
        conversation_id,
        &allowed.origin,
        &event,
    )
}
