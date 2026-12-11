#[cfg(any(feature = "standalone", feature = "servers"))]
use {
    super::{client::TokenSource, ToolError},
    futures::future::BoxFuture,
    std::sync::atomic::Ordering,
};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    sync::{
        atomic::{AtomicBool, AtomicUsize},
        Arc, Mutex,
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    task::JoinHandle,
};

#[derive(Default)]
pub(super) struct Tokens {
    pub count: AtomicUsize,
    pub stopped: AtomicBool,
}
#[cfg(any(feature = "standalone", feature = "servers"))]
impl TokenSource for Tokens {
    fn token(&self) -> BoxFuture<'_, Result<String, ToolError>> {
        Box::pin(async {
            if self.stopped.load(Ordering::SeqCst) {
                return Err(ToolError::Unavailable);
            }
            Ok(format!(
                "test-token-{}",
                self.count.fetch_add(1, Ordering::SeqCst)
            ))
        })
    }
}

#[derive(Clone, Debug)]
pub(super) struct Request {
    pub path: String,
    pub headers: BTreeMap<String, String>,
    pub json: Value,
}

pub(super) struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub chunk_size: Option<usize>,
    pub delay: Duration,
    pub linger: Duration,
}
impl Response {
    pub fn raw(status: u16, content_type: &str, body: impl Into<Vec<u8>>) -> Self {
        Self {
            status,
            headers: vec![("Content-Type".into(), content_type.into())],
            body: body.into(),
            chunk_size: None,
            delay: Duration::ZERO,
            linger: Duration::ZERO,
        }
    }
    pub fn json(value: Value) -> Self {
        Self::raw(200, "application/json", value.to_string())
    }
    pub fn result(req: &Request, result: Value) -> Self {
        Self::json(json!({"jsonrpc":"2.0", "id":req.json["id"], "result":result}))
    }
    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }
}

pub(super) fn standard(req: &Request) -> Response {
    match req.json["method"].as_str().unwrap() {
        "initialize" => Response::result(
            req,
            json!({"protocolVersion":"2025-11-25", "capabilities":{"tools":{}}, "serverInfo":{"name":"test","version":"1"}}),
        ),
        "notifications/initialized" => Response::raw(202, "", ""),
        "tools/list" => Response::result(req, json!({"tools":[tool()]})),
        _ => Response::result(req, json!({"content":[{"type":"text", "text":"done"}]})),
    }
}

pub(super) fn tool() -> Value {
    json!({"name":"add_item", "description":"Add an item", "inputSchema":{"type":"object","additionalProperties":false}, "annotations":{"readOnlyHint":false}})
}

pub(super) struct Server {
    pub origin: String,
    pub requests: Arc<Mutex<Vec<Request>>>,
    task: JoinHandle<()>,
}
impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl Server {
    pub async fn start(
        handler: impl Fn(usize, &Request) -> Response + Send + Sync + 'static,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = requests.clone();
        let handler = Arc::new(handler);
        let task = tokio::spawn(async move {
            let mut jobs = tokio::task::JoinSet::new();
            loop {
                tokio::select! {
                    accepted = listener.accept() => {
                        let (mut socket, _) = accepted.unwrap();
                        let handler = handler.clone();
                        let recorded = recorded.clone();
                        jobs.spawn(async move {
                            let mut bytes = Vec::new();
                            let boundary = loop {
                                let mut buffer = [0; 4096];
                                let n = socket.read(&mut buffer).await.unwrap_or(0);
                                if n == 0 { return; }
                                bytes.extend_from_slice(&buffer[..n]);
                                if let Some(pos) = bytes.windows(4).position(|b| b == b"\r\n\r\n") { break pos + 4; }
                                assert!(bytes.len() < 64 * 1024);
                            };
                            let head = String::from_utf8(bytes[..boundary].to_vec()).unwrap();
                            let headers: BTreeMap<String, String> = head.lines().skip(1).filter_map(|line| line.split_once(':'))
                                .map(|(k,v)| (k.to_ascii_lowercase(),v.trim().to_owned())).collect();
                            let length: usize = headers.get("content-length").map(|s| s.parse().unwrap()).unwrap_or(0);
                            while bytes.len() < boundary + length {
                                let mut buffer = [0; 4096];
                                let n = socket.read(&mut buffer).await.unwrap_or(0);
                                if n == 0 { return; }
                                bytes.extend_from_slice(&buffer[..n]);
                            }
                            let request = Request { path: head.lines().next().unwrap().split_whitespace().nth(1).unwrap().into(),
                                headers, json: serde_json::from_slice(&bytes[boundary..boundary + length]).unwrap_or(Value::Null) };
                            let index = { let mut r = recorded.lock().unwrap(); let index = r.len(); r.push(request.clone()); index };
                            let reply = handler(index, &request);
                            tokio::time::sleep(reply.delay).await;
                            let mut head = format!("HTTP/1.1 {} Test\r\nConnection: close\r\n", reply.status);
                            for (key, value) in reply.headers { head.push_str(&format!("{key}: {value}\r\n")); }
                            if reply.chunk_size.is_some() { head.push_str("Transfer-Encoding: chunked\r\n\r\n"); }
                            else { head.push_str(&format!("Content-Length: {}\r\n\r\n", reply.body.len())); }
                            if socket.write_all(head.as_bytes()).await.is_err() { return; }
                            if let Some(size) = reply.chunk_size {
                                for chunk in reply.body.chunks(size) {
                                    if socket.write_all(format!("{:x}\r\n",chunk.len()).as_bytes()).await.is_err()
                                        || socket.write_all(chunk).await.is_err() || socket.write_all(b"\r\n").await.is_err() { return; }
                                }
                                tokio::time::sleep(reply.linger).await;
                                let _ = socket.write_all(b"0\r\n\r\n").await;
                            } else { let _ = socket.write_all(&reply.body).await; }
                        });
                    }
                    _ = jobs.join_next(), if !jobs.is_empty() => {}
                }
            }
        });
        Self {
            origin,
            requests,
            task,
        }
    }
}
