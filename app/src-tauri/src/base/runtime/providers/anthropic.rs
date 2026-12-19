//! Anthropic Messages API, streamed. Checked 2026-11-18 against `platform.claude.com/docs/en/`
//! `build-with-claude/streaming`, `agents-and-tools/tool-use/define-tools`,
//! `agents-and-tools/tool-use/handle-tool-calls`, `api/messages`, `api/versioning`,
//! `api/migration-2026-10-21` and `build-with-claude/refusals-and-fallback`.
//!
//! - Request: `POST {base}/v1/messages`, headers `x-api-key` and `anthropic-version`
//!   ([`VERSION`]), body `{ model, max_tokens, stream: true, system?, messages, tools?,
//!   tool_choice? }`. No `temperature` / `top_p` / `top_k` — under `2026-10-21` each is a 400 —
//!   and no `thinking`: a thinking block would have to go back unmodified beside its `tool_use`.
//! - Tools: `{ name, description, input_schema }`.
//! - Stream: `message_start` (usage), per block `content_block_start` / `_delta` / `_stop`,
//!   `message_delta` (stop reason, cumulative usage), `message_stop`; `ping` anywhere; `error`
//!   mid-stream. The `data` carries the event's `type`, which is what is read; event types the
//!   docs say may be added later are skipped. A `tool_use` block's input arrives as
//!   `input_json_delta.partial_json` fragments split anywhere and is parsed at its
//!   `content_block_stop`; with no fragments it is the block's own `input` (`{}`).
//! - Results: one `user` message holding only `tool_result` blocks `{ tool_use_id, content,
//!   is_error? }`, all of a step together, directly after the assistant message with the calls.
//! - `tool_choice` is sent only as `{ type: "none" }`, for the closing request. `any` and `tool`
//!   are a 400 on the current models.
//! - Ids: a `tool_use` id must be `^[a-zA-Z0-9_-]+$`; a stored id with `.` or `:` is written as a
//!   digest of itself on both the call and its result.
//!
//! Where this differs from the plan: the version is `2026-10-21` rather than today's
//! `2023-06-01` — the migration page lists no change to the stream's event shapes, and the
//! three things it refuses are never sent. A base URL already ending in `/v1` (which
//! `runners::vet` accepts for the preset) does not get a second `/v1`. A reply whose
//! `stop_reason` is `refusal` has its calls dropped: the refusals page says output before a
//! refusal is incomplete. A request offering no tools whose history has calls declares the
//! names those calls used, with an open object schema, under `tool_choice: none` — the plan
//! does not cover that case, and the API has been known to refuse `tool_use` blocks in a request
//! that declares no tools (not re-checked in the current docs). A `tool_use` block that is never
//! stopped fails the turn rather than being dropped.

use std::collections::BTreeMap;

use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use super::framing::Sse;
use super::{
    echoable_id, mint_id, vendor_message, Delta, Message, ModelError, ModelReply, ModelRequest, RawArguments, StreamDecoder,
    Stop, ToolCall, ToolChoice, Usage,
};

/// The `anthropic-version` header.
pub(crate) const VERSION: &str = "2026-10-21";

pub(super) fn body(req: &ModelRequest) -> Value {
    let mut body = json!({
        "model": req.model,
        "max_tokens": req.max_output_tokens,
        "stream": true,
        "messages": messages(req),
    });
    if let Some(system) = req.system.as_deref().filter(|s| !s.is_empty()) {
        body["system"] = json!(system);
    }
    if !req.tools.is_empty() {
        body["tools"] = req
            .tools
            .iter()
            .map(|t| json!({ "name": t.name.as_str(), "description": t.description, "input_schema": t.input_schema.raw() }))
            .collect();
        if req.choice == ToolChoice::None {
            body["tool_choice"] = json!({ "type": "none" });
        }
    } else {
        // No tools now (the host went away, or the model lost them), but the history has calls:
        // the names it used are declared with an open object schema and forbidden, so the
        // request stays one the API takes with `tool_use` blocks in it and nothing can be called.
        let mut names: Vec<&str> = Vec::new();
        for m in &req.messages {
            if let Message::Assistant { calls, .. } = m {
                for c in calls {
                    if plain(&c.name, 128) && !names.contains(&c.name.as_str()) {
                        names.push(&c.name);
                    }
                }
            }
        }
        if !names.is_empty() {
            body["tools"] = names.iter().map(|n| json!({ "name": n, "input_schema": { "type": "object" } })).collect();
            body["tool_choice"] = json!({ "type": "none" });
        }
    }
    body
}

/// `^[A-Za-z0-9_-]{1,max}$` — Anthropic's rule for a tool name and (without the length) for a
/// `tool_use` id.
fn plain(s: &str, max: usize) -> bool {
    (1..=max).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// The id written for a call and its result. An id that passed [`echoable_id`] may still hold
/// `.` or `:`, which Anthropic refuses; such an id (from a history another dialect wrote) is
/// replaced by a digest of itself, the same on the call and on its result.
fn wire_id(id: &str) -> String {
    if plain(id, usize::MAX) {
        return id.to_owned();
    }
    let digest = Sha256::digest(id.as_bytes());
    format!("call_{}", digest[..16].iter().map(|b| format!("{b:02x}")).collect::<String>())
}

/// The request's messages, the turn's pictures as image blocks ahead of its prompt's text, and the
/// newest step's tool pictures as image blocks inside their `tool_result`s, after the text.
fn messages(req: &ModelRequest) -> Vec<Value> {
    let with_pictures = super::picture_message(&req.messages).filter(|_| !req.pictures.is_empty());
    let with_result_pictures = super::result_picture_message(&req.messages).filter(|_| !req.result_pictures.is_empty());
    req.messages
        .iter()
        .enumerate()
        .filter_map(|(i, m)| match m {
            Message::User(text) if Some(i) == with_pictures => {
                let mut content: Vec<Value> = req.pictures.iter().map(|p| p.anthropic_block()).collect();
                content.push(json!({ "type": "text", "text": text }));
                Some(json!({ "role": "user", "content": content }))
            }
            Message::ToolResults(_) if Some(i) == with_result_pictures => {
                let mut message = message(m)?;
                for block in message["content"].as_array_mut().into_iter().flatten() {
                    let id = block["tool_use_id"].as_str().unwrap_or_default().to_string();
                    let pictures: Vec<Value> = req
                        .result_pictures
                        .iter()
                        .filter(|p| wire_id(&p.call_id) == id)
                        .map(|p| p.picture.anthropic_block())
                        .collect();
                    if pictures.is_empty() {
                        continue;
                    }
                    let mut content = match block.get("content").and_then(Value::as_str) {
                        Some(text) => vec![json!({ "type": "text", "text": text })],
                        None => Vec::new(),
                    };
                    content.extend(pictures);
                    block["content"] = Value::Array(content);
                }
                Some(message)
            }
            m => message(m),
        })
        .collect()
}

/// One history entry as an Anthropic message; `None` for an assistant message with neither
/// text nor calls (an empty text block is a 400) and for an empty result list.
fn message(m: &Message) -> Option<Value> {
    match m {
        Message::User(text) => Some(json!({ "role": "user", "content": [{ "type": "text", "text": text }] })),
        Message::Assistant { text, calls } => {
            let mut content: Vec<Value> = Vec::new();
            if !text.is_empty() {
                content.push(json!({ "type": "text", "text": text }));
            }
            content.extend(calls.iter().map(|c| {
                json!({ "type": "tool_use", "id": wire_id(&c.id), "name": c.name, "input": c.arguments.object_or_empty() })
            }));
            (!content.is_empty()).then(|| json!({ "role": "assistant", "content": content }))
        }
        Message::ToolResults(results) => {
            let content: Vec<Value> = results
                .iter()
                .map(|r| {
                    let mut block = json!({ "type": "tool_result", "tool_use_id": wire_id(&r.call_id) });
                    if !r.text.is_empty() {
                        block["content"] = json!(r.text);
                    }
                    if r.is_error {
                        block["is_error"] = json!(true);
                    }
                    block
                })
                .collect();
            (!content.is_empty()).then(|| json!({ "role": "user", "content": content }))
        }
    }
}

enum Block {
    Text,
    Tool { id: String, name: String, json: String, initial: Map<String, Value> },
    Other,
}

#[derive(Default)]
pub(crate) struct Decoder {
    sse: Sse,
    started: bool,
    ended: bool,
    blocks: BTreeMap<u64, Block>,
    text: String,
    calls: Vec<ToolCall>,
    stop: Option<String>,
    usage: Usage,
}

fn framing(what: &str) -> ModelError {
    ModelError::Framing(format!("anthropic stream: {what}"))
}

fn read_usage(usage: &mut Usage, v: &Value) {
    let field = |name: &str| v.get(name).and_then(Value::as_u64);
    if let Some(n) = field("input_tokens") {
        usage.input = n;
    }
    if let Some(n) = field("output_tokens") {
        usage.output = n;
    }
    if let Some(n) = field("cache_read_input_tokens") {
        usage.cache_read = n;
    }
    if let Some(n) = field("cache_creation_input_tokens") {
        usage.cache_write = n;
    }
}

impl Decoder {
    fn event(&mut self, data: &str, out: &mut Vec<Delta>) -> Result<(), ModelError> {
        let v: Value = serde_json::from_str(data).map_err(|_| framing("an event is not JSON"))?;
        let kind = v.get("type").and_then(Value::as_str).unwrap_or_default();
        if kind == "error" {
            let error = &v["error"];
            let message = error["message"].as_str().or(error["type"].as_str()).unwrap_or("error");
            return Err(vendor_message(message));
        }
        if self.ended || kind == "ping" {
            return Ok(());
        }
        if kind == "message_start" {
            self.started = true;
            read_usage(&mut self.usage, &v["message"]["usage"]);
            return Ok(());
        }
        let known = ["content_block_start", "content_block_delta", "content_block_stop", "message_delta", "message_stop"];
        if !known.contains(&kind) {
            return Ok(());
        }
        if !self.started {
            return Err(framing("an event before message_start"));
        }
        let index = || v.get("index").and_then(Value::as_u64).ok_or_else(|| framing("a block event without an index"));
        match kind {
            "content_block_start" => {
                let index = index()?;
                let block = &v["content_block"];
                let started = match block["type"].as_str() {
                    Some("text") => {
                        let text = block["text"].as_str().unwrap_or_default();
                        self.text(text, out);
                        Block::Text
                    }
                    Some("tool_use") => Block::Tool {
                        id: block["id"].as_str().ok_or_else(|| framing("a tool_use block without an id"))?.to_owned(),
                        name: block["name"].as_str().ok_or_else(|| framing("a tool_use block without a name"))?.to_owned(),
                        json: String::new(),
                        initial: block["input"].as_object().cloned().unwrap_or_default(),
                    },
                    _ => Block::Other,
                };
                if self.blocks.insert(index, started).is_some() {
                    return Err(framing("a block started twice"));
                }
            }
            "content_block_delta" => {
                let delta = &v["delta"];
                let piece = |field: &str| delta[field].as_str().unwrap_or_default();
                match (self.blocks.get_mut(&index()?), delta["type"].as_str()) {
                    (None, _) => return Err(framing("a delta for a block that is not open")),
                    (Some(Block::Text), Some("text_delta")) => {
                        let text = piece("text").to_owned();
                        self.text(&text, out);
                    }
                    (Some(Block::Tool { json, .. }), Some("input_json_delta")) => json.push_str(piece("partial_json")),
                    (Some(_), Some("text_delta" | "input_json_delta")) => return Err(framing("a delta of the wrong kind")),
                    (Some(_), _) => {}
                }
            }
            "content_block_stop" => match self.blocks.remove(&index()?) {
                None => return Err(framing("a stop for a block that is not open")),
                Some(Block::Tool { id, name, json, initial }) => {
                    let arguments = if json.trim().is_empty() {
                        RawArguments::Object(initial)
                    } else {
                        match serde_json::from_str::<Value>(&json) {
                            Ok(Value::Object(map)) => RawArguments::Object(map),
                            _ => RawArguments::Text(json),
                        }
                    };
                    let id = if echoable_id(&id) { id } else { mint_id() };
                    self.calls.push(ToolCall { id, name, arguments });
                }
                Some(_) => {}
            },
            "message_delta" => {
                if let Some(reason) = v["delta"]["stop_reason"].as_str() {
                    self.stop = Some(reason.to_owned());
                }
                read_usage(&mut self.usage, &v["usage"]);
            }
            _ => self.ended = true, // message_stop
        }
        Ok(())
    }

    fn text(&mut self, text: &str, out: &mut Vec<Delta>) {
        if !text.is_empty() {
            self.text.push_str(text);
            out.push(Delta::Text(text.to_owned()));
        }
    }
}

impl StreamDecoder for Decoder {
    fn push(&mut self, bytes: &[u8]) -> Result<Vec<Delta>, ModelError> {
        let mut out = Vec::new();
        for event in self.sse.push(bytes)? {
            self.event(&event.data, &mut out)?;
        }
        Ok(out)
    }

    fn finish(mut self: Box<Self>, out: &mut Vec<Delta>) -> Result<ModelReply, ModelError> {
        for event in self.sse.finish()? {
            self.event(&event.data, out)?;
        }
        if !self.ended {
            return Err(ModelError::Incomplete);
        }
        if self.blocks.values().any(|b| matches!(b, Block::Tool { .. })) {
            return Err(framing("a tool_use block was never stopped"));
        }
        let stop = match self.stop.as_deref() {
            Some("end_turn" | "stop_sequence") => Stop::Done,
            Some("tool_use") => Stop::ToolCalls,
            Some("max_tokens") => Stop::Length,
            Some("refusal") => Stop::Refusal,
            other => Stop::Other(other.unwrap_or_default().to_owned()),
        };
        let calls = if stop == Stop::Refusal { Vec::new() } else { self.calls };
        Ok(ModelReply { text: self.text, calls, stop, refusal: None, usage: self.usage })
    }
}
