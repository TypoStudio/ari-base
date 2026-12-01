//! The standalone server's own tools — the sample's, `server/notes` — through the base's MCP client
//! (`runtime::toolhost::mcp_http`), on the real Node server (no desktop launch). The base tests its
//! client and handler against the official SDK without them (`mcp_http::interop_tests`).
use crate::runtime::ids::ConversationId;
use crate::runtime::toolhost::mcp_http::{host as mcp_host, TokenSource};
use crate::runtime::toolhost::{CallPath, GateToken, ToolCaller, ToolError, ToolHost, ToolName};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use futures::future::BoxFuture;
use hmac::{Hmac, Mac};
use serde_json::{json, Value};
use sha2::Sha256;
use std::{
    path::PathBuf,
    process::Stdio,
    sync::atomic::{AtomicBool, Ordering},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdout, Command};

fn server_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../server")
}

struct SignedTokens {
    secret: String,
    audience: &'static str,
    alive: AtomicBool,
    issued: Mutex<Vec<Value>>,
}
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
struct RealServer {
    child: Child,
    _stdout: BufReader<ChildStdout>,
    _directory: tempfile::TempDir,
    origin: String,
    tokens: Arc<SignedTokens>,
}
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

#[tokio::test]
async fn real_server_initialize_list_write_read_validation_and_fresh_mcp_tokens() {
    let mut server = RealServer::start().await;
    let host = mcp_host(&server.origin, server.tokens.clone()).unwrap();
    let conversation: ConversationId = "conv_a".parse().unwrap();
    let caller = ToolCaller { origin: "app://bundled", conversation_id: &conversation, turn_id: "", path: CallPath::Loop, principal: None };
    let token = GateToken::for_tests();
    let tools = host.list(&caller).await.unwrap();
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
        .call(&token, &caller, &tools[1].name, json!({"title":"from Rust MCP","body":"본문","tags":["agent"]}))
        .await
        .unwrap();
    assert!(result.ok);
    let value: Value = serde_json::from_str(&result.text).unwrap();
    assert_eq!(value["note"]["title"], "from Rust MCP");
    let read = host.call(&token, &caller, &tools[0].name, json!({"limit":1})).await.unwrap();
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
        let refused = host.call(&token, &caller, &tools[1].name, args).await.unwrap();
        assert!(!refused.ok);
        assert!(refused.text.starts_with("Invalid arguments:"));
    }
    let unknown = host.call(&token, &caller, &ToolName::parse("not_listed").unwrap(), json!({})).await.unwrap();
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
    assert_eq!(host.list(&caller).await, Err(ToolError::Unavailable));
}

#[tokio::test]
async fn real_server_refuses_a_web_audience_token_on_mcp() {
    let mut server = RealServer::start().await;
    let wrong = Arc::new(SignedTokens {
        secret: server.tokens.secret.clone(),
        audience: "web",
        alive: AtomicBool::new(true),
        issued: Mutex::new(vec![]),
    });
    let host = mcp_host(&server.origin, wrong).unwrap();
    let conversation: ConversationId = "conv_a".parse().unwrap();
    let caller = ToolCaller { origin: "app://bundled", conversation_id: &conversation, turn_id: "", path: CallPath::Loop, principal: None };
    assert_eq!(host.list(&caller).await, Err(ToolError::Unavailable));
    server.stop().await;
}


/// H1: the trait the gate calls, on the real server. The listing arrives admitted — schemas loaded
/// into the subset, the write flag from `readOnlyHint` — and a call reaches the fixed endpoint.
#[tokio::test]
async fn the_tool_host_trait_admits_the_real_list_and_calls_the_fixed_endpoint() {
    let mut server = RealServer::start().await;
    let host: Arc<dyn ToolHost> = mcp_host(&server.origin, server.tokens.clone()).unwrap();
    let conversation: ConversationId = "conv_a".parse().unwrap();
    let caller = ToolCaller { origin: "app://bundled", conversation_id: &conversation, turn_id: "", path: CallPath::Loop, principal: None };
    let tools = host.list(&caller).await.unwrap();
    let flags: Vec<(&str, bool)> = tools.iter().map(|t| (t.name.as_str(), t.write)).collect();
    assert_eq!(flags, [("list_notes", false), ("add_note", true)]);
    assert!(tools[1].input_schema.validate(&json!({}), "arguments").is_some(), "the schema was loaded, not passed through");

    let token = GateToken::for_tests();
    let added = host.call(&token, &caller, &tools[1].name, json!({"title":"through the trait"})).await.unwrap();
    assert!(added.ok, "{added:?}");
    let read = host.call(&token, &caller, &tools[0].name, json!({"limit":1})).await.unwrap();
    assert!(read.text.contains("through the trait"), "{read:?}");
    server.stop().await;
    assert_eq!(host.list(&caller).await, Err(ToolError::Unavailable), "no server, no list");
}
