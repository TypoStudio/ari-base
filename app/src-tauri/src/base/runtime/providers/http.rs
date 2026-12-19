//! The three dialects over HTTP (plan P4 §2.2, §2.7): one streamed request per model step.
//!
//! The codecs ([`Dialect::body`], [`Dialect::decoder`]) are pure; this file sends the body, reads
//! the answer chunk by chunk as it arrives, pushes each text delta to the turn's sink, and races
//! every wait — the send, each chunk — with the turn's [`Cancel`] and with the model's silence.
//! Dropping the response on a cancel closes the connection, which is how a local server is told to
//! stop generating.
//!
//! What a request carries is the dialect's body and these headers, nothing else: no `Origin`, no
//! cookie. Redirects are not followed — a 3xx is a failed request — so no answer can send the
//! runner's key to another host.

use std::time::Duration;

use futures::future::BoxFuture;

use super::{ChatDialect, Delta, DeltaSink, Dialect, ModelError, ModelReply, ModelRequest};
use crate::runtime::cancel::Cancel;
use crate::runtime::runners::{HttpRunner, Runner};
use crate::runtime::toolhost::limits;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// How much of an error answer's body is read for its message.
const ERROR_BODY_BYTES: usize = 16 * 1024;

/// One runner's endpoint in its dialect.
#[derive(Clone, Debug)]
pub(crate) struct HttpDialect {
    dialect: Dialect,
    base_url: String,
    api_key: Option<String>,
    /// How long the server may send nothing — before the answer's head, and between chunks.
    silence: Duration,
    /// The Unix socket of a server the app runs (`managed_http`); `base_url` then only names paths.
    socket: Option<std::path::PathBuf>,
    /// The model every request names, for a server the app runs (`managed_http`).
    served_model: Option<String>,
    /// Fields every request carries, for a server the app runs (`managed_http`).
    served_body: Option<serde_json::Map<String, serde_json::Value>>,
}

/// The dialect a runner of this type speaks — `sessions::run_path_of`'s answer, the one place it is
/// decided.
pub(crate) fn dialect_of(runner: &HttpRunner) -> Dialect {
    match crate::runtime::sessions::run_path_of(&Runner::Http(runner.clone())) {
        crate::runtime::sessions::RunPath::OneShot(crate::runtime::sessions::OneShotKind::Http(dialect)) => dialect,
        // An HTTP runner never has a resident path; the arm is here for the type checker.
        _ => Dialect::OpenAiChat { include_usage: false },
    }
}

impl HttpDialect {
    pub(crate) fn new(dialect: Dialect, base_url: &str, api_key: Option<&str>) -> HttpDialect {
        HttpDialect {
            dialect,
            base_url: base_url.to_string(),
            api_key: api_key.filter(|k| !k.is_empty()).map(str::to_string),
            silence: limits::MODEL_SILENCE,
            socket: None,
            served_model: None,
            served_body: None,
        }
    }

    pub(crate) fn of_runner(runner: &HttpRunner) -> HttpDialect {
        let mut http = HttpDialect::new(dialect_of(runner), &runner.base_url, runner.api_key.as_deref());
        http.socket = runner.socket.clone();
        http.served_model = runner.served_model.clone();
        http.served_body = runner.served_body.clone();
        http
    }

    /// For tests: a shorter model silence than [`limits::MODEL_SILENCE`].
    pub(crate) fn with_silence(mut self, silence: Duration) -> HttpDialect {
        self.silence = silence;
        self
    }

    /// The dialect's body, naming the served model when the server has one.
    fn body(&self, req: &ModelRequest) -> serde_json::Value {
        let mut body = self.dialect.body(req);
        if let (Some(model), Some(slot)) = (&self.served_model, body.get_mut("model")) {
            *slot = serde_json::Value::String(model.clone());
        }
        if let (Some(extra), Some(fields)) = (&self.served_body, body.as_object_mut()) {
            for (key, value) in extra {
                fields.entry(key.clone()).or_insert_with(|| value.clone());
            }
        }
        body
    }

    fn request(&self, client: &reqwest::Client, req: &ModelRequest) -> reqwest::RequestBuilder {
        let mut request = client
            .post(self.dialect.endpoint(&self.base_url))
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .json(&self.body(req));
        match self.dialect {
            Dialect::Anthropic => {
                request = request
                    .header(reqwest::header::ACCEPT, "text/event-stream")
                    .header("anthropic-version", super::anthropic::VERSION);
                if let Some(key) = &self.api_key {
                    request = request.header("x-api-key", key);
                }
            }
            Dialect::OpenAiChat { .. } => {
                request = request.header(reqwest::header::ACCEPT, "text/event-stream");
                if let Some(key) = &self.api_key {
                    request = request.bearer_auth(key);
                }
            }
            Dialect::Ollama => {
                request = request.header(reqwest::header::ACCEPT, "application/x-ndjson");
                if let Some(key) = &self.api_key {
                    request = request.bearer_auth(key);
                }
            }
        }
        request
    }

    async fn send(&self, req: &ModelRequest, sink: &mut dyn DeltaSink, cancel: &Cancel) -> Result<ModelReply, ModelError> {
        if cancel.is_cancelled() {
            return Err(ModelError::Cancelled);
        }
        let client = crate::http::over_socket(
            crate::http::builder().connect_timeout(CONNECT_TIMEOUT).redirect(reqwest::redirect::Policy::none()),
            self.socket.as_deref(),
        )
        .build()
        .map_err(|e| ModelError::Transport(e.to_string()))?;
        let sent = self.request(&client, req).send();
        let mut response = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(ModelError::Cancelled),
            sent = tokio::time::timeout(self.silence, sent) => match sent {
                Err(_) => return Err(ModelError::Silent),
                Ok(Err(e)) => return Err(ModelError::Transport(transport_message(&e))),
                Ok(Ok(response)) => response,
            },
        };
        let status = response.status();
        if !status.is_success() {
            let body = self.read_bounded(&mut response, cancel).await?;
            let mut message = error_message(&body);
            // A server or proxy that echoes the request's key does not get it onto the page.
            if let Some(key) = self.api_key.as_deref().filter(|k| k.len() >= 4) {
                message = message.replace(key, "***");
            }
            return Err(ModelError::Status { status: status.as_u16(), message });
        }
        let mut decoder = self.dialect.decoder();
        loop {
            let chunk = tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(ModelError::Cancelled),
                chunk = tokio::time::timeout(self.silence, response.chunk()) => match chunk {
                    Err(_) => return Err(ModelError::Silent),
                    Ok(Err(e)) => return Err(ModelError::Transport(transport_message(&e))),
                    Ok(Ok(chunk)) => chunk,
                },
            };
            let Some(bytes) = chunk else { break };
            sink.alive();
            for Delta::Text(text) in decoder.push(&bytes)? {
                sink.text(&text);
            }
        }
        let mut tail = Vec::new();
        let reply = decoder.finish(&mut tail);
        for Delta::Text(text) in tail {
            sink.text(&text);
        }
        reply
    }

    /// At most [`ERROR_BODY_BYTES`] of an error answer, under the same cancel and silence.
    async fn read_bounded(&self, response: &mut reqwest::Response, cancel: &Cancel) -> Result<Vec<u8>, ModelError> {
        let mut body = Vec::new();
        while body.len() < ERROR_BODY_BYTES {
            let chunk = tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(ModelError::Cancelled),
                chunk = tokio::time::timeout(self.silence, response.chunk()) => match chunk {
                    Ok(Ok(chunk)) => chunk,
                    _ => None,
                },
            };
            let Some(bytes) = chunk else { break };
            body.extend_from_slice(&bytes);
        }
        body.truncate(ERROR_BODY_BYTES);
        Ok(body)
    }
}

impl ChatDialect for HttpDialect {
    fn turn<'a>(
        &'a self,
        req: &'a ModelRequest,
        sink: &'a mut dyn DeltaSink,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<ModelReply, ModelError>> {
        Box::pin(self.send(req, sink, cancel))
    }
}

/// The vendor's own sentence out of an error body — `error.message` (Anthropic, OpenAI-style),
/// `error` as a string (Ollama), else the text — cut to 400 characters.
fn error_message(body: &[u8]) -> String {
    let text = String::from_utf8_lossy(body);
    let parsed: Option<serde_json::Value> = serde_json::from_str(text.trim()).ok();
    let message = parsed
        .as_ref()
        .and_then(|v| {
            let error = v.get("error")?;
            error.get("message").and_then(|m| m.as_str()).or_else(|| error.as_str()).map(str::to_string)
        })
        .unwrap_or_else(|| text.trim().to_string());
    message.chars().filter(|c| !c.is_control()).take(limits::VENDOR_MESSAGE_CHARS).collect()
}

/// A transport failure without the URL reqwest puts in its own message: the endpoint is the
/// runner's, and an error line is not the place to repeat it.
fn transport_message(error: &reqwest::Error) -> String {
    let kind = if error.is_connect() {
        "connect"
    } else if error.is_timeout() {
        "timeout"
    } else if error.is_redirect() {
        "redirect"
    } else if error.is_body() || error.is_decode() {
        "body"
    } else {
        "request"
    };
    kind.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::providers::fake_server::{script, FakeModelServer, Reply};
    use crate::runtime::providers::{Message, Stop, ToolChoice};

    #[derive(Default)]
    struct Collect(Vec<String>);
    impl DeltaSink for Collect {
        fn text(&mut self, delta: &str) {
            self.0.push(delta.to_string());
        }
    }

    fn request() -> ModelRequest {
        ModelRequest {
            model: "m".into(),
            system: None,
            messages: vec![Message::User("hi".into())],
            tools: vec![],
            choice: ToolChoice::Auto,
            max_output_tokens: 64,
            pictures: Vec::new(),
            result_pictures: Vec::new(),
        }
    }

    const ALL: [Dialect; 3] = [Dialect::Anthropic, Dialect::OpenAiChat { include_usage: false }, Dialect::Ollama];

    /// A server the app runs that knows its model by another name gets that name, whatever the
    /// conversation picked; any other runner's request names the picked model.
    #[tokio::test]
    async fn a_served_model_name_replaces_the_picked_one() {
        let dialect = Dialect::OpenAiChat { include_usage: false };
        for (served, sent) in [(Some("qwen3.8:27b"), "qwen3.8:27b"), (None, "m")] {
            let server = FakeModelServer::start().await;
            server.push(script::text(dialect, &["ok"]));
            let runner = HttpRunner {
                r#type: "openai-compat".into(),
                base_url: server.base_url(),
                served_model: served.map(str::to_string),
                ..Default::default()
            };
            let mut http = HttpDialect::of_runner(&runner);
            http.dialect = dialect;
            http.turn(&request(), &mut Collect::default(), &Cancel::new()).await.unwrap();
            assert_eq!(server.seen()[0].body["model"], sent);
        }
    }

    #[tokio::test]
    async fn a_served_body_adds_its_fields_and_overrides_none() {
        let dialect = Dialect::OpenAiChat { include_usage: false };
        let server = FakeModelServer::start().await;
        server.push(script::text(dialect, &["ok"]));
        let extra = serde_json::json!({ "lora": [{ "id": 0, "scale": 1.0 }], "messages": "not this" });
        let runner = HttpRunner {
            r#type: "openai-compat".into(),
            base_url: server.base_url(),
            served_body: extra.as_object().cloned(),
            ..Default::default()
        };
        let mut http = HttpDialect::of_runner(&runner);
        http.dialect = dialect;
        http.turn(&request(), &mut Collect::default(), &Cancel::new()).await.unwrap();
        let body = &server.seen()[0].body;
        assert_eq!(body["lora"], serde_json::json!([{ "id": 0, "scale": 1.0 }]));
        assert!(body["messages"].is_array(), "a field of the request stays: {body}");
    }

    /// Each dialect's text arrives at the sink as the server sends it, before the reply is whole.
    #[tokio::test]
    async fn text_arrives_as_deltas() {
        for dialect in ALL {
            let server = FakeModelServer::start().await;
            server.push(script::text(dialect, &["Hel", "lo", " there."]).paced(std::time::Duration::from_millis(5)));
            let mut sink = Collect::default();
            let reply = HttpDialect::new(dialect, &server.base_url(), Some("k"))
                .turn(&request(), &mut sink, &Cancel::new())
                .await
                .unwrap_or_else(|e| panic!("{dialect:?}: {e:?}"));
            assert_eq!(reply.text, "Hello there.", "{dialect:?}");
            assert_eq!(sink.0.concat(), "Hello there.", "{dialect:?}");
            assert!(sink.0.len() >= 3, "{dialect:?}: streamed, not whole: {:?}", sink.0);
            assert_eq!(reply.stop, Stop::Done);
            let seen = &server.seen()[0];
            assert_eq!(seen.path, dialect.endpoint("").as_str(), "{dialect:?}");
            assert_eq!(seen.body["stream"], true);
            match dialect {
                Dialect::Anthropic => {
                    assert_eq!(seen.header("x-api-key").as_deref(), Some("k"));
                    assert_eq!(seen.header("anthropic-version").as_deref(), Some(super::super::anthropic::VERSION));
                    assert_eq!(seen.header("authorization"), None);
                }
                _ => assert_eq!(seen.header("authorization").as_deref(), Some("Bearer k")),
            }
            assert_eq!(seen.header("origin"), None);
        }
    }

    #[tokio::test]
    async fn a_streamed_call_is_assembled_whole() {
        for dialect in ALL {
            let server = FakeModelServer::start().await;
            server.push(script::calls(dialect, "", &[("call_1", "add_item", r#"{"title":"x"}"#)]));
            let reply = HttpDialect::new(dialect, &server.base_url(), None)
                .turn(&request(), &mut Collect::default(), &Cancel::new())
                .await
                .unwrap_or_else(|e| panic!("{dialect:?}: {e:?}"));
            assert_eq!(reply.calls.len(), 1, "{dialect:?}");
            assert_eq!(reply.calls[0].name, "add_item");
            assert_eq!(reply.calls[0].arguments.parse().expect("object")["title"], "x");
        }
    }

    #[tokio::test]
    async fn usage_is_read_from_the_final_event() {
        for dialect in [Dialect::Anthropic, Dialect::OpenAiChat { include_usage: true }, Dialect::Ollama] {
            let server = FakeModelServer::start().await;
            server.push(script::text(dialect, &["ok"]));
            let reply = HttpDialect::new(dialect, &server.base_url(), None)
                .turn(&request(), &mut Collect::default(), &Cancel::new())
                .await
                .expect("reply");
            assert_eq!((reply.usage.input, reply.usage.output), (script::INPUT_TOKENS, script::OUTPUT_TOKENS), "{dialect:?}");
        }
    }

    #[tokio::test]
    async fn an_error_event_fails_the_turn_with_a_bounded_message() {
        for dialect in ALL {
            let server = FakeModelServer::start().await;
            server.push(script::error(dialect, &"overloaded ".repeat(100)));
            let err = HttpDialect::new(dialect, &server.base_url(), None)
                .turn(&request(), &mut Collect::default(), &Cancel::new())
                .await
                .expect_err("an error event");
            let ModelError::Vendor(message) = err else { panic!("{dialect:?}: {err:?}") };
            assert!(message.starts_with("overloaded"), "{message}");
            assert!(message.chars().count() <= limits::VENDOR_MESSAGE_CHARS);
        }
    }

    #[tokio::test]
    async fn an_oversize_line_or_reply_fails_the_turn() {
        let server = FakeModelServer::start().await;
        // One NDJSON line just over 1 MiB, never ended.
        server.push(Reply::raw("application/x-ndjson", vec![vec![b'x'; limits::STREAM_LINE_BYTES + 1]]));
        let err = HttpDialect::new(Dialect::Ollama, &server.base_url(), None)
            .turn(&request(), &mut Collect::default(), &Cancel::new())
            .await
            .expect_err("an oversize line");
        assert!(matches!(&err, ModelError::Framing(m) if m.contains("1 MiB")), "{err:?}");

        // A reply over 8 MiB in lines that are each fine.
        let line = format!("{}\n", serde_json::json!({ "message": { "role": "assistant", "content": "y".repeat(512 * 1024) }, "done": false }));
        let chunks = vec![line.into_bytes(); 17];
        server.push(Reply::raw("application/x-ndjson", chunks));
        let err = HttpDialect::new(Dialect::Ollama, &server.base_url(), None)
            .turn(&request(), &mut Collect::default(), &Cancel::new())
            .await
            .expect_err("an oversize reply");
        assert!(matches!(&err, ModelError::Framing(m) if m.contains("8 MiB")), "{err:?}");
    }

    /// A status the server refuses with is the vendor's sentence and the status, bounded; a
    /// redirect is not followed — the second server never hears from us.
    #[tokio::test]
    async fn a_refused_request_and_a_redirect_are_failures() {
        let server = FakeModelServer::start().await;
        server.push(Reply::status(400, r#"{"error":"registry.ollama.ai/library/gemma3 does not support tools"}"#));
        let err = HttpDialect::new(Dialect::Ollama, &server.base_url(), None)
            .turn(&request(), &mut Collect::default(), &Cancel::new())
            .await
            .expect_err("400");
        assert_eq!(
            err,
            ModelError::Status { status: 400, message: "registry.ollama.ai/library/gemma3 does not support tools".into() }
        );

        // A body that echoes the key does not carry it into the message.
        server.push(Reply::status(401, r#"{"error":{"message":"invalid x-api-key: sk-test-SECRET-123"}}"#));
        let err = HttpDialect::new(Dialect::Anthropic, &server.base_url(), Some("sk-test-SECRET-123"))
            .turn(&request(), &mut Collect::default(), &Cancel::new())
            .await
            .expect_err("401");
        assert_eq!(err, ModelError::Status { status: 401, message: "invalid x-api-key: ***".into() });

        let elsewhere = FakeModelServer::start().await;
        server.push(Reply::redirect(&format!("{}/v1/messages", elsewhere.base_url())));
        let err = HttpDialect::new(Dialect::Anthropic, &server.base_url(), Some("secret"))
            .turn(&request(), &mut Collect::default(), &Cancel::new())
            .await
            .expect_err("307");
        assert!(matches!(err, ModelError::Status { status: 307, .. }), "{err:?}");
        assert!(elsewhere.seen().is_empty(), "the key went to the redirect's target");
    }

    /// Cancelling mid-stream returns at once and drops the connection — the server sees it go.
    #[tokio::test]
    async fn a_cancel_mid_stream_drops_the_connection() {
        let server = FakeModelServer::start().await;
        server.push(Reply::hang("text/event-stream", b"event: ping\ndata: {\"type\":\"ping\"}\n\n".to_vec()));
        let cancel = Cancel::new();
        let dialect = HttpDialect::new(Dialect::Anthropic, &server.base_url(), None);
        let canceller = {
            let cancel = cancel.clone();
            let server = server.clone();
            tokio::spawn(async move {
                server.wait_for_requests(1).await;
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                cancel.cancel();
            })
        };
        let started = std::time::Instant::now();
        let err = dialect.turn(&request(), &mut Collect::default(), &cancel).await.expect_err("cancelled");
        assert_eq!(err, ModelError::Cancelled);
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        canceller.await.expect("joined");
        assert!(server.wait_for_disconnects(1).await, "the server never saw the connection close");
    }

    /// A server that sends nothing for longer than the silence limit ends the turn.
    #[tokio::test]
    async fn a_silent_server_ends_the_turn() {
        let server = FakeModelServer::start().await;
        server.push(Reply::hang("text/event-stream", Vec::new()));
        let err = HttpDialect::new(Dialect::OpenAiChat { include_usage: false }, &server.base_url(), None)
            .with_silence(std::time::Duration::from_millis(200))
            .turn(&request(), &mut Collect::default(), &Cancel::new())
            .await
            .expect_err("silent");
        assert_eq!(err, ModelError::Silent);
    }
}
