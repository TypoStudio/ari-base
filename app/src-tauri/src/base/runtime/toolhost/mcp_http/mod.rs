//! The tool host's first implementation (plan P4 §1.3) and the MCP termination the proxy serves
//! from the gate (§1.6): `client::McpHttpHost`, fixed on `{origin}/api/mcp`, and `handler`, a pure
//! request handler bound to one launch's gate. Built ahead of P4 (`toolhost_mcp`), moved here by
//! lane S with one vocabulary (`toolhost::types`); a listing is a [`ListedTool`] until
//! [`ListedTool::admit`] makes it a `ToolSpec`. Lane H wires both in.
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

// The client is the optional modules': the `standalone` module's server, and with the `servers` module
// the servers the app's feature trusts (T3, `shell::server_trust`). A build with neither has no MCP
// client at all. The handler is the proxy's and stays.
#[cfg(any(feature = "standalone", feature = "servers"))]
pub(crate) mod client;
pub(crate) mod handler;
mod types;
mod wire;

pub(crate) use super::types::{ToolError, ToolOutcome, ToolSpec};
#[cfg(any(feature = "standalone", feature = "servers"))]
pub(crate) use super::types::ToolName;
#[cfg(any(feature = "standalone", feature = "servers"))]
pub(crate) use client::TokenSource;
#[cfg(any(feature = "standalone", feature = "servers"))]
pub(crate) use types::ListedTool;

/// The host for the server at `origin`, under `tokens`: an MCP client fixed on `{origin}/api/mcp`
/// (plan §1.3). `Err` for anything but a bare `http(s)` origin.
#[cfg(any(feature = "standalone", feature = "servers"))]
pub(crate) fn host(
    origin: &str,
    tokens: std::sync::Arc<dyn TokenSource>,
) -> Result<std::sync::Arc<dyn super::ToolHost>, ToolError> {
    Ok(std::sync::Arc::new(client::McpHttpHost::new(origin, tokens)?))
}

#[cfg(all(test, any(feature = "standalone", feature = "servers")))]
mod client_tests;
#[cfg(test)]
mod handler_tests;
#[cfg(test)]
mod interop_tests;
#[cfg(test)]
mod test_support;
