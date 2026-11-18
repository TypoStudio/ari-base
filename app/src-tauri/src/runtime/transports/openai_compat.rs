// Ported from desktop/src-tauri/src/transports/openai_compat.rs @ 1b877a8
// OpenAI-compatible HTTP transport (Ollama, LM Studio, llama.cpp, vLLM, etc.)
// Conversation continuation: sends the full messages array every turn. Relies on server-side prefix caching.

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
    let url = format!("{}/chat/completions", r.base_url.trim_end_matches('/'));
    let client = crate::http::builder()
        .timeout(RUN_TIMEOUT)
        .build()
        .map_err(|e| format!("http client: {e}"))?;
    let mut msg_array: Vec<serde_json::Value> = messages
        .iter()
        .map(|m| {
            let content = if m.role == "assistant" {
                sanitize_harmony(&m.content)
            } else {
                m.content.clone()
            };
            serde_json::json!({ "role": m.role, "content": content })
        })
        .collect();
    msg_array.push(serde_json::json!({ "role": "user", "content": prompt }));
    let body = serde_json::json!({
        "model": model,
        "messages": msg_array,
        "stream": false
    });
    let mut req = client.post(&url).json(&body);
    if let Some(key) = &r.api_key {
        req = req.bearer_auth(key);
    }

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
    let content = body
        .get("choices")
        .and_then(|c| c.get(0))
        .and_then(|c| c.get("message"))
        .and_then(|m| m.get("content"))
        .and_then(|s| s.as_str())
        .ok_or_else(|| format!("응답 형식 오류: choices[0].message.content 없음 — {body}"))?;
    Ok(sanitize_harmony(content))
}

/// Strip GPT-OSS Harmony channel markers and extract only the final message body.
/// Handles `<|channel|>final<|message|>BODY<|return|>` and variants (`<|channel>` without pipe).
/// Returns the original string unchanged if no Harmony markers are present.
fn sanitize_harmony(s: &str) -> String {
    if !s.contains("<|") {
        return s.to_string();
    }

    let mut sink = Sink::Drop;
    let mut channel = String::new();
    let mut final_body = String::new();
    let mut any_body = String::new();
    let mut saw_final = false;

    let bytes = s.as_bytes();
    let len = bytes.len();
    let mut i: usize = 0;
    let mut seg_start: usize = 0;

    while i < len {
        if bytes[i] == b'<' && i + 1 < len && bytes[i + 1] == b'|' {
            flush_segment(
                sink,
                &s[seg_start..i],
                &mut channel,
                &mut final_body,
                &mut any_body,
                &mut saw_final,
            );
            let mstart = i + 2;
            let mut j = mstart;
            while j < len && bytes[j] != b'>' {
                j += 1;
            }
            if j >= len {
                // Unterminated marker — flush the remainder to the previous sink and stop
                seg_start = i;
                break;
            }
            let mut body = &s[mstart..j];
            if body.ends_with('|') {
                body = &body[..body.len() - 1];
            }
            sink = match body {
                "channel" => Sink::ChannelName,
                "message" => Sink::MessageBody,
                _ => Sink::Drop,
            };
            i = j + 1;
            seg_start = i;
        } else {
            i += 1;
        }
    }
    flush_segment(
        sink,
        &s[seg_start..len],
        &mut channel,
        &mut final_body,
        &mut any_body,
        &mut saw_final,
    );

    if saw_final && !final_body.trim().is_empty() {
        final_body.trim().to_string()
    } else if !any_body.trim().is_empty() {
        any_body.trim().to_string()
    } else {
        // No structured message body (e.g. truncated output missing <|message|>)
        // → strip markers and return raw text safely.
        strip_markers(s).trim().to_string()
    }
}

fn strip_markers(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    let mut seg_start = 0;
    while i < len {
        if bytes[i] == b'<' && i + 1 < len && bytes[i + 1] == b'|' {
            out.push_str(&s[seg_start..i]);
            let mut j = i + 2;
            while j < len && bytes[j] != b'>' {
                j += 1;
            }
            i = if j < len { j + 1 } else { len };
            seg_start = i;
        } else {
            i += 1;
        }
    }
    out.push_str(&s[seg_start..]);
    out
}

fn flush_segment(
    sink: Sink,
    text: &str,
    channel: &mut String,
    final_body: &mut String,
    any_body: &mut String,
    saw_final: &mut bool,
) {
    if text.is_empty() {
        return;
    }
    match sink {
        Sink::Drop => {}
        Sink::ChannelName => {
            channel.clear();
            channel.push_str(text.trim());
        }
        Sink::MessageBody => {
            if channel == "final" {
                *saw_final = true;
                final_body.push_str(text);
            }
            any_body.push_str(text);
        }
    }
}

#[derive(Clone, Copy)]
enum Sink {
    Drop,
    ChannelName,
    MessageBody,
}
