//! OpenAI-style chat completions, streamed — the dialect of LM Studio and of the other
//! OpenAI-compatible local servers (plan §2.2; OpenAI's own API is not a v1 target, Q5).
//! Checked 2026-11-18 against `developers.openai.com/api/reference/resources/chat/subresources/`
//! `completions/methods/create` and `…/completions/streaming-events`,
//! `developers.openai.com/api/docs/guides/function-calling`, and LM Studio's
//! `lmstudio.ai/docs/developer/openai-compat/tools`, `…/openai-compat/chat-completions` and
//! `…/rest/list`.
//!
//! - Request: `POST {base}/chat/completions`, body `{ model, messages, stream: true, max_tokens,
//!   tools?, stream_options? }`. Tools: `{ type: "function", function: { name, description,
//!   parameters } }`. `tool_choice` is never sent (`auto` is the default with tools).
//! - Stream: SSE `data:` chunks, then `data: [DONE]`. `choices[0].delta` carries `content`,
//!   `refusal`, and `tool_calls[]` fragments `{ index, id?, type?, function: { name?, arguments? } }`
//!   accumulated by `index`; `finish_reason` is `stop`, `length`, `tool_calls`, `content_filter`
//!   or `function_call`. With `stream_options.include_usage` one more chunk with empty `choices`
//!   and `usage` comes before `[DONE]` (other chunks carry `usage: null`).
//! - Arguments are a JSON string the reference says "does not always generate valid JSON, and
//!   may hallucinate parameters" — kept as text and parsed strictly by the loop.
//! - Results: `{ role: "tool", tool_call_id, content }`, one per call; no error flag, so a
//!   refusal's text begins `Error: `.
//! - `reasoning_content` / `reasoning` (LM Studio, vLLM, llama.cpp) are not text and are not read.
//!
//! Where this differs from the plan or the docs: `max_tokens` is sent although OpenAI now calls
//! it deprecated in favour of `max_completion_tokens` — LM Studio's parameter list has only
//! `max_tokens`, and OpenAI's own API is out of scope. Which fragment carries `id` and `name` is
//! not stated by OpenAI; LM Studio's sample sends both in the first only. Here the first
//! non-empty value of each wins and later ones are ignored, so a server that repeats them is
//! read the same. A fragment without `index` fails the turn. An `{"error": …}` chunk, which
//! OpenAI does not document but compatible servers send, fails the turn with its message. A
//! `content_filter` finish or a non-empty `refusal` makes the reply a refusal and drops its calls.
//! Whether LM Studio honours `stream_options` was not confirmed; the caller decides per server
//! type ([`super::Dialect::OpenAiChat`]).

use std::collections::BTreeMap;

use serde_json::{json, Value};

use super::framing::Sse;
use super::harmony;
use super::{
    echoable_id, mint_id, vendor_message, Delta, Message, ModelError, ModelReply, ModelRequest, RawArguments, StreamDecoder,
    Stop, ToolCall, ToolChoice, Usage,
};

pub(super) fn body(req: &ModelRequest, include_usage: bool) -> Value {
    let mut messages = Vec::new();
    if let Some(system) = req.system.as_deref().filter(|s| !s.is_empty()) {
        messages.push(json!({ "role": "system", "content": system }));
    }
    let with_pictures = super::picture_message(&req.messages).filter(|_| !req.pictures.is_empty());
    let with_result_pictures = super::result_picture_message(&req.messages).filter(|_| !req.result_pictures.is_empty());
    for (i, m) in req.messages.iter().enumerate() {
        match m {
            // The turn's pictures as `image_url` parts ahead of its prompt's text.
            Message::User(text) if Some(i) == with_pictures => {
                let mut content: Vec<Value> = req.pictures.iter().map(|p| p.openai_part()).collect();
                content.push(json!({ "type": "text", "text": text }));
                messages.push(json!({ "role": "user", "content": content }));
            }
            Message::User(text) => messages.push(json!({ "role": "user", "content": text })),
            Message::Assistant { text, calls } => {
                let mut message = json!({ "role": "assistant", "content": text });
                if !calls.is_empty() {
                    if text.is_empty() {
                        message["content"] = Value::Null;
                    }
                    message["tool_calls"] = calls
                        .iter()
                        .map(|c| json!({ "id": c.id, "type": "function", "function": { "name": c.name, "arguments": c.arguments.text() } }))
                        .collect();
                }
                messages.push(message);
            }
            Message::ToolResults(results) => {
                messages.extend(
                    results.iter().map(|r| json!({ "role": "tool", "tool_call_id": r.call_id, "content": r.flagged_text() })),
                );
                // A `tool` message holds text only: the step's pictures follow the results as one
                // user message of `image_url` parts under a fixed line.
                if Some(i) == with_result_pictures {
                    let mut content = vec![json!({ "type": "text", "text": super::RESULT_PICTURES_TEXT })];
                    content.extend(req.result_pictures.iter().map(|p| p.picture.openai_part()));
                    messages.push(json!({ "role": "user", "content": content }));
                }
            }
        }
    }
    let mut body = json!({ "model": req.model, "messages": messages, "stream": true, "max_tokens": req.max_output_tokens });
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
    if include_usage {
        body["stream_options"] = json!({ "include_usage": true });
    }
    body
}

#[derive(Default)]
struct Partial {
    id: Option<String>,
    name: String,
    arguments: String,
}

#[derive(Default)]
pub(crate) struct Decoder {
    sse: Sse,
    done: bool,
    text: harmony::Stream,
    refusal: String,
    calls: BTreeMap<u64, Partial>,
    finish: Option<String>,
    usage: Usage,
}

fn framing(what: &str) -> ModelError {
    ModelError::Framing(format!("chat completions stream: {what}"))
}

impl Decoder {
    fn event(&mut self, data: &str, out: &mut Vec<Delta>) -> Result<(), ModelError> {
        if self.done {
            return Ok(());
        }
        if data.trim() == "[DONE]" {
            self.done = true;
            return Ok(());
        }
        let v: Value = serde_json::from_str(data).map_err(|_| framing("a chunk is not JSON"))?;
        if let Some(error) = v.get("error").filter(|e| !e.is_null()) {
            let message = error["message"].as_str().or(error.as_str()).unwrap_or("error");
            return Err(vendor_message(message));
        }
        if let Some(usage) = v.get("usage").filter(|u| u.is_object()) {
            let n = |v: &Value| v.as_u64().unwrap_or(0);
            self.usage = Usage {
                input: n(&usage["prompt_tokens"]),
                output: n(&usage["completion_tokens"]),
                cache_read: n(&usage["prompt_tokens_details"]["cached_tokens"]),
                cache_write: n(&usage["prompt_tokens_details"]["cache_write_tokens"]),
            };
        }
        let Some(choice) = v.get("choices").and_then(Value::as_array).and_then(|c| c.first()) else {
            return Ok(());
        };
        let delta = &choice["delta"];
        if let Some(text) = delta["content"].as_str() {
            out.extend(self.text.push(text).map(Delta::Text));
        }
        if let Some(refusal) = delta["refusal"].as_str() {
            self.refusal.push_str(refusal);
        }
        for fragment in delta["tool_calls"].as_array().into_iter().flatten() {
            let index = fragment["index"].as_u64().ok_or_else(|| framing("a tool call fragment without an index"))?;
            let call = self.calls.entry(index).or_default();
            if let Some(id) = fragment["id"].as_str().filter(|s| !s.is_empty()) {
                call.id.get_or_insert_with(|| id.to_owned());
            }
            let function = &fragment["function"];
            if let Some(name) = function["name"].as_str().filter(|s| !s.is_empty()) {
                if call.name.is_empty() {
                    call.name = name.to_owned();
                }
            }
            if let Some(arguments) = function["arguments"].as_str() {
                call.arguments.push_str(arguments);
            }
        }
        if let Some(reason) = choice["finish_reason"].as_str() {
            self.finish = Some(reason.to_owned());
        }
        Ok(())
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
        // `[DONE]` is the end marker; a server that closes after a `finish_reason` without it
        // has still finished the reply.
        if !self.done && self.finish.is_none() {
            return Err(ModelError::Incomplete);
        }
        let (text, rest) = std::mem::take(&mut self.text).finish();
        out.extend(rest.map(Delta::Text));
        let refused = !self.refusal.is_empty() || self.finish.as_deref() == Some("content_filter");
        let stop = match self.finish.as_deref() {
            _ if refused => Stop::Refusal,
            Some("stop") => Stop::Done,
            Some("tool_calls" | "function_call") => Stop::ToolCalls,
            Some("length") => Stop::Length,
            other => Stop::Other(other.unwrap_or_default().to_owned()),
        };
        let calls = if refused {
            Vec::new()
        } else {
            std::mem::take(&mut self.calls)
                .into_values()
                .map(|p| ToolCall {
                    id: p.id.filter(|id| echoable_id(id)).unwrap_or_else(mint_id),
                    name: p.name,
                    arguments: RawArguments::Text(p.arguments),
                })
                .collect()
        };
        let refusal = (!self.refusal.is_empty()).then(|| std::mem::take(&mut self.refusal));
        Ok(ModelReply { text, calls, stop, refusal, usage: self.usage })
    }
}
