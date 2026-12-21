//! Drives the Standalone run contract against this repository's `server/`, started with the `node`
//! on `PATH`: the app's half (`standalone::server::Supervisor`) against the real server, in a temp
//! data folder. Nothing here goes near the real app data folder or keychain.
//!
//! Needs Node 22.13 or later on `PATH` (the server's `node:sqlite`); the test fails, rather than
//! skips, without it.
//!
//! The last test installs a package built by `server/scripts/build-package.sh` and runs only when
//! `STANDALONE_TEST_PKG` names that script's output folder (`--out`); without it, it says so and
//! passes. It signs the archive with a throwaway key made here: no real key is involved.
// The `standalone` module's own: nothing of it is compiled without that feature.
#![cfg(feature = "standalone")]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use ari_base_lib::standalone::package::{self, Layout, Manifest, SignatureCheck};
use ari_base_lib::standalone::release;
use ari_base_lib::standalone::server::{Audience, ServerSpec, Status, Supervisor};

const NODE: &str = if cfg!(windows) { "node.exe" } else { "node" };

/// A throwaway folder for a server's data: under `/tmp` on unix, as these tests always put it, and in
/// the user's temp folder on Windows, which has no `/tmp`.
fn scratch() -> tempfile::TempDir {
    if cfg!(unix) {
        tempfile::tempdir_in("/tmp").unwrap()
    } else {
        tempfile::tempdir().unwrap()
    }
}

/// The `node` the server runs under, as a package's own would be: an absolute path.
fn node() -> PathBuf {
    let found = std::env::var_os("PATH")
        .and_then(|paths| std::env::split_paths(&paths).map(|dir| dir.join(NODE)).find(|p| p.is_file()))
        .expect("these tests run server/ with the node on PATH; install Node 22.13 or later");
    let version = Command::new(&found).arg("--version").output().expect("node --version");
    let version = String::from_utf8_lossy(&version.stdout);
    let parts: Vec<u32> = version.trim().trim_start_matches('v').split('.').filter_map(|p| p.parse().ok()).collect();
    assert!(parts >= vec![22, 13], "server/ needs Node 22.13 or later, found {version}");
    found
}

/// Whether `server/` is a fork's own (no `server/base`): the two tests that start it drive this
/// repository's sample server, so they stand down there with a word on stderr.
fn sample_server_replaced() -> bool {
    let replaced = !Path::new(env!("CARGO_MANIFEST_DIR")).join("../../server/base").is_dir();
    if replaced {
        eprintln!("skipped: server/ is this product's own, not the sample this test drives; test your package against the run contract (docs/public/standalone-run-contract.md)");
    }
    replaced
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
    let client = ari_base_lib::base::http::client();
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
    ari_base_lib::base::http::client()
        .post(format!("{origin}/api/notes"))
        .bearer_auth(token)
        .json(&serde_json::json!({ "title": title }))
        .send()
        .await
        .unwrap()
        .status()
}

async fn note_titles(origin: &str, token: &str) -> Vec<String> {
    let body: serde_json::Value = ari_base_lib::base::http::client()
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
    if sample_server_replaced() {
        return;
    }
    // A space, because the real data folder is under "Application Support".
    let tmp = scratch();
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
    let other_host = ari_base_lib::base::http::client()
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
    if sample_server_replaced() {
        return;
    }
    let tmp = scratch();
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

/// A throwaway key as `tauri.conf.json` holds one, and what `tauri signer sign` writes for `data`.
fn throwaway_signature(data: &[u8]) -> (String, String) {
    let pair = minisign::KeyPair::generate_unencrypted_keypair().unwrap();
    let public = STANDARD.encode(pair.pk.to_box().unwrap().to_string());
    let signature = minisign::sign(Some(&pair.pk), &pair.sk, std::io::Cursor::new(data), None, None).unwrap();
    (public, STANDARD.encode(signature.to_string()))
}

/// The built package goes through what a release install does — size, sha256, a signature from the
/// updater key, the manifest inside agreeing with the one beside it — lands without a quarantine
/// attribute, and runs: the server it starts accepts this app's token.
#[tokio::test(flavor = "multi_thread")]
async fn a_built_package_verifies_installs_and_runs() {
    let Some(out) = std::env::var_os("STANDALONE_TEST_PKG").filter(|v| !v.is_empty()).map(PathBuf::from) else {
        eprintln!("skipped: STANDALONE_TEST_PKG does not name a build-package.sh output folder");
        return;
    };
    let app = env!("CARGO_PKG_VERSION");
    let text = std::fs::read_to_string(out.join(release::manifest_name())).expect("the fixed-name manifest");
    let mut manifest: Manifest = serde_json::from_str(&text).unwrap();
    let archive = out.join(&manifest.archive.as_ref().expect("archive entry").file);
    let bytes = std::fs::read(&archive).unwrap();
    let (public_key, signature) = throwaway_signature(&bytes);
    let required = SignatureCheck::Required { public_key: &public_key };

    let refused = package::verify_archive(&archive, &manifest, app, required, &|_| {}).unwrap_err();
    assert_eq!(refused.code(), "SIGNATURE_MISSING", "as built: unsigned");
    let (_, other) = throwaway_signature(&bytes);
    manifest.signature = Some(other);
    let required = SignatureCheck::Required { public_key: &public_key };
    let refused = package::verify_archive(&archive, &manifest, app, required, &|_| {}).unwrap_err();
    assert_eq!(refused.code(), "SIGNATURE_INVALID", "another key's signature");
    manifest.signature = Some(signature);
    let required = SignatureCheck::Required { public_key: &public_key };
    package::verify_archive(&archive, &manifest, app, required, &|_| {}).expect("signed with the key the app holds");

    let tmp = scratch();
    let layout = Layout::new(tmp.path().join("standalone"));
    let (archive2, manifest2, layout2) = (archive.clone(), manifest.clone(), layout.clone());
    let installed = tokio::task::spawn_blocking(move || package::replace_package(&archive2, &manifest2, &layout2, &|_| {}))
        .await
        .unwrap()
        .expect("install");
    assert_eq!(installed.version, manifest.version);
    assert!(layout.is_installed());
    assert!(!layout.data().exists(), "installing starts nothing");
    if cfg!(target_os = "macos") {
        let xattr = Command::new("xattr").arg("-r").arg(layout.package()).output().unwrap();
        assert!(!String::from_utf8_lossy(&xattr.stdout).contains("com.apple.quarantine"), "nothing quarantined");
    }

    let spec = ServerSpec {
        node: package::entry_path(&layout.package(), &installed.entry.node).unwrap(),
        script: package::entry_path(&layout.package(), &installed.entry.script).unwrap(),
        data_dir: layout.data(),
        port: None,
    };
    let sup = Arc::new(Supervisor::new());
    let ready = sup.start(spec).await.expect("start from the install");
    assert_eq!(ready.version, manifest.version);
    assert_eq!(call(&ready.origin, "/api/health", &sup.sign_token(Audience::Web).unwrap()).await, 200);
    sup.stop().await;
    assert_eq!(sup.status(), Status::Stopped);
}
