//! The gate (plan P4 §1.5): the one enforcement point between a conversation and its tool host,
//! for the MCP proxy and the tool loop alike.
//!
//! **A seam (P4 lane S).** The signatures are fixed here so that lane H can fill the bodies and
//! lane L can call them without either editing the other's files. Until H lands, the gate offers
//! no tools and refuses every call with the sentence a model reads when no host exists — which is
//! what a conversation gets today.
//!
//! What H's `call` does, in order (plan §1.5): resolve the host; rate and concurrency; the name is
//! in the host's list; the arguments are one object within the limits; the arguments validate
//! against the tool's schema; approval for a write tool through `PermissionTable::raise`, with
//! `Gate::Elevated`; the conversation is still the one the approval was for
//! (`Elevations::generation`); the host's call inside the tool's timeout, raced with `cancel`; the
//! result cut to 64 KiB.
//!
//! Who holds it: [`CommandCore`](crate::runtime::commands::CommandCore) builds it from its own
//! [`Elevations`] and hands it to the session store (`SessionStore::set_tool_gate`), which is how
//! `sessions::launch` (the proxy's capability) and the one-shot runner reach the same instance.
//! The loop should hold it as an `Arc<dyn ToolAccess>`, so that its tests can pass
//! [`UncheckedGate`] and a scripted host before the real gate exists.

use std::sync::Arc;

use futures::future::BoxFuture;
use serde_json::Value;

use super::limits::Refusal;
use super::{ToolCaller, ToolOutcome, ToolSpec};
use crate::runtime::cancel::Cancel;
use crate::runtime::permissions::Elevations;
use crate::runtime::protocol::Decision;
use crate::runtime::SharedRuntime;

pub struct ToolGate {
    ctx: SharedRuntime,
    elevations: Arc<Elevations>,
}

impl ToolGate {
    /// `elevations` is the core's own table — the gate reads the level through it and never caches
    /// it (plan §1.9, P-1/P-2).
    pub fn new(ctx: SharedRuntime, elevations: Arc<Elevations>) -> ToolGate {
        ToolGate { ctx, elevations }
    }

    /// The tools offered to this caller: the host's list, admitted and capped at 64 (plan §2.5).
    /// Empty when the origin has no host.
    pub async fn list(&self, caller: &ToolCaller<'_>) -> Vec<ToolSpec> {
        let _ = caller;
        Vec::new()
    }

    /// Runs one call, or says why not. Never `Err`: every refusal is a result the model can read.
    pub async fn call(&self, caller: &ToolCaller<'_>, name: &str, args: Value, cancel: &Cancel) -> ToolOutcome {
        let _ = (caller, name, args, cancel);
        Refusal::NoTools.outcome()
    }

    /// From `permission.respond`, after `PermissionTable::decide` claimed the row: wakes the call
    /// waiting on the prompt whose sealed `internal_ref` is `{"toolGate": <id>}`. Also told, as a
    /// refusal, when `close_pending` closed such a prompt. `false` when no call was waiting.
    pub fn answered(&self, internal_ref: &Value, decision: Decision) -> bool {
        let _ = (internal_ref, decision);
        false
    }

    /// Whether `internal_ref` names one of this gate's prompts rather than a CLI's own request. The
    /// `permission.respond` arm branches on it before it looks for a session — a one-shot
    /// conversation has none.
    pub fn owns(internal_ref: &Value) -> bool {
        internal_ref.get("toolGate").is_some_and(Value::is_string)
    }
}

/// What the tool loop and the proxy need of the gate, as a trait so that the loop can be built and
/// tested before lane H fills [`ToolGate`] (plan §7.2: L "works against `FakeToolHost` and the gate's
/// public signature"). The app passes its one `ToolGate`; tests may pass [`UncheckedGate`].
pub trait ToolAccess: Send + Sync {
    fn list<'a>(&'a self, caller: &'a ToolCaller<'a>) -> BoxFuture<'a, Vec<ToolSpec>>;
    fn call<'a>(
        &'a self,
        caller: &'a ToolCaller<'a>,
        name: &'a str,
        args: Value,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, ToolOutcome>;
}

impl ToolAccess for ToolGate {
    fn list<'a>(&'a self, caller: &'a ToolCaller<'a>) -> BoxFuture<'a, Vec<ToolSpec>> {
        Box::pin(ToolGate::list(self, caller))
    }

    fn call<'a>(
        &'a self,
        caller: &'a ToolCaller<'a>,
        name: &'a str,
        args: Value,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, ToolOutcome> {
        Box::pin(ToolGate::call(self, caller, name, args, cancel))
    }
}

/// **Tests only.** Lists and calls the resolved host with no check at all — no list membership, no
/// schema, no limits, no approval. For testing what drives the gate (the loop) apart from the gate.
#[cfg(any(test, feature = "test-support"))]
pub struct UncheckedGate {
    ctx: SharedRuntime,
}

#[cfg(any(test, feature = "test-support"))]
impl UncheckedGate {
    pub fn new(ctx: SharedRuntime) -> UncheckedGate {
        UncheckedGate { ctx }
    }
}

#[cfg(any(test, feature = "test-support"))]
impl ToolAccess for UncheckedGate {
    fn list<'a>(&'a self, caller: &'a ToolCaller<'a>) -> BoxFuture<'a, Vec<ToolSpec>> {
        Box::pin(async move {
            match super::resolve(self.ctx.as_ref(), caller.origin) {
                Some(host) => host.list(caller).await.unwrap_or_default(),
                None => Vec::new(),
            }
        })
    }

    fn call<'a>(
        &'a self,
        caller: &'a ToolCaller<'a>,
        name: &'a str,
        args: Value,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, ToolOutcome> {
        Box::pin(async move {
            let (Some(host), Some(name)) = (super::resolve(self.ctx.as_ref(), caller.origin), super::ToolName::parse(name))
            else {
                return Refusal::NoTools.outcome();
            };
            let token = super::GateToken::new();
            tokio::select! {
                answer = host.call(&token, caller, &name, args) => match answer {
                    Ok(outcome) => outcome,
                    Err(_) => Refusal::TimedOut.outcome(),
                },
                () = cancel.cancelled() => Refusal::Cancelled.outcome(),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::ids::ConversationId;
    use crate::runtime::test_ctx::InMemoryRuntimeContext;
    use crate::runtime::toolhost::CallPath;

    /// The seam's behaviour until lane H fills it: nothing offered, every call refused in the
    /// model's own words, no prompt to wake.
    #[tokio::test]
    async fn the_seam_offers_nothing_and_refuses_readably() {
        let ctx: SharedRuntime = Arc::new(InMemoryRuntimeContext::new());
        let gate = ToolGate::new(ctx, Arc::new(Elevations::new()));
        let conversation: ConversationId = "conv_a".parse().expect("id");
        let caller = ToolCaller { origin: "app://bundled", conversation_id: &conversation, turn_id: "", path: CallPath::Proxy };
        assert!(gate.list(&caller).await.is_empty());
        let outcome = gate.call(&caller, "add_note", serde_json::json!({}), &Cancel::new()).await;
        assert!(!outcome.ok);
        assert_eq!(outcome.text, "No tools are available.");
        assert!(!gate.answered(&serde_json::json!({ "toolGate": "x" }), Decision::Allow));
        assert!(ToolGate::owns(&serde_json::json!({ "toolGate": "x" })));
        assert!(!ToolGate::owns(&serde_json::json!({ "requestId": "x" })));
    }

    /// The test-only gate reaches a scripted host through `resolve`, and only for the origin it was
    /// scripted for.
    #[tokio::test]
    async fn the_unchecked_gate_reaches_the_scripted_host_of_that_origin_only() {
        use crate::runtime::toolhost::{FakeToolHost, ToolHost};
        let ctx = Arc::new(InMemoryRuntimeContext::new());
        let schema = serde_json::json!({ "type": "object", "additionalProperties": false });
        let host = FakeToolHost::new(vec![FakeToolHost::tool("add_note", true, schema)]);
        ctx.set_tool_host("app://bundled", Some(host.clone() as Arc<dyn ToolHost>));
        let shared: SharedRuntime = ctx.clone();
        let gate: Arc<dyn ToolAccess> = Arc::new(UncheckedGate::new(shared));
        let conversation: ConversationId = "conv_a".parse().expect("id");
        let caller = ToolCaller { origin: "app://bundled", conversation_id: &conversation, turn_id: "turn_a", path: CallPath::Loop };
        assert_eq!(gate.list(&caller).await.len(), 1);
        let outcome = gate.call(&caller, "add_note", serde_json::json!({}), &Cancel::new()).await;
        assert!(outcome.ok, "{outcome:?}");
        let other = ToolCaller { origin: "https://elsewhere.test", ..caller };
        assert!(gate.list(&other).await.is_empty());
        assert_eq!(host.calls().len(), 1);
    }
}
