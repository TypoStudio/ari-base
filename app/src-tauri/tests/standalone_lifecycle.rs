//! Drives the Standalone run contract against a real built package (IST-86-5): the app's half,
//! from `standalone::server`, with a temp data dir and a made-up secret. Nothing here goes near the
//! real app data folder or keychain.
//!
//! Needs the package from `standalone/server/scripts/build-package.sh`. Skipped when it is not
//! there, so a checkout without one still passes. Override with `STANDALONE_TEST_PKG`. `start.js` is
//! this checkout's, laid over the built package's dependencies (`current_package`), so a package
//! built before a change to it still tests that change.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use simple_issue_tracker_relay_lib::standalone::package::{self, Layout};
use simple_issue_tracker_relay_lib::standalone::server::{Audience, ServerSpec, Status, Supervisor};

fn package_dir() -> Option<PathBuf> {
    let path = std::env::var("STANDALONE_TEST_PKG")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/tmp/ist86-5-out/stage/darwin-arm64"));
    (cfg!(all(target_os = "macos", target_arch = "aarch64")) && path.join("manifest.json").is_file()).then_some(path)
}

/// The built package with this checkout's `server/*.js`. Links for everything else: the package is
/// hundreds of megabytes and only these files change.
fn current_package(pkg: &Path, into: &Path) -> PathBuf {
    use std::os::unix::fs::symlink;
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../server");
    std::fs::create_dir_all(into.join("server")).unwrap();
    for name in ["node", "api", "web", "manifest.json"] {
        symlink(pkg.join(name), into.join(name)).unwrap();
    }
    symlink(pkg.join("server/node_modules"), into.join("server/node_modules")).unwrap();
    for name in ["start.js", "local-s3.js", "package.json"] {
        std::fs::copy(source.join(name), into.join("server").join(name)).unwrap();
    }
    into.to_path_buf()
}

fn spec(pkg: &Path, data: &Path) -> ServerSpec {
    ServerSpec {
        node: pkg.join("node/bin/node"),
        script: pkg.join("server/start.js"),
        data_dir: data.to_path_buf(),
        port: None,
    }
}

fn postgres_running(data: &Path) -> bool {
    Command::new("pgrep")
        .arg("-f")
        .arg(format!("postgres -D {}", data.join("pg").display()))
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

async fn me(origin: &str, token: &str) -> reqwest::StatusCode {
    reqwest::Client::new()
        .get(format!("{origin}/api/auth/me"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
        .status()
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

/// The whole lifecycle in one server's life, because each start of the real package costs seconds:
/// first start, token, relay on, LOCKED, PORT_IN_USE, crash and restart, moved port, stop.
#[tokio::test(flavor = "multi_thread")]
async fn the_app_side_of_the_run_contract() {
    let Some(pkg) = package_dir() else {
        eprintln!("skipped: no standalone package built");
        return;
    };
    // A space, because the real data folder is under "Application Support".
    let tmp = tempfile::tempdir_in("/tmp").unwrap();
    let pkg = current_package(&pkg, &tmp.path().join("pkg"));
    let data = tmp.path().join("Application Support/standalone/data");
    std::fs::create_dir_all(data.parent().unwrap()).unwrap();

    let sup = Arc::new(Supervisor::new());
    let ready = sup.start(spec(&pkg, &data)).await.expect("first start");
    assert_eq!(ready.contract, package::RUN_CONTRACT);
    assert!(ready.origin.starts_with("http://127.0.0.1:"));
    assert!(matches!(sup.status(), Status::Running { .. }));

    // The token this app signs itself is what the api accepts.
    let token = sup.sign_token(Audience::Web).expect("a token");
    assert_eq!(me(&ready.origin, &token).await, 200, "self-signed admin token");
    assert_eq!(me(&ready.origin, "not-a-token").await, 401);

    // What the agent connection needs from this server (IST-86-4 review §7): relay on, FRONT_URL.
    let manifest: serde_json::Value = reqwest::get(format!("{}/api/agent/relay/manifest", ready.origin))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(manifest["data"]["relay"]["enabled"], true, "{manifest}");
    assert_eq!(manifest["data"]["relay"]["deploymentOrigin"], ready.origin.as_str(), "{manifest}");

    // The server refuses any other Host: the window must use `ready.origin` as it is.
    let other_host = reqwest::Client::new()
        .get(format!("http://localhost:{}/health", ready.port))
        .send()
        .await
        .unwrap();
    assert_eq!(other_host.status(), 421);

    // A second server on the same data folder.
    let second = Arc::new(Supervisor::new());
    let locked = second.start(spec(&pkg, &data)).await.unwrap_err();
    assert_eq!(locked.code, "LOCKED", "{locked}");

    // The server dies; the app notices and can bring it back on the same address.
    let pid = ready.pid;
    Command::new("kill").arg("-9").arg(pid.to_string()).status().unwrap();
    wait_for_crash(&sup).await;
    assert_eq!(sup.ready(), None);
    assert_eq!(sup.sign_token(Audience::Web), None, "no server, no token");

    let again = sup.start(spec(&pkg, &data)).await.expect("restart after the crash");
    assert_eq!(again.origin, ready.origin, "the port is part of the data");
    assert_eq!(me(&again.origin, &sup.sign_token(Audience::Web).unwrap()).await, 200);

    // A clean stop takes Postgres with it and frees the folder.
    sup.stop().await;
    assert_eq!(sup.status(), Status::Stopped);
    assert!(!postgres_running(&data), "postgres went down with the server");
    assert!(!data.join("server.lock").exists());

    // Someone else is on the port now: the server moves and says so.
    let squatter = std::net::TcpListener::bind(("127.0.0.1", ready.port)).unwrap();
    let moved = sup.start(spec(&pkg, &data)).await.expect("start on a taken port");
    assert!(moved.port_changed);
    assert_eq!(moved.previous_port, Some(ready.port));
    assert_ne!(moved.origin, ready.origin);
    sup.stop().await;
    drop(squatter);

    // An explicit port that is taken is refused by the contract's name.
    let squatter = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let taken = squatter.local_addr().unwrap().port();
    let mut pinned = spec(&pkg, &data);
    pinned.port = Some(taken);
    let refused = sup.start(pinned).await.unwrap_err();
    assert_eq!(refused.code, "PORT_IN_USE", "{refused}");
    assert!(matches!(sup.status(), Status::Failed { .. }));
    assert!(!postgres_running(&data));
}

/// The published archive, unpacked the way the settings window does it, runs and carries no
/// quarantine attribute. Separate because unpacking takes a while.
#[tokio::test(flavor = "multi_thread")]
async fn the_archive_installs_runs_and_is_not_quarantined() {
    let Some(pkg) = package_dir() else {
        eprintln!("skipped: no standalone package built");
        return;
    };
    let out = pkg.parent().and_then(Path::parent).unwrap();
    let name = "issue-tracker-standalone-0.1.0-darwin-arm64";
    let (archive, manifest) = (out.join(format!("{name}.tar.xz")), out.join(format!("{name}.json")));
    if !archive.is_file() {
        eprintln!("skipped: no standalone archive built");
        return;
    }
    let tmp = tempfile::tempdir_in("/tmp").unwrap();
    let layout = Layout::new(tmp.path().join("standalone"));
    let archive2 = archive.clone();
    let layout2 = layout.clone();
    tokio::task::spawn_blocking(move || {
        package::install(&archive2, &manifest, &layout2, "0.3.0", &|_| {})
    })
    .await
    .unwrap()
    .expect("install");
    assert!(layout.is_installed());
    assert!(!layout.data().exists());

    let xattr = Command::new("xattr").arg("-r").arg(layout.package()).output().unwrap();
    assert!(
        !String::from_utf8_lossy(&xattr.stdout).contains("com.apple.quarantine"),
        "nothing quarantined"
    );

    let sup = Arc::new(Supervisor::new());
    let ready = sup.start(spec(&layout.package(), &layout.data())).await.expect("start from the install");
    assert_eq!(me(&ready.origin, &sup.sign_token(Audience::Web).unwrap()).await, 200);
    sup.stop().await;
    assert_eq!(sup.status(), Status::Stopped);
}
