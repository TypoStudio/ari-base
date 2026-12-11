//! `GET /v1/commands/:commandId` — what happened to one command (RLY-5-1).
//!
//! ## Why the loopback needs this at all
//!
//! A browser that sent a command and never saw the answer knows one of two things happened: the
//! command never arrived, or it arrived and ran and the *receipt* was lost. §3.4 already makes the
//! second harmless — a resend under the same `commandId` is answered from the record and nothing
//! runs twice — so this route is not what keeps execution exactly-once. What it does is let the
//! browser **find out before resending**, which matters for the two answers a resend cannot give
//! cheaply:
//!
//!   - a command still running here answers `accepted`, and the browser waits rather than posting a
//!     second sealed frame that will only be told `duplicate: true`;
//!   - a command accepted by a *previous* run of the app answers `unverified`, design §8's
//!     중단·확인 불가, which is a decision for a human and not a retry.
//!
//! The relayed path has had this since RLY-4-2 (`GET …/commands/:commandId?deviceId=`). Having the
//! same question answerable on both roads is what lets one `RelayChannel` implement one ack-loss
//! rule, which is the whole of RLY-5-1's second half.
//!
//! ## What it is not
//!
//! It never reserves. [`Dedupe::peek`](crate::runtime::dedupe::Dedupe::peek) reads and only reads —
//! asking `begin` would insert a row for a command that never arrived, and the real delivery would
//! then be answered 확인 불가 by a row this read created.
//!
//! It is sealed and session-bound like every route in this directory, and the `deploymentId` it
//! reads with is `session.deployment_id` (D8) — so another server's command with the same id is
//! simply absent. Within one deployment it does not narrow further by browser, and that is a
//! decision rather than an omission: command ids are 22 base64url characters of randomness and the
//! conversation routes beside it are answerable by any session of the conversation's account, so
//! per-browser narrowing here would add no confidentiality that the neighbouring routes decline to
//! add. Written down in README §8 as well, so that a later ticket adding a `browser_key_id` column
//! to `commands` for some other reason does not read this route as a bug. It does narrow by account
//! as they do: a command on another account's conversation answers `unknown`.

use super::super::envelope::CONTROL_CONVERSATION_ID;
use super::super::guard::Allowed;
use super::super::local::sealed_response;
use super::super::local::LocalTransport;
use super::{context, Handled};
use crate::runtime::dedupe::Duplicate;

/// The states this route reports. Kept as strings rather than as the browser's own vocabulary
/// because they are the `commands.state` column plus the one split that column cannot express.
const STATE_UNKNOWN: &str = "unknown";
const STATE_ACCEPTED: &str = "accepted";
const STATE_DONE: &str = "done";
const STATE_UNVERIFIED: &str = "unverified";

pub fn status(transport: &LocalTransport, allowed: &Allowed, command_id: &str) -> Handled {
    let (session, core) = context(transport, allowed)?;

    let found = core
        .dedupe()
        .peek(&session.deployment_id, command_id)
        .map_err(|e| {
            eprintln!("[relay] command status unavailable: {e}");
            super::super::local::rejection(503, "command-status-unavailable", &allowed.origin)
        })?;

    // `event` is the terminal event a resend would have been answered with, and it is present only
    // when there *is* one. An accepted-and-running command has no outcome yet, and reporting an
    // acknowledgement as one is how a running turn gets drawn as finished.
    // Another account's command reads as one this app never saw.
    let found = found.filter(|status| {
        !core.hidden_from(&session.deployment_id, &status.conversation_id, &session.browser_key_id)
    });
    let body = match found {
        None => serde_json::json!({ "commandId": command_id, "state": STATE_UNKNOWN, "event": null }),
        Some(status) => {
            let state = match status.duplicate {
                Duplicate::Recorded(_) => STATE_DONE,
                Duplicate::InFlight => STATE_ACCEPTED,
                Duplicate::Unverified => STATE_UNVERIFIED,
            };
            let in_flight = matches!(status.duplicate, Duplicate::InFlight);
            // The same builder a resend goes through, so the two answers cannot drift: §3.4's
            // "기록된 … 그대로" is a property of `answer_duplicate`, not of this route.
            let outcome = core.answer_duplicate(
                command_id,
                &status.client_request_id,
                &status.conversation_id,
                status.duplicate,
            );
            serde_json::json!({
                "commandId": command_id,
                "state": state,
                "conversationId": status.conversation_id,
                "event": if in_flight {
                    serde_json::Value::Null
                } else {
                    serde_json::to_value(outcome.response).unwrap_or(serde_json::Value::Null)
                },
            })
        }
    };

    // Under the control conversation, like `GET /v1/capabilities`: the question is about a command
    // and the answer may be about the reserved `"-"`, so binding the envelope to whichever
    // conversation the row names would make the AAD depend on the answer.
    sealed_response(
        transport,
        session,
        CONTROL_CONVERSATION_ID,
        &allowed.origin,
        &body,
    )
}
