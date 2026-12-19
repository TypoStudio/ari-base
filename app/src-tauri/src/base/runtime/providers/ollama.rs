//! Ollama's native chat API, streamed. Checked 2026-11-18 against `docs.ollama.com/api/chat`,
//! `…/capabilities/tool-calling`, `…/capabilities/streaming`, `…/api/errors`,
//! `…/api-reference/show-model-details`, and `api/types.go` in the ollama repository.
//!
//! - Request: `POST {root}/api/chat`, `root` being the runner's base URL without a trailing
//!   `/v1` (the preset is `http://localhost:11434/v1`). Body `{ model, messages, stream: true,
//!   options: { num_predict }, tools? }`; tools in the OpenAI shape `{ type: "function",
//!   function: { name, description, parameters } }`. `think` is not sent.
//! - Stream: NDJSON. Each line's `message` carries partial `content`, `thinking` (not read) and
//!   `tool_calls`; the last line has `done: true`, `done_reason`, and `prompt_eval_count`,
//!   `eval_count`, `prompt_eval_cached_count`. A failure after the stream began is a final line
//!   `{"error": "…"}`.
//! - A call is `{ type: "function", function: { index, name, arguments } }` with `arguments` an
//!   object. The docs tell a client to accumulate `tool_calls` over chunks; each entry is read
//!   as one whole call.
//! - Results: `{ role: "tool", tool_name, content }`, one per call; no error flag, so a
//!   refusal's text begins `Error: `.
//!
//! Where this differs from the plan or is not documented: `types.go` has an optional
//! `tool_calls[].id` and a `tool_call_id` on messages, but the docs show neither — results are
//! keyed by `tool_name` as documented, and the app mints every call id. A call whose
//! `arguments` arrive as a string (not documented) is kept as text and parsed strictly like an
//! OpenAI one. Only `stop` is documented as a `done_reason`; `length` is read as the output
//! limit and anything else is reported as it came. The plan does not name
//! `prompt_eval_cached_count`; it is read as cached input. Whether a model supports tools is
//! the caller's question (`POST /api/show` → `capabilities` contains `"tools"`; the docs'
//! example lists only `completion`, `thinking`, `vision`), and the text of Ollama's refusal of
//! tools for a model without them was not found in the docs.

use serde_json::{json, Value};

use super::framing::Lines;
use super::{
    mint_id, vendor_message, Delta, Message, ModelError, ModelReply, ModelRequest, RawArguments, StreamDecoder, Stop, ToolCall,
    ToolChoice, Usage,
};

pub(super) fn body(req: &ModelRequest) -> Value {
    let mut messages = Vec::new();
    if let Some(system) = req.system.as_deref().filter(|s| !s.is_empty()) {
        messages.push(json!({ "role": "system", "content": system }));
    }
    let with_pictures = super::picture_message(&req.messages).filter(|_| !req.pictures.is_empty());
    let with_result_pictures = super::result_picture_message(&req.messages).filter(|_| !req.result_pictures.is_empty());
    for (i, m) in req.messages.iter().enumerate() {
        match m {
            // Ollama takes a message's pictures as a list of bare base64 strings beside its text.
            Message::User(text) if Some(i) == with_pictures => messages.push(json!({
                "role": "user",
                "content": text,
                "images": req.pictures.iter().map(|p| p.data.as_str()).collect::<Vec<_>>(),
            })),
            Message::User(text) => messages.push(json!({ "role": "user", "content": text })),
            Message::Assistant { text, calls } => {
                let mut message = json!({ "role": "assistant", "content": text });
                if !calls.is_empty() {
                    message["tool_calls"] = calls
                        .iter()
                        .enumerate()
                        .map(|(i, c)| {
                            json!({ "type": "function", "function": {
                                "index": i, "name": c.name, "arguments": c.arguments.object_or_empty() } })
                        })
                        .collect();
                }
                messages.push(message);
            }
            Message::ToolResults(results) => {
                messages.extend(results.iter().map(|r| json!({ "role": "tool", "tool_name": r.name, "content": r.flagged_text() })));
                // The step's pictures follow the results as one user message under a fixed line.
                if Some(i) == with_result_pictures {
                    messages.push(json!({
                        "role": "user",
                        "content": super::RESULT_PICTURES_TEXT,
                        "images": req.result_pictures.iter().map(|p| p.picture.data.as_str()).collect::<Vec<_>>(),
                    }));
                }
            }
        }
    }
    let mut body = json!({
        "model": req.model,
        "messages": messages,
        "stream": true,
        "options": { "num_predict": req.max_output_tokens },
    });
    if req.choice == ToolChoice::Auto && !req.tools.is_empty() {
        body["tools"] = req
            .tools
            .iter()
            .map(|t| {
                json!({ "type": "function", "function": {
                    "name": t.name.as_str(), "description": t.description, "parameters": t.input_schema.raw() } })
            })
            .collect();
    }
    body
}

#[derive(Default)]
pub(crate) struct Decoder {
    lines: Lines,
    done: bool,
    text: String,
    calls: Vec<ToolCall>,
    reason: Option<String>,
    usage: Usage,
}

impl Decoder {
    fn line(&mut self, line: &str, out: &mut Vec<Delta>) -> Result<(), ModelError> {
        if line.trim().is_empty() || self.done {
            return Ok(());
        }
        let v: Value =
            serde_json::from_str(line).map_err(|_| ModelError::Framing("ollama stream: a line is not JSON".into()))?;
        if let Some(error) = v.get("error").filter(|e| !e.is_null()) {
            return Err(vendor_message(error.as_str().or(error["message"].as_str()).unwrap_or("error")));
        }
        let message = &v["message"];
        if let Some(text) = message["content"].as_str().filter(|t| !t.is_empty()) {
            self.text.push_str(text);
            out.push(Delta::Text(text.to_owned()));
        }
        for call in message["tool_calls"].as_array().into_iter().flatten() {
            let function = &call["function"];
            let arguments = match &function["arguments"] {
                Value::Object(map) => RawArguments::Object(map.clone()),
                Value::String(text) => RawArguments::Text(text.clone()),
                Value::Null => RawArguments::Object(Default::default()),
                other => RawArguments::Text(other.to_string()),
            };
            let name = function["name"].as_str().unwrap_or_default().to_owned();
            self.calls.push(ToolCall { id: mint_id(), name, arguments });
        }
        if v["done"].as_bool() == Some(true) {
            self.done = true;
            self.reason = v["done_reason"].as_str().map(str::to_owned);
            let n = |field: &str| v[field].as_u64().unwrap_or(0);
            self.usage = Usage {
                input: n("prompt_eval_count"),
                output: n("eval_count"),
                cache_read: n("prompt_eval_cached_count"),
                cache_write: 0,
            };
        }
        Ok(())
    }
}

impl StreamDecoder for Decoder {
    fn push(&mut self, bytes: &[u8]) -> Result<Vec<Delta>, ModelError> {
        let mut out = Vec::new();
        for line in self.lines.push(bytes)? {
            self.line(&line, &mut out)?;
        }
        Ok(out)
    }

    fn finish(mut self: Box<Self>, out: &mut Vec<Delta>) -> Result<ModelReply, ModelError> {
        if let Some(line) = self.lines.finish()? {
            self.line(&line, out)?;
        }
        if !self.done {
            return Err(ModelError::Incomplete);
        }
        let stop = match self.reason.as_deref() {
            Some("stop") if self.calls.is_empty() => Stop::Done,
            Some("stop") => Stop::ToolCalls,
            Some("length") => Stop::Length,
            other => Stop::Other(other.unwrap_or_default().to_owned()),
        };
        Ok(ModelReply { text: self.text, calls: self.calls, stop, refusal: None, usage: self.usage })
    }
}
