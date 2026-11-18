// Ported from desktop/src-tauri/src/transports/anthropic.rs @ 1b877a8
// Anthropic native HTTP transport — POST /v1/messages
// Uses prompt caching cache_control markers to reduce conversation continuation cost:
//   - Attach `cache_control: { type: "ephemeral" }` to the first user message content in accumulated messages
//   - Same marker on the system field (when system is non-empty)
// Anthropic caches the prefix up to the marker position for 5 minutes, billing subsequent calls at ~10% input token cost.
//
// Anthropic API format summary:
//   - URL: POST {baseUrl}/v1/messages
//   - Headers: x-api-key, anthropic-version: 2023-06-01
//   - Request: { model, max_tokens, system?, messages, stream }
//   - Response: { content: [{ type: "text", text }, ...], usage: { input_tokens, cache_creation_input_tokens, cache_read_input_tokens, output_tokens } }
//
// Unlike OpenAI-compatible endpoints, system messages must be extracted into a separate field.

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use super::util::{cancel_waiter, RUN_TIMEOUT};
use crate::runtime::transports::ChatMessage;
use crate::runtime::runners::HttpRunner;

pub async fn run(
    r: &HttpRunner,
    model: &str,
    prompt: &str,
    cancel: Arc<AtomicBool>,
    messages: &[ChatMessage],
) -> Result<String, String> {
    let api_key = r.api_key.as_deref().unwrap_or("");
    if api_key.is_empty() {
        return Err(format!("{}: apiKey가 필요합니다 (x-api-key)", r.name));
    }

    let url = format!("{}/v1/messages", r.base_url.trim_end_matches('/'));
    let client = crate::http::builder()
        .timeout(RUN_TIMEOUT)
        .build()
        .map_err(|e| format!("http client: {e}"))?;

    // Extract system messages into a separate field. Only user/assistant go in the messages array.
    let mut system_text = String::new();
    let mut convo: Vec<&ChatMessage> = Vec::new();
    for m in messages {
        if m.role == "system" {
            if !system_text.is_empty() {
                system_text.push_str("\n\n");
            }
            system_text.push_str(&m.content);
        } else {
            convo.push(m);
        }
    }

    // cache_control only on the first user message. The rest use plain string content.
    let mut msg_array: Vec<serde_json::Value> = Vec::new();
    let mut first_user_marked = false;
    for m in &convo {
        let content = if !first_user_marked && m.role == "user" {
            first_user_marked = true;
            serde_json::json!([
                {
                    "type": "text",
                    "text": m.content,
                    "cache_control": { "type": "ephemeral" }
                }
            ])
        } else {
            serde_json::Value::String(m.content.clone())
        };
        msg_array.push(serde_json::json!({ "role": m.role, "content": content }));
    }
    // New user prompt — appended last. If there were no prior user messages, this gets the cache marker.
    let new_user_content = if !first_user_marked {
        serde_json::json!([
            {
                "type": "text",
                "text": prompt,
                "cache_control": { "type": "ephemeral" }
            }
        ])
    } else {
        serde_json::Value::String(prompt.to_string())
    };
    msg_array.push(serde_json::json!({ "role": "user", "content": new_user_content }));

    // system field uses array of content blocks form with cache_control attached
    let mut body = serde_json::json!({
        "model": model,
        "max_tokens": 4096,
        "messages": msg_array,
        "stream": false,
    });
    if !system_text.is_empty() {
        body["system"] = serde_json::json!([
            {
                "type": "text",
                "text": system_text,
                "cache_control": { "type": "ephemeral" }
            }
        ]);
    }

    let req = client
        .post(&url)
        .header("x-api-key", api_key)
        .header("anthropic-version", "2023-06-01")
        .header("content-type", "application/json")
        .json(&body);

    let res = tokio::select! {
        biased;
        _ = cancel_waiter(cancel) => return Err("취소됨".to_string()),
        res = req.send() => res.map_err(|e| format!("요청 실패: {e}"))?,
    };
    let status = res.status();
    if !status.is_success() {
        let text = res.text().await.unwrap_or_default();
        return Err(format!("HTTP {status}: {}", text.trim()));
    }
    let body: serde_json::Value = res.json().await.map_err(|e| format!("응답 JSON 파싱: {e}"))?;

    // Verify cache behaviour — log usage field (debug)
    if let Some(usage) = body.get("usage") {
        let read = usage.get("cache_read_input_tokens").and_then(|v| v.as_i64()).unwrap_or(0);
        let create = usage.get("cache_creation_input_tokens").and_then(|v| v.as_i64()).unwrap_or(0);
        if read > 0 || create > 0 {
            eprintln!(
                "anthropic cache: read={read} create={create} input={} output={}",
                usage.get("input_tokens").and_then(|v| v.as_i64()).unwrap_or(0),
                usage.get("output_tokens").and_then(|v| v.as_i64()).unwrap_or(0),
            );
        }
    }

    let text = body
        .get("content")
        .and_then(|c| c.as_array())
        .and_then(|arr| {
            arr.iter()
                .find(|b| b.get("type").and_then(|t| t.as_str()) == Some("text"))
        })
        .and_then(|b| b.get("text").and_then(|s| s.as_str()))
        .ok_or_else(|| format!("응답 형식 오류: content[].text 없음 — {body}"))?;
    Ok(text.to_string())
}
