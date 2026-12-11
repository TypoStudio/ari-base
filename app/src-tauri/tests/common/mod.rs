//! Shared fixtures for the loopback transport's integration tests.
//!
//! Three things live here because more than one test file needs the same one, and two copies of a
//! test client are two chances to test something the app does not do:
//!
//!  - [`send`] — a raw HTTP/1.1 client that writes the request line and headers verbatim. That is
//!    the point of it: the properties under test are `Host`, `Origin`, the method, the request
//!    target's form and the body size, and no HTTP client library will let a caller send a `GET`
//!    with a body, a forged `Host` or an absolute-form target to a loopback server.
//!  - [`TestBrowser`] and [`approve_windows`] — the page double: a long-term ECDSA identity key the
//!    app approved for an app window (the approval `shell::agent_window` installs on attach), plus a
//!    fresh ECDH agreement key per connection.
//!  - [`open_session`], [`open_session_over_relay`] and [`seal`] — the handshake (over the port, or
//!    through the window relay) and the frame builder, run the way the page runs them, so a test
//!    that opens a session is exercising the shipped path rather than injecting a `Session` into the
//!    registry.
//!
//! `#![allow(dead_code)]`: each `tests/*.rs` file is its own crate, so anything only one of them
//! uses is dead code in the others.

#![allow(dead_code)]

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use p256::ecdsa::{Signature, SigningKey, VerifyingKey};
use p256::SecretKey;
use rand_core::OsRng;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use ari_base_lib::transport::session::SESSION_HEADER;
use ari_base_lib::crypto::envelope::EnvelopeHeader;
use ari_base_lib::crypto::frame::{seal_command, Frame};
use ari_base_lib::crypto::identity::CommandBinding;
use ari_base_lib::crypto::keys::{jwk_to_public, public_to_jwk, PublicJwk};
use ari_base_lib::crypto::session::{
    derive_session_keys, Direction, HandshakeContext, SessionKeys,
};
use ari_base_lib::crypto::PROTOCOL_VERSION;
use ari_base_lib::transport::session::{connect_payload, ConnectRole};
use ari_base_lib::transport::local::relay_from_window;
use ari_base_lib::transport::{
    ApprovedBrowser, ApprovedBrowsers, LocalTransportHandle, WindowApproval,
};

// ---------------------------------------------------------------------------
// A raw HTTP/1.1 client
// ---------------------------------------------------------------------------

pub struct Reply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl Reply {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    pub fn json(&self) -> serde_json::Value {
        serde_json::from_str(&self.body)
            .unwrap_or_else(|e| panic!("body is not JSON ({e}): {}", self.body))
    }
}

/// Writes one request verbatim and reads until the server closes.
///
/// `target` is the request line's target, written as given — which is how an absolute-form target
/// (`http://attacker.test/v1/health`) gets sent. A `Host` header is supplied only when the caller
/// did not give one, so a test that wants to forge it simply passes its own.
pub async fn send(
    port: u16,
    method: &str,
    target: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
) -> Reply {
    let stream = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect to the loopback listener");

    let mut head = format!("{method} {target} HTTP/1.1\r\n");
    if !headers
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("host"))
    {
        head.push_str(&format!("Host: 127.0.0.1:{port}\r\n"));
    }
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("Connection: close\r\n");
    if let Some(body) = body {
        head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    // Windows throws away what it has received once the reset below arrives, and a big body is still
    // being written when it does, so the 413 was lost there. A body over the default cap goes the way
    // curl sends one instead: `Expect: 100-continue`, the head alone, the body after the go-ahead.
    let expect = cfg!(windows) && body.is_some_and(|b| b.len() > ari_base_lib::transport::DEFAULT_MAX_BODY_BYTES);
    if expect {
        head.push_str("Expect: 100-continue\r\n");
    }
    head.push_str("\r\n");

    let mut raw = head.into_bytes();
    let mut stream = stream;
    let mut answered = Vec::new();
    if expect {
        stream.write_all(&raw).await.expect("write the head");
        raw.clear();
        let mut chunk = [0u8; 8192];
        while !answered.windows(4).any(|w| w == b"\r\n\r\n") {
            match stream.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(read) => answered.extend_from_slice(&chunk[..read]),
            }
        }
        if !answered.starts_with(b"HTTP/1.1 100") {
            // The answer came instead of the go-ahead: the body is never sent.
            loop {
                match stream.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(read) => answered.extend_from_slice(&chunk[..read]),
                }
            }
            return parse(&answered);
        }
        let end = answered.windows(4).position(|w| w == b"\r\n\r\n").expect("a whole go-ahead") + 4;
        answered.drain(..end);
    }
    if let Some(body) = body {
        raw.extend_from_slice(body);
    }

    // Written and read concurrently on purpose. A refused oversize request is answered *before* its
    // body finishes arriving, and a server that closes with unread bytes still in its receive queue
    // makes the kernel send RST — which discards whatever is sitting in this side's receive buffer.
    // Reading while writing is what keeps that 413 from being lost, and a reset arriving after a
    // complete response is a normal end of message rather than a failure (Windows reports that
    // reset as an abort, WSAECONNABORTED, once its own send has failed).
    //
    // The write half is deliberately never shut down: hyper's `http1::Builder::half_close` defaults
    // to false, so a client FIN before the response is read makes it drop the connection. No
    // browser half-closes either, so `join!` here keeps `writer` alive until the read is done.
    let (mut reader, mut writer) = stream.into_split();
    let writing = async {
        let _ = writer.write_all(&raw).await;
    };
    let reading = async {
        let mut buffer = answered;
        let mut chunk = [0u8; 8192];
        loop {
            match reader.read(&mut chunk).await {
                Ok(0) => break,
                Ok(read) => buffer.extend_from_slice(&chunk[..read]),
                Err(e)
                    if matches!(e.kind(), std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted)
                        && !buffer.is_empty() =>
                {
                    break
                }
                Err(e) => panic!("read the response: {e}"),
            }
        }
        buffer
    };

    let (_, buffer) = tokio::join!(writing, reading);
    parse(&buffer)
}

fn parse(raw: &[u8]) -> Reply {
    let text = String::from_utf8_lossy(raw).into_owned();
    let (head, body) = text
        .split_once("\r\n\r\n")
        .unwrap_or_else(|| panic!("no header/body separator in: {text:?}"));
    let mut lines = head.split("\r\n");
    let status_line = lines.next().expect("status line");
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .unwrap_or_else(|| panic!("no status code in {status_line:?}"));

    let headers = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_string(), value.trim().to_string()))
        .collect();

    Reply {
        status,
        headers,
        body: body.to_string(),
    }
}

// ---------------------------------------------------------------------------
// The device side of the handshake
// ---------------------------------------------------------------------------

/// The identity key installed on each test transport, keyed by port.
///
/// `/v1/connections/challenge` signs its transcript with this key (RLY-4-1 결함 4) and answers 503
/// without one, so every harness has to install one — and [`open_session`] verifies the signature,
/// which is how every existing handshake test now also asserts the device half of the exchange.
fn device_keys() -> &'static Mutex<HashMap<u16, VerifyingKey>> {
    static KEYS: OnceLock<Mutex<HashMap<u16, VerifyingKey>>> = OnceLock::new();
    KEYS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Gives a freshly started transport an identity: the private half signs the challenge transcript,
/// the public half is what the app hands an attached window (`devicePublicJwk`). Call it right after
/// `transport::start`; returns the public key for a test that wants to assert on it.
pub fn install_device_identity(handle: &LocalTransportHandle) -> VerifyingKey {
    let signing = SigningKey::from(&SecretKey::random(&mut OsRng));
    let verifying = *signing.verifying_key();
    handle
        .transport()
        .set_device_public_jwk(public_to_jwk(&p256::PublicKey::from(&verifying)));
    handle.transport().set_device_identity(signing.clone());
    device_keys()
        .lock()
        .expect("device key table")
        .insert(handle.port(), verifying);
    verifying
}

/// The `keyGeneration` the next [`open_session`] proposes.
///
/// Monotone across the whole test process, because the app refuses a challenge whose generation is
/// not ahead of the last one that opened a session for that browser key (결함 7). A test that opens
/// two sessions would be refused the second one if this were a constant.
fn next_key_generation() -> u32 {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    NEXT.fetch_add(1, Ordering::SeqCst)
}

/// `Origin` + `Content-Type: application/json`, and `X-Agent-Session` when there is one.
pub fn json_headers<'a>(origin: &'a str, session: Option<&'a str>) -> Vec<(&'a str, &'a str)> {
    let mut headers = vec![("Origin", origin), ("Content-Type", "application/json")];
    if let Some(session) = session {
        headers.push((SESSION_HEADER, session));
    }
    headers
}

// ---------------------------------------------------------------------------
// The browser side
// ---------------------------------------------------------------------------

/// What an attached page holds: a long-term identity key the app approved for its window, and a
/// fresh agreement key per connection.
pub struct TestBrowser {
    pub identity: SigningKey,
    pub agree: SecretKey,
}

impl TestBrowser {
    pub fn new() -> TestBrowser {
        TestBrowser {
            identity: SigningKey::from(&SecretKey::random(&mut OsRng)),
            agree: SecretKey::random(&mut OsRng),
        }
    }

    /// The approval the app installs for this page's key on `deployment_id`; hand it to
    /// [`approve_windows`] with the window's label.
    pub fn approval(
        &self,
        deployment_id: &str,
        browser_key_id: &str,
        pairing_id: &str,
        device_id: &str,
    ) -> ApprovedBrowser {
        ApprovedBrowser {
            deployment_id: deployment_id.to_string(),
            browser_key_id: browser_key_id.to_string(),
            identity_public: *self.identity.verifying_key(),
            pairing_id: pairing_id.to_string(),
            device_id: device_id.to_string(),
            principal: ari_base_lib::runtime::origins::LOCAL_ACCOUNT.to_string(),
        }
    }

    pub fn agree_jwk(&self) -> PublicJwk {
        public_to_jwk(&self.agree.public_key())
    }

    pub fn identity_jwk(&self) -> PublicJwk {
        public_to_jwk(&p256::PublicKey::from(self.identity.verifying_key()))
    }
}

impl Default for TestBrowser {
    fn default() -> Self {
        TestBrowser::new()
    }
}

/// Installs one window approval per `(label, approval)`, at epoch 1 — what `shell::agent_window`
/// installs when the document in that window attaches. A label holds one approval, and a key id is
/// one window's on a given server, as in the app.
pub fn approve_windows(browsers: &ApprovedBrowsers, windows: &[(&str, ApprovedBrowser)]) {
    for (label, entry) in windows {
        browsers
            .approve_window(WindowApproval {
                label: label.to_string(),
                epoch: 1,
                entry: entry.clone(),
            })
            .unwrap_or_else(|refused| panic!("approve window {label}: {refused:?}"));
    }
}

/// What `POST /v1/connections/challenge` takes, at generation 0.
///
/// For the refusal tests, which never get as far as opening a session and therefore never move the
/// app's generation ledger. [`open_session`] builds its own body with [`next_key_generation`].
pub fn challenge_body(
    deployment_id: &str,
    browser_key_id: &str,
    agree_jwk: &PublicJwk,
) -> Vec<u8> {
    challenge_body_at(deployment_id, browser_key_id, agree_jwk, 0)
}

pub fn challenge_body_at(
    deployment_id: &str,
    browser_key_id: &str,
    agree_jwk: &PublicJwk,
    key_generation: u32,
) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "deploymentId": deployment_id,
        "browserKeyId": browser_key_id,
        "browserAgreePublicJwk": agree_jwk,
        "keyGeneration": key_generation,
    }))
    .expect("serialise the challenge")
}

/// The whole handshake, as the browser runs it: challenge, sign the transcript with the approved
/// identity key, open. Returns the session id and the keys the browser derived on its own side.
pub async fn open_session(
    port: u16,
    browser: &TestBrowser,
    deployment_id: &str,
    browser_key_id: &str,
    pairing_id: &str,
) -> (String, SessionKeys) {
    handshake(port, browser, deployment_id, browser_key_id, pairing_id, |path, body| async move {
        let reply = send(port, "POST", path, &json_headers(deployment_id, None), Some(&body)).await;
        (reply.status, reply.body)
    })
    .await
}

/// The same handshake, sent the way an app window sends it: each step handed to
/// `transport::local::relay_from_window` with `deployment_id` as the window's committed origin,
/// instead of written to the port.
pub async fn open_session_over_relay(
    handle: &LocalTransportHandle,
    browser: &TestBrowser,
    deployment_id: &str,
    browser_key_id: &str,
    pairing_id: &str,
) -> (String, SessionKeys) {
    handshake(handle.port(), browser, deployment_id, browser_key_id, pairing_id, |path, body| {
        let transport = Arc::clone(handle.transport());
        async move {
            let reply = relay_from_window(
                transport,
                deployment_id,
                "POST",
                path,
                &[("Content-Type".to_string(), "application/json".to_string())],
                Some(String::from_utf8(body).expect("the body is JSON")),
            )
            .await
            .expect("relayed");
            (reply.status, reply.body)
        }
    })
    .await
}

/// Challenge, check the device's signature, sign, open — with `post` carrying each step to the app
/// and answering its status and body. `port` names the transport whose identity key
/// [`install_device_identity`] recorded.
async fn handshake<F, Fut>(
    port: u16,
    browser: &TestBrowser,
    deployment_id: &str,
    browser_key_id: &str,
    pairing_id: &str,
    post: F,
) -> (String, SessionKeys)
where
    F: Fn(&'static str, Vec<u8>) -> Fut,
    Fut: Future<Output = (u16, String)>,
{
    let key_generation = next_key_generation();
    let (status, body) = post(
        "/v1/connections/challenge",
        challenge_body_at(
            deployment_id,
            browser_key_id,
            &browser.agree_jwk(),
            key_generation,
        ),
    )
    .await;
    assert_eq!(status, 200, "challenge: {body}");
    let challenge: serde_json::Value = serde_json::from_str(&body).expect("challenge json");

    let challenge_id = challenge["challengeId"].as_str().expect("challengeId");
    let nonce = URL_SAFE_NO_PAD
        .decode(challenge["serverNonce"].as_str().expect("serverNonce"))
        .expect("the nonce is base64url");
    let device_jwk: PublicJwk =
        serde_json::from_value(challenge["deviceAgreePublicJwk"].clone()).expect("device jwk");
    let device_agree = jwk_to_public(&device_jwk).expect("the device agree key is a P-256 point");

    // R-4 — one transcript per role. The device signed under `…:device` and the browser signs under
    // `…:browser`, so the two are built separately here rather than shared.
    let transcript = |role: ConnectRole| {
        connect_payload(
            role,
            deployment_id,
            challenge_id,
            browser_key_id,
            &nonce,
            &browser.agree.public_key(),
            &device_agree,
            key_generation,
        )
        .expect("connect payload")
    };

    // 결함 4 — the browser checks the device's half before it signs its own. Every test that opens a
    // session asserts this, which is the point: the property has to hold on the shipped path.
    let device_signature = URL_SAFE_NO_PAD
        .decode(
            challenge["deviceSignature"]
                .as_str()
                .expect("the challenge carries a deviceSignature"),
        )
        .expect("the device signature is base64url");
    let device_signature =
        Signature::from_slice(&device_signature).expect("64-byte r||s");
    let device_identity = *device_keys()
        .lock()
        .expect("device key table")
        .get(&port)
        .expect("install_device_identity was called for this transport");
    ecdsa::signature::Verifier::verify(
        &device_identity,
        &transcript(ConnectRole::Device),
        &device_signature,
    )
    .expect("the challenge is signed by the device the app identified itself as");

    let signature: Signature =
        ecdsa::signature::Signer::sign(&browser.identity, &transcript(ConnectRole::Browser));

    let (status, opened) = post(
        "/v1/connections/open",
        serde_json::to_vec(&serde_json::json!({
            "challengeId": challenge_id,
            "browserSignature": URL_SAFE_NO_PAD.encode(signature.to_bytes()),
        }))
        .unwrap(),
    )
    .await;
    assert_eq!(status, 200, "open: {opened}");
    let opened: serde_json::Value = serde_json::from_str(&opened).expect("open json");

    let keys = derive_session_keys(
        &browser.agree,
        &device_agree,
        &HandshakeContext {
            deployment_id,
            device_public: &device_agree,
            browser_public: &browser.agree.public_key(),
            pairing_id,
            key_generation,
        },
    )
    .expect("derive the session keys");

    (
        opened["sessionId"]
            .as_str()
            .expect("sessionId")
            .to_string(),
        keys,
    )
}

// ---------------------------------------------------------------------------
// Frames
// ---------------------------------------------------------------------------

/// Everything a command frame needs that is not the payload. Written out as a struct rather than
/// eleven positional arguments so a test that forges exactly one field says which one.
pub struct FrameSpec<'a> {
    pub deployment_id: &'a str,
    pub browser_key_id: &'a str,
    pub device_id: &'a str,
    pub conversation_id: &'a str,
    pub command_id: &'a str,
    pub client_request_id: &'a str,
    pub generation: u32,
    pub seq: u64,
    pub now_ms: u64,
    pub ttl_ms: u64,
    pub protocol_version: u8,
}

impl<'a> FrameSpec<'a> {
    /// The ordinary case: this protocol version, a 30 second life.
    pub fn new(
        deployment_id: &'a str,
        browser_key_id: &'a str,
        device_id: &'a str,
        conversation_id: &'a str,
        command_id: &'a str,
        client_request_id: &'a str,
        seq: u64,
        now_ms: u64,
    ) -> FrameSpec<'a> {
        FrameSpec {
            deployment_id,
            browser_key_id,
            device_id,
            conversation_id,
            command_id,
            client_request_id,
            generation: 1,
            seq,
            now_ms,
            ttl_ms: 30_000,
            protocol_version: PROTOCOL_VERSION,
        }
    }
}

/// Signs and seals `inner` into the frame `spec` describes.
///
/// `signing` is separate from the spec on purpose: a forged frame is one signed by a key the app
/// never approved, and that is the only difference the test wants to express.
pub fn seal(spec: &FrameSpec<'_>, keys: &SessionKeys, signing: &SigningKey, inner: &serde_json::Value) -> Frame {
    let expires_at_ms = spec.now_ms + spec.ttl_ms;
    let header = EnvelopeHeader {
        protocol_version: spec.protocol_version,
        deployment_id: spec.deployment_id.to_string(),
        key_generation: 0,
        sender_id: spec.browser_key_id.to_string(),
        target_id: spec.device_id.to_string(),
        conversation_id: spec.conversation_id.to_string(),
        seq: spec.seq,
        expires_at_ms,
        direction: Direction::BrowserToDevice,
    };
    let binding = CommandBinding {
        deployment_id: spec.deployment_id.to_string(),
        command_id: spec.command_id.to_string(),
        client_request_id: spec.client_request_id.to_string(),
        conversation_id: spec.conversation_id.to_string(),
        target_device_id: spec.device_id.to_string(),
        generation: spec.generation,
        seq: spec.seq,
        expires_at_ms,
    };
    seal_command(
        &header,
        &binding,
        &keys.browser_to_device,
        signing,
        &serde_json::to_vec(inner).expect("inner json"),
    )
    .expect("seal the frame")
}

/// Opens a sealed reply with the keys the browser derived.
pub fn open_sealed(keys: &SessionKeys, reply: &Reply) -> serde_json::Value {
    assert_eq!(reply.status, 200, "body: {}", reply.body);
    let envelope = reply.json();
    let header: EnvelopeHeader = serde_json::from_value(envelope.clone()).expect("header");
    let ciphertext = URL_SAFE_NO_PAD
        .decode(envelope["ciphertext"].as_str().expect("ciphertext"))
        .expect("base64url");
    let plaintext = ari_base_lib::crypto::envelope::open(
        &keys.device_to_browser,
        &header,
        &ciphertext,
    )
    .expect("open the sealed reply");
    serde_json::from_slice(&plaintext).expect("inner json")
}
