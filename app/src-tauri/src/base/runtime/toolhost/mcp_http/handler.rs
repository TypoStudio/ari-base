use super::{
    wire::{valid_id, INFO_KEY, LEGACY, MAX_BODY, MODERN, VERSION_KEY},
    ToolOutcome, ToolSpec,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use futures::future::BoxFuture;
use serde_json::{json, Value};

/// Bound to ONE launch by the future proxy. No caller-supplied origin,
/// conversation, credential, permission decision or endpoint crosses this seam.
/// `call` must validate the list/schema/limits and await the ordinary permission
/// gate. Dropping its future must close its pending prompt at P4 integration.
pub(crate) trait LaunchGate: Send + Sync {
    fn list(&self) -> BoxFuture<'_, Vec<ToolSpec>>;
    fn call<'a>(&'a self, name: &'a str, arguments: Value) -> BoxFuture<'a, ToolOutcome>;
}

/// Only the three protocol metadata headers are admitted for comparison. They
/// are never forwarded to the gate or the upstream client.
#[derive(Default)]
pub(crate) struct ProtocolHeaders<'a> {
    pub version: Option<&'a str>,
    pub method: Option<&'a str>,
    pub name: Option<&'a str>,
}

#[derive(Debug)]
pub(crate) struct Reply {
    pub status: u16,
    /// None means HTTP 202 with no body. Errors without a readable id omit it.
    pub json: Option<Value>,
}

fn error(status: u16, id: Option<&Value>, code: i32, message: &str) -> Reply {
    let mut value = json!({"jsonrpc":"2.0", "error":{"code":code,"message":message}});
    if let Some(id) = id {
        value["id"] = id.clone();
    }
    Reply {
        status,
        json: Some(value),
    }
}

/// Convenience for the future proxy after its bounded body read. Pure protocol
/// logic: no listener, HTTP client, global state, filesystem or app context.
pub(crate) async fn handle_bytes(
    bytes: &[u8],
    headers: ProtocolHeaders<'_>,
    gate: &dyn LaunchGate,
) -> Reply {
    if bytes.len() > MAX_BODY {
        return error(413, None, -32600, "MCP request exceeds 1 MiB");
    }
    match serde_json::from_slice(bytes) {
        Ok(message) => handle(message, headers, gate).await,
        Err(_) => error(400, None, -32700, "Invalid JSON"),
    }
}

pub(crate) async fn handle(
    message: Value,
    headers: ProtocolHeaders<'_>,
    gate: &dyn LaunchGate,
) -> Reply {
    if !message.is_object()
        || message["jsonrpc"] != "2.0"
        || !message["method"].is_string()
        || message.get("result").is_some()
        || message.get("error").is_some()
    {
        return error(
            400,
            None,
            -32600,
            "Expected one JSON-RPC request or notification",
        );
    }
    let id = message.get("id");
    if id.is_some_and(|v| !valid_id(v)) {
        return error(400, None, -32600, "Invalid request id");
    }
    let params = message.get("params");
    if params.is_some_and(|p| !p.is_object()) {
        return error(
            if id.is_some() { 200 } else { 400 },
            id,
            -32602,
            "params must be an object",
        );
    }
    // JSON-RPC notifications never execute tools, even if called tools/call.
    let Some(id) = id else {
        return Reply {
            status: 202,
            json: None,
        };
    };
    let method = message["method"].as_str().unwrap();
    let empty = json!({});
    let params = params.unwrap_or(&empty);
    let asked = params.get("_meta").and_then(|m| m.get(VERSION_KEY));
    let modern = asked.is_some() || method == "server/discover" || headers.version == Some(MODERN);
    if modern {
        if headers.version.is_none() || headers.method != Some(method) {
            return error(
                400,
                Some(id),
                -32020,
                "Missing or mismatched protocol headers",
            );
        }
        let Some(version) = asked.and_then(Value::as_str) else {
            return error(400, Some(id), -32602, "Missing protocol version metadata");
        };
        if headers.version != Some(version) || headers.method != Some(method) {
            return error(
                400,
                Some(id),
                -32020,
                "Protocol headers do not match the message",
            );
        }
        let name = match method {
            "tools/call" | "prompts/get" => params.get("name"),
            "resources/read" => params.get("uri"),
            _ => None,
        };
        if matches!(method, "tools/call" | "prompts/get" | "resources/read")
            && (name.and_then(Value::as_str).is_none()
                || decoded_name(headers.name).as_deref() != name.and_then(Value::as_str))
        {
            return error(400, Some(id), -32020, "Mcp-Name does not match the message");
        }
        if version != MODERN {
            let mut reply = error(400, Some(id), -32022, "Unsupported protocol version");
            reply.json.as_mut().unwrap()["error"]["data"] = json!({"supported": [MODERN, LEGACY[0], LEGACY[1], LEGACY[2]], "requested": version});
            return reply;
        }
        let meta = &params["_meta"];
        let bad_info = meta
            .get("io.modelcontextprotocol/clientInfo")
            .is_some_and(|info| !info["name"].is_string() || !info["version"].is_string());
        if bad_info || !meta["io.modelcontextprotocol/clientCapabilities"].is_object() {
            return error(400, Some(id), -32602, "Invalid client metadata");
        }
    } else if headers.version.is_some_and(|v| !LEGACY.contains(&v)) {
        return error(400, Some(id), -32600, "Unsupported MCP-Protocol-Version");
    }

    let server_info = json!({"name":"ari-tool-host", "version":"1"});
    let capabilities = json!({"tools":{}});
    let invalid = |message| error(if modern { 400 } else { 200 }, Some(id), -32602, message);
    let mut result = match method {
        "initialize" if !modern => {
            let Some(version) = params["protocolVersion"].as_str() else {
                return invalid("Missing protocolVersion");
            };
            if !params["capabilities"].is_object()
                || !params["clientInfo"]["name"].is_string()
                || !params["clientInfo"]["version"].is_string()
            {
                return invalid("Invalid initialization parameters");
            }
            json!({"protocolVersion": if LEGACY.contains(&version) { version } else { LEGACY[0] },
                "capabilities":capabilities, "serverInfo":server_info})
        }
        "server/discover" if modern => {
            json!({"supportedVersions":[MODERN, LEGACY[0], LEGACY[1], LEGACY[2]], "capabilities":capabilities})
        }
        "ping" if !modern => json!({}),
        "tools/list" => {
            // The gate offers one bounded page (at most 64 tools). We never mint
            // cursors, so an incoming cursor cannot select a different launch.
            if params.get("cursor").is_some() {
                return invalid("No pagination cursor is available");
            }
            let tools: Vec<Value> = gate
                .list()
                .await
                .into_iter()
                .map(|tool| {
                    json!({
                        "name":tool.name.as_str(), "description":tool.description,
                        "inputSchema":tool.input_schema.raw(), "annotations":{"readOnlyHint":!tool.write}
                    })
                })
                .collect();
            json!({"tools":tools})
        }
        "tools/call" => {
            let Some(name) = params["name"].as_str() else {
                return invalid("Tool name must be a string");
            };
            // Tasks / MRTR are not advertised. Refuse rather than run a task as
            // an ordinary call, or trust a client-supplied permission response.
            if ["task", "inputResponses", "requestState"]
                .iter()
                .any(|k| params.get(k).is_some())
            {
                return invalid("Only direct tool calls are supported");
            }
            let arguments = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            if !arguments.is_object() {
                return invalid("Tool arguments must be an object");
            }
            let outcome = gate.call(name, arguments).await;
            // The text first, then each picture as MCP image content (base64, its media type
            // as its bytes say — the gate checked them).
            let mut content = vec![json!({"type":"text", "text":outcome.text})];
            content.extend(outcome.pictures.iter().map(|p| json!({"type":"image", "data":p.data, "mimeType":p.media_type})));
            json!({"content":content, "isError":!outcome.ok})
        }
        _ => {
            return error(
                if modern { 404 } else { 200 },
                Some(id),
                -32601,
                "Method not found",
            )
        }
    };
    if modern {
        result["resultType"] = json!("complete");
        result["_meta"] = json!({INFO_KEY:server_info});
        if method == "tools/list" || method == "server/discover" {
            result["ttlMs"] = json!(0);
            result["cacheScope"] = json!("private");
        }
    }
    Reply {
        status: 200,
        json: Some(json!({"jsonrpc":"2.0", "id":id, "result":result})),
    }
}

fn decoded_name(header: Option<&str>) -> Option<String> {
    let header = header?;
    if let Some(encoded) = header
        .strip_prefix("=?base64?")
        .and_then(|s| s.strip_suffix("?="))
    {
        String::from_utf8(STANDARD.decode(encoded).ok()?).ok()
    } else if header.trim() == header
        && header
            .bytes()
            .all(|b| b == b'\t' || (0x20..=0x7e).contains(&b))
    {
        Some(header.to_owned())
    } else {
        None
    }
}
