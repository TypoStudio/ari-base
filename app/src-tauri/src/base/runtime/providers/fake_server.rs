//! **Tests only** (`test-support`). A fake model server on a loopback port: it answers each request
//! with the next scripted [`Reply`], streamed in chunks, and records what it was sent.
//!
//! It speaks just enough HTTP/1.1 for `reqwest`: one request per connection, `Content-Length`
//! bodies, and an answer with no length that ends when the connection closes. The scripts in
//! [`script`] are written from the vendors' documented stream shapes, the same reconstructions the
//! codec tests use — no model was run to capture them.
//!
//! In `src` rather than `tests/common` so the loop's unit tests and the integration tests use one
//! server (the plan names `tests/common/fake_model.rs`).

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;

/// One scripted answer.
#[derive(Clone, Debug)]
pub struct Reply {
    status: u16,
    headers: Vec<(String, String)>,
    content_type: String,
    chunks: Vec<Vec<u8>>,
    pace: Duration,
    /// After the chunks, keep the connection open until the client goes away.
    hang: bool,
}

impl Reply {
    /// `200` with these chunks, each written as it is.
    pub fn raw(content_type: &str, chunks: Vec<Vec<u8>>) -> Reply {
        Reply { status: 200, headers: Vec::new(), content_type: content_type.into(), chunks, pace: Duration::ZERO, hang: false }
    }

    /// `status` with a JSON body.
    pub fn status(status: u16, body: &str) -> Reply {
        Reply { status, ..Reply::raw("application/json", vec![body.as_bytes().to_vec()]) }
    }

    /// `307` to `location`.
    pub fn redirect(location: &str) -> Reply {
        Reply {
            status: 307,
            headers: vec![("location".into(), location.into())],
            ..Reply::raw("text/plain", Vec::new())
        }
    }

    /// `200`, `first`, then nothing more until the client closes the connection.
    pub fn hang(content_type: &str, first: Vec<u8>) -> Reply {
        Reply { hang: true, ..Reply::raw(content_type, vec![first]) }
    }

    /// A pause before each chunk, so a test can see text arrive before the reply is whole.
    pub fn paced(mut self, pace: Duration) -> Reply {
        self.pace = pace;
        self
    }

    /// Keeps the connection open after the last chunk (a stream that never ends).
    pub fn then_hang(mut self) -> Reply {
        self.hang = true;
        self
    }
}

/// One request the server received.
#[derive(Clone, Debug)]
pub struct Seen {
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    /// The body as JSON, `Null` when there was none or it was not JSON.
    pub body: Value,
}

impl Seen {
    /// A header's value; names are compared without case.
    pub fn header(&self, name: &str) -> Option<String> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.clone())
    }
}

#[derive(Default)]
struct State {
    replies: Mutex<VecDeque<Reply>>,
    routes: Mutex<HashMap<String, Reply>>,
    seen: Mutex<Vec<Seen>>,
    disconnects: AtomicUsize,
    changed: Notify,
}

/// The server. Cloning shares it; it stops when the test's runtime does.
#[derive(Clone)]
pub struct FakeModelServer {
    port: u16,
    state: Arc<State>,
}

impl FakeModelServer {
    pub async fn start() -> FakeModelServer {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("bind the fake model server");
        let port = listener.local_addr().expect("addr").port();
        let state = Arc::new(State::default());
        let serving = Arc::clone(&state);
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(serve(stream, Arc::clone(&serving)));
            }
        });
        FakeModelServer { port, state }
    }

    /// `http://127.0.0.1:<port>` — what a runner's `baseUrl` is set to.
    pub fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// The answer to the next request that no [`route`](Self::route) answers.
    pub fn push(&self, reply: Reply) {
        self.state.replies.lock().expect("replies").push_back(reply);
    }

    /// The answer to every request for `path` (a capability probe), instead of the queue.
    pub fn route(&self, path: &str, reply: Reply) {
        self.state.routes.lock().expect("routes").insert(path.to_string(), reply);
    }

    pub fn seen(&self) -> Vec<Seen> {
        self.state.seen.lock().expect("seen").clone()
    }

    /// The requests for `path`, in order.
    pub fn seen_at(&self, path: &str) -> Vec<Seen> {
        self.seen().into_iter().filter(|s| s.path == path).collect()
    }

    /// How many hanging answers the client walked away from.
    pub fn disconnects(&self) -> usize {
        self.state.disconnects.load(Ordering::SeqCst)
    }

    /// Waits up to five seconds for `n` requests.
    pub async fn wait_for_requests(&self, n: usize) -> bool {
        self.wait_until(|s| s.seen.lock().expect("seen").len() >= n).await
    }

    /// Waits up to five seconds for `n` disconnects.
    pub async fn wait_for_disconnects(&self, n: usize) -> bool {
        self.wait_until(|s| s.disconnects.load(Ordering::SeqCst) >= n).await
    }

    async fn wait_until(&self, done: impl Fn(&State) -> bool) -> bool {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let changed = self.state.changed.notified();
            tokio::pin!(changed);
            // Registered before the state is read, so a change in between still wakes us.
            changed.as_mut().enable();
            if done(&self.state) {
                return true;
            }
            if tokio::time::timeout_at(deadline, changed).await.is_err() {
                return done(&self.state);
            }
        }
    }
}

async fn serve(mut stream: TcpStream, state: Arc<State>) {
    let Some(seen) = read_request(&mut stream).await else { return };
    // The queue answers the three dialects' chat endpoints only; anything else not routed (a
    // capability probe nobody scripted) is a 404, and takes no scripted reply from a turn.
    let chat = ["/v1/messages", "/chat/completions", "/api/chat"].iter().any(|p| seen.path.ends_with(p));
    let reply = {
        let routed = state.routes.lock().expect("routes").get(&seen.path).cloned();
        routed.or_else(|| if chat { state.replies.lock().expect("replies").pop_front() } else { Some(Reply::status(404, "{}")) })
    }
    .unwrap_or_else(|| Reply::status(500, r#"{"error":"the fake model server has no reply scripted"}"#));
    state.seen.lock().expect("seen").push(seen);
    state.changed.notify_waiters();

    let reason = match reply.status {
        200 => "OK",
        307 => "Temporary Redirect",
        400 => "Bad Request",
        404 => "Not Found",
        _ => "Status",
    };
    let mut head = format!("HTTP/1.1 {} {reason}\r\ncontent-type: {}\r\nconnection: close\r\n", reply.status, reply.content_type);
    for (name, value) in &reply.headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    if stream.write_all(head.as_bytes()).await.is_err() {
        return;
    }
    for chunk in &reply.chunks {
        if !reply.pace.is_zero() {
            tokio::time::sleep(reply.pace).await;
        }
        if stream.write_all(chunk).await.is_err() || stream.flush().await.is_err() {
            return;
        }
    }
    if reply.hang {
        let mut buf = [0u8; 512];
        loop {
            match stream.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
        }
        state.disconnects.fetch_add(1, Ordering::SeqCst);
        state.changed.notify_waiters();
        return;
    }
    let _ = stream.shutdown().await;
}

async fn read_request(stream: &mut TcpStream) -> Option<Seen> {
    let mut raw = Vec::new();
    let mut buf = [0u8; 8192];
    let head_end = loop {
        let n = stream.read(&mut buf).await.ok()?;
        if n == 0 {
            return None;
        }
        raw.extend_from_slice(&buf[..n]);
        if let Some(at) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            break at + 4;
        }
    };
    let head = String::from_utf8_lossy(&raw[..head_end]).to_string();
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split(' ');
    let method = first.next()?.to_string();
    let path = first.next()?.to_string();
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
        .collect();
    let length: usize = headers.iter().find(|(k, _)| k == "content-length").and_then(|(_, v)| v.parse().ok()).unwrap_or(0);
    let mut body = raw[head_end..].to_vec();
    while body.len() < length {
        let n = stream.read(&mut buf).await.ok()?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&buf[..n]);
    }
    let body = serde_json::from_slice(&body).unwrap_or(Value::Null);
    Some(Seen { method, path, headers, body })
}

/// Streams in each dialect's documented shape.
pub mod script {
    use serde_json::{json, Value};

    use super::Reply;
    use crate::runtime::providers::Dialect;

    pub const INPUT_TOKENS: u64 = 42;
    pub const OUTPUT_TOKENS: u64 = 7;

    fn sse(events: &[Value]) -> Vec<Vec<u8>> {
        events.iter().map(|e| format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap_or("message")).into_bytes()).collect()
    }

    fn data(chunks: &[Value]) -> Vec<Vec<u8>> {
        let mut out: Vec<Vec<u8>> = chunks.iter().map(|c| format!("data: {c}\n\n").into_bytes()).collect();
        out.push(b"data: [DONE]\n\n".to_vec());
        out
    }

    fn ndjson(lines: &[Value]) -> Vec<Vec<u8>> {
        lines.iter().map(|l| format!("{l}\n").into_bytes()).collect()
    }

    fn openai_chunk(delta: Value, finish: Option<&str>) -> Value {
        json!({ "id": "chatcmpl-1", "object": "chat.completion.chunk", "created": 1763424000, "model": "m",
            "choices": [{ "index": 0, "delta": delta, "finish_reason": finish }] })
    }

    /// A reply of text only, in these pieces.
    pub fn text(dialect: Dialect, pieces: &[&str]) -> Reply {
        reply(dialect, pieces, &[])
    }

    /// A reply with `text` (may be empty) and these calls: `(vendor id, name, arguments as JSON
    /// text)`. Arguments are streamed in two fragments where the dialect streams them.
    pub fn calls(dialect: Dialect, text: &str, calls: &[(&str, &str, &str)]) -> Reply {
        let pieces: Vec<&str> = if text.is_empty() { vec![] } else { vec![text] };
        reply(dialect, &pieces, calls)
    }

    /// A reply that thinks in `thoughts` pieces before its `text` — llama.cpp's and LM Studio's
    /// `reasoning_content`, Ollama's `thinking`: streamed, never shown.
    pub fn thinking(dialect: Dialect, thoughts: &[&str], text: &str) -> Reply {
        let mut reply = reply(dialect, &[text], &[]);
        let thought = |t: &str| match dialect {
            Dialect::OpenAiChat { .. } => data(&[openai_chunk(json!({ "reasoning_content": t }), None)]).remove(0),
            Dialect::Ollama => ndjson(&[json!({ "model": "m", "created_at": "2026-11-18T09:00:00Z",
                "message": { "role": "assistant", "content": "", "thinking": t }, "done": false })])
            .remove(0),
            Dialect::Anthropic => panic!("not scripted for Anthropic"),
        };
        let at = usize::from(matches!(dialect, Dialect::OpenAiChat { .. }));
        for (i, t) in thoughts.iter().enumerate() {
            reply.chunks.insert(at + i, thought(t));
        }
        reply
    }

    /// A reply the output limit cut: `text` (may be empty) and these calls, ending with the
    /// dialect's length signal — Anthropic `max_tokens`, OpenAI `length`, Ollama `done_reason: length`.
    pub fn cut(dialect: Dialect, text: &str, calls: &[(&str, &str, &str)]) -> Reply {
        let pieces: Vec<&str> = if text.is_empty() { vec![] } else { vec![text] };
        reply_ending(dialect, &pieces, calls, true)
    }

    fn reply(dialect: Dialect, pieces: &[&str], calls: &[(&str, &str, &str)]) -> Reply {
        reply_ending(dialect, pieces, calls, false)
    }

    fn reply_ending(dialect: Dialect, pieces: &[&str], calls: &[(&str, &str, &str)], cut: bool) -> Reply {
        match dialect {
            Dialect::Anthropic => {
                let mut events = vec![json!({ "type": "message_start", "message": { "id": "msg_1", "type": "message", "role": "assistant",
                    "model": "m", "content": [], "stop_reason": null,
                    "usage": { "input_tokens": INPUT_TOKENS, "output_tokens": 1 } } })];
                let mut index = 0u64;
                if !pieces.is_empty() {
                    events.push(json!({ "type": "content_block_start", "index": index, "content_block": { "type": "text", "text": "" } }));
                    for p in pieces {
                        events.push(json!({ "type": "content_block_delta", "index": index, "delta": { "type": "text_delta", "text": p } }));
                    }
                    events.push(json!({ "type": "content_block_stop", "index": index }));
                    index += 1;
                }
                for (id, name, arguments) in calls {
                    events.push(json!({ "type": "content_block_start", "index": index,
                        "content_block": { "type": "tool_use", "id": id, "name": name, "input": {} } }));
                    let (a, b) = arguments.split_at(arguments.len() / 2);
                    for part in [a, b] {
                        events.push(json!({ "type": "content_block_delta", "index": index,
                            "delta": { "type": "input_json_delta", "partial_json": part } }));
                    }
                    events.push(json!({ "type": "content_block_stop", "index": index }));
                    index += 1;
                }
                let reason = if cut { "max_tokens" } else if calls.is_empty() { "end_turn" } else { "tool_use" };
                events.push(json!({ "type": "message_delta", "delta": { "stop_reason": reason }, "usage": { "output_tokens": OUTPUT_TOKENS } }));
                events.push(json!({ "type": "message_stop" }));
                Reply::raw("text/event-stream", sse(&events))
            }
            Dialect::OpenAiChat { .. } => {
                let mut chunks = vec![openai_chunk(json!({ "role": "assistant", "content": "" }), None)];
                for p in pieces {
                    chunks.push(openai_chunk(json!({ "content": p }), None));
                }
                for (i, (id, name, arguments)) in calls.iter().enumerate() {
                    let (a, b) = arguments.split_at(arguments.len() / 2);
                    chunks.push(openai_chunk(
                        json!({ "tool_calls": [{ "index": i, "id": id, "type": "function", "function": { "name": name, "arguments": a } }] }),
                        None,
                    ));
                    chunks.push(openai_chunk(json!({ "tool_calls": [{ "index": i, "function": { "arguments": b } }] }), None));
                }
                let reason = if cut { "length" } else if calls.is_empty() { "stop" } else { "tool_calls" };
                chunks.push(openai_chunk(json!({}), Some(reason)));
                chunks.push(json!({ "id": "chatcmpl-1", "object": "chat.completion.chunk", "choices": [],
                    "usage": { "prompt_tokens": INPUT_TOKENS, "completion_tokens": OUTPUT_TOKENS, "total_tokens": INPUT_TOKENS + OUTPUT_TOKENS } }));
                Reply::raw("text/event-stream", data(&chunks))
            }
            Dialect::Ollama => {
                let line = |message: Value| json!({ "model": "m", "created_at": "2026-11-18T09:00:00Z", "message": message, "done": false });
                let mut lines: Vec<Value> = pieces.iter().map(|p| line(json!({ "role": "assistant", "content": p }))).collect();
                for (i, (_, name, arguments)) in calls.iter().enumerate() {
                    let arguments: Value = serde_json::from_str(arguments).unwrap_or_else(|_| json!(arguments));
                    lines.push(line(json!({ "role": "assistant", "content": "",
                        "tool_calls": [{ "type": "function", "function": { "index": i, "name": name, "arguments": arguments } }] })));
                }
                lines.push(json!({ "model": "m", "created_at": "2026-11-18T09:00:01Z", "message": { "role": "assistant", "content": "" },
                    "done": true, "done_reason": if cut { "length" } else { "stop" }, "prompt_eval_count": INPUT_TOKENS, "eval_count": OUTPUT_TOKENS }));
                Reply::raw("application/x-ndjson", ndjson(&lines))
            }
        }
    }

    /// A stream that starts, then reports `message` as an error.
    pub fn error(dialect: Dialect, message: &str) -> Reply {
        match dialect {
            Dialect::Anthropic => Reply::raw(
                "text/event-stream",
                sse(&[
                    json!({ "type": "message_start", "message": { "id": "msg_1", "type": "message", "role": "assistant", "content": [],
                        "usage": { "input_tokens": 1, "output_tokens": 1 } } }),
                    json!({ "type": "error", "error": { "type": "overloaded_error", "message": message } }),
                ]),
            ),
            Dialect::OpenAiChat { .. } => {
                Reply::raw("text/event-stream", vec![format!("data: {}\n\n", json!({ "error": { "message": message } })).into_bytes()])
            }
            Dialect::Ollama => Reply::raw("application/x-ndjson", ndjson(&[json!({ "error": message })])),
        }
    }
}
