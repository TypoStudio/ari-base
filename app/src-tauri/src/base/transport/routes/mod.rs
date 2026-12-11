//! The `/v1` read and permission routes (RLY-2-7).
//!
//! `local.rs` owns the listener, the frame intake and the handshake; this directory owns the
//! routes that answer *from the store* — the capability table, the conversation list, a
//! conversation's snapshot, its event cursor, and a permission answer.
//!
//! Three rules hold for every one of them:
//!
//! 1. **Sealed.** D2: "HTTP 루프백 위에서도 업무 데이터는 D1 의 암호화 봉투 안에서만 이동한다." Every
//!    body below leaves through [`sealed_response`](super::local::sealed_response), under the
//!    control conversation id (§2.3) when it belongs to no conversation and under the
//!    conversation's own id when it does.
//! 2. **Session-bound, and the session decides the server.** The `deploymentId` a route reads with
//!    is `session.deployment_id`, never a path or query parameter. D8 is not a filter applied to a
//!    wider answer; it is the only key the question is ever asked with.
//! 3. **404, not 403, for another server's conversation.** Design §2.1: "다른 서버의 개체 ID 를
//!    넣으면 존재하지 않는 것으로 답한다." A 403 would confirm that the id names something.
//!
//! ## Why `POST /…/commands` is not one of them
//!
//! It is in `local.rs` and it stays there, and it is the one conversation-scoped route that does
//! **not** answer 404 for a conversation this server has no row for — because
//! `conversation.start` is exactly that request. Its refusal for a conversation that is not this
//! server's is the core's recorded `command.rejected { code: "scope" }`, which §3.4 requires: the
//! answer has to be de-duplicated and replayable, and a bare 404 is neither.

pub mod capabilities;
pub mod commands;
pub mod conversations;
pub mod permissions;
pub mod workspaces;

use super::guard::Allowed;
use super::local::{rejection, LocalTransport};
use super::session::Session;
use crate::runtime::commands::CommandCore;
use hyper::http::Response;
use http_body_util::Full;
use hyper::body::Bytes;

use super::guard::Rejection;

/// The core, or the 503 that says this app is still starting.
///
/// Every route here reads through the core's `RuntimeContext`. Without it there is no store to
/// read — the same condition the guard already answers 503 for when the credential store refused,
/// answered the same way rather than as an empty list, which would be a lie about what exists.
pub(crate) fn require_core<'a>(
    transport: &'a LocalTransport,
    allowed: &Allowed,
) -> Result<&'a CommandCore, Rejection> {
    transport
        .core()
        .map(|core| core.as_ref())
        .ok_or_else(|| rejection(503, "core-unavailable", &allowed.origin))
}

/// The session plus the core, which is what every route in this directory starts with.
pub(crate) fn context<'a>(
    transport: &'a LocalTransport,
    allowed: &'a Allowed,
) -> Result<(&'a Session, &'a CommandCore), Rejection> {
    let session = super::local::require_session(allowed)?;
    let core = require_core(transport, allowed)?;
    Ok((session, core))
}

/// The answer for a conversation this server does not have. See the module documentation.
pub(crate) fn not_found(allowed: &Allowed) -> Rejection {
    rejection(404, "unknown-conversation", &allowed.origin)
}

/// Whether this session may see `conversation_id`: the core's own step-9 answer, so a read
/// and a command can never disagree about whose conversation it is. Another account's conversation
/// on the same server is answered [`not_found`], exactly like one that does not exist.
pub(crate) fn visible(core: &CommandCore, session: &Session, conversation_id: &str) -> bool {
    core.scope()
        .visible_to(&session.deployment_id, conversation_id, &session.browser_key_id)
}

/// A convenience alias so the route signatures read the same as `local.rs`'s.
pub(crate) type Handled = Result<Response<Full<Bytes>>, Rejection>;
