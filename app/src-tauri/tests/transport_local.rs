//! The loopback transport against a real bound listener (RLY-2-5).
//!
//! Every test here drives an actual TCP socket on an OS-assigned loopback port with hand-written
//! HTTP/1.1, rather than calling the handler directly. That is deliberate: the properties under
//! test are `Host`, `Origin`, method, content type and body size — all of which a direct call would
//! let the test author decide rather than observe. The client is ~40 lines of raw request writing
//! precisely so it can send things no HTTP client library would let it send: a `GET` with a body, a
//! forged `Host`, a missing `Origin`.
//!
//! Design §6 step 5 and D8 are what is being checked. The five origin predicates carried over from
//! the RLY-0-3 spike live as unit tests in `transport::guard`; these are the end-to-end versions.

mod common;

use std::sync::Arc;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use p256::ecdsa::{Signature, SigningKey};
use p256::SecretKey;
use rand_core::OsRng;

use common::{json_headers, open_sealed, send, FrameSpec, Reply, TestBrowser};

use simple_issue_tracker_relay_lib::auth::enrollment::{self, Enrollment};
use simple_issue_tracker_relay_lib::crypto::envelope::EnvelopeHeader;
use simple_issue_tracker_relay_lib::crypto::frame::Frame;
use simple_issue_tracker_relay_lib::crypto::keys::{jwk_to_public, public_to_jwk, PublicJwk};
use simple_issue_tracker_relay_lib::crypto::session::SessionKeys;
use simple_issue_tracker_relay_lib::crypto::PROTOCOL_VERSION;
use simple_issue_tracker_relay_lib::storage::secrets::InMemorySecretStore;
use simple_issue_tracker_relay_lib::storage::Storage;
use simple_issue_tracker_relay_lib::transport::session::{connect_payload, ConnectRole};
use simple_issue_tracker_relay_lib::transport::{
    ApprovedBrowsers, InMemoryHost, LocalTransportConfig, LocalTransportHandle, TransportHost,
};

const DEPLOYMENT_A: &str = "https://issue.example-a.test";
const DEPLOYMENT_B: &str = "https://issue.example-b.test";
const BROWSER_KEY_ID: &str = "brw_19CAqY3_VUp3r-nz-R9mxA";
const PAIRING_ID: &str = "pair_eBDSuDrJ2V6vMAmsykyHJg";
const DEVICE_ID: &str = "dev_5BsJZSPshSbKBs11uZRzuQ";
const CONVERSATION_ID: &str = "conv_eBDSuDrJ2V6vMAmsykyHJg";
const COMMAND_ID: &str = "cmd_zGXqvyeSkOnjFVYyQRmpxw";
const CLIENT_REQUEST_ID: &str = "req_8Tdjvus_SJ8G80rLWleiEA";

// ---------------------------------------------------------------------------
// The client, the browser double and the handshake live in `tests/common`
// ---------------------------------------------------------------------------

struct Harness {
    handle: LocalTransportHandle,
    host: Arc<InMemoryHost>,
    browsers: Arc<ApprovedBrowsers>,
    browser: TestBrowser,
}

impl Harness {
    fn port(&self) -> u16 {
        self.handle.port()
    }
}

/// One listener on an OS-assigned port, with `browser`'s key approved for one window per
/// deployment in `deployments`: the first in `main`, the next in `server-1`, and so on.
fn boot(deployments: &[&str], host: Arc<InMemoryHost>) -> Harness {
    let browser = TestBrowser::new();
    let browsers = Arc::new(ApprovedBrowsers::new());
    let labels: Vec<String> = (0..deployments.len())
        .map(|i| if i == 0 { "main".to_string() } else { format!("server-{i}") })
        .collect();
    let windows: Vec<_> = deployments
        .iter()
        .zip(&labels)
        .map(|(deployment, label)| {
            (
                label.as_str(),
                browser.approval(deployment, BROWSER_KEY_ID, PAIRING_ID, DEVICE_ID),
            )
        })
        .collect();
    common::approve_windows(&browsers, &windows);
    serve(browser, browsers, host)
}

/// [`boot`] with pairing-era approvals, for the `/v1/pairings/complete` cases only: that route
/// answers from paired approvals and never from a window's. They go with pairing.
fn boot_paired(deployments: &[&str], host: Arc<InMemoryHost>) -> Harness {
    let browser = TestBrowser::new();
    let browsers = Arc::new(ApprovedBrowsers::with_entries(
        deployments
            .iter()
            .map(|deployment| browser.approval(deployment, BROWSER_KEY_ID, PAIRING_ID, DEVICE_ID))
            .collect(),
    ));
    serve(browser, browsers, host)
}

fn serve(browser: TestBrowser, browsers: Arc<ApprovedBrowsers>, host: Arc<InMemoryHost>) -> Harness {
    let handle = simple_issue_tracker_relay_lib::transport::start(
        LocalTransportConfig {
            port: 0,
            bind_v6: false,
            ..LocalTransportConfig::default()
        },
        Arc::clone(&host) as Arc<dyn TransportHost>,
        Arc::clone(&browsers),
    )
    .expect("start the loopback transport");
    // An app with no identity key cannot sign the challenge transcript, so the handshake answers
    // 503 (결함 4). The tests that assert on the published public key override it afterwards.
    common::install_device_identity(&handle);

    Harness {
        handle,
        host,
        browsers,
        browser,
    }
}

fn ready() -> Arc<InMemoryHost> {
    Arc::new(InMemoryHost::new())
}

/// The handshake, run against this harness's listener. The steps themselves are in
/// `tests/common`; this only supplies the ids this file approves.
async fn open_session(harness: &Harness, deployment_id: &str) -> (String, SessionKeys) {
    common::open_session(
        harness.port(),
        &harness.browser,
        deployment_id,
        BROWSER_KEY_ID,
        PAIRING_ID,
    )
    .await
}

/// A signed, sealed `conversation.prompt` for `(commandId, seq)`.
fn prompt_frame(
    keys: &SessionKeys,
    identity: &SigningKey,
    deployment_id: &str,
    command_id: &str,
    seq: u64,
    now_ms: u64,
) -> Frame {
    let spec = FrameSpec::new(
        deployment_id,
        BROWSER_KEY_ID,
        DEVICE_ID,
        CONVERSATION_ID,
        command_id,
        CLIENT_REQUEST_ID,
        seq,
        now_ms,
    );
    common::seal(
        &spec,
        keys,
        identity,
        &serde_json::json!({
            "type": "conversation.prompt",
            "commandId": command_id,
            "clientRequestId": CLIENT_REQUEST_ID,
            "conversationId": CONVERSATION_ID,
            "generation": 1,
            "issuedAtMs": now_ms,
            "expectedRevision": 3,
            "text": "hello",
        }),
    )
}

async fn post_frame(harness: &Harness, session_id: &str, origin: &str, frame: &Frame) -> Reply {
    send(
        harness.port(),
        "POST",
        &format!("/v1/conversations/{CONVERSATION_ID}/commands"),
        &json_headers(origin, Some(session_id)),
        Some(serde_json::to_vec(frame).unwrap().as_slice()),
    )
    .await
}

// ---------------------------------------------------------------------------
// Binding
// ---------------------------------------------------------------------------

#[tokio::test]
async fn the_listener_is_loopback_only() {
    let harness = boot(&[DEPLOYMENT_A], ready());
    let info = harness.handle.info();

    assert!(!info.addrs.is_empty());
    for addr in &info.addrs {
        // `addrs` is built from each listener's `local_addr()`, so this is the socket's own report.
        assert!(addr.ip().is_loopback(), "{addr} is not loopback");
        assert!(!addr.ip().is_unspecified(), "{addr} is a wildcard bind");
        assert_ne!(addr.ip().to_string(), "0.0.0.0");
        assert_eq!(addr.port(), info.port);
    }
    assert!(info.is_loopback_only());
}

// ---------------------------------------------------------------------------
// Guard — Host and Origin
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_host_header_the_app_did_not_bind_is_refused() {
    let harness = boot(&[DEPLOYMENT_A], ready());
    let port = harness.port();

    // The three spellings the app did bind.
    for host in [
        format!("127.0.0.1:{port}"),
        format!("localhost:{port}"),
        format!("[::1]:{port}"),
    ] {
        let reply = send(
            port,
            "GET",
            "/v1/health",
            &[("Host", host.as_str()), ("Origin", DEPLOYMENT_A)],
            None,
        )
        .await;
        assert_eq!(reply.status, 200, "Host: {host}");
    }

    // DNS rebinding: the name resolves here, the header does not.
    for host in [
        "evil.example".to_string(),
        format!("evil.example:{port}"),
        "127.0.0.1".to_string(),
        format!("127.0.0.1:{}", port.wrapping_add(1)),
        format!("0.0.0.0:{port}"),
    ] {
        let reply = send(
            port,
            "GET",
            "/v1/health",
            &[("Host", host.as_str()), ("Origin", DEPLOYMENT_A)],
            None,
        )
        .await;
        assert_eq!(reply.status, 403, "Host: {host}");
        assert!(reply.body.is_empty(), "a refusal carries no body");
        assert!(reply.header("access-control-allow-origin").is_none());
    }
}

#[tokio::test]
async fn null_missing_and_unregistered_origins_are_refused() {
    let harness = boot(&[DEPLOYMENT_A], ready());
    let port = harness.port();

    let body = serde_json::to_vec(&serde_json::json!({
        "deploymentId": DEPLOYMENT_A,
        "browserKeyId": BROWSER_KEY_ID,
        "browserAgreePublicJwk": harness.browser.agree_jwk(),
        "keyGeneration": 0,
    }))
    .unwrap();

    for origin in [None, Some("null"), Some("*"), Some(DEPLOYMENT_B), Some("")] {
        let mut headers = vec![("Content-Type", "application/json")];
        if let Some(origin) = origin {
            headers.push(("Origin", origin));
        }
        let reply = send(
            port,
            "POST",
            "/v1/connections/challenge",
            &headers,
            Some(&body),
        )
        .await;
        assert_eq!(reply.status, 403, "Origin: {origin:?}");
        assert!(reply.body.is_empty());
        assert!(
            reply.header("access-control-allow-origin").is_none(),
            "a refused origin is never echoed"
        );
    }

    assert_eq!(
        harness.handle.transport().sessions.session_count(),
        0,
        "no refused request created state"
    );
}

#[tokio::test]
async fn a_preflight_is_answered_with_headers_and_no_data() {
    let harness = boot(&[DEPLOYMENT_A], ready());
    let port = harness.port();

    let reply = send(
        port,
        "OPTIONS",
        "/v1/connections/challenge",
        &[
            ("Origin", DEPLOYMENT_A),
            ("Access-Control-Request-Method", "POST"),
            ("Access-Control-Request-Headers", "content-type"),
            ("Access-Control-Request-Private-Network", "true"),
        ],
        None,
    )
    .await;

    assert_eq!(reply.status, 204);
    assert!(reply.body.is_empty(), "a preflight returns no data");
    assert_eq!(reply.header("access-control-allow-origin"), Some(DEPLOYMENT_A));
    assert_eq!(reply.header("vary"), Some("Origin"));
    assert_eq!(reply.header("access-control-allow-private-network"), Some("true"));
    assert_eq!(reply.header("access-control-allow-headers"), Some("content-type"));

    // Without the Chromium header the app does not volunteer the answer.
    let reply = send(
        port,
        "OPTIONS",
        "/v1/connections/challenge",
        &[("Origin", DEPLOYMENT_A), ("Access-Control-Request-Method", "POST")],
        None,
    )
    .await;
    assert_eq!(reply.status, 204);
    assert!(reply.header("access-control-allow-private-network").is_none());

    // And a preflight from an origin nobody paired with is still a 403.
    let reply = send(
        port,
        "OPTIONS",
        "/v1/connections/challenge",
        &[("Origin", DEPLOYMENT_B)],
        None,
    )
    .await;
    assert_eq!(reply.status, 403);
    assert!(reply.header("access-control-allow-origin").is_none());
}

/// The one exemption (RLY-5-39): the preflight of `/v1/pairings/complete`.
///
/// At the last step of a first pairing the browser calls it while this app is still recording the
/// approval, so the deployment is not known yet. Refusing the *preflight* does not refuse the call
/// — it makes the answer unreadable, because a rejected preflight reaches the page as an opaque
/// network error indistinguishable from "the app is not running", and the browser's retry (which
/// reads the status) never fires. The call itself is still refused, and readably.
/// RLY-5-52. `/v1/health` says whether this app still holds a registration for the asking origin.
///
/// The browser needs it to tell two states apart that are otherwise identical from outside: an app
/// that is restarting — session momentarily dead, registration intact — and an app that has dropped
/// its enrolment and will refuse every handshake. Inferring it from "health answered but my call
/// failed" reads the first as the second and discards a working pairing.
#[tokio::test]
async fn health_says_whether_this_app_knows_the_asking_origin() {
    let harness = boot(&[DEPLOYMENT_A], ready());
    // The registry answers for A only; B is a server this app has never paired with.
    let reply = send(
        harness.port(),
        "GET",
        "/v1/health",
        &[("Origin", DEPLOYMENT_A)],
        None,
    )
    .await;
    assert_eq!(reply.status, 200);
    assert_eq!(reply.json()["knowsYou"], true);

    let stranger = send(
        harness.port(),
        "GET",
        "/v1/health",
        &[("Origin", "https://stranger.test")],
        None,
    )
    .await;
    // Still answered — health is the one route every origin may ask — and the answer is about the
    // asker: no registration here for you.
    assert_eq!(stranger.status, 200);
    assert_eq!(stranger.json()["knowsYou"], false);
}

#[tokio::test]
async fn the_complete_preflight_is_answered_even_for_an_unknown_deployment() {
    let harness = boot_paired(&[DEPLOYMENT_A], ready());
    let port = harness.port();

    let preflight = send(
        port,
        "OPTIONS",
        "/v1/pairings/complete",
        &[("Origin", DEPLOYMENT_B), ("Access-Control-Request-Method", "POST")],
        None,
    )
    .await;
    assert_eq!(preflight.status, 204, "the question about the call is answerable");

    // The call itself is not exempt: it is refused, with a status the page can read and retry on.
    let post = send(
        port,
        "POST",
        "/v1/pairings/complete",
        &[("Origin", DEPLOYMENT_B), ("Content-Type", "application/json")],
        Some(b"{}"),
    )
    .await;
    assert_eq!(post.status, 403, "the call is still judged by rule 5");

    // And the exemption is that narrow — another route's preflight from the same origin is refused.
    let other = send(
        port,
        "OPTIONS",
        "/v1/conversations",
        &[("Origin", DEPLOYMENT_B), ("Access-Control-Request-Method", "GET")],
        None,
    )
    .await;
    assert_eq!(other.status, 403);
}

#[tokio::test]
async fn an_unknown_route_is_a_404_with_no_body() {
    let harness = boot(&[DEPLOYMENT_A], ready());

    // `/v1/conversations` is a route since RLY-2-7; `/v1/conversations/` is not, and neither is a
    // conversation id with a path separator in it.
    for path in [
        "/",
        "/v1",
        "/v1/conversations/",
        "/v1/conversations/conv_1/events/extra",
        "/v2/health",
        "/v1/health/",
    ] {
        let reply = send(harness.port(), "GET", path, &[("Origin", DEPLOYMENT_A)], None).await;
        assert_eq!(reply.status, 404, "{path}");
        assert!(reply.body.is_empty(), "{path}");
    }
}

// ---------------------------------------------------------------------------
// Guard — method, content type, size
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_get_never_reaches_a_mutating_route_even_with_a_body() {
    let harness = boot(&[DEPLOYMENT_A], ready());
    let body = serde_json::to_vec(&serde_json::json!({
        "deploymentId": DEPLOYMENT_A,
        "browserKeyId": BROWSER_KEY_ID,
        "browserAgreePublicJwk": harness.browser.agree_jwk(),
        "keyGeneration": 0,
    }))
    .unwrap();

    for path in [
        "/v1/connections/challenge",
        "/v1/connections/open",
        "/v1/pairings/complete",
    ] {
        let reply = send(
            harness.port(),
            "GET",
            path,
            &json_headers(DEPLOYMENT_A, None),
            Some(&body),
        )
        .await;
        assert_eq!(reply.status, 405, "{path}");
        assert!(reply.body.is_empty(), "{path}");
    }

    // A `GET` on a route that exists but takes `POST` changed nothing: the whole handshake still
    // has to be run from scratch, and it works.
    assert_eq!(harness.handle.transport().sessions.session_count(), 0);
    let (_, _) = open_session(&harness, DEPLOYMENT_A).await;
    assert_eq!(harness.handle.transport().sessions.session_count(), 1);
}

#[tokio::test]
async fn a_post_without_a_json_content_type_is_refused() {
    let harness = boot(&[DEPLOYMENT_A], ready());
    let body = b"{}";

    for content_type in [
        None,
        Some("text/plain"),
        Some("application/x-www-form-urlencoded"),
        Some("multipart/form-data; boundary=x"),
    ] {
        let mut headers = vec![("Origin", DEPLOYMENT_A)];
        if let Some(content_type) = content_type {
            headers.push(("Content-Type", content_type));
        }
        let reply = send(
            harness.port(),
            "POST",
            "/v1/connections/challenge",
            &headers,
            Some(body),
        )
        .await;
        assert_eq!(reply.status, 415, "{content_type:?}");
        assert!(reply.body.is_empty());
    }
}

#[tokio::test]
async fn a_body_over_the_cap_is_refused_before_it_is_parsed() {
    let harness = boot(&[DEPLOYMENT_A], ready());

    let oversize = vec![b'x'; 64 * 1024 + 1];
    let reply = send(
        harness.port(),
        "POST",
        "/v1/connections/challenge",
        &json_headers(DEPLOYMENT_A, None),
        Some(&oversize),
    )
    .await;
    assert_eq!(reply.status, 413);
    assert!(reply.body.is_empty());

    // A body inside the cap is still refused, but for being the wrong shape — proving the cap is
    // the reason above and not a coincidence.
    let reply = send(
        harness.port(),
        "POST",
        "/v1/connections/challenge",
        &json_headers(DEPLOYMENT_A, None),
        Some(&vec![b'x'; 1024]),
    )
    .await;
    assert_eq!(reply.status, 400);
}

// ---------------------------------------------------------------------------
// Sessions
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_challenge_and_a_signed_open_yield_a_working_session() {
    let harness = boot(&[DEPLOYMENT_A], ready());
    let (session_id, keys) = open_session(&harness, DEPLOYMENT_A).await;

    assert!(session_id.starts_with("ses_"));
    assert_eq!(harness.handle.transport().sessions.session_count(), 1);

    // `/v1/capabilities` comes back sealed, so the plaintext is nowhere in the response.
    let reply = send(
        harness.port(),
        "GET",
        "/v1/capabilities",
        &[("Origin", DEPLOYMENT_A), ("X-Relay-Session", session_id.as_str())],
        None,
    )
    .await;
    assert_eq!(reply.status, 200, "{}", reply.body);
    assert!(!reply.body.contains("protocolVersions"), "the answer travels sealed");

    let envelope = reply.json();
    assert_eq!(envelope["direction"], "device-to-browser");
    assert_eq!(envelope["deploymentId"], DEPLOYMENT_A);
    assert_eq!(envelope["senderId"], DEVICE_ID);
    assert_eq!(envelope["targetId"], BROWSER_KEY_ID);
    assert!(envelope.get("signature").is_none(), "responses are not signed");

    // The browser opens it with the key it derived on its own side.
    let header: EnvelopeHeader = serde_json::from_value(envelope.clone()).expect("header");
    let ciphertext = URL_SAFE_NO_PAD
        .decode(envelope["ciphertext"].as_str().unwrap())
        .unwrap();
    let plaintext = simple_issue_tracker_relay_lib::crypto::envelope::open(
        &keys.device_to_browser,
        &header,
        &ciphertext,
    )
    .expect("the browser opens the response");
    let body: serde_json::Value = serde_json::from_slice(&plaintext).unwrap();
    assert_eq!(body["protocolVersions"], serde_json::json!([1]));
}

#[tokio::test]
async fn a_browser_key_that_was_never_approved_gets_no_session() {
    let harness = boot(&[DEPLOYMENT_A], ready());

    // (a) A key id nobody approved is refused at the challenge, before any ECDH is done.
    let reply = send(
        harness.port(),
        "POST",
        "/v1/connections/challenge",
        &json_headers(DEPLOYMENT_A, None),
        Some(
            serde_json::to_vec(&serde_json::json!({
                "deploymentId": DEPLOYMENT_A,
                "browserKeyId": "brw_neverApproved______",
                "browserAgreePublicJwk": harness.browser.agree_jwk(),
                "keyGeneration": 0,
            }))
            .unwrap()
            .as_slice(),
        ),
    )
    .await;
    assert_eq!(reply.status, 403);
    assert!(reply.body.is_empty());

    // (b) An approval withdrawn between the challenge and the open — design §7.2, "브라우저·기기
    //     연결 해제 시 해당 키의 새 연결과 명령을 거부한다".
    let challenge = send(
        harness.port(),
        "POST",
        "/v1/connections/challenge",
        &json_headers(DEPLOYMENT_A, None),
        Some(
            serde_json::to_vec(&serde_json::json!({
                "deploymentId": DEPLOYMENT_A,
                "browserKeyId": BROWSER_KEY_ID,
                "browserAgreePublicJwk": harness.browser.agree_jwk(),
                "keyGeneration": 0,
            }))
            .unwrap()
            .as_slice(),
        ),
    )
    .await;
    assert_eq!(challenge.status, 200);
    assert!(harness.browsers.revoke_window("main").is_some());

    let challenge = challenge.json();
    let nonce = URL_SAFE_NO_PAD
        .decode(challenge["serverNonce"].as_str().unwrap())
        .unwrap();
    let device_agree: PublicJwk =
        serde_json::from_value(challenge["deviceAgreePublicJwk"].clone()).unwrap();
    let device_agree = jwk_to_public(&device_agree).unwrap();
    let payload = connect_payload(
        ConnectRole::Browser,
        DEPLOYMENT_A,
        challenge["challengeId"].as_str().unwrap(),
        BROWSER_KEY_ID,
        &nonce,
        &harness.browser.agree.public_key(),
        &device_agree,
        0,
    )
    .unwrap();
    let signature: Signature = ecdsa::signature::Signer::sign(&harness.browser.identity, &payload);

    // The origin is no longer a registered deployment either, so the guard stops it first — which
    // is the same 403 and the same "no session".
    let reply = send(
        harness.port(),
        "POST",
        "/v1/connections/open",
        &json_headers(DEPLOYMENT_A, None),
        Some(
            serde_json::to_vec(&serde_json::json!({
                "challengeId": challenge["challengeId"],
                "browserSignature": URL_SAFE_NO_PAD.encode(signature.to_bytes()),
            }))
            .unwrap()
            .as_slice(),
        ),
    )
    .await;
    assert_eq!(reply.status, 403);
    assert_eq!(harness.handle.transport().sessions.session_count(), 0);
}

/// RLY-5-40. `key-generation-not-ahead` is the one handshake refusal the browser has to *read*: it
/// answers by proposing a higher generation (결함 7, RLY-5-38). A 409 with no CORS echo reaches the
/// page as an opaque network error with no status, so that answer never came and the pairing ended
/// at `연결 실패 (단계: connecting)`. `open` already echoed its 409; `challenge` did not.
#[tokio::test]
async fn a_stale_generation_challenge_is_a_409_the_browser_can_read() {
    let harness = boot(&[DEPLOYMENT_A], ready());
    // Moves the ledger for this browser key past 0.
    let _ = open_session(&harness, DEPLOYMENT_A).await;

    let reply = send(
        harness.port(),
        "POST",
        "/v1/connections/challenge",
        &json_headers(DEPLOYMENT_A, None),
        Some(&common::challenge_body_at(
            DEPLOYMENT_A,
            BROWSER_KEY_ID,
            &harness.browser.agree_jwk(),
            0,
        )),
    )
    .await;
    assert_eq!(reply.status, 409);
    assert_eq!(reply.header("access-control-allow-origin"), Some(DEPLOYMENT_A));

    // Every other refusal keeps saying nothing to the page: an unapproved key is 403 with no echo,
    // because which keys are approved is not for a stranger to probe.
    let reply = send(
        harness.port(),
        "POST",
        "/v1/connections/challenge",
        &json_headers(DEPLOYMENT_A, None),
        Some(&common::challenge_body_at(
            DEPLOYMENT_A,
            "bk_nobody",
            &harness.browser.agree_jwk(),
            99,
        )),
    )
    .await;
    assert_eq!(reply.status, 403);
    assert_eq!(reply.header("access-control-allow-origin"), None);
}

#[tokio::test]
async fn a_challenge_cannot_be_opened_twice() {
    let harness = boot(&[DEPLOYMENT_A], ready());
    let port = harness.port();

    let challenge = send(
        port,
        "POST",
        "/v1/connections/challenge",
        &json_headers(DEPLOYMENT_A, None),
        Some(
            serde_json::to_vec(&serde_json::json!({
                "deploymentId": DEPLOYMENT_A,
                "browserKeyId": BROWSER_KEY_ID,
                "browserAgreePublicJwk": harness.browser.agree_jwk(),
                "keyGeneration": 0,
            }))
            .unwrap()
            .as_slice(),
        ),
    )
    .await
    .json();

    let nonce = URL_SAFE_NO_PAD
        .decode(challenge["serverNonce"].as_str().unwrap())
        .unwrap();
    let device_agree: PublicJwk =
        serde_json::from_value(challenge["deviceAgreePublicJwk"].clone()).unwrap();
    let device_agree = jwk_to_public(&device_agree).unwrap();
    let payload = connect_payload(
        ConnectRole::Browser,
        DEPLOYMENT_A,
        challenge["challengeId"].as_str().unwrap(),
        BROWSER_KEY_ID,
        &nonce,
        &harness.browser.agree.public_key(),
        &device_agree,
        0,
    )
    .unwrap();
    let signature: Signature = ecdsa::signature::Signer::sign(&harness.browser.identity, &payload);
    let open_body = serde_json::to_vec(&serde_json::json!({
        "challengeId": challenge["challengeId"],
        "browserSignature": URL_SAFE_NO_PAD.encode(signature.to_bytes()),
    }))
    .unwrap();

    let first = send(
        port,
        "POST",
        "/v1/connections/open",
        &json_headers(DEPLOYMENT_A, None),
        Some(&open_body),
    )
    .await;
    assert_eq!(first.status, 200);

    let second = send(
        port,
        "POST",
        "/v1/connections/open",
        &json_headers(DEPLOYMENT_A, None),
        Some(&open_body),
    )
    .await;
    assert_eq!(second.status, 409, "a spent challenge is not a forgery, it is spent");
    assert!(second.body.is_empty());
    assert_eq!(
        harness.handle.transport().sessions.session_count(),
        1,
        "the replay made no second session"
    );
}

#[tokio::test]
async fn a_session_for_one_deployment_is_refused_from_another_origin() {
    // Both servers are paired, so an allow-list alone would let B through. The session binding is
    // what stops it (D8).
    let harness = boot(&[DEPLOYMENT_A, DEPLOYMENT_B], ready());
    let (session_id, _) = open_session(&harness, DEPLOYMENT_A).await;

    let reply = send(
        harness.port(),
        "GET",
        "/v1/capabilities",
        &[("Origin", DEPLOYMENT_B), ("X-Relay-Session", session_id.as_str())],
        None,
    )
    .await;
    assert_eq!(reply.status, 403);
    assert!(reply.body.is_empty());
    assert!(reply.header("access-control-allow-origin").is_none());

    // The same session from its own origin still works, so the 403 was the binding and not a
    // session that had gone bad.
    let reply = send(
        harness.port(),
        "GET",
        "/v1/capabilities",
        &[("Origin", DEPLOYMENT_A), ("X-Relay-Session", session_id.as_str())],
        None,
    )
    .await;
    assert_eq!(reply.status, 200);
}

#[tokio::test]
async fn an_idle_session_stops_being_accepted() {
    let host = ready();
    let harness = boot(&[DEPLOYMENT_A], Arc::clone(&host));
    let (session_id, _) = open_session(&harness, DEPLOYMENT_A).await;

    // Just inside the idle window.
    host.advance_ms(15 * 60 * 1000 - 1);
    let reply = send(
        harness.port(),
        "GET",
        "/v1/capabilities",
        &[("Origin", DEPLOYMENT_A), ("X-Relay-Session", session_id.as_str())],
        None,
    )
    .await;
    assert_eq!(reply.status, 200);

    // And past it. The successful request above restarted the timer, so this is a full window.
    host.advance_ms(15 * 60 * 1000);
    let reply = send(
        harness.port(),
        "GET",
        "/v1/capabilities",
        &[("Origin", DEPLOYMENT_A), ("X-Relay-Session", session_id.as_str())],
        None,
    )
    .await;
    assert_eq!(reply.status, 401);
    assert!(reply.body.is_empty());
    assert_eq!(harness.handle.transport().sessions.session_count(), 0);

    // A route that needs a session and did not get one is the same 401.
    let reply = send(
        harness.port(),
        "GET",
        "/v1/capabilities",
        &[("Origin", DEPLOYMENT_A)],
        None,
    )
    .await;
    assert_eq!(reply.status, 401);
}

#[tokio::test]
async fn revoking_a_browser_key_ends_its_open_session_immediately() {
    let harness = boot(&[DEPLOYMENT_A, DEPLOYMENT_B], ready());
    let (session_id, _) = open_session(&harness, DEPLOYMENT_A).await;

    let headers = [("Origin", DEPLOYMENT_A), ("X-Relay-Session", session_id.as_str())];
    let reply = send(harness.port(), "GET", "/v1/capabilities", &headers, None).await;
    assert_eq!(reply.status, 200);

    // Design §7.2 — the next request is refused, not the one after the idle timeout.
    assert!(harness.browsers.revoke_window("main").is_some());
    let reply = send(harness.port(), "GET", "/v1/capabilities", &headers, None).await;
    assert_eq!(reply.status, 403);
    assert!(reply.body.is_empty());
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_resent_command_is_recognised_and_not_processed_twice() {
    let host = ready();
    let harness = boot(&[DEPLOYMENT_A], Arc::clone(&host));
    let (session_id, keys) = open_session(&harness, DEPLOYMENT_A).await;
    let now_ms = host.now_ms();

    let first = prompt_frame(
        &keys,
        &harness.browser.identity,
        DEPLOYMENT_A,
        COMMAND_ID,
        1,
        now_ms,
    );
    let reply = post_frame(&harness, &session_id, DEPLOYMENT_A, &first).await;
    assert_eq!(reply.status, 200, "{}", reply.body);
    assert_eq!(host.seen_count(), 1);

    let accepted = open_sealed(&keys, &reply);
    assert_eq!(accepted["type"], "command.accepted");
    assert_eq!(accepted["duplicate"], false);

    // A byte-identical replay repeats the outer `seq`, which is a transport replay and never
    // reaches the command at all.
    let reply = post_frame(&harness, &session_id, DEPLOYMENT_A, &first).await;
    assert_eq!(reply.status, 403);
    assert_eq!(host.seen_count(), 1);

    // The resend §3.4 actually describes: same `commandId`, new envelope. The dedupe closure fires
    // and the command is not processed a second time.
    let resent = prompt_frame(
        &keys,
        &harness.browser.identity,
        DEPLOYMENT_A,
        COMMAND_ID,
        2,
        now_ms,
    );
    let reply = post_frame(&harness, &session_id, DEPLOYMENT_A, &resent).await;
    assert_eq!(reply.status, 200, "{}", reply.body);
    let accepted = open_sealed(&keys, &reply);
    assert_eq!(accepted["duplicate"], true);
    assert_eq!(
        host.seen_count(),
        1,
        "the tuple was recorded once, so the command ran once"
    );

    // A different command on the same session is a different tuple.
    let other = prompt_frame(
        &keys,
        &harness.browser.identity,
        DEPLOYMENT_A,
        "cmd_aaaaaaaaaaaaaaaaaaaaaa",
        3,
        now_ms,
    );
    let reply = post_frame(&harness, &session_id, DEPLOYMENT_A, &other).await;
    assert_eq!(reply.status, 200);
    assert_eq!(open_sealed(&keys, &reply)["duplicate"], false);
    assert_eq!(host.seen_count(), 2);
}

#[tokio::test]
async fn a_frame_for_another_deployment_is_refused_on_this_session() {
    let harness = boot(&[DEPLOYMENT_A, DEPLOYMENT_B], ready());
    let (session_id, keys) = open_session(&harness, DEPLOYMENT_A).await;
    let now_ms = harness.host.now_ms();

    // Sealed and signed with this session's keys, but claiming server B (§5 step 2 refuses it
    // before the signature is even checked).
    let frame = prompt_frame(
        &keys,
        &harness.browser.identity,
        DEPLOYMENT_B,
        COMMAND_ID,
        1,
        now_ms,
    );
    let reply = post_frame(&harness, &session_id, DEPLOYMENT_A, &frame).await;
    assert_eq!(reply.status, 403);
    assert_eq!(harness.host.seen_count(), 0);
}

#[tokio::test]
async fn an_expired_frame_is_refused() {
    let host = ready();
    let harness = boot(&[DEPLOYMENT_A], Arc::clone(&host));
    let (session_id, keys) = open_session(&harness, DEPLOYMENT_A).await;

    let frame = prompt_frame(
        &keys,
        &harness.browser.identity,
        DEPLOYMENT_A,
        COMMAND_ID,
        1,
        host.now_ms(),
    );
    // Past `expiresAtMs` plus the leeway, but well inside the session's idle window.
    host.advance_ms(60_000);

    let reply = post_frame(&harness, &session_id, DEPLOYMENT_A, &frame).await;
    assert_eq!(reply.status, 403);
    assert_eq!(host.seen_count(), 0, "an expired frame never reaches the dedupe store");
}

// ---------------------------------------------------------------------------
// Pairing completion and storage (RLY-2-4)
// ---------------------------------------------------------------------------

/// The body `POST /v1/pairings/complete` takes: a registration the browser believes exists here.
fn complete_body(pairing_id: &str, browser_key_id: &str) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "pairingId": pairing_id,
        "browserKeyId": browser_key_id,
    }))
    .expect("serialise")
}

/// This machine's identity public key, as pairing would have published it.
fn device_identity_jwk() -> (SigningKey, PublicJwk) {
    let key = SigningKey::from(&SecretKey::random(&mut OsRng));
    let jwk = public_to_jwk(&p256::PublicKey::from(key.verifying_key()));
    (key, jwk)
}

#[tokio::test]
async fn pairing_completion_hands_back_the_key_of_the_machine_the_browser_is_sitting_at() {
    // Design §2: the browser must not conclude "this is my computer" from the server's device
    // list. It asks the loopback what key the app here actually holds, and compares.
    let harness = boot_paired(&[DEPLOYMENT_A], ready());
    let (_identity, jwk) = device_identity_jwk();
    harness.handle.transport().set_device_public_jwk(jwk.clone());

    let reply = send(
        harness.port(),
        "POST",
        "/v1/pairings/complete",
        &json_headers(DEPLOYMENT_A, None),
        Some(&complete_body(PAIRING_ID, BROWSER_KEY_ID)),
    )
    .await;
    assert_eq!(reply.status, 200, "{}", reply.body);

    let body = reply.json();
    assert_eq!(body["deviceId"], DEVICE_ID);
    assert_eq!(
        serde_json::from_value::<PublicJwk>(body["devicePublicJwk"].clone()).expect("jwk"),
        jwk
    );
    assert_eq!(body["protocolVersions"][0], PROTOCOL_VERSION);
    // No session was needed: this is the step *before* the handshake.
    assert_eq!(reply.header("access-control-allow-origin"), Some(DEPLOYMENT_A));
}

#[tokio::test]
async fn pairing_completion_refuses_a_pairing_that_is_not_this_origin_s() {
    // Both servers have paired with this app, and (D8) their ids live in separate namespaces. A
    // page on B asking about A's pairing must not learn the device id A issued.
    let harness = boot_paired(&[DEPLOYMENT_A, DEPLOYMENT_B], ready());
    let (_identity, jwk) = device_identity_jwk();
    harness.handle.transport().set_device_public_jwk(jwk);

    let reply = send(
        harness.port(),
        "POST",
        "/v1/pairings/complete",
        &json_headers(DEPLOYMENT_B, None),
        Some(&complete_body(PAIRING_ID, BROWSER_KEY_ID)),
    )
    .await;
    assert_eq!(reply.status, 403);
    assert!(reply.body.is_empty());
    // Not acknowledged at all: the origin is registered, but not for this pairing.
    assert_eq!(reply.header("access-control-allow-origin"), None);

    // And an origin nobody paired with never reaches the handler in the first place.
    let stranger = send(
        harness.port(),
        "POST",
        "/v1/pairings/complete",
        &json_headers("https://evil.test", None),
        Some(&complete_body(PAIRING_ID, BROWSER_KEY_ID)),
    )
    .await;
    assert_eq!(stranger.status, 403);
}

#[tokio::test]
async fn pairing_completion_is_a_404_for_a_registration_this_app_never_made() {
    let harness = boot_paired(&[DEPLOYMENT_A], ready());
    let (_identity, jwk) = device_identity_jwk();
    harness.handle.transport().set_device_public_jwk(jwk);

    let unknown = send(
        harness.port(),
        "POST",
        "/v1/pairings/complete",
        &json_headers(DEPLOYMENT_A, None),
        Some(&complete_body("pair_8Tdjvus_SJ8G80rLWleiEA", BROWSER_KEY_ID)),
    )
    .await;
    assert_eq!(unknown.status, 404);

    // The right pairing with somebody else's browser key is the same answer: the caller cannot
    // show it owns a registration here.
    let wrong_key = send(
        harness.port(),
        "POST",
        "/v1/pairings/complete",
        &json_headers(DEPLOYMENT_A, None),
        Some(&complete_body(PAIRING_ID, "brw_8Tdjvus_SJ8G80rLWleiEA")),
    )
    .await;
    assert_eq!(wrong_key.status, 404);
}

#[tokio::test]
async fn an_approval_read_back_from_storage_opens_a_session() {
    // The end of the pairing flow, through the durable path: nothing is injected into the registry
    // here. The rows `auth::pairing` writes are loaded and installed, and the browser those rows
    // describe opens a session — which is what makes a restart keep a paired browser paired.
    let harness = boot(&[], ready());
    let dir = tempfile::tempdir().expect("temp dir");
    let storage =
        Storage::open_in(dir.path(), &InMemorySecretStore::new()).expect("open the store");

    let at = "2026-09-12T00:00:00.000Z";
    enrollment::ensure_deployment(storage.conn(), DEPLOYMENT_A, at).expect("register the server");
    enrollment::record(
        storage.conn(),
        &Enrollment {
            deployment_id: DEPLOYMENT_A.to_string(),
            device_id: DEVICE_ID.to_string(),
            account_user_id: "u_alice".to_string(),
            org_ids: vec!["org_a".to_string()],
            browser_key_id: BROWSER_KEY_ID.to_string(),
            browser_public_jwk: public_to_jwk(&p256::PublicKey::from(
                harness.browser.identity.verifying_key(),
            )),
            pairing_id: PAIRING_ID.to_string(),
            at: at.to_string(),
        },
    )
    .expect("record the approval");

    harness.browsers.replace_all(
        enrollment::load_approved_browsers(storage.conn()).expect("load the approvals"),
    );

    let (session_id, _keys) = open_session(&harness, DEPLOYMENT_A).await;
    assert!(session_id.starts_with("ses_"));
}

#[tokio::test]
async fn without_the_protected_store_only_health_answers() {
    let harness = boot(&[DEPLOYMENT_A], Arc::new(InMemoryHost::unavailable()));

    let reply = send(
        harness.port(),
        "GET",
        "/v1/health",
        &[("Origin", DEPLOYMENT_A)],
        None,
    )
    .await;
    assert_eq!(reply.status, 200);
    assert_eq!(reply.json()["ok"], true);

    for (method, path) in [
        ("POST", "/v1/connections/challenge"),
        ("POST", "/v1/connections/open"),
        ("POST", "/v1/pairings/complete"),
    ] {
        let reply = send(
            harness.port(),
            method,
            path,
            &json_headers(DEPLOYMENT_A, None),
            Some(b"{}"),
        )
        .await;
        assert_eq!(reply.status, 503, "{path}");
        assert!(reply.body.is_empty());
    }
}
