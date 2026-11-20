//! Real Node server and official SDK interoperability tests (no desktop launch).
#[cfg(feature = "standalone")]
use super::client::{McpHttpHost, TokenSource};
#[cfg(feature = "standalone")]
use super::{ToolError, ToolName};
use super::{
    handler::{self, LaunchGate, ProtocolHeaders},
    types::project_tool,
    ToolOutcome, ToolSpec,
};
use futures::future::BoxFuture;
use http_body_util::{BodyExt, Full};
use hyper::{body::Bytes, service::service_fn};
use serde_json::{json, Value};
use std::{
    convert::Infallible,
    path::PathBuf,
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::process::Command;
#[cfg(feature = "standalone")]
use {
    base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine},
    hmac::{Hmac, Mac},
    sha2::Sha256,
    std::sync::atomic::{AtomicBool, Ordering},
    std::time::{SystemTime, UNIX_EPOCH},
    tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    tokio::process::{Child, ChildStdout},
};

fn server_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../server")
}
// The real server and the client against it are the `standalone` module's; the official SDK against
// the handler (below) is the proxy's, and runs in every build.
#[cfg(feature = "standalone")]
struct SignedTokens {
    secret: String,
    audience: &'static str,
    alive: AtomicBool,
    issued: Mutex<Vec<Value>>,
}
#[cfg(feature = "standalone")]
impl SignedTokens {
    fn sign(&self, audience: &str) -> String {
        let iat = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let claims = json!({"sub":"local","aud":audience,"iat":iat,"exp":iat+300,"jti":uuid::Uuid::new_v4().to_string()});
        self.issued.lock().unwrap().push(claims.clone());
        let head = URL_SAFE_NO_PAD.encode(br#"{"alg":"HS256","typ":"JWT"}"#);
        let body = format!("{head}.{}", URL_SAFE_NO_PAD.encode(claims.to_string()));
        let mut mac = Hmac::<Sha256>::new_from_slice(self.secret.as_bytes()).unwrap();
        mac.update(body.as_bytes());
        format!(
            "{body}.{}",
            URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
        )
    }
}
#[cfg(feature = "standalone")]
impl TokenSource for SignedTokens {
    fn token(&self) -> BoxFuture<'_, Result<String, ToolError>> {
        Box::pin(async {
            if !self.alive.load(Ordering::SeqCst) {
                return Err(ToolError::Unavailable);
            }
            Ok(self.sign(self.audience))
        })
    }
}
#[cfg(feature = "standalone")]
struct RealServer {
    child: Child,
    _stdout: BufReader<ChildStdout>,
    _directory: tempfile::TempDir,
    origin: String,
    tokens: Arc<SignedTokens>,
}
#[cfg(feature = "standalone")]
impl RealServer {
    async fn start() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let tokens = Arc::new(SignedTokens {
            secret: uuid::Uuid::new_v4().to_string().replace('-', ""),
            audience: "mcp",
            alive: AtomicBool::new(true),
            issued: Mutex::new(vec![]),
        });
        let mut child = Command::new("node")
            .arg(server_dir().join("start.js"))
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("STANDALONE_DATA_DIR", directory.path().join("data"))
            .env("STANDALONE_WEB_DIR", directory.path().join("no-web"))
            .env("STANDALONE_JWT_SECRET", &tokens.secret)
            .env("STANDALONE_CONTROL", "stdin")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("node must be installed");
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let origin = tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                let mut line = String::new();
                assert_ne!(
                    stdout.read_line(&mut line).await.unwrap(),
                    0,
                    "server exited before ready"
                );
                let event: Value = serde_json::from_str(&line).unwrap();
                assert_ne!(event["event"], "error", "server startup failed: {event}");
                if event["event"] == "ready" {
                    break event["origin"].as_str().unwrap().to_owned();
                }
            }
        })
        .await
        .unwrap();
        Self {
            child,
            _stdout: stdout,
            _directory: directory,
            origin,
            tokens,
        }
    }
    async fn stop(&mut self) {
        self.tokens.alive.store(false, Ordering::SeqCst);
        self.child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(b"{\"cmd\":\"stop\"}\n")
            .await
            .unwrap();
        assert!(
            tokio::time::timeout(Duration::from_secs(10), self.child.wait())
                .await
                .unwrap()
                .unwrap()
                .success()
        );
    }
}

#[cfg(feature = "standalone")]
#[tokio::test]
async fn real_server_initialize_list_write_read_validation_and_fresh_mcp_tokens() {
    let mut server = RealServer::start().await;
    let host = McpHttpHost::new(&server.origin, server.tokens.clone()).unwrap();
    let tools = host.list().await.unwrap();
    assert_eq!(
        tools.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(),
        vec!["list_notes", "add_note"]
    );
    assert!(!tools[0].write);
    assert!(tools[1].write);
    let first = server.tokens.issued.lock().unwrap()[0]["iat"]
        .as_u64()
        .unwrap();
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let result = host
        .call(
            &tools[1].name,
            json!({"title":"from Rust MCP","body":"본문","tags":["agent"]}),
            tools[1].timeout,
        )
        .await
        .unwrap();
    assert!(result.ok);
    let value: Value = serde_json::from_str(&result.text).unwrap();
    assert_eq!(value["note"]["title"], "from Rust MCP");
    let read = host
        .call(&tools[0].name, json!({"limit":1}), tools[0].timeout)
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&read.text).unwrap()["notes"][0]["title"],
        "from Rust MCP"
    );
    for args in [
        json!({}),
        json!({"title":42}),
        json!({"title":""}),
        json!({"title":"x","path":"outside"}),
        json!({"title":"x","tags":[1]}),
    ] {
        let refused = host
            .call(&tools[1].name, args, tools[1].timeout)
            .await
            .unwrap();
        assert!(!refused.ok);
        assert!(refused.text.starts_with("Invalid arguments:"));
    }
    let unknown = host
        .call(
            &ToolName::parse("not_listed").unwrap(),
            json!({}),
            Duration::from_secs(60),
        )
        .await
        .unwrap();
    assert!(!unknown.ok);
    assert!(unknown.text.contains("Unknown tool"));
    {
        let issued = server.tokens.issued.lock().unwrap();
        assert_eq!(issued.len(), 11);
        assert!(issued.iter().all(|c| c["aud"] == "mcp"));
        assert!(issued.last().unwrap()["iat"].as_u64().unwrap() > first);
        let ids: std::collections::HashSet<_> =
            issued.iter().map(|c| c["jti"].as_str().unwrap()).collect();
        assert_eq!(ids.len(), issued.len());
    }
    let web_token = server.tokens.sign("web");
    let page = crate::http::client()
        .get(format!("{}/api/notes", server.origin))
        .bearer_auth(web_token)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert!(page["data"]
        .as_array()
        .unwrap()
        .iter()
        .any(|n| n["title"] == "from Rust MCP"));
    server.stop().await;
    assert_eq!(host.list().await, Err(ToolError::Unavailable));
}

#[cfg(feature = "standalone")]
#[tokio::test]
async fn real_server_refuses_a_web_audience_token_on_mcp() {
    let mut server = RealServer::start().await;
    let wrong = Arc::new(SignedTokens {
        secret: server.tokens.secret.clone(),
        audience: "web",
        alive: AtomicBool::new(true),
        issued: Mutex::new(vec![]),
    });
    let host = McpHttpHost::new(&server.origin, wrong).unwrap();
    assert_eq!(host.list().await, Err(ToolError::Unavailable));
    server.stop().await;
}

#[tokio::test]
async fn official_sdk_uses_the_pure_handler_in_both_protocol_eras() {
    struct Gate;
    impl LaunchGate for Gate {
        fn list(&self) -> BoxFuture<'_, Vec<ToolSpec>> {
            Box::pin(async {
                vec![project_tool(&json!({"name":"add_note","description":"Test note","inputSchema":{"type":"object","properties":{"title":{"type":"string"}},"required":["title"],"additionalProperties":false},"annotations":{"readOnlyHint":false}})).unwrap().admit().unwrap()]
            })
        }
        fn call<'a>(&'a self, name: &'a str, args: Value) -> BoxFuture<'a, ToolOutcome> {
            Box::pin(async move {
                let ok = name == "add_note" && args["title"] == "allowed";
                ToolOutcome {
                    ok,
                    text: if ok {
                        "allowed"
                    } else {
                        "The user did not allow this call."
                    }
                    .into(),
                    truncated: false,
                }
            })
        }
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}/api/mcp", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let recorded = seen.clone();
    let listener_task = tokio::spawn(async move {
        let mut jobs = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                accepted=listener.accept()=>{
                    let(socket,_)=accepted.unwrap(); let recorded=recorded.clone();
                    jobs.spawn(async move {
                        let service=service_fn(move |request:hyper::Request<hyper::body::Incoming>| {
                            let recorded=recorded.clone();
                            async move {
                                if request.method()!=hyper::Method::POST {
                                    return Ok::<_,Infallible>(hyper::Response::builder().status(405).header("Allow","POST").body(Full::new(Bytes::new())).unwrap());
                                }
                                let (parts,body)=request.into_parts();
                                let body=body.collect().await.unwrap().to_bytes();
                                let message:Value=serde_json::from_slice(&body).unwrap(); recorded.lock().unwrap().push(message);
                                let get=|key|parts.headers.get(key).and_then(|v|v.to_str().ok());
                                let reply=handler::handle_bytes(&body,ProtocolHeaders{version:get("mcp-protocol-version"),method:get("mcp-method"),name:get("mcp-name")},&Gate).await;
                                Ok(hyper::Response::builder().status(reply.status).header("Content-Type","application/json")
                                    .body(Full::new(Bytes::from(reply.json.map(|v|v.to_string()).unwrap_or_default()))).unwrap())
                            }
                        });
                        let _=hyper::server::conn::http1::Builder::new().serve_connection(hyper_util::rt::TokioIo::new(socket),service).await;
                    });
                }
                _=jobs.join_next(),if !jobs.is_empty()=>{}
            }
        }
    });
    struct Abort(tokio::task::JoinHandle<()>);
    impl Drop for Abort {
        fn drop(&mut self) {
            self.0.abort();
        }
    }
    let _listener = Abort(listener_task);
    let child = Command::new("node")
        .arg(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("src/base/runtime/toolhost/mcp_http/sdk_client.mjs"),
        )
        .env("MCP_TEST_PACKAGE", server_dir().join("package.json"))
        .env("MCP_TEST_URL", origin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let output = tokio::time::timeout(Duration::from_secs(30), child.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    assert!(
        output.status.success(),
        "SDK failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let messages = seen.lock().unwrap();
    assert!(messages.iter().any(|m| m["method"] == "initialize"));
    assert!(messages
        .iter()
        .any(|m| m["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"] == "2026-07-28"));
    assert_eq!(
        messages
            .iter()
            .filter(|m| m["method"] == "tools/call")
            .count(),
        6
    );
}

/// H1: the trait the gate calls, on the real server. The listing arrives admitted — schemas loaded
/// into the subset, the write flag from `readOnlyHint` — and a call reaches the fixed endpoint.
#[cfg(feature = "standalone")]
#[tokio::test]
async fn the_tool_host_trait_admits_the_real_list_and_calls_the_fixed_endpoint() {
    use crate::runtime::ids::ConversationId;
    use crate::runtime::toolhost::{CallPath, GateToken, ToolCaller, ToolHost};
    let mut server = RealServer::start().await;
    let host: Arc<dyn ToolHost> = super::host(&server.origin, server.tokens.clone()).unwrap();
    let conversation: ConversationId = "conv_a".parse().unwrap();
    let caller = ToolCaller { origin: "app://bundled", conversation_id: &conversation, turn_id: "", path: CallPath::Loop };
    let tools = host.list(&caller).await.unwrap();
    let flags: Vec<(&str, bool)> = tools.iter().map(|t| (t.name.as_str(), t.write)).collect();
    assert_eq!(flags, [("list_notes", false), ("add_note", true)]);
    assert!(tools[1].input_schema.validate(&json!({}), "arguments").is_some(), "the schema was loaded, not passed through");

    let token = GateToken::new();
    let added = host.call(&token, &caller, &tools[1].name, json!({"title":"through the trait"})).await.unwrap();
    assert!(added.ok, "{added:?}");
    let read = host.call(&token, &caller, &tools[0].name, json!({"limit":1})).await.unwrap();
    assert!(read.text.contains("through the trait"), "{read:?}");
    server.stop().await;
    assert_eq!(host.list(&caller).await, Err(ToolError::Unavailable), "no server, no list");
}
