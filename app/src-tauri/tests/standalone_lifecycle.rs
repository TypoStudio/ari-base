//! Drives the Standalone run contract against this repository's `server/`, started with the `node`
//! on `PATH`: the app's half (`standalone::server::Supervisor`) against the real server, in a temp
//! data folder. Nothing here goes near the real app data folder or keychain.
//!
//! Needs Node 22.13 or later on `PATH` (the server's `node:sqlite`); the test fails, rather than
//! skips, without it.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use simple_issue_tracker_relay_lib::standalone::package;
use simple_issue_tracker_relay_lib::standalone::server::{Audience, ServerSpec, Status, Supervisor};

/// The `node` the server runs under, as a package's own would be: an absolute path.
fn node() -> PathBuf {
    let found = std::env::var_os("PATH")
        .and_then(|paths| std::env::split_paths(&paths).map(|dir| dir.join("node")).find(|p| p.is_file()))
        .expect("these tests run server/ with the node on PATH; install Node 22.13 or later");
    let version = Command::new(&found).arg("--version").output().expect("node --version");
    let version = String::from_utf8_lossy(&version.stdout);
    let parts: Vec<u32> = version.trim().trim_start_matches('v').split('.').filter_map(|p| p.parse().ok()).collect();
    assert!(parts >= vec![22, 13], "server/ needs Node 22.13 or later, found {version}");
    found
}

fn spec(data: &Path) -> ServerSpec {
    let server = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../server/start.js");
    ServerSpec {
        node: node(),
        script: server.canonicalize().expect("server/start.js in this checkout"),
        data_dir: data.to_path_buf(),
        port: None,
    }
}

/// The status of one authenticated request. `/api/mcp` gets a JSON-RPC ping, as a client sends it.
async fn call(origin: &str, path: &str, token: &str) -> reqwest::StatusCode {
    let client = reqwest::Client::new();
    let request = if path == "/api/mcp" {
        client
            .post(format!("{origin}{path}"))
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .body(r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#)
    } else {
        client.get(format!("{origin}{path}"))
    };
    request.bearer_auth(token).send().await.unwrap().status()
}

async fn add_note(origin: &str, token: &str, title: &str) -> reqwest::StatusCode {
    reqwest::Client::new()
        .post(format!("{origin}/api/notes"))
        .bearer_auth(token)
        .json(&serde_json::json!({ "title": title }))
        .send()
        .await
        .unwrap()
        .status()
}

async fn note_titles(origin: &str, token: &str) -> Vec<String> {
    let body: serde_json::Value = reqwest::Client::new()
        .get(format!("{origin}/api/notes"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    body["data"].as_array().unwrap().iter().map(|n| n["title"].as_str().unwrap().to_string()).collect()
}

async fn wait_for_crash(sup: &Supervisor) {
    let mut status = sup.subscribe();
    tokio::time::timeout(
        Duration::from_secs(10),
        status.wait_for(|s| matches!(s, Status::Crashed { .. })),
    )
    .await
    .expect("the crash was noticed")
    .unwrap();
}

/// The whole lifecycle in one server's life: start, ready, tokens and their audiences, Host check,
/// LOCKED, crash and restart (with a new secret), stop, moved port, PORT_IN_USE.
#[tokio::test(flavor = "multi_thread")]
async fn the_app_side_of_the_run_contract() {
    // A space, because the real data folder is under "Application Support".
    let tmp = tempfile::tempdir_in("/tmp").unwrap();
    let data = tmp.path().join("Application Support/standalone/data");
    std::fs::create_dir_all(data.parent().unwrap()).unwrap();

    let sup = Arc::new(Supervisor::new());
    let ready = sup.start(spec(&data)).await.expect("first start");
    assert_eq!(ready.contract, package::RUN_CONTRACT);
    assert_eq!(ready.origin, format!("http://127.0.0.1:{}", ready.port));
    assert!(!ready.port_changed);
    assert!(matches!(sup.status(), Status::Running { .. }));
    assert!(sup.is_live_origin(&ready.origin));

    // The tokens this app signs are what the server accepts, each at its own routes only.
    let web = sup.sign_token(Audience::Web).expect("a window token");
    let mcp = sup.sign_token(Audience::Mcp).expect("a proxy token");
    assert_eq!(call(&ready.origin, "/api/health", &web).await, 200);
    assert_eq!(add_note(&ready.origin, &web, "before the crash").await, 201);
    assert_eq!(call(&ready.origin, "/api/mcp", &mcp).await, 200);
    assert_eq!(call(&ready.origin, "/api/notes", &mcp).await, 401, "a proxy token is no use to a page");
    assert_eq!(call(&ready.origin, "/api/mcp", &web).await, 401, "a window token is no use at /api/mcp");
    assert_eq!(call(&ready.origin, "/api/health", "not-a-token").await, 401);

    // What a page finds out about the server without a token.
    let manifest = reqwest::get(format!("{}/.well-known/{}-agent.json", ready.origin, env!("BRAND_SLUG")))
        .await
        .unwrap();
    assert_eq!(manifest.status(), 200);
    assert_eq!(manifest.json::<serde_json::Value>().await.unwrap()["mcp"], true);

    // The server refuses any other Host: the window must use `ready.origin` as it is.
    let other_host = reqwest::Client::new()
        .get(format!("http://localhost:{}/api/health", ready.port))
        .bearer_auth(&web)
        .send()
        .await
        .unwrap();
    assert_eq!(other_host.status(), 421);

    // A second server on the same data folder.
    let second = Arc::new(Supervisor::new());
    let locked = second.start(spec(&data)).await.unwrap_err();
    assert_eq!(locked.code, "LOCKED", "{locked}");

    // The server dies; the app notices and can bring it back on the same address.
    Command::new("kill").arg("-9").arg(ready.pid.to_string()).status().unwrap();
    wait_for_crash(&sup).await;
    assert_eq!(sup.ready(), None);
    assert!(!sup.is_origin(&ready.origin));
    assert_eq!(sup.sign_token(Audience::Web), None, "no server, no token");

    let again = sup.start(spec(&data)).await.expect("restart after the crash (stale lock)");
    assert_eq!(again.origin, ready.origin, "the port is part of the data");
    // Security review S-17: the restart has a new secret, so the old run's token is dead.
    assert_eq!(call(&again.origin, "/api/health", &web).await, 401, "a token from the last run");
    let web = sup.sign_token(Audience::Web).unwrap();
    assert_eq!(note_titles(&again.origin, &web).await, ["before the crash"], "the data survived");

    // A clean stop frees the folder.
    sup.stop().await;
    assert_eq!(sup.status(), Status::Stopped);
    assert!(!data.join("server.lock").exists());

    // Someone else is on the port now: the server moves and says so.
    let squatter = std::net::TcpListener::bind(("127.0.0.1", ready.port)).unwrap();
    let moved = sup.start(spec(&data)).await.expect("start on a taken port");
    assert!(moved.port_changed);
    assert_eq!(moved.previous_port, Some(ready.port));
    assert_ne!(moved.origin, ready.origin);
    sup.stop().await;
    drop(squatter);

    // An explicit port that is taken is refused by the contract's name.
    let squatter = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let taken = squatter.local_addr().unwrap().port();
    let mut pinned = spec(&data);
    pinned.port = Some(taken);
    let refused = sup.start(pinned).await.unwrap_err();
    assert_eq!(refused.code, "PORT_IN_USE", "{refused}");
    assert!(matches!(sup.status(), Status::Failed { .. }));
}

/// A data folder written by a newer server (a migration this one does not have) is refused by the
/// contract's name, before anything listens.
#[tokio::test(flavor = "multi_thread")]
async fn data_from_a_newer_server_is_refused() {
    let tmp = tempfile::tempdir_in("/tmp").unwrap();
    let data = tmp.path().join("data");
    let sup = Arc::new(Supervisor::new());
    sup.start(spec(&data)).await.expect("first start");
    sup.stop().await;
    let script = format!(
        "new (require('node:sqlite').DatabaseSync)({:?}).exec('PRAGMA user_version = 999')",
        data.join("app.db")
    );
    assert!(Command::new(node()).arg("-e").arg(script).status().unwrap().success());
    let error = sup.start(spec(&data)).await.unwrap_err();
    assert_eq!(error.code, "DATA_TOO_NEW", "{error}");
    assert!(!data.join("server.lock").exists(), "the refused start let go of the folder");
}
