//! IST-86-4. An app window's approval opens a loopback session like a paired browser's, the IPC
//! relay serves it through the same guard, and revoking the window ends it on the next request.

mod common;

use std::sync::Arc;

use common::{challenge_body, open_session, TestBrowser};

use simple_issue_tracker_relay_lib::transport::session::SESSION_HEADER;
use simple_issue_tracker_relay_lib::transport::local::relay_from_window;
use simple_issue_tracker_relay_lib::transport::{
    ApprovedBrowsers, InMemoryHost, LocalTransportConfig, LocalTransportHandle, TransportHost,
    WindowApproval,
};

const DEPLOYMENT_A: &str = "https://issue.example-a.test";
const DEPLOYMENT_B: &str = "https://issue.example-b.test";
const BROWSER_KEY_ID: &str = "brw_window0000000000000A";
const PAIRING_ID: &str = "win_eBDSuDrJ2V6vMAmsykyHJg";
const DEVICE_ID: &str = "dev_5BsJZSPshSbKBs11uZRzuQ";

fn boot() -> (LocalTransportHandle, Arc<ApprovedBrowsers>) {
    let browsers = Arc::new(ApprovedBrowsers::new());
    let handle = simple_issue_tracker_relay_lib::transport::start(
        LocalTransportConfig {
            port: 0,
            bind_v6: false,
            ..LocalTransportConfig::default()
        },
        Arc::new(InMemoryHost::new()) as Arc<dyn TransportHost>,
        Arc::clone(&browsers),
    )
    .expect("start the loopback transport");
    common::install_device_identity(&handle);
    (handle, browsers)
}

fn approve(browsers: &ApprovedBrowsers, browser: &TestBrowser, label: &str) {
    browsers.approve_window(WindowApproval {
        label: label.into(),
        epoch: 1,
        entry: browser.approval(DEPLOYMENT_A, BROWSER_KEY_ID, PAIRING_ID, DEVICE_ID),
    })
    .expect("approved");
}

fn session_header(session: &str) -> Vec<(String, String)> {
    vec![(SESSION_HEADER.to_string(), session.to_string())]
}

#[tokio::test]
async fn a_window_approval_opens_a_session_and_revoking_the_window_ends_it() {
    let (handle, browsers) = boot();
    let browser = TestBrowser::new();
    approve(&browsers, &browser, "main");

    let (session, _keys) =
        open_session(handle.port(), &browser, DEPLOYMENT_A, BROWSER_KEY_ID, PAIRING_ID).await;

    let transport = Arc::clone(handle.transport());
    let reply = relay_from_window(
        Arc::clone(&transport),
        DEPLOYMENT_A,
        "GET",
        "/v1/capabilities",
        &session_header(&session),
        None,
    )
    .await
    .expect("relayed");
    assert_eq!(reply.status, 200, "{}", reply.body);
    assert!(!reply.body.contains("protocolVersions"), "the answer travels sealed");

    assert!(browsers.revoke_window("main").is_some());
    let reply = relay_from_window(
        Arc::clone(&transport),
        DEPLOYMENT_A,
        "GET",
        "/v1/capabilities",
        &session_header(&session),
        None,
    )
    .await
    .expect("relayed");
    assert_eq!(reply.status, 403, "the next request after the window went is refused");
}

/// The origin is the app's to set: a session of server A relayed for a window on server B is the
/// D8 refusal, and an `Origin` the page put among its headers is dropped.
#[tokio::test]
async fn the_relay_speaks_for_the_committed_origin_only() {
    let (handle, browsers) = boot();
    let browser = TestBrowser::new();
    approve(&browsers, &browser, "main");
    let (session, _keys) =
        open_session(handle.port(), &browser, DEPLOYMENT_A, BROWSER_KEY_ID, PAIRING_ID).await;
    let transport = Arc::clone(handle.transport());

    let mut headers = session_header(&session);
    headers.push(("Origin".to_string(), DEPLOYMENT_A.to_string()));
    let reply = relay_from_window(
        Arc::clone(&transport),
        DEPLOYMENT_B,
        "GET",
        "/v1/capabilities",
        &headers,
        None,
    )
    .await
    .expect("relayed");
    assert_eq!(reply.status, 403);
}

/// A POST body goes through too: the handshake's first step, over the relay, answers the challenge.
#[tokio::test]
async fn the_handshake_runs_over_the_relay() {
    let (handle, browsers) = boot();
    let browser = TestBrowser::new();
    approve(&browsers, &browser, "server-1");
    let transport = Arc::clone(handle.transport());

    let body = String::from_utf8(challenge_body(DEPLOYMENT_A, BROWSER_KEY_ID, &browser.agree_jwk()))
        .expect("utf-8");
    let reply = relay_from_window(
        Arc::clone(&transport),
        DEPLOYMENT_A,
        "POST",
        "/v1/connections/challenge",
        &[("Content-Type".to_string(), "application/json".to_string())],
        Some(body),
    )
    .await
    .expect("relayed");
    assert_eq!(reply.status, 200, "{}", reply.body);
    let answer: serde_json::Value = serde_json::from_str(&reply.body).expect("json");
    assert!(answer["challengeId"].as_str().is_some_and(|id| id.starts_with("chl_")));
    assert!(answer["deviceSignature"].is_string());
}

#[tokio::test]
async fn the_relay_refuses_what_is_not_a_v1_request() {
    let (handle, _browsers) = boot();
    let transport = Arc::clone(handle.transport());
    for (method, path) in [
        ("DELETE", "/v1/capabilities"),
        ("GET", "/api/auth/me"),
        ("GET", "http://evil.test/v1/capabilities"),
    ] {
        let refused =
            relay_from_window(Arc::clone(&transport), DEPLOYMENT_A, method, path, &[], None).await;
        assert!(refused.is_err(), "{method} {path}");
    }
    // Protocol v2 has no event socket: its old path is no route at all, not a refused upgrade.
    let socket = relay_from_window(Arc::clone(&transport), DEPLOYMENT_A, "GET", "/v1/ws", &[], None)
        .await
        .expect("a /v1 path reaches the guard");
    assert_eq!(socket.status, 404);
}

/// 삭제 in the settings window takes an attached window's agent at once, by the same teardown.
#[tokio::test]
async fn ending_an_origin_closes_its_windows_and_their_sessions() {
    let (handle, browsers) = boot();
    let browser = TestBrowser::new();
    approve(&browsers, &browser, "main");
    let (session, _keys) =
        open_session(handle.port(), &browser, DEPLOYMENT_A, BROWSER_KEY_ID, PAIRING_ID).await;
    let transport = Arc::clone(handle.transport());
    assert_eq!(transport.sessions.session_count(), 1);

    simple_issue_tracker_relay_lib::shell::agent_window::end_origin_on(&transport, DEPLOYMENT_A);

    assert_eq!(browsers.window_count(), 0);
    assert_eq!(transport.sessions.session_count(), 0);
    let reply = relay_from_window(
        Arc::clone(&transport),
        DEPLOYMENT_A,
        "GET",
        "/v1/capabilities",
        &session_header(&session),
        None,
    )
    .await
    .expect("relayed");
    assert_ne!(reply.status, 200);
}
