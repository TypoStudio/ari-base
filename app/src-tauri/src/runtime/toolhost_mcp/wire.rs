use super::{types::protocol, ToolError};
use serde_json::Value;

pub(super) const LEGACY: [&str; 3] = ["2025-11-25", "2025-06-18", "2025-03-26"];
pub(super) const MODERN: &str = "2026-07-28";
pub(super) const VERSION_KEY: &str = "io.modelcontextprotocol/protocolVersion";
pub(super) const INFO_KEY: &str = "io.modelcontextprotocol/serverInfo";
pub(super) const MAX_BODY: usize = 1024 * 1024;

pub(super) fn valid_id(id: &Value) -> bool {
    id.is_string()
        || id
            .as_i64()
            .is_some_and(|n| (-9_007_199_254_740_991..=9_007_199_254_740_991).contains(&n))
        || id
            .as_f64()
            .is_some_and(|n| n.fract() == 0.0 && n.abs() <= 9_007_199_254_740_991.0)
}

/// A response is never interpreted as a request or as free-form tool text.
pub(super) fn response(value: Value, id: &Value) -> Result<Value, ToolError> {
    if !value.is_object()
        || value["jsonrpc"] != "2.0"
        || value.get("id") != Some(id)
        || value.get("method").is_some()
        || value.get("result").is_some() == value.get("error").is_some()
    {
        return Err(protocol("Invalid JSON-RPC response"));
    }
    if let Some(error) = value.get("error") {
        if !error.is_object() || error["code"].as_i64().is_none() || !error["message"].is_string() {
            return Err(protocol("Invalid JSON-RPC error"));
        }
    } else if !value["result"].is_object() {
        return Err(protocol("Invalid JSON-RPC result"));
    }
    Ok(value)
}

/// Incremental SSE framing, including CR, LF, CRLF and multiline data. The caller
/// counts ALL received bytes before feeding this parser, including ignored events.
#[derive(Default)]
pub(super) struct Sse {
    line: Vec<u8>,
    data: Vec<u8>,
    after_cr: bool,
    first_line: bool,
    started: bool,
}

impl Sse {
    pub(super) fn feed(&mut self, bytes: &[u8], id: &Value) -> Result<Option<Value>, ToolError> {
        for &byte in bytes {
            if self.after_cr && byte == b'\n' {
                self.after_cr = false;
                continue;
            }
            self.after_cr = byte == b'\r';
            if byte == b'\r' || byte == b'\n' {
                if let Some(value) = self.end_line(id)? {
                    return Ok(Some(value));
                }
            } else {
                self.line.push(byte);
            }
        }
        Ok(None)
    }

    fn end_line(&mut self, id: &Value) -> Result<Option<Value>, ToolError> {
        if !self.started {
            self.first_line = true;
            self.started = true;
        }
        let line = std::mem::take(&mut self.line);
        let mut line = std::str::from_utf8(&line).map_err(|_| protocol("Invalid SSE UTF-8"))?;
        if self.first_line {
            line = line.strip_prefix('\u{feff}').unwrap_or(line);
            self.first_line = false;
        }
        if line.is_empty() {
            if self.data.is_empty() {
                return Ok(None);
            }
            self.data.pop(); // Final newline added by the data field algorithm.
            let data = std::mem::take(&mut self.data);
            if data.is_empty() {
                return Ok(None); // Empty priming event is legal in 2025-11-25.
            }
            let value: Value =
                serde_json::from_slice(&data).map_err(|_| protocol("Invalid SSE JSON"))?;
            if !value.is_object() || value["jsonrpc"] != "2.0" {
                return Err(protocol("Invalid SSE message"));
            }
            if value.get("method").is_some() {
                if value.get("id").is_some() || !value["method"].is_string() {
                    return Err(protocol("Server requests are not supported"));
                }
                return Ok(None);
            }
            if value.get("id") == Some(id) {
                return response(value, id).map(Some);
            }
            return Ok(None);
        }
        let (field, value) = line.split_once(':').unwrap_or((line, ""));
        if field == "data" {
            self.data
                .extend_from_slice(value.strip_prefix(' ').unwrap_or(value).as_bytes());
            self.data.push(b'\n');
        }
        Ok(None)
    }
}
