//! The in-app tool host: tools that live inside the app (plan P4 §1.2, design §5.3) — the second
//! [`ToolHost`] beside the MCP client (`mcp_http`).
//!
//! A feature contributes [`AppTool`]s (`feature::AppFeature::tools`); the app builds one
//! [`AppToolHost`] over its open store and hands it to the conversations of its own pages
//! (`RuntimeContext::tool_host` for `origins::BUNDLED_ORIGIN`). The page has no say in that.
//!
//! Nothing here decides whether a call may run. A call reaches [`ToolHost::call`] only through
//! `ToolGate` (it needs a [`GateToken`]), which has already checked the name against this list, the
//! arguments against the tool's schema, the limits, and — for a tool not marked read-only — asked
//! the user in the permission box under the conversation's elevation rule. An in-app write tool is
//! held for approval exactly like a server's.

use std::sync::Arc;

use futures::future::BoxFuture;
use serde_json::Value;

use super::{GateToken, ToolCaller, ToolChange, ToolError, ToolHost, ToolName, ToolOutcome, ToolSpec};
use crate::runtime::context::{lock_storage, SharedStorageSlot};
use crate::storage::Storage;

/// What a tool does with the store and its (already validated) arguments: a JSON answer for the
/// model, or a sentence saying why not (the model reads it and may try again).
pub type RunTool = fn(&Storage, &ToolCaller<'_>, Value) -> Result<Value, String>;

/// What a write tool would change, from the store as it is now and the (already validated)
/// arguments — `None` when there is nothing to show. Runs before the prompt and changes nothing.
pub type PreviewTool = fn(&Storage, &Value) -> Option<ToolChange>;

/// One tool that lives in the app.
#[derive(Clone)]
pub struct AppTool {
    pub name: &'static str,
    pub description: &'static str,
    pub input_schema: fn() -> Value,
    /// Changes something. Everything but a pure read is a write, and is asked about.
    pub write: bool,
    pub run: RunTool,
    /// Shows a person what a write would change before they approve it. Without one the prompt
    /// shows the arguments only (`gate::summary_of`, each value's start).
    pub preview: Option<PreviewTool>,
}

/// Tools that live in the app, over its open store.
pub struct AppToolHost {
    storage: SharedStorageSlot,
    tools: Vec<AppTool>,
}

impl AppToolHost {
    pub fn new(storage: SharedStorageSlot, tools: Vec<AppTool>) -> Arc<AppToolHost> {
        Arc::new(AppToolHost { storage, tools })
    }

    fn find(&self, name: &ToolName) -> Option<&AppTool> {
        self.tools.iter().find(|t| t.name == name.as_str())
    }
}

impl ToolHost for AppToolHost {
    fn list<'a>(&'a self, _caller: &'a ToolCaller<'a>) -> BoxFuture<'a, Result<Vec<ToolSpec>, ToolError>> {
        Box::pin(async move {
            let listed: Vec<(&str, &str, Value, bool)> =
                self.tools.iter().map(|t| (t.name, t.description, (t.input_schema)(), t.write)).collect();
            // The same admission a server's list goes through: a tool that breaks the name, size or
            // schema rules is not offered.
            Ok(listed
                .iter()
                .filter_map(|(name, description, schema, write)| match ToolSpec::admit(name, description, schema, *write) {
                    Ok(spec) => Some(spec),
                    Err(why) => {
                        eprintln!("[relay] 앱 도구 {name} 을 내놓지 않습니다: {why:?}");
                        None
                    }
                })
                .collect())
        })
    }

    fn preview<'a>(&'a self, _caller: &'a ToolCaller<'a>, name: &'a ToolName, args: &'a Value) -> BoxFuture<'a, Option<ToolChange>> {
        Box::pin(async move {
            let preview = self.find(name)?.preview?;
            // As in `call`: the store's lock is never held across an await.
            let storage = lock_storage(&self.storage).ok()?;
            preview(&storage, args)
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
            let tool = self.find(name).ok_or_else(|| ToolError::Protocol(format!("no app tool {}", name.as_str())))?;
            // Taken and dropped inside this block: the store's lock is never held across an await.
            let answer = {
                let storage = lock_storage(&self.storage).map_err(|_| ToolError::Unavailable)?;
                (tool.run)(&storage, caller, args)
            };
            Ok(match answer {
                Ok(value) => ToolOutcome { ok: true, text: value.to_string(), truncated: false, pictures: Vec::new() },
                Err(why) => ToolOutcome { ok: false, text: why, truncated: false, pictures: Vec::new() },
            })
        })
    }
}
