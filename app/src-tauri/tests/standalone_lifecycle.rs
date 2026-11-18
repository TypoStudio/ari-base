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
use simple_issue_tracker_relay_lib::standalone::server::{FirstRun, ServerSpec, Status, Supervisor};

const SECRET: &str = "fake-app-secret-for-the-standalone-lifecycle-test";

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
        jwt_secret: SECRET.to_string(),
        first_run: None,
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
    assert!(ready.first_run);
    assert!(ready.origin.starts_with("http://127.0.0.1:"));
    assert_eq!(ready.admin["sub"], "me@standalone.local");
    assert!(matches!(sup.status(), Status::Running { .. }));

    // The token this app signs itself is what the api accepts.
    let token = sup.sign_token().expect("a token");
    assert_eq!(me(&ready.origin, &token).await, 200, "self-signed admin token");
    assert_eq!(me(&ready.origin, "not-a-token").await, 401);
    let issued = sup.request_admin_token().await.expect("stdin admin-token");
    assert_eq!(me(&ready.origin, &issued).await, 200, "server-issued token");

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
    assert_eq!(sup.sign_token(), None, "no server, no token");

    let again = sup.start(spec(&pkg, &data)).await.expect("restart after the crash");
    assert_eq!(again.origin, ready.origin, "the port is part of the data");
    assert!(!again.first_run);
    assert_eq!(me(&again.origin, &sup.sign_token().unwrap()).await, 200);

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

async fn org_of(origin: &str, token: &str, org_id: &str) -> serde_json::Value {
    let body: serde_json::Value = reqwest::Client::new()
        .get(format!("{origin}/api/orgs/{org_id}"))
        .bearer_auth(token)
        .header("X-Org-Id", org_id)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    body["data"].clone()
}

/// What the settings window asked for is what gets created, the token follows the account it made
/// rather than a constant, and a data folder that has been through this ignores new values.
#[tokio::test(flavor = "multi_thread")]
async fn the_first_run_creates_the_named_account_once() {
    let Some(pkg) = package_dir() else {
        eprintln!("skipped: no standalone package built");
        return;
    };
    let tmp = tempfile::tempdir_in("/tmp").unwrap();
    let pkg = current_package(&pkg, &tmp.path().join("pkg"));
    let layout = Layout::new(tmp.path().join("standalone"));
    assert!(!layout.is_bootstrapped());

    let mut first = spec(&pkg, &layout.data());
    first.first_run = Some(FirstRun {
        name: "홍길동".into(),
        org_name: "우리 회사".into(),
        email: Some("hong@example.com".into()),
        org_lang: Some("en".into()),
    });
    let sup = Arc::new(Supervisor::new());
    let ready = sup.start(first).await.expect("first start");
    assert!(ready.first_run);
    assert_eq!(ready.admin["sub"], "hong@example.com");
    assert_eq!(ready.admin["email"], "hong@example.com");
    assert_eq!(ready.admin["name"], "홍길동");
    assert!(layout.is_bootstrapped());

    let token = sup.sign_token().unwrap();
    assert_eq!(me(&ready.origin, &token).await, 200, "signed for the account it made");
    let issued = sup.request_admin_token().await.expect("stdin admin-token finds the same account");
    assert_eq!(me(&ready.origin, &issued).await, 200);

    let org_id = ready.org.as_ref().unwrap()["id"].as_str().unwrap().to_string();
    let org = org_of(&ready.origin, &token, &org_id).await;
    assert_eq!(org["name"], "우리 회사", "{org}");
    assert_eq!(org["emailLang"], "en", "{org}");
    assert_eq!(ready.org.as_ref().unwrap()["slug"], "local");
    sup.stop().await;

    let mut second = spec(&pkg, &layout.data());
    second.first_run = Some(FirstRun {
        name: "다른 사람".into(),
        org_name: "다른 조직".into(),
        email: Some("other@example.com".into()),
        org_lang: Some("ko".into()),
    });
    let again = sup.start(second).await.expect("second start");
    assert!(!again.first_run);
    assert_eq!(again.admin["sub"], "hong@example.com", "the account stays");
    assert_eq!(again.admin["name"], "홍길동");
    let token = sup.sign_token().unwrap();
    assert_eq!(me(&again.origin, &token).await, 200);
    let org = org_of(&again.origin, &token, &org_id).await;
    assert_eq!(org["name"], "우리 회사", "{org}");
    assert_eq!(org["emailLang"], "en", "{org}");
    sup.stop().await;

    // 초기화: the data goes, the package does not, and the next start is a first run again.
    package::delete_data(&layout).unwrap();
    assert!(!layout.is_bootstrapped(), "the page asks again");
    assert!(pkg.join("server/start.js").is_file(), "the package stays");
    let mut after_reset = spec(&pkg, &layout.data());
    after_reset.first_run = Some(FirstRun {
        name: "새 사람".into(),
        org_name: "새 조직".into(),
        email: None,
        org_lang: None,
    });
    let fresh = sup.start(after_reset).await.expect("start after the reset");
    assert!(fresh.first_run);
    assert_eq!(fresh.admin["name"], "새 사람");
    assert_eq!(fresh.admin["sub"], "me@standalone.local", "the old account is gone");
    sup.stop().await;
}

/// A first run with an address that is not one stops before anything is created.
#[tokio::test(flavor = "multi_thread")]
async fn a_bad_email_is_refused_by_the_contract() {
    let Some(pkg) = package_dir() else {
        eprintln!("skipped: no standalone package built");
        return;
    };
    let tmp = tempfile::tempdir_in("/tmp").unwrap();
    let pkg = current_package(&pkg, &tmp.path().join("pkg"));
    let layout = Layout::new(tmp.path().join("standalone"));
    let mut bad = spec(&pkg, &layout.data());
    bad.first_run = Some(FirstRun {
        name: "a".into(),
        org_name: "b".into(),
        email: Some("not-an-email".into()),
        org_lang: None,
    });
    let sup = Arc::new(Supervisor::new());
    let error = sup.start(bad).await.unwrap_err();
    assert_eq!(error.code, "CONFIG", "{error}");
    assert!(!layout.is_bootstrapped());
    assert!(!postgres_running(&layout.data()), "postgres went down with the failed boot");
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
    assert!(!layout.is_bootstrapped(), "installing asks nothing and starts nothing");
    assert!(!layout.data().exists());

    let xattr = Command::new("xattr").arg("-r").arg(layout.package()).output().unwrap();
    assert!(
        !String::from_utf8_lossy(&xattr.stdout).contains("com.apple.quarantine"),
        "nothing quarantined"
    );

    let sup = Arc::new(Supervisor::new());
    let ready = sup.start(spec(&layout.package(), &layout.data())).await.expect("start from the install");
    assert_eq!(me(&ready.origin, &sup.sign_token().unwrap()).await, 200);
    sup.stop().await;
    assert_eq!(sup.status(), Status::Stopped);
}
