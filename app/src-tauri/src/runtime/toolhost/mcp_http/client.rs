use super::{
    types::{bounded_text, protocol},
    wire::{self, Sse, LEGACY, MAX_BODY},
    ListedTool, ToolError, ToolName, ToolOutcome, ToolSpec,
};
use crate::runtime::toolhost::{limits, GateToken, ToolCaller, ToolHost};
use futures::future::BoxFuture;
use reqwest::{header, redirect::Policy, Client};
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};
use tokio::sync::Mutex;
use url::Url;

/// Where a host's credential comes from: a newly obtained `aud: mcp` token for every request, or
/// `Unavailable` once the server is gone. The standalone's supervisor is the app's one source
/// (`standalone::tool_host_for`); `Upstream::Account` (T3) would be another.
pub(crate) trait TokenSource: Send + Sync {
    fn token(&self) -> BoxFuture<'_, Result<String, ToolError>>;
}

#[derive(Clone, Default)]
struct Session {
    ready: bool,
    id: Option<String>,
    version: String,
    generation: u64,
}

/// The MCP client behind the first [`ToolHost`]. The endpoint and the credential source are
/// app-owned constructor arguments, never tool arguments.
pub(crate) struct McpHttpHost {
    endpoint: Url,
    http: Client,
    tokens: Arc<dyn TokenSource>,
    session: Mutex<Session>,
}

enum Exchange {
    Reply(Value, Option<String>),
    Accepted,
    Expired,
}

impl McpHttpHost {
    pub(super) fn new(origin: &str, tokens: Arc<dyn TokenSource>) -> Result<Self, ToolError> {
        let mut endpoint = Url::parse(origin).map_err(|_| protocol("Invalid tool origin"))?;
        if !matches!(endpoint.scheme(), "http" | "https")
            || endpoint.host_str().is_none()
            || !endpoint.username().is_empty()
            || endpoint.password().is_some()
            || endpoint.path() != "/"
            || endpoint.query().is_some()
            || endpoint.fragment().is_some()
        {
            return Err(protocol(
                "Expected an HTTP origin without credentials or a path",
            ));
        }
        endpoint.set_path("/api/mcp");
        let http = crate::http::builder()
            .redirect(Policy::none())
            .no_proxy()
            .connect_timeout(Duration::from_secs(15))
            .build()
            .map_err(|_| ToolError::Unavailable)?;
        Ok(Self {
            endpoint,
            http,
            tokens,
            session: Mutex::new(Session::default()),
        })
    }

    pub(super) async fn list(&self) -> Result<Vec<ListedTool>, ToolError> {
        tokio::time::timeout(Duration::from_secs(60), async {
            let mut tools = Vec::new();
            let mut cursor = None;
            let mut seen_cursors = Vec::new();
            let mut seen_names = std::collections::HashSet::new();
            for _ in 0..4 {
                let params = cursor
                    .as_ref()
                    .map_or_else(|| json!({}), |c| json!({"cursor": c}));
                let reply = self.request("tools/list", params).await?;
                let result = rpc_result(reply)?;
                let entries = result["tools"]
                    .as_array()
                    .ok_or_else(|| protocol("Missing tool list"))?;
                for entry in entries {
                    if let Some(spec) = project_tool(entry) {
                        if !seen_names.insert(spec.name.as_str().to_owned()) {
                            return Err(protocol("Duplicate tool name"));
                        }
                        tools.push(spec);
                    }
                }
                cursor = match result.get("nextCursor") {
                    None => return Ok(tools),
                    Some(Value::String(c)) => Some(c.clone()),
                    _ => return Err(protocol("Invalid pagination cursor")),
                };
                if seen_cursors.contains(&cursor) {
                    return Err(protocol("Repeated pagination cursor"));
                }
                seen_cursors.push(cursor.clone());
            }
            Err(protocol("Tool list exceeds four pages"))
        })
        .await
        .map_err(|_| ToolError::Timeout)?
    }

    /// P4's gate supplies this app-owned timeout; no server field may set it.
    pub(super) async fn call(
        &self,
        name: &ToolName,
        args: Value,
        timeout: Duration,
    ) -> Result<ToolOutcome, ToolError> {
        tokio::time::timeout(timeout, async {
            let reply = self
                .request(
                    "tools/call",
                    json!({"name": name.as_str(), "arguments": args}),
                )
                .await?;
            if let Some(error) = reply.get("error") {
                if error["code"] == -32602 {
                    return Ok(ToolOutcome {
                        ok: false,
                        text: bounded_text(
                            error["message"].as_str().unwrap_or("Invalid tool call"),
                            1600,
                        )
                        .chars()
                        .take(400)
                        .collect(),
                        truncated: false,
                    });
                }
            }
            project_outcome(rpc_result(reply)?)
        })
        .await
        .map_err(|_| ToolError::Timeout)?
    }

    async fn initialized(&self) -> Result<Session, ToolError> {
        let mut state = self.session.lock().await;
        if state.ready {
            return Ok(state.clone());
        }
        let request = json!({"jsonrpc":"2.0", "id":uuid::Uuid::new_v4().to_string(), "method":"initialize",
            "params":{"protocolVersion":LEGACY[0], "capabilities":{},
                "clientInfo":{"name":"ari-tool-host", "version":"1"}}});
        let Exchange::Reply(reply, session_id) = self.exchange(&request, None, None).await? else {
            return Err(protocol("Initialization did not return a result"));
        };
        let result = rpc_result(reply)?;
        let version = result["protocolVersion"]
            .as_str()
            .filter(|v| LEGACY.contains(v))
            .ok_or_else(|| protocol("Unsupported negotiated MCP version"))?;
        if !result["capabilities"]["tools"].is_object()
            || !result["serverInfo"]["name"].is_string()
            || !result["serverInfo"]["version"].is_string()
        {
            return Err(protocol(
                "Invalid initialization capabilities or server information",
            ));
        }
        let notice = json!({"jsonrpc":"2.0", "method":"notifications/initialized"});
        if !matches!(
            self.exchange(&notice, session_id.as_deref(), Some(version))
                .await?,
            Exchange::Accepted
        ) {
            return Err(protocol("Initialized notification was not accepted"));
        }
        *state = Session {
            ready: true,
            id: session_id,
            version: version.to_owned(),
            generation: state.generation + 1,
        };
        Ok(state.clone())
    }

    async fn request(&self, method: &str, params: Value) -> Result<Value, ToolError> {
        // A 404 with a session id means the request was refused before execution.
        // No retry for timeouts, disconnects, other statuses, or stateless 404s.
        for attempt in 0..2 {
            let session = self.initialized().await?;
            let request = json!({"jsonrpc":"2.0", "id":uuid::Uuid::new_v4().to_string(), "method":method, "params":params});
            match self
                .exchange(&request, session.id.as_deref(), Some(&session.version))
                .await?
            {
                Exchange::Reply(reply, _) => return Ok(reply),
                Exchange::Expired => {
                    let mut state = self.session.lock().await;
                    if state.generation == session.generation {
                        state.ready = false;
                        state.id = None;
                    }
                    if attempt == 1 {
                        return Err(protocol("MCP session expired after reinitialization"));
                    }
                }
                Exchange::Accepted => return Err(protocol("Request has no response")),
            }
        }
        Err(protocol("MCP session unavailable"))
    }

    async fn exchange(
        &self,
        request: &Value,
        session: Option<&str>,
        version: Option<&str>,
    ) -> Result<Exchange, ToolError> {
        let token = self.tokens.token().await?;
        if token.is_empty() {
            return Err(ToolError::Unavailable);
        }
        let mut authorization = header::HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|_| protocol("Invalid bearer token"))?;
        authorization.set_sensitive(true);
        let mut builder = self
            .http
            .post(self.endpoint.clone())
            .header(header::AUTHORIZATION, authorization)
            .header(header::ACCEPT, "application/json, text/event-stream")
            .json(request);
        if let Some(id) = session {
            let mut id =
                header::HeaderValue::from_str(id).map_err(|_| protocol("Invalid session id"))?;
            id.set_sensitive(true);
            builder = builder.header("Mcp-Session-Id", id);
        }
        if let Some(version) = version {
            builder = builder.header("MCP-Protocol-Version", version);
        }
        let mut reply = builder.send().await.map_err(http_error)?;
        let status = reply.status();
        if status.as_u16() == 404 && session.is_some() {
            return Ok(Exchange::Expired);
        }
        if status.is_redirection() {
            return Err(protocol("Tool endpoint redirected"));
        }
        if status.as_u16() == 401 || status.as_u16() == 403 {
            return Err(ToolError::Unavailable);
        }
        if !status.is_success() {
            return Err(protocol("Tool endpoint returned an HTTP error"));
        }
        let id = request.get("id");
        if id.is_none() && status.as_u16() != 202 {
            return Err(protocol("Notification requires HTTP 202"));
        }
        if id.is_some() && status.as_u16() != 200 {
            return Err(protocol("Request requires HTTP 200"));
        }
        if reply.content_length().is_some_and(|n| n > MAX_BODY as u64) {
            return Err(ToolError::TooLarge);
        }
        let session_id = reply
            .headers()
            .get("Mcp-Session-Id")
            .map(|v| {
                let text = v.to_str().map_err(|_| protocol("Invalid session id"))?;
                if text.is_empty() || !text.bytes().all(|b| (0x21..=0x7e).contains(&b)) {
                    return Err(protocol("Invalid session id"));
                }
                Ok(text.to_owned())
            })
            .transpose()?;
        let content_type = reply
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let sse = content_type == "text/event-stream";
        if id.is_some() && !sse && content_type != "application/json" {
            return Err(protocol("Unsupported MCP response content type"));
        }
        let mut received = 0usize;
        let mut json_body = Vec::new();
        let mut stream = Sse::default();
        while let Some(chunk) = reply.chunk().await.map_err(http_error)? {
            received = received
                .checked_add(chunk.len())
                .ok_or(ToolError::TooLarge)?;
            if received > MAX_BODY {
                return Err(ToolError::TooLarge);
            }
            if let Some(id) = id.filter(|_| sse) {
                if let Some(value) = stream.feed(&chunk, id)? {
                    return Ok(Exchange::Reply(value, session_id));
                }
            } else {
                json_body.extend_from_slice(&chunk);
            }
        }
        match id {
            None if received == 0 => Ok(Exchange::Accepted),
            None => Err(protocol("Notification response must be empty")),
            Some(_) if sse => Err(protocol("SSE ended before the matching response")),
            Some(id) => {
                let value = serde_json::from_slice(&json_body)
                    .map_err(|_| protocol("Invalid response JSON"))?;
                Ok(Exchange::Reply(wire::response(value, id)?, session_id))
            }
        }
    }
}

/// The trait the gate calls (plan §1.2–1.3). A listing is admitted here, entry by entry: a tool
/// whose name, description or schema is outside the limits is absent, with one log line, and is
/// never offered unvalidated.
impl ToolHost for McpHttpHost {
    fn list<'a>(&'a self, _caller: &'a ToolCaller<'a>) -> BoxFuture<'a, Result<Vec<ToolSpec>, ToolError>> {
        Box::pin(async move {
            let listed = McpHttpHost::list(self).await?;
            let mut offered = Vec::new();
            for tool in &listed {
                match tool.admit() {
                    Ok(spec) => offered.push(spec),
                    Err(why) => eprintln!("[relay] tool {} not offered: {why:?}", tool.name.as_str()),
                }
            }
            offered.truncate(limits::TOOLS_OFFERED);
            Ok(offered)
        })
    }

    fn call<'a>(
        &'a self,
        _gate: &'a GateToken,
        _caller: &'a ToolCaller<'a>,
        name: &'a ToolName,
        args: Value,
    ) -> BoxFuture<'a, Result<ToolOutcome, ToolError>> {
        // The gate races its own per-tool timeout as well; this one bounds the request itself.
        Box::pin(McpHttpHost::call(self, name, args, limits::TOOL_TIMEOUT))
    }
}

fn http_error(error: reqwest::Error) -> ToolError {
    // Never expose reqwest's URL, headers, server body or token in diagnostics.
    if error.is_timeout() {
        ToolError::Timeout
    } else {
        ToolError::Unavailable
    }
}

fn rpc_result(reply: Value) -> Result<Value, ToolError> {
    if reply.get("error").is_some() {
        return Err(protocol("MCP returned a protocol error"));
    }
    Ok(reply["result"].clone())
}

pub(super) fn project_tool(entry: &Value) -> Option<ListedTool> {
    let name = ToolName::parse(entry["name"].as_str()?)?;
    let schema = entry.get("inputSchema")?.as_object()?;
    Some(ListedTool {
        name,
        description: bounded_text(entry["description"].as_str().unwrap_or(""), 2048),
        input_schema: Value::Object(schema.clone()),
        write: entry["annotations"]["readOnlyHint"] != true,
        timeout: Duration::from_secs(60),
    })
}

pub(super) fn project_outcome(result: Value) -> Result<ToolOutcome, ToolError> {
    if result.get("isError").is_some_and(|v| !v.is_boolean()) {
        return Err(protocol("Invalid tool error flag"));
    }
    let content = result["content"]
        .as_array()
        .ok_or_else(|| protocol("Missing tool content"))?;
    let mut text = Vec::new();
    for item in content {
        let kind = item["type"]
            .as_str()
            .ok_or_else(|| protocol("Invalid tool content"))?;
        text.push(if kind == "text" {
            item["text"]
                .as_str()
                .ok_or_else(|| protocol("Invalid tool text"))?
        } else {
            "[Non-text tool content omitted]"
        });
    }
    Ok(ToolOutcome {
        ok: result["isError"] != true,
        text: text.join("\n"),
        truncated: false,
    })
}
