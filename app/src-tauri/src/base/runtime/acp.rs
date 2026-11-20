// Ported from desktop/src-tauri/src/acp.rs @ 1b877a8
// Agent Client Protocol — JSON-RPC 2.0 over the child's stdin/stdout, one object per line.
//
// Why this exists alongside the stream-json transport: every CLI invented its own
// non-interactive protocol, and only Claude Code's happens to accept turns on stdin. ACP is
// the cross-agent standard for the same job, and it additionally carries the one thing the
// print-mode protocols cannot express — the agent asking the client for permission before a
// sensitive tool call, which is a request the client answers.
//
// Flow (verified against gemini-cli 0.54.4):
//   → initialize            {protocolVersion, clientCapabilities}
//   ← result                {protocolVersion, agentInfo, agentCapabilities}
//   → session/new           {cwd, mcpServers}
//   ← result                {sessionId, modes, models}
//   → session/prompt        {sessionId, prompt:[{type:"text",text}]}
//   ← session/update        notifications: agent_message_chunk | agent_thought_chunk |
//                           tool_call | tool_call_update | available_commands_update
//   ← session/request_permission   request — the client must reply with the chosen option
//   ← result (of prompt)    {stopReason}
//
// This module is pure message construction and classification; the process, the store and
// the event plumbing all live in sessions.rs.

use serde_json::{json, Value};

/// Protocol version this client implements.
pub const PROTOCOL_VERSION: u32 = 1;

/// Request ids we originate. The agent numbers its own requests independently, so incoming
/// ids are never compared against these.
pub const ID_INITIALIZE: i64 = 1;
pub const ID_SESSION_NEW: i64 = 2;
pub const ID_AUTHENTICATE: i64 = 3;
/// Prompts and everything after are numbered from here upward.
pub const ID_PROMPT_BASE: i64 = 100;

/// ACP reserves -32000 for "authentication required" — the agent has not been signed in,
/// so no session can be created until `authenticate` succeeds. Agents attach their own
/// wording to it, which is worth surfacing but is not what identifies the condition.
pub const ERROR_AUTH_REQUIRED: i64 = -32000;

/// Picks the sign-in method the agent asked for. `method_id` must be one of the ids the
/// agent advertised in its initialize response.
pub fn authenticate(method_id: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": ID_AUTHENTICATE,
        "method": "authenticate",
        "params": { "methodId": method_id }
    })
}

pub fn initialize() -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": ID_INITIALIZE,
        "method": "initialize",
        "params": {
            "protocolVersion": PROTOCOL_VERSION,
            // Declared false because this client does not serve fs/* or terminal/* calls
            // back to the agent. Agents fall back to their own file and shell tools, which
            // is what the permission prompts above cover.
            "clientCapabilities": {
                "fs": { "readTextFile": false, "writeTextFile": false },
                "terminal": false
            }
        }
    })
}

pub fn session_new(cwd: &str, mcp_servers: Vec<Value>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": ID_SESSION_NEW,
        "method": "session/new",
        "params": { "cwd": cwd, "mcpServers": mcp_servers }
    })
}

/// Reattaches to a conversation the agent stored earlier. Only valid when the agent
/// advertised `loadSession`; callers check that before using it.
pub fn session_load(session_id: &str, cwd: &str, mcp_servers: Vec<Value>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": ID_SESSION_NEW,
        "method": "session/load",
        "params": { "sessionId": session_id, "cwd": cwd, "mcpServers": mcp_servers }
    })
}

pub fn session_prompt(id: i64, session_id: &str, text: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "session/prompt",
        "params": {
            "sessionId": session_id,
            "prompt": [{ "type": "text", "text": text }]
        }
    })
}

/// Aborts the running turn. The session stays usable for the next prompt.
pub fn session_cancel(session_id: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "session/cancel",
        "params": { "sessionId": session_id }
    })
}

/// Switches the session's permission mode. ACP carries this as a first-class call, so it
/// takes effect immediately — no restart, unlike the launch-flag protocols.
pub fn set_mode(id: i64, session_id: &str, mode_id: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "session/set_mode",
        "params": { "sessionId": session_id, "modeId": mode_id }
    })
}

/// Answer to `session/request_permission`, echoing the agent's own request id.
pub fn permission_response(request_id: &Value, option_id: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": request_id,
        "result": { "outcome": { "outcome": "selected", "optionId": option_id } }
    })
}

/// The answer to `session/request_permission` that picks nothing: the prompt was refused and no
/// reject option was offered to name.
pub fn permission_cancelled(request_id: &Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": request_id,
        "result": { "outcome": { "outcome": "cancelled" } }
    })
}

/// Refusal for agent→client calls this client does not implement (fs/*, terminal/*).
/// Declaring the capabilities false should prevent these, but a stray call must still be
/// answered or the agent waits forever.
pub fn method_not_found(request_id: &Value, method: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": request_id,
        "error": { "code": -32601, "message": format!("method not supported by client: {method}") }
    })
}

/// What a decoded incoming line means to the session driver.
pub enum Incoming {
    /// Reply to `initialize`, carrying the sign-in methods the agent offers. They are only
    /// needed once authentication turns out to be required, so they are kept until then.
    Initialized { auth_methods: Vec<Value> },
    /// Reply to `session/new` or `session/load`: the agent-side session id, plus the
    /// permission modes this agent offers. The modes are named by the agent itself, so they
    /// cannot be hardcoded on our side.
    SessionReady { session_id: String, modes: Vec<Value> },
    /// A `session/update` notification, passed through for normalization in the UI.
    Update { update: Value },
    /// The agent is asking whether a tool call may proceed.
    PermissionRequest { request_id: Value, params: Value },
    /// Some other agent→client request that must still be answered.
    UnsupportedRequest { request_id: Value, method: String },
    /// A prompt finished — the session is ready for the next one.
    TurnEnded,
    /// The agent refused to open a session because it is not signed in.
    AuthRequired { message: String },
    /// `authenticate` succeeded; opening a session can be retried.
    Authenticated,
    /// An error reply to one of our requests. `fatal` marks the ones that leave the session
    /// with nothing to talk to — a rejected handshake means no session was ever created, so
    /// the driver must stop reporting it as ready.
    Failed { message: String, fatal: bool },
    /// Nothing the driver needs to act on.
    Ignored,
}

/// Classifies one decoded JSON-RPC line.
pub fn classify(v: &Value) -> Incoming {
    // agent → client request: has both a method and an id.
    if let (Some(method), Some(id)) = (v.get("method").and_then(|m| m.as_str()), v.get("id")) {
        return match method {
            "session/request_permission" => Incoming::PermissionRequest {
                request_id: id.clone(),
                params: v.get("params").cloned().unwrap_or(Value::Null),
            },
            other => Incoming::UnsupportedRequest {
                request_id: id.clone(),
                method: other.to_string(),
            },
        };
    }

    // agent → client notification: method without id.
    if let Some(method) = v.get("method").and_then(|m| m.as_str()) {
        if method == "session/update" {
            if let Some(update) = v.get("params").and_then(|p| p.get("update")) {
                return Incoming::Update { update: update.clone() };
            }
        }
        return Incoming::Ignored;
    }

    // Replies to our own requests.
    if let Some(err) = v.get("error") {
        let message = err
            .get("message")
            .and_then(|m| m.as_str())
            .unwrap_or("unknown error")
            .to_string();
        // Not signed in is a distinct outcome from a broken session: it is recoverable by
        // authenticating, so the driver must offer that rather than report a dead session.
        if err.get("code").and_then(|c| c.as_i64()) == Some(ERROR_AUTH_REQUIRED) {
            return Incoming::AuthRequired { message };
        }
        // Only the handshake is fatal: a prompt that errors leaves the session usable for
        // the next turn, but a refused initialize or session/new does not.
        let fatal = matches!(
            v.get("id").and_then(|i| i.as_i64()),
            Some(ID_INITIALIZE) | Some(ID_SESSION_NEW)
        );
        return Incoming::Failed { message, fatal };
    }
    let Some(result) = v.get("result") else {
        return Incoming::Ignored;
    };
    match v.get("id").and_then(|i| i.as_i64()) {
        Some(ID_INITIALIZE) => Incoming::Initialized {
            auth_methods: result
                .get("authMethods")
                .and_then(|m| m.as_array())
                .cloned()
                .unwrap_or_default(),
        },
        Some(ID_AUTHENTICATE) => Incoming::Authenticated,
        Some(ID_SESSION_NEW) => Incoming::SessionReady {
            // session/load returns no id — the one we passed in stays valid.
            session_id: result
                .get("sessionId")
                .and_then(|s| s.as_str())
                .unwrap_or_default()
                .to_string(),
            modes: result
                .get("modes")
                .and_then(|m| m.get("availableModes"))
                .and_then(|a| a.as_array())
                .cloned()
                .unwrap_or_default(),
        },
        Some(id) if id >= ID_PROMPT_BASE => Incoming::TurnEnded,
        _ => Incoming::Ignored,
    }
}
