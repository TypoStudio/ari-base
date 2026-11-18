//! The tool host's pure parts (P4 plan §1.2, §1.5, §2.2–2.8), built ahead of P4 so that P4 only
//! wires them in. No I/O, no storage, no Tauri, and no conversation or session type:
//!
//! - [`types`] — `ToolName`, `ToolSpec` (with a validated schema), `ToolOutcome`, `ToolError`.
//! - [`schema`] — the JSON Schema subset tool arguments are checked against, shared with
//!   `server/schema.js` and `packages/agent-client/src/ask/schema.ts` through
//!   `protocol/schema-cases.json`.
//! - [`limits`] — the loop's and the gate's limits, and the sentences the model reads when a
//!   call is not run.
//! - [`providers`] — the three tool-calling dialects: request bodies, incremental stream
//!   decoders, tool results in each vendor's own form.
//!
//! Not here, because each names a type P3 is changing: the `ToolHost` trait (its `ToolCaller`
//! carries P3's `ConversationId`), `resolve`, the gate, the loop, and the `ChatDialect` trait's
//! async `turn` (it races P4's `Cancel` and sends HTTP).
// Removed when P4 wires this module in.
#![allow(dead_code)]

pub(crate) mod limits;
pub(crate) mod providers;
pub(crate) mod schema;
pub(crate) mod types;
