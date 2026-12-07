//! The app's own binary as an MCP server over stdio (`<binary> --mcp`): what an agent on this
//! computer runs to reach the feature's tools (`base::external`).
//!
//! It holds no tools and decides nothing. It reads newline-delimited JSON-RPC from stdin (the MCP
//! stdio transport), POSTs each message to the URL in `endpoint.json` — the app's external grant on
//! its MCP proxy, which serves `tools/list` and `tools/call` from the tool gate — and writes each
//! JSON reply as one line to stdout; nothing for a notification (HTTP 202). stdout carries only
//! JSON-RPC; what the shim has to say goes to stderr.
//!
//! - **No `endpoint.json`**: the setting is off. Every request is answered with a JSON-RPC error
//!   that tells the person, in Korean and English, to turn it on in the app's settings.
//! - **Connection refused**: the app is not running (the file is a quit's leftover). The shim starts
//!   the app once — `open -g -a <bundle>` inside a macOS bundle, else this binary with no arguments,
//!   detached — waits up to 20 s for an endpoint that accepts a connection, and tries again.
//! - **Under a session the app launched**: when one of the shim's ancestors is the pid in
//!   `endpoint.json`, the agent is one of the app's own sessions, which already has the tools
//!   through its session's grant. The shim then answers here, through the same MCP handler with no
//!   tools — `initialize` as usual, `tools/list` empty — and never contacts the app, so the agent
//!   does not see every tool twice and is not asked twice for every write.
//!
//! The protocol headers an HTTP client adds are the shim's to add: `mcp-protocol-version` once
//! `initialize` was answered (2025 revisions), or the version, method and name a 2026-07-28 message
//! carries in its `_meta`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine as _;
use futures::future::BoxFuture;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};

use super::endpoint::{self, Endpoint};
use crate::runtime::toolhost::limits::Refusal;
use crate::runtime::toolhost::mcp_http::handler::{self, LaunchGate, ProtocolHeaders};
use crate::runtime::toolhost::{ToolOutcome, ToolSpec};

/// How far up the process tree the shim looks for the app.
const ANCESTRY_DEPTH: usize = 16;
/// How long a started app has to open its endpoint.
const LAUNCH_WAIT: Duration = Duration::from_secs(20);
/// How often the endpoint is looked at while waiting.
const POLL: Duration = Duration::from_millis(200);
/// A loopback connection either opens at once or not at all.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
/// Where a 2026-07-28 message names its protocol version (`mcp_http::wire::VERSION_KEY`).
const VERSION_KEY: &str = "io.modelcontextprotocol/protocolVersion";

/// `<binary> --mcp`. Returns the process's exit code: 0 when stdin closed, 1 when the shim could not
/// start at all.
pub fn run() -> i32 {
    let Some(data) = endpoint::app_data_dir() else {
        log("이 사용자의 데이터 폴더를 찾지 못했습니다 / no data folder for this user");
        return 1;
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build() {
        Ok(runtime) => runtime,
        Err(e) => {
            log(&format!("runtime: {e}"));
            return 1;
        }
    };
    let ancestors = ancestry(std::process::id(), parent_of, ANCESTRY_DEPTH);
    let shim = Arc::new(Shim::new(endpoint::file_in(&data), ancestors, Box::new(launch_app), LAUNCH_WAIT));
    runtime.block_on(shim.serve(tokio::io::stdin(), tokio::io::stdout()));
    // Nothing is left to wait for: stdin is closed and every reply written.
    runtime.shutdown_background();
    0
}

fn log(message: &str) {
    eprintln!("[{} --mcp] {message}", env!("BRAND_SLUG"));
}

/// What starts the app.
pub(crate) type Launch = Box<dyn Fn() -> Result<(), String> + Send + Sync>;

/// One shim: where the endpoint file is, who its ancestors are, and how to start the app.
pub(crate) struct Shim {
    file: PathBuf,
    ancestors: Vec<u32>,
    launch: Launch,
    wait: Duration,
    client: reqwest::Client,
    /// The app is started at most once per shim.
    launched: AtomicBool,
    /// The protocol version `initialize` settled on (2025 revisions), for `mcp-protocol-version`.
    negotiated: Mutex<Option<String>>,
}

/// The protocol headers one message is sent with.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Headers {
    version: Option<String>,
    method: Option<String>,
    name: Option<String>,
}

impl Headers {
    fn protocol(&self) -> ProtocolHeaders<'_> {
        ProtocolHeaders { version: self.version.as_deref(), method: self.method.as_deref(), name: self.name.as_deref() }
    }
}

/// How the app answered one POST.
enum Posted {
    /// 202, or a success with no body: a notification.
    Nothing,
    Json(Value),
    /// Neither: the HTTP status.
    Unreadable(u16),
}

impl Shim {
    pub(crate) fn new(file: PathBuf, ancestors: Vec<u32>, launch: Launch, wait: Duration) -> Shim {
        let client = crate::http::builder()
            // Loopback only: never through a proxy the environment names.
            .no_proxy()
            .connect_timeout(CONNECT_TIMEOUT)
            .build()
            .unwrap_or_else(|_| crate::http::client());
        Shim { file, ancestors, launch, wait, client, launched: AtomicBool::new(false), negotiated: Mutex::new(None) }
    }

    /// Answers every line of `input` on `output` until `input` closes, then waits for the answers
    /// still on their way. Each message is answered on its own task: a write waiting for approval
    /// does not hold up a `ping` or a `tools/list` behind it.
    pub(crate) async fn serve<R, W>(self: Arc<Self>, input: R, output: W)
    where
        R: AsyncRead + Unpin,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let writer = tokio::spawn(async move {
            let mut output = output;
            while let Some(line) = rx.recv().await {
                let written = async {
                    output.write_all(line.as_bytes()).await?;
                    output.write_all(b"\n").await?;
                    output.flush().await
                };
                if written.await.is_err() {
                    break;
                }
            }
        });
        let mut lines = BufReader::new(input).lines();
        let mut tasks = tokio::task::JoinSet::new();
        loop {
            match lines.next_line().await {
                Ok(Some(line)) if line.trim().is_empty() => {}
                Ok(Some(line)) => {
                    let shim = Arc::clone(&self);
                    let tx = tx.clone();
                    tasks.spawn(async move {
                        if let Some(reply) = shim.answer(&line).await {
                            let _ = tx.send(reply);
                        }
                    });
                }
                Ok(None) => break,
                Err(e) => {
                    log(&format!("stdin: {e}"));
                    break;
                }
            }
            while tasks.try_join_next().is_some() {}
        }
        while tasks.join_next().await.is_some() {}
        drop(tx);
        let _ = writer.await;
    }

    /// The line to write for one incoming line, or `None` (a notification, or a client's response).
    async fn answer(&self, line: &str) -> Option<String> {
        let Ok(message) = serde_json::from_str::<Value>(line) else {
            return Some(rpc_error(&Value::Null, -32700, "Parse error"));
        };
        // No method: a response to a request of ours. The shim sends none.
        message.get("method")?;
        let id = message.get("id").cloned();
        let found = match endpoint::read(&self.file) {
            Ok(Some(found)) => found,
            Ok(None) => return id.map(|id| rpc_error(&id, -32001, &off_message())),
            Err(e) => {
                log(&e);
                return id.map(|id| rpc_error(&id, -32001, &unreadable_message()));
            }
        };
        let negotiated = self.negotiated.lock().ok().and_then(|held| held.clone());
        let headers = headers_for(&message, negotiated);
        if self.ancestors.contains(&found.pid) {
            return answer_here(message, &headers).await;
        }
        self.forward(found, line, &message, &headers, id).await
    }

    async fn forward(&self, mut found: Endpoint, line: &str, message: &Value, headers: &Headers, id: Option<Value>) -> Option<String> {
        let mut started = false;
        loop {
            match self.post(&found.url, line, headers).await {
                Ok(Posted::Nothing) => return None,
                Ok(Posted::Json(reply)) => {
                    self.keep_version(message, &reply);
                    return Some(reply.to_string());
                }
                Ok(Posted::Unreadable(status)) => {
                    return id.map(|id| rpc_error(&id, -32603, &format!("The app answered HTTP {status} without a JSON-RPC reply.")));
                }
                Err(e) if e.is_connect() && !started => {
                    started = true;
                    match self.start_app().await {
                        Some(fresh) => found = fresh,
                        None => return id.map(|id| rpc_error(&id, -32001, &not_running_message())),
                    }
                }
                Err(e) => {
                    log(&format!("POST: {e}"));
                    return id.map(|id| rpc_error(&id, -32603, &not_running_message()));
                }
            }
        }
    }

    async fn post(&self, url: &str, body: &str, headers: &Headers) -> Result<Posted, reqwest::Error> {
        let mut request = self
            .client
            .post(url)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .header(reqwest::header::ACCEPT, "application/json, text/event-stream")
            .body(body.to_string());
        for (name, value) in [("mcp-protocol-version", &headers.version), ("mcp-method", &headers.method), ("mcp-name", &headers.name)] {
            if let Some(value) = value {
                request = request.header(name, value);
            }
        }
        let response = request.send().await?;
        let status = response.status();
        let bytes = response.bytes().await?;
        if bytes.is_empty() {
            return Ok(if status.is_success() { Posted::Nothing } else { Posted::Unreadable(status.as_u16()) });
        }
        Ok(match serde_json::from_slice::<Value>(&bytes) {
            Ok(reply) if reply.is_object() => Posted::Json(reply),
            _ => Posted::Unreadable(status.as_u16()),
        })
    }

    /// Keeps the version an `initialize` reply settled on, for the requests after it.
    fn keep_version(&self, message: &Value, reply: &Value) {
        if message["method"] != "initialize" {
            return;
        }
        if let (Some(version), Ok(mut held)) = (reply["result"]["protocolVersion"].as_str(), self.negotiated.lock()) {
            *held = Some(version.to_string());
        }
    }

    /// Starts the app (once per shim) and waits for an endpoint that accepts a connection.
    async fn start_app(&self) -> Option<Endpoint> {
        if !self.launched.swap(true, Ordering::SeqCst) {
            log("앱을 시작합니다 / starting the app");
            if let Err(e) = (self.launch)() {
                log(&format!("앱을 시작하지 못했습니다 / could not start the app: {e}"));
            }
        }
        let deadline = Instant::now() + self.wait;
        while Instant::now() < deadline {
            if let Ok(Some(found)) = endpoint::read(&self.file) {
                if connectable(&found.url).await {
                    return Some(found);
                }
            }
            tokio::time::sleep(POLL).await;
        }
        None
    }
}

/// The headers `message` is sent with: a 2026-07-28 message's own version, method and name
/// (`tools/call`'s tool, `resources/read`'s URI), else the version `initialize` settled on.
pub(crate) fn headers_for(message: &Value, negotiated: Option<String>) -> Headers {
    let method = message["method"].as_str();
    let params = &message["params"];
    if let Some(asked) = params.get("_meta").and_then(|meta| meta.get(VERSION_KEY)).and_then(Value::as_str) {
        let name = match method {
            Some("tools/call" | "prompts/get") => params["name"].as_str(),
            Some("resources/read") => params["uri"].as_str(),
            _ => None,
        };
        return Headers { version: Some(asked.to_string()), method: method.map(str::to_string), name: name.map(header_text) };
    }
    Headers { version: negotiated, method: None, name: None }
}

/// A header value for `text`: as it is when it is printable ASCII with no space at either end, else
/// the `=?base64?…?=` form the handler decodes.
fn header_text(text: &str) -> String {
    let plain = text.trim() == text && text.bytes().all(|b| (0x20..=0x7e).contains(&b));
    if plain {
        text.to_string()
    } else {
        format!("=?base64?{}?=", base64::engine::general_purpose::STANDARD.encode(text))
    }
}

/// The answer under a session the app launched: the MCP handler over no tools.
async fn answer_here(message: Value, headers: &Headers) -> Option<String> {
    handler::handle(message, headers.protocol(), &NoTools).await.json.map(|reply| reply.to_string())
}

/// A gate with nothing behind it.
struct NoTools;

impl LaunchGate for NoTools {
    fn list(&self) -> BoxFuture<'_, Vec<ToolSpec>> {
        Box::pin(async { Vec::new() })
    }

    fn call<'a>(&'a self, _name: &'a str, _arguments: Value) -> BoxFuture<'a, ToolOutcome> {
        Box::pin(async { Refusal::NoTools.outcome() })
    }
}

async fn connectable(url: &str) -> bool {
    let Ok(url) = url::Url::parse(url) else { return false };
    let (Some(host), Some(port)) = (url.host_str(), url.port()) else { return false };
    matches!(
        tokio::time::timeout(CONNECT_TIMEOUT, tokio::net::TcpStream::connect((host, port))).await,
        Ok(Ok(_))
    )
}

fn rpc_error(id: &Value, code: i64, message: &str) -> String {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } }).to_string()
}

fn off_message() -> String {
    let product = env!("BRAND_PRODUCT_NAME");
    format!(
        "{product}의 도구를 쓰려면 {product}의 설정 › AI 에이전트 › 이 컴퓨터의 에이전트에서 「이 컴퓨터의 에이전트가 {product}의 기능을 쓰게 하기」를 켜세요. / \
         To use {product}'s tools, turn on \"Let agents on this computer use {product}'s features\" in {product}'s Settings › AI agents › Agents on this computer."
    )
}

fn not_running_message() -> String {
    let product = env!("BRAND_PRODUCT_NAME");
    format!(
        "{product}에 연결하지 못했습니다. {product}를 연 뒤 다시 시도하세요. / \
         Could not reach {product}. Open {product}, then try again."
    )
}

fn unreadable_message() -> String {
    let product = env!("BRAND_PRODUCT_NAME");
    format!(
        "{product}의 연결 정보를 읽지 못했습니다. {product}의 설정에서 이 기능을 껐다가 다시 켜 보세요. / \
         Could not read {product}'s connection file. Turn the setting off and on again in {product}'s settings."
    )
}

/// The ancestors of `pid`, nearest first, at most `depth` of them: each `parent_of` the one before,
/// stopping at the first that is unknown, the system's first process (0 or 1), or already seen.
pub(crate) fn ancestry(pid: u32, parent_of: impl Fn(u32) -> Option<u32>, depth: usize) -> Vec<u32> {
    let mut found = Vec::new();
    let mut at = pid;
    while found.len() < depth {
        match parent_of(at) {
            Some(parent) if parent > 1 && parent != pid && !found.contains(&parent) => {
                found.push(parent);
                at = parent;
            }
            _ => break,
        }
    }
    found
}

/// `ps -o ppid= -p <pid>` (macOS, Linux). None on Windows, where the check is skipped.
fn parent_of(pid: u32) -> Option<u32> {
    if cfg!(windows) {
        return None;
    }
    let output = std::process::Command::new("ps")
        .args(["-o", "ppid=", "-p", &pid.to_string()])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8_lossy(&output.stdout).trim().parse().ok()
}

/// The `.app` bundle `exe` runs in, when it is `<bundle>.app/Contents/MacOS/<binary>`.
pub(crate) fn bundle_of(exe: &Path) -> Option<PathBuf> {
    let macos = exe.parent()?;
    let contents = macos.parent()?;
    let bundle = contents.parent()?;
    (macos.file_name()? == "MacOS" && contents.file_name()? == "Contents" && bundle.extension()? == "app")
        .then(|| bundle.to_path_buf())
}

/// Starts the app, detached from the shim and from its stdio (stdout is the agent's channel): the
/// bundle through LaunchServices in the background on macOS (so it starts as the app, with its
/// own environment), this binary with no arguments otherwise. A running app takes a second launch
/// as a request for a window (single instance), which is not what happens here — the endpoint was
/// refused, so none runs.
fn launch_app() -> Result<(), String> {
    let exe = std::env::current_exe().and_then(|exe| exe.canonicalize()).map_err(|e| e.to_string())?;
    let mut command = match bundle_of(&exe).filter(|_| cfg!(target_os = "macos")) {
        Some(bundle) => {
            let mut open = std::process::Command::new("/usr/bin/open");
            open.arg("-g").arg("-a").arg(bundle);
            open
        }
        None => std::process::Command::new(&exe),
    };
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        // DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP
        command.creation_flags(0x0000_0008 | 0x0000_0200);
    }
    command.spawn().map(drop).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::atomic::AtomicUsize;

    use http_body_util::{BodyExt as _, Full};
    use hyper::body::Bytes;

    /// One request the fake app received: its headers (lower-case names) and its message.
    type Seen = Arc<Mutex<Vec<(HashMap<String, String>, Value)>>>;

    /// A fake app endpoint at `http://127.0.0.1:<port>/mcp/cap`: answers each message with
    /// `answer`'s status and body, and keeps what it received.
    async fn fake_app(answer: fn(&Value) -> (u16, Option<Value>)) -> (String, Seen) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp/cap", listener.local_addr().unwrap());
        let seen: Seen = Arc::default();
        let sink = Arc::clone(&seen);
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let sink = Arc::clone(&sink);
                tokio::spawn(async move {
                    let service = hyper::service::service_fn(move |request: hyper::Request<hyper::body::Incoming>| {
                        let sink = Arc::clone(&sink);
                        async move {
                            let headers = request
                                .headers()
                                .iter()
                                .map(|(k, v)| (k.as_str().to_string(), v.to_str().unwrap_or_default().to_string()))
                                .collect();
                            let body = request.into_body().collect().await.unwrap().to_bytes();
                            let message: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                            let (status, reply) = answer(&message);
                            sink.lock().unwrap().push((headers, message));
                            let body = reply.map(|r| r.to_string()).unwrap_or_default();
                            Ok::<_, std::convert::Infallible>(
                                hyper::Response::builder().status(status).body(Full::new(Bytes::from(body))).unwrap(),
                            )
                        }
                    });
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(hyper_util::rt::TokioIo::new(stream), service)
                        .await;
                });
            }
        });
        (url, seen)
    }

    /// What a working app answers.
    fn app_answers(message: &Value) -> (u16, Option<Value>) {
        let Some(id) = message.get("id") else { return (202, None) };
        let result = match message["method"].as_str() {
            Some("initialize") => json!({ "protocolVersion": "2025-06-18", "capabilities": { "tools": {} }, "serverInfo": { "name": "ari-tool-host", "version": "1" } }),
            Some("tools/list") => json!({ "tools": [{ "name": "list_items", "inputSchema": { "type": "object" } }] }),
            _ => json!({}),
        };
        (200, Some(json!({ "jsonrpc": "2.0", "id": id, "result": result })))
    }

    /// A shim over `file`, its stdin and stdout as two pipes, serving on its own task.
    struct Running {
        stdin: tokio::io::DuplexStream,
        stdout: tokio::io::Lines<tokio::io::BufReader<tokio::io::DuplexStream>>,
        served: tokio::task::JoinHandle<()>,
    }

    fn running(file: PathBuf, ancestors: Vec<u32>, launch: Launch, wait: Duration) -> Running {
        let shim = Arc::new(Shim::new(file, ancestors, launch, wait));
        let (stdin, input) = tokio::io::duplex(1 << 16);
        let (output, stdout) = tokio::io::duplex(1 << 16);
        let served = tokio::spawn(shim.serve(input, output));
        Running { stdin, stdout: tokio::io::BufReader::new(stdout).lines(), served }
    }

    impl Running {
        async fn send(&mut self, message: Value) {
            self.send_line(&message.to_string()).await;
        }

        async fn send_line(&mut self, line: &str) {
            self.stdin.write_all(format!("{line}\n").as_bytes()).await.unwrap();
        }

        async fn reply(&mut self) -> Value {
            let line = tokio::time::timeout(Duration::from_secs(10), self.stdout.next_line()).await.expect("a reply").unwrap().expect("a line");
            serde_json::from_str(&line).expect("one JSON value per line")
        }

        /// Closes stdin; every line written after the last `reply`.
        async fn close(mut self) -> Vec<Value> {
            self.stdin.shutdown().await.unwrap();
            drop(self.stdin);
            self.served.await.unwrap();
            let mut rest = Vec::new();
            while let Some(line) = self.stdout.next_line().await.unwrap() {
                rest.push(serde_json::from_str(&line).unwrap());
            }
            rest
        }
    }

    fn no_launch() -> Launch {
        Box::new(|| panic!("the app must not be started"))
    }

    fn initialize(id: u64) -> Value {
        json!({ "jsonrpc": "2.0", "id": id, "method": "initialize", "params": { "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "agent", "version": "1" } } })
    }

    /// The setting is off (no `endpoint.json`): every request gets an error that says where to turn
    /// it on; a notification gets nothing; a line that is not JSON gets a parse error.
    #[tokio::test]
    async fn without_an_endpoint_every_request_is_told_to_turn_the_setting_on() {
        let root = tempfile::tempdir().unwrap();
        let mut shim = running(endpoint::file_in(root.path()), Vec::new(), no_launch(), Duration::ZERO);
        shim.send(initialize(1)).await;
        let reply = shim.reply().await;
        assert_eq!(reply["id"], 1);
        let message = reply["error"]["message"].as_str().unwrap();
        assert!(message.contains("설정") && message.contains("Settings"), "{message}");
        assert!(message.contains(env!("BRAND_PRODUCT_NAME")), "{message}");
        shim.send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })).await;
        shim.send(json!({ "jsonrpc": "2.0", "id": "two", "method": "tools/list" })).await;
        let reply = shim.reply().await;
        assert_eq!(reply["id"], "two", "the notification was not answered");
        assert!(reply["error"]["message"].is_string());
        shim.send_line("not json").await;
        let reply = shim.reply().await;
        assert_eq!(reply["error"]["code"], -32700);
        assert_eq!(reply["id"], Value::Null);
        assert!(shim.close().await.is_empty());
    }

    /// Each message goes to the app and each JSON reply comes back as one line; a notification's 202
    /// writes nothing; after `initialize` every request carries the version it settled on.
    #[tokio::test]
    async fn messages_are_carried_to_the_app_and_a_202_writes_nothing() {
        let root = tempfile::tempdir().unwrap();
        let file = endpoint::file_in(root.path());
        let (url, seen) = fake_app(app_answers).await;
        endpoint::write(&file, &Endpoint { url, pid: u32::MAX }).unwrap();
        let mut shim = running(file, vec![10, 20], no_launch(), Duration::ZERO);

        shim.send(initialize(1)).await;
        assert_eq!(shim.reply().await["result"]["protocolVersion"], "2025-06-18");
        shim.send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })).await;
        shim.send(json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" })).await;
        let reply = shim.reply().await;
        assert_eq!(reply["id"], 2, "nothing was written for the notification");
        assert_eq!(reply["result"]["tools"][0]["name"], "list_items");
        assert!(shim.close().await.is_empty());

        let seen = seen.lock().unwrap().clone();
        let methods: Vec<&str> = seen.iter().map(|(_, m)| m["method"].as_str().unwrap()).collect();
        assert_eq!(methods, ["initialize", "notifications/initialized", "tools/list"]);
        assert_eq!(seen[0].0.get("mcp-protocol-version"), None, "not before initialize was answered");
        assert_eq!(seen[2].0.get("mcp-protocol-version").map(String::as_str), Some("2025-06-18"));
        assert_eq!(seen[2].0.get("content-type").map(String::as_str), Some("application/json"));
    }

    /// Under a session the app launched (its pid is an ancestor), the shim answers here with no tools
    /// and never contacts the app.
    #[tokio::test]
    async fn under_the_apps_own_session_no_tools_are_offered_and_the_app_is_not_contacted() {
        let root = tempfile::tempdir().unwrap();
        let file = endpoint::file_in(root.path());
        let (url, seen) = fake_app(app_answers).await;
        endpoint::write(&file, &Endpoint { url, pid: 4242 }).unwrap();
        let mut shim = running(file, vec![300, 4242, 1000], no_launch(), Duration::ZERO);

        shim.send(initialize(1)).await;
        let reply = shim.reply().await;
        assert_eq!(reply["result"]["protocolVersion"], "2025-06-18");
        assert!(reply["result"]["capabilities"]["tools"].is_object());
        shim.send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })).await;
        shim.send(json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" })).await;
        let reply = shim.reply().await;
        assert_eq!(reply["id"], 2);
        assert_eq!(reply["result"]["tools"], json!([]));
        shim.send(json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": { "name": "add_item", "arguments": {} } })).await;
        assert_eq!(shim.reply().await["result"]["isError"], true);
        assert!(shim.close().await.is_empty());
        assert!(seen.lock().unwrap().is_empty(), "the app was never contacted");
    }

    /// A refused connection (the file is a quit's leftover) starts the app once and waits for its
    /// fresh endpoint; an app that never comes gives a readable error, and is not started again.
    #[tokio::test]
    async fn a_refused_connection_starts_the_app_once_and_retries() {
        // A port nobody listens on.
        let closed = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            format!("http://{}/mcp/old", listener.local_addr().unwrap())
        };
        let root = tempfile::tempdir().unwrap();
        let file = endpoint::file_in(root.path());
        endpoint::write(&file, &Endpoint { url: closed.clone(), pid: 7 }).unwrap();
        let (url, seen) = fake_app(app_answers).await;
        let starts = Arc::new(AtomicUsize::new(0));
        let launch: Launch = {
            let (starts, file) = (Arc::clone(&starts), file.clone());
            Box::new(move || {
                starts.fetch_add(1, Ordering::SeqCst);
                endpoint::write(&file, &Endpoint { url: url.clone(), pid: 8 }).map_err(|e| e.to_string())
            })
        };
        let mut shim = running(file.clone(), Vec::new(), launch, Duration::from_secs(10));
        shim.send(json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" })).await;
        assert_eq!(shim.reply().await["result"]["tools"][0]["name"], "list_items");
        assert_eq!(starts.load(Ordering::SeqCst), 1);
        assert_eq!(seen.lock().unwrap().len(), 1);
        assert!(shim.close().await.is_empty());

        // An app that does not come up.
        endpoint::write(&file, &Endpoint { url: closed, pid: 7 }).unwrap();
        let starts = Arc::new(AtomicUsize::new(0));
        let launch: Launch = {
            let starts = Arc::clone(&starts);
            Box::new(move || {
                starts.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
        };
        let mut shim = running(file, Vec::new(), launch, Duration::from_millis(300));
        shim.send(json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" })).await;
        let message = shim.reply().await["error"]["message"].as_str().unwrap().to_string();
        assert!(message.contains(env!("BRAND_PRODUCT_NAME")), "{message}");
        shim.send(json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" })).await;
        assert!(shim.reply().await["error"].is_object());
        assert_eq!(starts.load(Ordering::SeqCst), 1, "started once per shim");
        assert!(shim.close().await.is_empty());
    }

    /// A 2026-07-28 message carries its own version, method and name; a name that is not plain
    /// ASCII is sent in the form the handler decodes; a 2025 message carries the negotiated version.
    #[test]
    fn the_protocol_headers_come_from_the_message_or_the_negotiated_version() {
        let modern = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "add_item", "arguments": {}, "_meta": { VERSION_KEY: "2026-07-28" } } });
        assert_eq!(
            headers_for(&modern, Some("2025-06-18".into())),
            Headers { version: Some("2026-07-28".into()), method: Some("tools/call".into()), name: Some("add_item".into()) },
        );
        let named = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": "항목 추가", "_meta": { VERSION_KEY: "2026-07-28" } } });
        let header = headers_for(&named, None).name.unwrap();
        assert!(header.starts_with("=?base64?") && header.is_ascii(), "{header}");
        let legacy = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" });
        assert_eq!(headers_for(&legacy, Some("2025-06-18".into())), Headers { version: Some("2025-06-18".into()), method: None, name: None });
        assert_eq!(headers_for(&legacy, None), Headers::default());
    }

    /// The walk up the process tree: nearest first, stopping at the system's first process, a loop,
    /// an unknown parent, or the depth.
    #[test]
    fn ancestry_walks_up_to_the_first_process_and_no_further() {
        let tree: HashMap<u32, u32> = [(50, 40), (40, 30), (30, 1), (1, 0)].into();
        assert_eq!(ancestry(50, |p| tree.get(&p).copied(), 16), vec![40, 30]);
        assert_eq!(ancestry(50, |p| tree.get(&p).copied(), 1), vec![40]);
        assert_eq!(ancestry(99, |p| tree.get(&p).copied(), 16), Vec::<u32>::new());
        let looped: HashMap<u32, u32> = [(5, 6), (6, 7), (7, 6)].into();
        assert_eq!(ancestry(5, |p| looped.get(&p).copied(), 16), vec![6, 7]);
        let back: HashMap<u32, u32> = [(5, 6), (6, 5)].into();
        assert_eq!(ancestry(5, |p| back.get(&p).copied(), 16), vec![6]);
        let deep = |p: u32| Some(p + 1);
        assert_eq!(ancestry(100, deep, 16).len(), 16);
        // The real walk finds this test process's parent.
        #[cfg(unix)]
        assert!(!ancestry(std::process::id(), parent_of, ANCESTRY_DEPTH).is_empty());
    }

    #[test]
    fn the_bundle_is_found_only_from_its_own_binary() {
        assert_eq!(
            bundle_of(Path::new("/Applications/Some App.app/Contents/MacOS/some-app")),
            Some(PathBuf::from("/Applications/Some App.app")),
        );
        assert_eq!(bundle_of(Path::new("/work/target/debug/some-app")), None);
        assert_eq!(bundle_of(Path::new("/x/Some.app/Contents/Resources/bin")), None);
        assert_eq!(bundle_of(Path::new("/x/Some/Contents/MacOS/bin")), None);
    }
}
