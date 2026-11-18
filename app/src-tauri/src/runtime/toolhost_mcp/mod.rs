//! Pre-P4 MCP transport and termination, independent of runtime conversations.
//!
//! Checked against the official MCP specifications on 2026-11-18:
//! - <https://modelcontextprotocol.io/specification/2025-11-25/basic/transports>
//! - <https://modelcontextprotocol.io/specification/2025-11-25/basic/lifecycle>
//! - <https://modelcontextprotocol.io/specification/2025-11-25/server/tools>
//! - <https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/streamable-http>
//! - <https://modelcontextprotocol.io/specification/2026-07-28/basic>
//! - <https://modelcontextprotocol.io/specification/2026-07-28/changelog>
//!
//! The upstream client deliberately negotiates 2025-11-25 (also accepting the two
//! earlier Streamable HTTP revisions), as P4 §1.3 requires. It sends the required
//! initialized notification, supports JSON and bounded SSE, and never replays a
//! call after an ambiguous transport failure. SSE reconnection is not implemented:
//! an incomplete response fails closed, without replaying a possible write.
//! The pure handler also serves the current 2026-07-28 revision, including discovery
//! and header/body checks. HTTP admission, capability binding and disconnect
//! cancellation remain the future proxy's responsibility. Only the gate decides
//! authorization; a notification never calls it.
//! Unlike the plan's server-dispatch sketch, modern ping is refused (removed in
//! 2026-07-28), discovery rejects unsupported revisions, required metadata errors
//! use HTTP 400, and modern clientInfo remains optional. Legacy ping is supported.
// Remove this allowance when P4 wires the module in.
#![allow(dead_code)]

pub(crate) mod client;
pub(crate) mod handler;
mod types;
mod wire;

pub(crate) use types::{ToolError, ToolName, ToolOutcome, ToolSpec};

#[cfg(test)]
mod client_tests;
#[cfg(test)]
mod handler_tests;
#[cfg(test)]
mod interop_tests;
#[cfg(test)]
mod test_support;
