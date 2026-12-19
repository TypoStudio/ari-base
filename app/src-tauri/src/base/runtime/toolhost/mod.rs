//! The tool host (plan P4 §1): the one interface through which a conversation reaches tools, on
//! both paths — the MCP proxy for CLI runners and the tool loop for HTTP runners.
//!
//! - [`ToolHost`] — list tools, call a tool. No URL, host name or credential in it: a caller says
//!   which origin, which conversation, which turn ([`ToolCaller`]), and the host owns its upstream.
//! - [`resolve`] — which host a conversation gets. The app's decision alone, through
//!   [`RuntimeContext::tool_host`](super::RuntimeContext::tool_host); no protocol message names one.
//! - [`gate::ToolGate`] — the one enforcement point (name, arguments, limits, approval). The proxy
//!   and the loop call the gate and nothing else; a host's `call` needs a [`GateToken`], which only
//!   this module can make.
//! - [`types`] — `ToolName`, `ToolSpec` (with a validated schema), `ToolOutcome`, `ToolError`.
//! - [`schema`] — the JSON Schema subset tool arguments are checked against, shared with
//!   `server/base/schema.js` and `packages/agent-client/src/ask/schema.ts` through
//!   `protocol/schema-cases.json`.
//! - `limits` — the loop's and the gate's limits, and the sentences the model reads when a call is
//!   not run.
//! - [`folder`] — the tools the gate adds for a tool-loop conversation with a chosen work folder.
//! - `mcp_http` — the first host, an MCP client fixed on `{origin}/api/mcp`, and the MCP
//!   termination the proxy serves from the gate.
//! - [`FakeToolHost`] — a scripted host for tests (`test-support`).
//!
//! The model-side dialects that were built beside these live in `runtime::providers`.
// Removed when P4 wires this module in (lanes H and L).
#![allow(dead_code)]

/// The in-app host: tools that live inside the app (the app's feature's, `feature::AppFeature::tools`).
pub mod app;
/// The folder tools: list, search, read, edit, write and run in a conversation's work folder, for
/// the tool loop's runners.
pub mod folder;
pub mod gate;
pub(crate) mod limits;
pub(crate) mod mcp_http;
pub mod schema;
pub mod types;

use std::sync::Arc;

use futures::future::BoxFuture;
use serde_json::Value;

use super::ids::ConversationId;
use super::RuntimeContext;

pub use types::{ListRefusal, ToolChange, ToolError, ToolName, ToolOutcome, ToolSpec};

/// Which path a call came by. For the log line; no decision reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallPath {
    /// A CLI runner's MCP client, through `mcp_proxy`.
    Proxy,
    /// The app's own tool loop for an HTTP runner.
    Loop,
}

/// Who is asking: the three facts a host is given, and nothing that could name a target.
#[derive(Clone, Copy, Debug)]
pub struct ToolCaller<'a> {
    /// The conversation's origin — the envelope's `deploymentId`.
    pub origin: &'a str,
    pub conversation_id: &'a ConversationId,
    /// `""` when the path cannot know it.
    pub turn_id: &'a str,
    pub path: CallPath,
    /// The account the conversation runs as (`StartMeta::principal`; `None` — the app's own). The
    /// gate fills it in from the conversation's start record before it asks a host anything, so a
    /// host never takes a path's word for it (security review L6): a host that acts as an account
    /// on a server uses this one, never "the origin's current account".
    pub principal: Option<&'a str>,
}

/// Proof that a call to a host comes from [`gate::ToolGate`]. Only this module can make one, so
/// code outside it — the proxy, the loop, a page's command — cannot reach a host's
/// [`ToolHost::call`] except through the gate (plan §8.2: a compile-time property). A host
/// implementation receives it and has no use for it.
pub struct GateToken(());

impl GateToken {
    pub(in crate::base::runtime::toolhost) fn new() -> GateToken {
        GateToken(())
    }

    /// A token for a test that calls a host directly, as the gate would: test builds only.
    #[cfg(test)]
    pub(crate) fn for_tests() -> GateToken {
        GateToken(())
    }
}

/// A source of tools for a conversation (plan §1.2). An in-app host (Ari Deck's `ui.*`, `store.*`)
/// implements it directly; a host keys its own state by `(origin, conversation_id)`.
pub trait ToolHost: Send + Sync {
    /// The tools this host offers to this caller now.
    fn list<'a>(&'a self, caller: &'a ToolCaller<'a>) -> BoxFuture<'a, Result<Vec<ToolSpec>, ToolError>>;

    /// What a write call would change, for its prompt — asked by the gate after the arguments
    /// validated and before anyone is asked; must change nothing. `None` (the default) leaves the
    /// prompt with the arguments alone.
    fn preview<'a>(&'a self, _caller: &'a ToolCaller<'a>, _name: &'a ToolName, _args: &'a Value) -> BoxFuture<'a, Option<ToolChange>> {
        Box::pin(async { None })
    }

    /// Runs one tool. Reached only through the gate, which has already checked the name, the
    /// arguments, the limits and the approval, and races this with the turn's cancel and the
    /// tool's timeout.
    fn call<'a>(
        &'a self,
        gate: &'a GateToken,
        caller: &'a ToolCaller<'a>,
        name: &'a ToolName,
        args: Value,
    ) -> BoxFuture<'a, Result<ToolOutcome, ToolError>>;
}

/// The host this origin's conversations get right now, or none (plan §1.4). Resolved at every use —
/// each `tools/list` and `tools/call` on the proxy, each turn of the loop — never stored on the
/// conversation, so a standalone that starts later gives the next turn its tools and one that stops
/// takes them away.
pub fn resolve(ctx: &dyn RuntimeContext, origin: &str) -> Option<Arc<dyn ToolHost>> {
    ctx.tool_host(origin)
}

#[cfg(any(test, feature = "test-support"))]
pub use fake::{FakeCall, FakeToolHost, Script};

#[cfg(any(test, feature = "test-support"))]
mod fake {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use futures::future::BoxFuture;
    use serde_json::Value;

    use super::{CallPath, GateToken, ToolCaller, ToolError, ToolHost, ToolName, ToolOutcome, ToolSpec};

    /// What a scripted tool does when called.
    #[derive(Clone, Debug)]
    pub enum Script {
        Answer(Result<ToolOutcome, ToolError>),
        /// Never answers — for timeouts, cancellation and closed prompts.
        Hang,
    }

    /// One call the host received, as the host saw it.
    #[derive(Clone, Debug, PartialEq)]
    pub struct FakeCall {
        pub origin: String,
        pub conversation_id: String,
        pub turn_id: String,
        pub path: CallPath,
        /// `ToolCaller::principal` as the host was handed it.
        pub principal: Option<String>,
        pub name: String,
        pub args: Value,
    }

    /// A host whose list and answers a test sets, and which records every call it receives. A tool
    /// with no script answers `ok` with `"<name>: done"`.
    #[derive(Default)]
    pub struct FakeToolHost {
        tools: Mutex<Vec<ToolSpec>>,
        scripts: Mutex<HashMap<String, Script>>,
        list_error: Mutex<Option<ToolError>>,
        calls: Mutex<Vec<FakeCall>>,
        lists: AtomicUsize,
    }

    impl FakeToolHost {
        pub fn new(tools: Vec<ToolSpec>) -> Arc<FakeToolHost> {
            let host = FakeToolHost::default();
            *host.tools.lock().expect("tools") = tools;
            Arc::new(host)
        }

        /// A listed tool, admitted as a real host's would be. Panics on a schema outside the subset.
        pub fn tool(name: &str, write: bool, input_schema: Value) -> ToolSpec {
            ToolSpec::admit(name, &format!("The {name} tool."), &input_schema, write)
                .unwrap_or_else(|why| panic!("{name}: {why:?}"))
        }

        pub fn set_tools(&self, tools: Vec<ToolSpec>) {
            *self.tools.lock().expect("tools") = tools;
        }

        pub fn script(&self, name: &str, script: Script) {
            self.scripts.lock().expect("scripts").insert(name.to_string(), script);
        }

        /// `Some` makes every `list` fail with it; `None` restores the list.
        pub fn fail_list(&self, error: Option<ToolError>) {
            *self.list_error.lock().expect("list error") = error;
        }

        pub fn calls(&self) -> Vec<FakeCall> {
            self.calls.lock().expect("calls").clone()
        }

        /// How many times `list` was asked.
        pub fn lists(&self) -> usize {
            self.lists.load(Ordering::SeqCst)
        }
    }

    impl ToolHost for FakeToolHost {
        fn list<'a>(&'a self, _caller: &'a ToolCaller<'a>) -> BoxFuture<'a, Result<Vec<ToolSpec>, ToolError>> {
            Box::pin(async move {
                self.lists.fetch_add(1, Ordering::SeqCst);
                match self.list_error.lock().expect("list error").clone() {
                    Some(error) => Err(error),
                    None => Ok(self.tools.lock().expect("tools").clone()),
                }
            })
        }

        fn call<'a>(
            &'a self,
            _gate: &'a GateToken,
            caller: &'a ToolCaller<'a>,
            name: &'a ToolName,
            args: Value,
        ) -> BoxFuture<'a, Result<ToolOutcome, ToolError>> {
            Box::pin(async move {
                self.calls.lock().expect("calls").push(FakeCall {
                    origin: caller.origin.to_string(),
                    conversation_id: caller.conversation_id.to_string(),
                    turn_id: caller.turn_id.to_string(),
                    path: caller.path,
                    principal: caller.principal.map(str::to_string),
                    name: name.as_str().to_string(),
                    args,
                });
                let script = self.scripts.lock().expect("scripts").get(name.as_str()).cloned();
                match script {
                    Some(Script::Answer(answer)) => answer,
                    Some(Script::Hang) => std::future::pending().await,
                    None => Ok(ToolOutcome { ok: true, text: format!("{}: done", name.as_str()), truncated: false, pictures: Vec::new() }),
                }
            })
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::runtime::ids::ConversationId;
        use serde_json::json;

        #[tokio::test]
        async fn a_scripted_host_lists_answers_and_records() {
            let schema = json!({ "type": "object", "additionalProperties": false });
            let host = FakeToolHost::new(vec![FakeToolHost::tool("add_item", true, schema)]);
            let conversation: ConversationId = "conv_a".parse().expect("id");
            let caller = ToolCaller { origin: "app://bundled", conversation_id: &conversation, turn_id: "turn_a", path: CallPath::Loop, principal: None };
            assert_eq!(host.list(&caller).await.expect("list").len(), 1);
            host.script("add_item", Script::Answer(Err(ToolError::Timeout)));
            let name = ToolName::parse("add_item").expect("name");
            let token = GateToken::new();
            assert_eq!(host.call(&token, &caller, &name, json!({ "a": 1 })).await, Err(ToolError::Timeout));
            assert_eq!(host.calls()[0].args, json!({ "a": 1 }));
            assert_eq!(host.calls()[0].conversation_id, "conv_a");
            host.fail_list(Some(ToolError::Unavailable));
            assert_eq!(host.list(&caller).await, Err(ToolError::Unavailable));
            assert_eq!(host.lists(), 2);
        }
    }
}
