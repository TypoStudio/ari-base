//! The official MCP SDK against the proxy's pure handler (no desktop launch). The real Node
//! server's own tools, through the client, are tested where the app is put together, beside the
//! feature that gives that server its tools.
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

/// The SDK is the app workspace's own dev dependency (root `yarn install`), not the server slot's.
fn app_package() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../package.json")
}


#[tokio::test]
async fn official_sdk_uses_the_pure_handler_in_both_protocol_eras() {
    struct Gate;
    impl LaunchGate for Gate {
        fn list(&self) -> BoxFuture<'_, Vec<ToolSpec>> {
            Box::pin(async {
                vec![project_tool(&json!({"name":"add_item","description":"Test item","inputSchema":{"type":"object","properties":{"title":{"type":"string"}},"required":["title"],"additionalProperties":false},"annotations":{"readOnlyHint":false}})).unwrap().admit().unwrap()]
            })
        }
        fn call<'a>(&'a self, name: &'a str, args: Value) -> BoxFuture<'a, ToolOutcome> {
            Box::pin(async move {
                let ok = name == "add_item" && args["title"] == "allowed";
                ToolOutcome {
                    ok,
                    text: if ok {
                        "allowed"
                    } else {
                        "The user did not allow this call."
                    }
                    .into(),
                    truncated: false,
                    pictures: Vec::new(),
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
        .env("MCP_TEST_PACKAGE", app_package())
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
