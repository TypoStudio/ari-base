//! The server-relayed transport (RLY-4-3).
//!
//! What is under test is the loop, not HTTP: cadence, backoff, exactly-once execution, ordering,
//! delivery bookkeeping and backpressure. So [`RemoteApi`] is faked at the trait — a socket would
//! add a second thing that can be wrong and would make "did it retry" a question about timeouts.
//!
//! One test is the exception and holds a real listener: `the_device_signature_covers_the_body_bytes`
//! drives `HttpRemoteApi` against a raw TCP socket, reads the request off the wire, and verifies the
//! `Relay-Device` header the way `api/src/middleware/relayDeviceAuth.js` verifies it — label v2,
//! method, path without the query, and `lp(sha256(body))` over the bytes that actually arrived.
//! Without that one, "the signature covers the body" is only a claim about a helper function.
//!
//! Everything a relayed command is opened with is real: a real ECDH handshake, real session keys,
//! real `seal_command`, and `envelope::run_command` — the same function the loopback route calls.
//! §7.3 and design §8 both ask for that in the same words, so a fake that shortcut it would be
//! testing the wrong path.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use p256::ecdsa::{Signature, SigningKey, VerifyingKey};
use p256::SecretKey;
use rand_core::OsRng;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use simple_issue_tracker_relay_lib::auth::lease::{devauth_payload, LeaseGate};
use simple_issue_tracker_relay_lib::crypto::device_identity::DeviceIdentity;
use simple_issue_tracker_relay_lib::crypto::envelope::EnvelopeHeader;
use simple_issue_tracker_relay_lib::crypto::frame::{seal_command, Frame};
use simple_issue_tracker_relay_lib::crypto::identity::CommandBinding;
use simple_issue_tracker_relay_lib::crypto::session::{
    derive_session_keys, Direction, HandshakeContext, SessionKeys,
};
use simple_issue_tracker_relay_lib::crypto::PROTOCOL_VERSION;
use simple_issue_tracker_relay_lib::runtime::commands::{
    BackendFuture, BackendRequest, CommandBackend, CommandCore, InMemoryScope,
};
use simple_issue_tracker_relay_lib::runtime::context::RuntimeContext;
use simple_issue_tracker_relay_lib::runtime::deployments;
use simple_issue_tracker_relay_lib::runtime::outbox::{Outbox, CURSOR_START};
use simple_issue_tracker_relay_lib::runtime::protocol::reject;
use simple_issue_tracker_relay_lib::runtime::test_ctx::InMemoryRuntimeContext;
use simple_issue_tracker_relay_lib::transport::remote::{
    ack_body, commands_path, events_path, CommandBatch, DeviceCall, HttpRemoteApi, PassOutcome,
    RelayedCommand, RemoteApi, RemoteApiError, RemoteConfig, RemoteDeployment, RemoteLoop,
    key_envelopes_path, RemoteSessions, COMMAND_PAGE, ENVELOPE_BATCH, EVENT_BATCH,
    MAX_DELIVERY_ATTEMPTS, MAX_PENDING_ACKS, MAX_PENDING_ENVELOPES,
};
use simple_issue_tracker_relay_lib::auth::browser_approval::KeyEnvelopeApi;
use simple_issue_tracker_relay_lib::crypto::records::{derive_command_keys, KeyEnvelope, RecordKey};
use simple_issue_tracker_relay_lib::transport::session::Session;

const A: &str = "https://issue.example-a.test";
const B: &str = "https://issue.example-b.test";
const DEVICE_A: &str = "dev_5BsJZSPshSbKBs11uZRzuQ";
const DEVICE_B: &str = "dev_6CtKaTQtiTcLCt22vAS0vR";
const BROWSER: &str = "brw_19CAqY3_VUp3r-nz-R9mxA";
const ORG: &str = "org_a";
const SESSION_ID: &str = "ses_remote_fixture____";

// ---------------------------------------------------------------------------
// The fake server
// ---------------------------------------------------------------------------

/// One request the loop made, as the fake recorded it. `path` is what the signature covered.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Seen {
    path: String,
    body: Vec<u8>,
    wait_secs: u8,
    after: Option<String>,
    limit: u32,
}

/// What the fake answers next. Scripted per call kind so a test can make one route fail while the
/// others keep working — which is the D8 property the loop has to have.
#[derive(Default)]
struct Script {
    /// Queued command pages, oldest first. An exhausted script answers an empty page, which is what
    /// a server with nothing to deliver answers.
    pages: Vec<Result<CommandBatch, RemoteApiError>>,
    acks: Vec<Result<(), RemoteApiError>>,
    events: Vec<Result<(), RemoteApiError>>,
    /// Queued answers for `POST /devices/:id/key-envelopes` (RLY-4-4b).
    envelopes: Vec<Result<(), RemoteApiError>>,
}

#[derive(Default)]
struct FakeApi {
    script: Mutex<Script>,
    /// When set, *every* ack fails with this rather than falling through to `Ok`. Needed by the
    /// backpressure test, where the result queue has to actually reach the cap.
    ack_always: Mutex<Option<RemoteApiError>>,
    seen: Mutex<Vec<Seen>>,
    /// Set while a request is being served, so a test can prove the loop never has two in flight.
    in_flight: Mutex<u32>,
    max_in_flight: Mutex<u32>,
}

impl FakeApi {
    fn new() -> Arc<FakeApi> {
        Arc::new(FakeApi::default())
    }

    fn queue_page(&self, batch: CommandBatch) {
        self.script.lock().unwrap().pages.push(Ok(batch));
    }

    fn queue_page_error(&self, error: RemoteApiError) {
        self.script.lock().unwrap().pages.push(Err(error));
    }

    fn queue_ack(&self, result: Result<(), RemoteApiError>) {
        self.script.lock().unwrap().acks.push(result);
    }

    fn queue_events(&self, result: Result<(), RemoteApiError>) {
        self.script.lock().unwrap().events.push(result);
    }

    fn queue_envelopes(&self, result: Result<(), RemoteApiError>) {
        self.script.lock().unwrap().envelopes.push(result);
    }

    fn fail_every_ack(&self, error: RemoteApiError) {
        *self.ack_always.lock().unwrap() = Some(error);
    }

    fn stop_failing_acks(&self) {
        *self.ack_always.lock().unwrap() = None;
    }

    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }

    /// Requests whose path *ends* with `suffix`.
    ///
    /// Ends rather than contains, because `…/commands/<id>/ack` contains `/commands` — matching by
    /// substring counted every ack as a command poll, which is how the first run of this file reported
    /// three polls for two.
    fn requests_ending(&self, suffix: &str) -> Vec<Seen> {
        self.seen()
            .into_iter()
            .filter(|s| s.path.ends_with(suffix))
            .collect()
    }

    fn command_polls(&self) -> Vec<Seen> {
        self.requests_ending("/commands")
    }

    fn acks(&self) -> Vec<Seen> {
        self.requests_ending("/ack")
    }

    fn event_posts(&self) -> Vec<Seen> {
        self.requests_ending("/events")
    }

    fn max_in_flight(&self) -> u32 {
        *self.max_in_flight.lock().unwrap()
    }

    fn record(&self, seen: Seen) {
        self.seen.lock().unwrap().push(seen);
        let mut in_flight = self.in_flight.lock().unwrap();
        *in_flight += 1;
        let mut max = self.max_in_flight.lock().unwrap();
        *max = (*max).max(*in_flight);
    }

    fn done(&self) {
        *self.in_flight.lock().unwrap() -= 1;
    }
}

impl RemoteApi for FakeApi {
    fn poll_commands<'a>(
        &'a self,
        call: DeviceCall,
        after: Option<String>,
        wait_secs: u8,
        limit: u32,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<CommandBatch, RemoteApiError>> + Send + 'a>,
    > {
        Box::pin(async move {
            self.record(Seen {
                path: call.path,
                body: call.body,
                wait_secs,
                after,
                limit,
            });
            // A yield, so two overlapping passes would actually overlap rather than each finishing
            // before the other starts.
            tokio::task::yield_now().await;
            let next = {
                let mut script = self.script.lock().unwrap();
                if script.pages.is_empty() {
                    None
                } else {
                    Some(script.pages.remove(0))
                }
            };
            self.done();
            next.unwrap_or_else(|| Ok(CommandBatch::default()))
        })
    }

    fn ack_command<'a>(
        &'a self,
        call: DeviceCall,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), RemoteApiError>> + Send + 'a>>
    {
        Box::pin(async move {
            self.record(Seen {
                path: call.path,
                body: call.body,
                wait_secs: 0,
                after: None,
                limit: 0,
            });
            tokio::task::yield_now().await;
            if let Some(always) = self.ack_always.lock().unwrap().clone() {
                self.done();
                return Err(always);
            }
            let next = {
                let mut script = self.script.lock().unwrap();
                if script.acks.is_empty() {
                    None
                } else {
                    Some(script.acks.remove(0))
                }
            };
            self.done();
            next.unwrap_or(Ok(()))
        })
    }

    fn send_events<'a>(
        &'a self,
        call: DeviceCall,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), RemoteApiError>> + Send + 'a>>
    {
        Box::pin(async move {
            self.record(Seen {
                path: call.path,
                body: call.body,
                wait_secs: 0,
                after: None,
                limit: 0,
            });
            tokio::task::yield_now().await;
            let next = {
                let mut script = self.script.lock().unwrap();
                if script.events.is_empty() {
                    None
                } else {
                    Some(script.events.remove(0))
                }
            };
            self.done();
            next.unwrap_or(Ok(()))
        })
    }

    fn put_key_envelopes<'a>(
        &'a self,
        call: DeviceCall,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), RemoteApiError>> + Send + 'a>>
    {
        Box::pin(async move {
            self.record(Seen {
                path: call.path,
                body: call.body,
                wait_secs: 0,
                after: None,
                limit: 0,
            });
            tokio::task::yield_now().await;
            let next = {
                let mut script = self.script.lock().unwrap();
                if script.envelopes.is_empty() {
                    None
                } else {
                    Some(script.envelopes.remove(0))
                }
            };
            self.done();
            next.unwrap_or(Ok(()))
        })
    }
}

// ---------------------------------------------------------------------------
// The browser, and the sessions the loop resolves against
// ---------------------------------------------------------------------------

/// A paired browser with a real identity key and the keys the **relayed** path actually uses.
///
/// RLY-4-4b: those are not session keys. A relayed command has no handshake to derive one from, so it
/// travels under keys derived from the conversation's record key
/// (`crypto::records::derive_command_keys`, README §2.1) — which is what the browser does too. The
/// loopback session this test installs still exists, but only to carry the *identity* the frame's
/// signature is checked against.
///
/// `session_keys` is kept for the one place a session's own keys are still the subject: proving the
/// two are different, so a regression that quietly went back to session keys fails rather than
/// passing on a coincidence.
struct TestBrowser {
    identity: SigningKey,
    session_keys: SessionKeys,
    /// Filled once the harness has created the record key, keyed by `(conversation, generation)`.
    record_keys: Mutex<HashMap<(String, u32), SessionKeys>>,
}

impl TestBrowser {
    fn new(deployment_id: &str) -> TestBrowser {
        let device_agree = SecretKey::random(&mut OsRng);
        let browser_agree = SecretKey::random(&mut OsRng);
        let session_keys = derive_session_keys(
            &browser_agree,
            &device_agree.public_key(),
            &HandshakeContext {
                deployment_id,
                device_public: &device_agree.public_key(),
                browser_public: &browser_agree.public_key(),
                pairing_id: "pair_remote",
                key_generation: 0,
            },
        )
        .expect("derive session keys");
        TestBrowser {
            identity: SigningKey::from(&SecretKey::random(&mut OsRng)),
            session_keys,
            record_keys: Mutex::new(HashMap::new()),
        }
    }

    fn verifying(&self) -> VerifyingKey {
        *self.identity.verifying_key()
    }

    /// Records what the app's `record_keys` row derives to, as the browser would from its envelope.
    fn learn_record_key(
        &self,
        deployment_id: &str,
        conversation_id: &str,
        generation: u32,
        key: &RecordKey,
    ) {
        let keys = derive_command_keys(key, deployment_id, conversation_id, generation)
            .expect("derive command keys");
        self.record_keys
            .lock()
            .unwrap()
            .insert((conversation_id.to_string(), generation), keys);
    }

    fn command_keys(&self, conversation_id: &str, generation: u32) -> SessionKeys {
        self.record_keys
            .lock()
            .unwrap()
            .get(&(conversation_id.to_string(), generation))
            .cloned()
            .expect("the harness shares a conversation before sealing for it")
    }
}

/// The loopback session the relayed path takes the browser's **identity** from.
///
/// Only the identity: since RLY-4-4 the AEAD keys are derived from the conversation's record key and
/// the counter that feeds their nonce is persisted beside it, so there is no outbound counter here to
/// keep. Built by hand rather than through the handshake because the handshake is
/// `transport_local.rs`'s subject.
struct FakeSessions {
    sessions: Mutex<HashMap<(String, String), Session>>,
    /// Counts the reads, so a test can prove a revoked browser's command is refused rather than run.
    lookups: AtomicU64,
}

impl FakeSessions {
    fn new() -> Arc<FakeSessions> {
        Arc::new(FakeSessions {
            sessions: Mutex::new(HashMap::new()),
            lookups: AtomicU64::new(0),
        })
    }

    fn install(
        &self,
        deployment_id: &str,
        device_id: &str,
        browser_key_id: &str,
        browser: &TestBrowser,
    ) {
        self.sessions.lock().unwrap().insert(
            (deployment_id.to_string(), browser_key_id.to_string()),
            Session {
                id: SESSION_ID.to_string(),
                deployment_id: deployment_id.to_string(),
                browser_key_id: browser_key_id.to_string(),
                device_id: device_id.to_string(),
                account_user_id: "u_alice".into(),
                key_generation: 0,
                keys: browser.session_keys.clone(),
                browser_identity: browser.verifying(),
            },
        );
    }

    fn forget(&self, deployment_id: &str, browser_key_id: &str) {
        self.sessions
            .lock()
            .unwrap()
            .remove(&(deployment_id.to_string(), browser_key_id.to_string()));
    }
}

impl RemoteSessions for FakeSessions {
    fn find_for_browser(&self, deployment_id: &str, browser_key_id: &str) -> Option<Session> {
        self.lookups.fetch_add(1, Ordering::SeqCst);
        self.sessions
            .lock()
            .unwrap()
            .get(&(deployment_id.to_string(), browser_key_id.to_string()))
            .cloned()
    }

}

// ---------------------------------------------------------------------------
// The backend and the gate
// ---------------------------------------------------------------------------

/// Counts what actually ran. "Exactly once" is a statement about this number.
#[derive(Default)]
struct CountingBackend {
    ran: Mutex<Vec<String>>,
}

impl CountingBackend {
    fn ran(&self) -> Vec<String> {
        self.ran.lock().unwrap().clone()
    }
}

impl CommandBackend for CountingBackend {
    fn run<'a>(
        &'a self,
        request: BackendRequest,
    ) -> BackendFuture<'a, Result<serde_json::Value, String>> {
        Box::pin(async move {
            self.ran
                .lock()
                .unwrap()
                .push(request.command.common().command_id.to_string());
            Ok(serde_json::json!({ "ok": true }))
        })
    }
}

/// A lease the test moves by hand.
struct SwitchGate(Mutex<bool>);

impl SwitchGate {
    fn on() -> Arc<SwitchGate> {
        Arc::new(SwitchGate(Mutex::new(true)))
    }

    fn set(&self, active: bool) {
        *self.0.lock().unwrap() = active;
    }
}

impl LeaseGate for SwitchGate {
    fn is_active(&self, _deployment_id: &str) -> bool {
        *self.0.lock().unwrap()
    }
}

// ---------------------------------------------------------------------------
// The harness
// ---------------------------------------------------------------------------

struct Harness {
    ctx: Arc<InMemoryRuntimeContext>,
    api: Arc<FakeApi>,
    sessions: Arc<FakeSessions>,
    backend: Arc<CountingBackend>,
    gate: Arc<SwitchGate>,
    remote: Arc<RemoteLoop>,
    browser: TestBrowser,
    /// Every line the loop logged, so the "no envelope bytes in any log" property is checkable.
    logs: Arc<Mutex<Vec<String>>>,
    outbox: Outbox,
}

impl Harness {
    fn new() -> Harness {
        Harness::with_servers(&[(A, DEVICE_A)])
    }

    fn with_servers(servers: &[(&str, &str)]) -> Harness {
        let ctx = Arc::new(InMemoryRuntimeContext::new());
        for (deployment_id, _) in servers {
            ctx.register_deployment(deployment_id);
            deployments::set_remote_enabled(ctx.as_ref(), deployment_id, true)
                .expect("turn remote on");
        }

        let scope = Arc::new(InMemoryScope::new());
        for (deployment_id, _) in servers {
            scope.approve_browser(deployment_id, BROWSER);
        }

        let backend = Arc::new(CountingBackend::default());
        let core = Arc::new(CommandCore::new(
            ctx.clone() as Arc<dyn RuntimeContext>,
            scope as Arc<dyn simple_issue_tracker_relay_lib::runtime::commands::ScopeCheck>,
            backend.clone() as Arc<dyn CommandBackend>,
        ));
        let outbox = core.outbox().clone();

        let api = FakeApi::new();
        let sessions = FakeSessions::new();
        let browser = TestBrowser::new(servers[0].0);
        for (deployment_id, device_id) in servers {
            sessions.install(deployment_id, device_id, BROWSER, &browser);
        }
        let gate = SwitchGate::on();

        let identity = Arc::new(
            DeviceIdentity::load_or_create(ctx.secrets()).expect("a device identity key"),
        );

        let remote = RemoteLoop::with_config(
            ctx.clone() as Arc<dyn RuntimeContext>,
            api.clone() as Arc<dyn RemoteApi>,
            core,
            sessions.clone() as Arc<dyn RemoteSessions>,
            identity,
            gate.clone() as Arc<dyn LeaseGate>,
            // Milliseconds, so `next_wait` can be asserted without waiting on real seconds.
            RemoteConfig {
                active_poll: Duration::from_millis(10),
                idle_poll_min: Duration::from_millis(50),
                idle_poll_max: Duration::from_millis(150),
                paused_poll: Duration::from_millis(10),
                backoff_min: Duration::from_millis(10),
                backoff_max: Duration::from_millis(600),
                remote_active_window: Duration::from_secs(60),
                active_wait_secs: 25,
            },
        );

        let logs = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&logs);
        remote.set_logger(Arc::new(move |line: &str| {
            sink.lock().unwrap().push(line.to_string());
        }));

        for (deployment_id, device_id) in servers {
            remote.register(RemoteDeployment {
                deployment_id: deployment_id.to_string(),
                device_id: device_id.to_string(),
                org_id: ORG.to_string(),
            });
        }

        // RLY-4-4b. A relayed command travels under keys derived from the conversation's record key,
        // so the harness has to share one before it can seal anything — the control conversation
        // (§2.3), which is what `capabilities.get` uses and what the app ensures when it grants a
        // browser records. The browser then derives the same pair from it, exactly as it would from
        // the key envelope it was sent.
        {
            let storage = ctx.storage().expect("storage");
            for (deployment_id, _) in servers {
                let key = simple_issue_tracker_relay_lib::storage::records::current_key(
                    &storage,
                    deployment_id,
                    "-",
                    "2026-09-12T00:00:00.000Z",
                )
                .expect("a record key for the control conversation");
                browser.learn_record_key(deployment_id, "-", 0, &key.key);
            }
        }

        Harness {
            ctx,
            api,
            sessions,
            backend,
            gate,
            remote,
            browser,
            logs,
            outbox,
        }
    }

    fn logs(&self) -> Vec<String> {
        self.logs.lock().unwrap().clone()
    }

    /// A sealed, signed §2.2 frame for `capabilities.get`, as JSON — the shape the server stores and
    /// hands back in `envelope`.
    ///
    /// `capabilities.get` on the control conversation (`"-"`, §2.3) because it needs no conversation
    /// row, no revision and no turn: the subject here is the transport, and a command that had to
    /// set a conversation up first would make every test about `conversation.start`.
    fn frame(&self, command_id: &str, seq: u64) -> serde_json::Value {
        self.frame_for(A, DEVICE_A, command_id, seq)
    }

    /// The same frame, JSON-encoded as an object rather than a string.
    ///
    /// Both encodings have been on this wire — the server stores the string, §2.2 and the loopback
    /// route carry the object — so both are exercised.
    fn frame_object(&self, command_id: &str, seq: u64) -> serde_json::Value {
        serde_json::from_str(
            self.frame_for(A, DEVICE_A, command_id, seq)
                .as_str()
                .expect("the fixture builds a string"),
        )
        .expect("and it is an object inside")
    }

    fn frame_for(
        &self,
        deployment_id: &str,
        device_id: &str,
        command_id: &str,
        seq: u64,
    ) -> serde_json::Value {
        self.frame_addressed(deployment_id, device_id, device_id, command_id, seq)
    }

    /// The same frame with the two copies of the target device name given separately: the outer
    /// `targetId` (AAD) and the `targetDeviceId` the signature covers. A browser always writes the
    /// same value in both, so the only way to produce a frame where they disagree is here.
    fn frame_addressed(
        &self,
        deployment_id: &str,
        target_id: &str,
        target_device_id: &str,
        command_id: &str,
        seq: u64,
    ) -> serde_json::Value {
        let now_ms = self.ctx.now_ms();
        let client_request_id = format!("req_{command_id}");
        let inner = serde_json::json!({
            "type": "capabilities.get",
            "commandId": command_id,
            "clientRequestId": client_request_id,
            "conversationId": "-",
            "generation": 0,
            "issuedAtMs": now_ms,
            "expectedRevision": serde_json::Value::Null,
        });
        let header = EnvelopeHeader {
            protocol_version: PROTOCOL_VERSION,
            deployment_id: deployment_id.to_string(),
            key_generation: 0,
            sender_id: BROWSER.to_string(),
            target_id: target_id.to_string(),
            conversation_id: "-".to_string(),
            seq,
            expires_at_ms: now_ms + 30_000,
            direction: Direction::BrowserToDevice,
        };
        let binding = CommandBinding {
            deployment_id: deployment_id.to_string(),
            command_id: command_id.to_string(),
            client_request_id,
            conversation_id: "-".to_string(),
            target_device_id: target_device_id.to_string(),
            generation: 0,
            seq,
            expires_at_ms: header.expires_at_ms,
        };
        let frame = seal_command(
            &header,
            &binding,
            &self.browser.command_keys("-", 0).browser_to_device,
            &self.browser.identity,
            &serde_json::to_vec(&inner).expect("serialise the inner command"),
        )
        .expect("seal the command");
        // A string, which is how `GET /devices/:id/commands` hands it back: the server stores the
        // envelope verbatim and never parses it, so it has nothing else to give.
        serde_json::Value::String(serde_json::to_string(&frame).expect("frame as JSON"))
    }
}

fn page(commands: Vec<(&str, serde_json::Value)>, cursor: &str) -> CommandBatch {
    CommandBatch {
        commands: commands
            .into_iter()
            .map(|(command_id, envelope)| RelayedCommand {
                command_id: command_id.to_string(),
                envelope,
            })
            .collect(),
        cursor: Some(cursor.to_string()),
    }
}

/// The ack bodies the loop sent, parsed.
fn ack_states(api: &FakeApi) -> Vec<(String, String)> {
    api.acks()
        .into_iter()
        .map(|seen| {
            let body: serde_json::Value = serde_json::from_slice(&seen.body).expect("ack body");
            let command_id = seen
                .path
                .trim_end_matches("/ack")
                .rsplit('/')
                .next()
                .unwrap_or_default()
                .to_string();
            (
                command_id,
                body["state"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

/// The core property: a relayed command runs through the same handler as a loopback one, exactly
/// once, and is acknowledged.
#[tokio::test]
async fn a_relayed_command_runs_once_and_is_acked() {
    let h = Harness::new();
    h.api
        .queue_page(page(vec![("cmd_one", h.frame("cmd_one", 0))], "CMD#1"));

    assert_eq!(h.remote.poll_once(A).await, PassOutcome::Ran);

    assert_eq!(h.backend.ran(), vec!["cmd_one".to_string()], "ran once");
    assert_eq!(
        ack_states(&h.api),
        vec![("cmd_one".to_string(), "completed".to_string())]
    );
    // The ack carries the sealed answer, which is what the browser reads the outcome from. Sealed,
    // not plain: the server is a carrier (README §6).
    let ack: serde_json::Value =
        serde_json::from_slice(&h.api.acks()[0].body).expect("ack body");
    // Verbatim bytes, so the field is a string and the browser opens what this app sealed.
    let raw = ack["resultEnvelope"].as_str().expect("a serialised envelope");
    let result: serde_json::Value = serde_json::from_str(raw).expect("and it parses");
    assert_eq!(result["direction"], "device-to-browser");
    assert_eq!(result["senderId"], DEVICE_A);
    assert_eq!(result["targetId"], BROWSER);
    assert!(result["ciphertext"].as_str().is_some_and(|c| !c.is_empty()));
    assert!(
        result.get("signature").is_none() || result["signature"].is_null(),
        "§2.2 — an answer carries no signature; the direction key authenticates it"
    );
}

/// The protocol README's invariant, from the relayed path's side: 공유하지 않은 대화는 서버에
/// 행·이벤트·키 봉투가 **하나도 없다**.
///
/// A relayed command still gets an answer — the ack's `resultEnvelope` — but running one does not put
/// the conversation's transcript on the server. The event stream copy is `EventLog::record`'s to
/// make, and it makes it only for a conversation somebody shared (`runtime::share`).
#[tokio::test]
async fn a_relayed_command_uploads_nothing_for_a_conversation_nobody_shared() {
    let h = Harness::new();
    h.api
        .queue_page(page(vec![("cmd_quiet", h.frame("cmd_quiet", 0))], "CMD#1"));

    h.remote.poll_once(A).await;

    assert_eq!(h.backend.ran(), vec!["cmd_quiet".to_string()], "it ran");
    let ack: serde_json::Value = serde_json::from_slice(&h.api.acks()[0].body).expect("ack body");
    assert!(
        ack["resultEnvelope"].as_str().is_some(),
        "and the sender got its answer"
    );
    assert!(
        h.api.event_posts().is_empty(),
        "but nothing was uploaded: this conversation is not shared"
    );
    assert!(h.outbox.pending(A, CURSOR_START).unwrap().is_empty());
}

/// §7.3 — "동일 암호문 재전송은 기록된 전달 결과만 반환하고 다시 실행하지 않는다". The relay can
/// redeliver: a restart asks from the start of the retained window, and an ack this app sent may not
/// have arrived. So the same command arriving twice must be answered, not re-run.
#[tokio::test]
async fn a_redelivered_command_is_acked_from_the_record_and_not_re_run() {
    let h = Harness::new();
    let envelope = h.frame("cmd_dup", 0);
    h.api
        .queue_page(page(vec![("cmd_dup", envelope.clone())], "CMD#1"));
    h.api.queue_page(page(vec![("cmd_dup", envelope)], "CMD#1"));

    h.remote.poll_once(A).await;
    h.remote.poll_once(A).await;

    assert_eq!(
        h.backend.ran(),
        vec!["cmd_dup".to_string()],
        "the second delivery reached the recorded result, not the backend"
    );
    let acks = ack_states(&h.api);
    assert_eq!(acks.len(), 2, "both deliveries are acknowledged");
    assert!(
        acks.iter().all(|(id, _)| id == "cmd_dup"),
        "and both under the same commandId"
    );
}

/// The routing copy beside the ciphertext is compared with the signed copy inside it (§7.1). A
/// server that put command X's envelope under command Y's id would otherwise have Y's ack record X's
/// result.
#[tokio::test]
async fn a_command_id_that_disagrees_with_the_frame_is_refused_without_running() {
    let h = Harness::new();
    h.api.queue_page(page(
        vec![("cmd_claimed", h.frame("cmd_signed", 0))],
        "CMD#1",
    ));

    h.remote.poll_once(A).await;

    assert!(h.backend.ran().is_empty(), "nothing ran");
    assert_eq!(
        ack_states(&h.api),
        vec![("cmd_claimed".to_string(), "rejected".to_string())]
    );
}

/// TODO(RLY-4-4) made explicit: until record keys exist, a browser this app has no session with has
/// no key material here, and the honest answer is a refusal rather than something improvised
/// (design §7.3 — 인증된 암호화가 성립하지 않으면 업무 데이터를 보내지 않는다).
#[tokio::test]
async fn a_browser_with_no_session_is_refused_with_no_session_key() {
    let h = Harness::new();
    h.sessions.forget(A, BROWSER);
    h.api
        .queue_page(page(vec![("cmd_nokey", h.frame("cmd_nokey", 0))], "CMD#1"));

    h.remote.poll_once(A).await;

    assert!(h.backend.ran().is_empty(), "no keys, so nothing ran");
    assert_eq!(
        ack_states(&h.api),
        vec![("cmd_nokey".to_string(), "rejected".to_string())]
    );
    // No result envelope: there were no keys to seal one with, and an unsealed one would be plaintext
    // on the relay.
    let ack: serde_json::Value =
        serde_json::from_slice(&h.api.acks()[0].body).expect("ack body");
    assert!(ack.get("resultEnvelope").is_none());
    assert!(
        h.logs().iter().any(|line| line.contains("세션 키가 없어")),
        "and it says why: {:?}",
        h.logs()
    );
}

/// RLY-5-7 (결함 B-2) — a frame addressed to another device is refused by a **check**, not by the
/// accident that its key does not fit.
///
/// Both copies of the name are exercised: the outer `targetId` that the AAD binds, and the
/// `targetDeviceId` the signature covers. Note the key here is this harness's own record key, so
/// the frame would otherwise open and run — which is the whole point. If this test ever passes
/// because of AEAD rather than the check, the third case below would be the one to look at: it is
/// the one whose ciphertext is byte-for-byte openable by this app.
#[tokio::test]
async fn an_envelope_addressed_to_another_device_is_refused_before_it_is_opened() {
    // One harness per case: a refused frame still burns its `commandId`.
    for (what, target_id, target_device_id) in [
        ("both names", DEVICE_B, DEVICE_B),
        ("only the outer targetId", DEVICE_B, DEVICE_A),
        ("only the signed targetDeviceId", DEVICE_A, DEVICE_B),
    ] {
        let h = Harness::new();
        h.api.queue_page(page(
            vec![(
                "cmd_elsewhere",
                h.frame_addressed(A, target_id, target_device_id, "cmd_elsewhere", 0),
            )],
            "CMD#1",
        ));

        h.remote.poll_once(A).await;

        assert!(h.backend.ran().is_empty(), "{what}: nothing ran");
        assert_eq!(
            ack_states(&h.api),
            vec![("cmd_elsewhere".to_string(), "rejected".to_string())],
            "{what}: acknowledged as refused so the server stops redelivering"
        );
        // Nothing sealed back: the frame names a target this app is not.
        let ack: serde_json::Value =
            serde_json::from_slice(&h.api.acks()[0].body).expect("ack body");
        assert!(ack.get("resultEnvelope").is_none(), "{what}");
        assert!(
            h.logs()
                .iter()
                .any(|line| line.contains(reject::TARGET_MISMATCH)),
            "{what}: and it says which check refused it: {:?}",
            h.logs()
        );
    }
}

/// A frame that is not a frame — a server bug, or a stored value from a future protocol version —
/// must not stop the queue. It is refused and acknowledged, so the server stops re-delivering it.
#[tokio::test]
async fn an_envelope_that_is_not_a_frame_is_rejected_rather_than_retried_forever() {
    let h = Harness::new();
    h.api.queue_page(page(
        vec![("cmd_junk", serde_json::json!({ "not": "a frame" }))],
        "CMD#1",
    ));

    h.remote.poll_once(A).await;

    assert!(h.backend.ran().is_empty());
    assert_eq!(
        ack_states(&h.api),
        vec![("cmd_junk".to_string(), "rejected".to_string())]
    );
}

// ---------------------------------------------------------------------------
// Events
// ---------------------------------------------------------------------------

/// Design §8 — "이벤트는 앱에서 순번과 함께 저장하고 서버 수신 확인까지 전송 대기 기록을 유지한다".
/// So: in order, and the local queue is trimmed only by an answer.
#[tokio::test]
async fn events_drain_in_order_and_only_an_accepted_batch_trims_the_outbox() {
    let h = Harness::new();
    for n in 0..3u64 {
        h.outbox
            .enqueue(A, &sealed_event_bytes("conv_one", n))
            .expect("enqueue");
    }

    h.remote.poll_once(A).await;

    let batches = h.api.event_posts();
    assert_eq!(batches.len(), 1, "three events fit in one batch");
    let sent: Vec<serde_json::Value> =
        serde_json::from_slice(&batches[0].body).expect("events body");
    assert_eq!(sent.len(), 3);
    assert_eq!(
        sent.iter().map(|e| e["seq"].as_i64().unwrap()).collect::<Vec<_>>(),
        vec![0, 1, 2],
        "oldest first, by the outbox's own per-deployment counter"
    );
    assert!(
        sent.iter().all(|e| e["conversationId"] == "conv_one"),
        "the conversation id is read out of the envelope's own AAD fields"
    );
    // Verbatim: the envelope string sent is the one the row holds, not a re-serialisation of it.
    let row: serde_json::Value =
        serde_json::from_slice(&sealed_event_bytes("conv_one", 0)).expect("row");
    assert_eq!(sent[0]["envelope"], row["envelope"]);
    assert_eq!(sent[0]["kind"], "event", "the server keys on it too");
    assert!(
        sent.iter().all(|e| e["generation"] == 0),
        "the execution generation, so a generation bump does not collide with the previous run"
    );
    assert!(
        h.outbox.pending(A, CURSOR_START).unwrap().is_empty(),
        "acknowledged, so trimmed"
    );
}

/// The other half of the same rule: silence leaves the queue alone, so a restart still has it.
#[tokio::test]
async fn an_unreachable_server_leaves_every_event_in_the_queue() {
    let h = Harness::new();
    h.outbox
        .enqueue(A, &sealed_event_bytes("conv_one", 0))
        .expect("enqueue");
    h.api
        .queue_events(Err(RemoteApiError::Unreachable("boom".into())));

    h.remote.poll_once(A).await;

    assert_eq!(
        h.outbox.pending(A, CURSOR_START).unwrap().len(),
        1,
        "still waiting for a server that did not answer"
    );
}

/// Batches are capped at [`EVENT_BATCH`] — the server answers 400 `RELAY_BATCH_TOO_LARGE` above it.
#[tokio::test]
async fn a_backlog_goes_out_in_batches_of_sixty_four() {
    let h = Harness::new();
    for n in 0..(EVENT_BATCH as u64 + 5) {
        h.outbox
            .enqueue(A, &sealed_event_bytes("conv_one", n))
            .expect("enqueue");
    }

    h.remote.poll_once(A).await;

    let batches = h.api.event_posts();
    assert_eq!(batches.len(), 2);
    let first: Vec<serde_json::Value> =
        serde_json::from_slice(&batches[0].body).expect("events body");
    let second: Vec<serde_json::Value> =
        serde_json::from_slice(&batches[1].body).expect("events body");
    assert_eq!(first.len(), EVENT_BATCH);
    assert_eq!(second.len(), 5);
    assert!(h.outbox.pending(A, CURSOR_START).unwrap().is_empty());
}

/// A 4xx is an answer. Retried a bounded number of times because a quota can clear, then abandoned
/// with `runtime.error { code: "relay_delivery_failed" }` — a queue that retries a permanent refusal
/// forever never drains.
#[tokio::test]
async fn a_refused_batch_is_dropped_after_five_attempts_with_a_runtime_error() {
    let h = Harness::new();
    h.outbox
        .enqueue(A, &sealed_event_bytes("conv_one", 0))
        .expect("enqueue");
    for _ in 0..MAX_DELIVERY_ATTEMPTS {
        h.api.queue_events(Err(RemoteApiError::Refused(413)));
    }

    for _ in 0..MAX_DELIVERY_ATTEMPTS {
        h.remote.poll_once(A).await;
    }

    assert_eq!(
        h.api.event_posts().len(),
        MAX_DELIVERY_ATTEMPTS as usize,
        "five attempts, not six and not forever"
    );
    assert!(
        h.outbox.pending(A, CURSOR_START).unwrap().is_empty(),
        "abandoned, so the queue is free again"
    );
    let events = h.ctx.drain_emitted();
    assert!(
        events.iter().any(|e| e.name == "runtime.error"
            && e.payload["code"] == "relay_delivery_failed"),
        "and the app said so: {events:?}"
    );
}

// ---------------------------------------------------------------------------
// Backoff, cadence, stopping
// ---------------------------------------------------------------------------

/// Silence is retried behind an exponential backoff and recovers on the first answer.
#[tokio::test]
async fn a_failing_queue_backs_off_and_then_recovers() {
    let h = Harness::new();
    for _ in 0..3 {
        h.api
            .queue_page_error(RemoteApiError::Unreachable("HTTP 503".into()));
    }

    // Three failures: each pass still makes exactly one request, and the wait grows.
    let mut waits = Vec::new();
    for _ in 0..3 {
        let outcome = h.remote.poll_once(A).await;
        assert_eq!(outcome, PassOutcome::Ran);
        waits.push(h.remote.next_wait(A, outcome));
    }
    assert_eq!(h.api.command_polls().len(), 3);
    assert!(
        waits[0] < waits[2],
        "the backoff grew: {waits:?}"
    );
    assert!(
        waits[2] <= Duration::from_millis(600),
        "and is capped: {waits:?}"
    );

    // The next answer clears it, and the cadence goes back to the idle window.
    let outcome = h.remote.poll_once(A).await;
    let wait = h.remote.next_wait(A, outcome);
    assert!(
        wait >= Duration::from_millis(50) && wait <= Duration::from_millis(150),
        "recovered to the idle window: {wait:?}"
    );
}

/// Design §7's cadence, asserted where the loop decides it rather than by timing the loop.
#[tokio::test]
async fn the_cadence_follows_whether_a_remote_browser_is_in_use() {
    let h = Harness::new();

    // Idle: no long poll, and the long interval.
    let outcome = h.remote.poll_once(A).await;
    assert_eq!(h.api.command_polls()[0].wait_secs, 0);
    let idle = h.remote.next_wait(A, outcome);
    assert!(idle >= Duration::from_millis(50) && idle <= Duration::from_millis(150));
    assert!(!h.remote.is_remote_active(A));

    // A relayed command is the evidence that a browser is attached.
    h.api
        .queue_page(page(vec![("cmd_live", h.frame("cmd_live", 0))], "CMD#1"));
    let outcome = h.remote.poll_once(A).await;
    assert!(h.remote.is_remote_active(A), "원격 연결");
    let active = h.remote.next_wait(A, outcome);
    assert!(
        active <= Duration::from_millis(12),
        "1 s cadence (10 ms here) ±10%: {active:?}"
    );

    // And the next request long-polls, because now there is somebody to long-poll for.
    h.remote.poll_once(A).await;
    let polls: Vec<u8> = h
        .api
        .command_polls()
        .into_iter()
        .map(|seen| seen.wait_secs)
        .collect();
    assert_eq!(
        polls.last(),
        Some(&25),
        "wait=25 while remote is in use: {polls:?}"
    );
}

/// RLY-2-11 and RLY-5-4 — a lease that is not Active is not polled at all, and nothing is asked.
#[tokio::test]
async fn the_loop_stops_asking_when_the_lease_goes_inactive() {
    let h = Harness::new();
    h.remote.poll_once(A).await;
    assert_eq!(h.api.command_polls().len(), 1);

    h.gate.set(false);
    assert_eq!(h.remote.poll_once(A).await, PassOutcome::Skipped);
    assert_eq!(
        h.api.command_polls().len(),
        1,
        "not one more request while the lease is down"
    );
    assert!(h.remote.is_registered(A), "and the loop is still there");

    // The lease coming back needs no re-registration.
    h.gate.set(true);
    assert_eq!(h.remote.poll_once(A).await, PassOutcome::Ran);
    assert_eq!(h.api.command_polls().len(), 2);
}

/// 원격 접근은 별도 활성화 (design §7). Turning it off stops the loop, and the flag is re-read every
/// pass so the settings window does not have to reach into the loop to do it.
#[tokio::test]
async fn the_loop_stops_when_remote_enabled_is_turned_off() {
    let h = Harness::new();
    h.remote.poll_once(A).await;
    assert_eq!(h.api.command_polls().len(), 1);

    deployments::set_remote_enabled(h.ctx.as_ref(), A, false).expect("turn remote off");

    assert_eq!(h.remote.poll_once(A).await, PassOutcome::Stopped);
    assert_eq!(
        h.api.command_polls().len(),
        1,
        "the pass ended before it asked anything"
    );
}

/// D8 — "한 서버의 장애가 다른 서버 루프를 막지 않는다". Two servers, independent cursors, independent
/// backoff.
#[tokio::test]
async fn two_servers_loop_independently() {
    let h = Harness::with_servers(&[(A, DEVICE_A), (B, DEVICE_B)]);

    // A fails; B is answered. The script is shared, so A's pass takes the error and B's takes the
    // page — which is also what proves the two passes are sequential rather than racing.
    h.api
        .queue_page_error(RemoteApiError::Unreachable("HTTP 502".into()));
    h.api.queue_page(page(
        vec![("cmd_b", h.frame_for(B, DEVICE_B, "cmd_b", 0))],
        "CMD#B1",
    ));

    let a_outcome = h.remote.poll_once(A).await;
    let b_outcome = h.remote.poll_once(B).await;

    assert_eq!(a_outcome, PassOutcome::Ran);
    assert_eq!(b_outcome, PassOutcome::Ran);
    assert_eq!(h.backend.ran(), vec!["cmd_b".to_string()], "B's work ran");
    assert!(
        h.remote.next_wait(A, a_outcome) < Duration::from_millis(20),
        "A is in backoff"
    );
    assert!(
        h.remote.is_remote_active(B) && !h.remote.is_remote_active(A),
        "and only B has a browser attached"
    );

    // A's cursor did not move; B's did.
    let polls = h.api.command_polls();
    assert!(polls.iter().all(|seen| seen.after.is_none()), "first pass each");
    h.remote.poll_once(B).await;
    let b_polls: Vec<Option<String>> = h
        .api
        .command_polls()
        .into_iter()
        .filter(|seen| seen.path == commands_path(DEVICE_B))
        .map(|seen| seen.after)
        .collect();
    assert_eq!(
        b_polls,
        vec![None, Some("CMD#B1".to_string())],
        "B resumed from its own cursor"
    );
    h.remote.poll_once(A).await;
    let a_polls: Vec<Option<String>> = h
        .api
        .command_polls()
        .into_iter()
        .filter(|seen| seen.path == commands_path(DEVICE_A))
        .map(|seen| seen.after)
        .collect();
    assert_eq!(
        a_polls,
        vec![None, None],
        "A never got a cursor, so it still asks from the start"
    );
}

/// Backpressure. Every entry in the local result queue is an outcome the browser has not been told
/// about, so at the cap this app stops taking commands in — the same 200 the server caps a device's
/// pending queue at.
#[tokio::test]
async fn a_full_result_queue_pauses_the_command_poll() {
    let h = Harness::new();
    // The acks never land, so the results pile up. Sticky rather than a queue of failures: the loop
    // attempts the front of the queue on every pass *and* after every command, so a finite script
    // would run out and let the queue drain halfway through.
    h.api
        .fail_every_ack(RemoteApiError::Unreachable("nobody home".into()));
    for n in 0..MAX_PENDING_ACKS {
        h.api.queue_page(page(
            vec![(
                &format!("cmd_{n}"),
                h.frame(&format!("cmd_{n}"), n as u64),
            )],
            "CMD#x",
        ));
    }

    // One command per pass, until the queue is full.
    for _ in 0..MAX_PENDING_ACKS {
        h.remote.poll_once(A).await;
    }
    assert_eq!(h.remote.pending_acks(A), MAX_PENDING_ACKS);

    // The page bound shrank as the queue filled, so no single answer could overshoot the cap.
    let limits: Vec<u32> = h.api.command_polls().into_iter().map(|s| s.limit).collect();
    assert_eq!(limits[0], COMMAND_PAGE, "a full page while the queue is empty");
    assert_eq!(
        limits.last(),
        Some(&1),
        "and one command's worth when there is one slot left: {:?}",
        &limits[limits.len().saturating_sub(3)..]
    );

    let polls_before = h.api.command_polls().len();
    assert_eq!(h.remote.poll_once(A).await, PassOutcome::Paused);
    assert_eq!(
        h.api.command_polls().len(),
        polls_before,
        "no command was taken in while the queue was full"
    );
    assert!(
        h.logs().iter().any(|line| line.contains("결과 대기열이 가득")),
        "and the reason is logged: {:?}",
        h.logs().last()
    );

    // Acks landing is the way out, and the queue drains in the order the commands came in.
    h.api.stop_failing_acks();
    h.remote.poll_once(A).await;
    assert_eq!(h.remote.pending_acks(A), 0, "one pass drains the whole queue");
    let delivered: Vec<String> = ack_states(&h.api)
        .into_iter()
        .map(|(command_id, _)| command_id)
        .collect();
    assert_eq!(
        delivered.iter().rev().take(3).cloned().collect::<Vec<_>>(),
        vec![
            format!("cmd_{}", MAX_PENDING_ACKS - 1),
            format!("cmd_{}", MAX_PENDING_ACKS - 2),
            format!("cmd_{}", MAX_PENDING_ACKS - 3),
        ],
        "oldest first, so a later turn's result never overtakes an earlier one's"
    );
}

/// Design §7's "단일 진행 요청". Two passes started at once must not put two requests on the wire for
/// one server.
#[tokio::test]
async fn only_one_request_is_in_flight_per_server() {
    let h = Harness::new();
    let first = h.remote.poll_once(A);
    let second = h.remote.poll_once(A);
    let (a, b) = tokio::join!(first, second);

    assert!(
        matches!((a, b), (PassOutcome::Ran, PassOutcome::Skipped))
            || matches!((a, b), (PassOutcome::Skipped, PassOutcome::Ran)),
        "one ran, one stood down: {a:?} {b:?}"
    );
    assert_eq!(h.api.max_in_flight(), 1);
    assert_eq!(h.api.command_polls().len(), 1);
}

// ---------------------------------------------------------------------------
// Logs
// ---------------------------------------------------------------------------

/// Design §7.1 — "중계 요청·이벤트의 HTTP 본문과 URL·분석·오류 로그에 평문 업무 데이터나 키를 넣지
/// 않는다". Every line the loop writes goes through one funnel, so the property is checkable rather
/// than a habit.
#[tokio::test]
async fn no_log_line_carries_envelope_bytes_or_plaintext() {
    let h = Harness::new();
    let envelope = h.frame("cmd_secret", 0);
    let ciphertext = h.frame_object("cmd_secret", 0)["envelope"]["ciphertext"]
        .as_str()
        .expect("ciphertext")
        .to_string();

    // Drive every logging path there is: a good command, a junk envelope, a missing session, a
    // refused ack, a refused batch, and an unreachable queue.
    h.api.queue_page(page(
        vec![
            ("cmd_secret", envelope.clone()),
            ("cmd_junk", serde_json::json!({ "nope": ciphertext.clone() })),
        ],
        "CMD#1",
    ));
    h.api.queue_ack(Err(RemoteApiError::Refused(429)));
    h.remote.poll_once(A).await;

    h.sessions.forget(A, BROWSER);
    h.api
        .queue_page(page(vec![("cmd_nokey", envelope.clone())], "CMD#2"));
    h.remote.poll_once(A).await;

    h.outbox
        .enqueue(A, &sealed_event_bytes("conv_one", 0))
        .expect("enqueue");
    h.api.queue_events(Err(RemoteApiError::Refused(400)));
    h.api
        .queue_page_error(RemoteApiError::Unreachable("HTTP 503".into()));
    h.remote.poll_once(A).await;

    let logs = h.logs();
    assert!(logs.len() >= 4, "the paths under test did log: {logs:?}");
    for line in &logs {
        assert!(
            !line.contains(&ciphertext),
            "a log line carried the ciphertext: {line}"
        );
        // A base64url run that long is either ciphertext or a key; neither belongs in a log.
        let longest = line
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
            .map(str::len)
            .max()
            .unwrap_or(0);
        assert!(
            longest <= 48,
            "a log line carried a {longest}-character opaque run: {line}"
        );
    }
}

// ---------------------------------------------------------------------------
// The one real socket: the device signature covers the body that arrives
// ---------------------------------------------------------------------------

/// `Relay-Device` v2, verified the way the server verifies it.
///
/// The fake above never looks at the `Authorization` header, so without this test "the signature
/// covers `lp(sha256(body))` over exactly the bytes sent" is a claim about
/// `lease::device_auth_header` rather than about what leaves this app. Here the bytes are read off a
/// socket and the payload is rebuilt from them.
#[tokio::test]
async fn the_device_signature_covers_the_body_bytes_that_arrive() {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .expect("bind a fake server");
    let port = listener.local_addr().expect("addr").port();
    // `http` is only allowed to loopback (`HttpPairingApi::base`), which is exactly where this is.
    let deployment_id = format!("http://127.0.0.1:{port}");

    let captured = Arc::new(Mutex::new(Vec::<u8>::new()));
    let sink = Arc::clone(&captured);
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept");
        let mut raw = Vec::new();
        let mut chunk = [0u8; 4096];
        // Read until the body is complete, which for this request is when `Content-Length` bytes
        // have arrived after the blank line.
        loop {
            let read = stream.read(&mut chunk).await.expect("read");
            if read == 0 {
                break;
            }
            raw.extend_from_slice(&chunk[..read]);
            if let Some(split) = find(&raw, b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&raw[..split]).to_lowercase();
                let want: usize = head
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length:"))
                    .and_then(|v| v.trim().parse().ok())
                    .unwrap_or(0);
                if raw.len() >= split + 4 + want {
                    break;
                }
            }
        }
        *sink.lock().unwrap() = raw;
        let body = br#"{"success":true,"data":{}}"#;
        let response = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
            body.len()
        );
        stream.write_all(response.as_bytes()).await.expect("write");
        stream.write_all(body).await.expect("write body");
        stream.flush().await.expect("flush");
    });

    // A real signed ack, built the way the loop builds one.
    let ctx = InMemoryRuntimeContext::new();
    let identity = DeviceIdentity::load_or_create(ctx.secrets()).expect("identity");
    let path = format!("/api/agent/devices/{DEVICE_A}/commands/cmd_signed/ack");
    let body = ack_body("completed", Some(r#"{"ciphertext":"abc"}"#));
    let ts_ms = ctx.now_ms() as i64;
    let authorization = simple_issue_tracker_relay_lib::auth::lease::device_auth_header(
        &identity,
        &deployment_id,
        DEVICE_A,
        ts_ms,
        "POST",
        &path,
        &body,
    )
    .expect("sign");

    HttpRemoteApi
        .ack_command(DeviceCall {
            deployment_id: deployment_id.clone(),
            device_id: DEVICE_A.to_string(),
            org_id: ORG.to_string(),
            authorization: authorization.clone(),
            path: path.clone(),
            body: body.clone(),
        })
        .await
        .expect("the fake server answered 200");
    server.await.expect("the fake server finished");

    let raw = captured.lock().unwrap().clone();
    let split = find(&raw, b"\r\n\r\n").expect("a header/body separator");
    let head = String::from_utf8_lossy(&raw[..split]).to_string();
    let sent_body = raw[split + 4..].to_vec();

    // The request line carries the path the signature covers, and the query string — of which there
    // is none here — is not part of it.
    assert!(
        head.starts_with(&format!("POST {path} HTTP/1.1")),
        "request line: {head}"
    );
    assert!(
        head.to_lowercase().contains("content-type: application/json"),
        "always declared JSON, or the server refuses the body outright (R-2/C1): {head}"
    );
    assert!(
        head.contains(&format!("X-Org-Id: {ORG}"))
            || head.to_lowercase().contains(&format!("x-org-id: {ORG}")),
        "the org hint: {head}"
    );
    assert_eq!(sent_body, body, "the bytes signed are the bytes sent");

    // And now the server's own check. `Relay-Device <deviceId>.<tsMs>.<sig>` over
    // `"SITKRELAY-DEVAUTH-v2" ‖ … ‖ lp(sha256(body))`, rebuilt from what arrived.
    let header = head
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("authorization")
                .then(|| value.trim().to_string())
        })
        .expect("an Authorization header");
    assert_eq!(header, authorization);
    let rest = header
        .strip_prefix("Relay-Device ")
        .expect("the Relay-Device scheme");
    let parts: Vec<&str> = rest.split('.').collect();
    assert_eq!(parts.len(), 3, "deviceId.tsMs.sig");
    assert_eq!(parts[0], DEVICE_A);
    let signed_ts: i64 = parts[1].parse().expect("tsMs");
    let signature = Signature::from_slice(
        &URL_SAFE_NO_PAD.decode(parts[2]).expect("base64url signature"),
    )
    .expect("64-byte r||s");

    let payload = devauth_payload(&deployment_id, DEVICE_A, signed_ts, "POST", &path, &sent_body)
        .expect("payload");
    ecdsa::signature::Verifier::verify(
        &identity.verifying_key(),
        &payload,
        &signature,
    )
    .expect("the signature verifies over the body that arrived");

    // The point of the body hash (결함 5): the same header over a different body does not verify.
    let tampered = devauth_payload(
        &deployment_id,
        DEVICE_A,
        signed_ts,
        "POST",
        &path,
        br#"{"state":"rejected"}"#,
    )
    .expect("payload");
    assert!(
        ecdsa::signature::Verifier::verify(
            &identity.verifying_key(),
            &tampered,
            &signature
        )
        .is_err(),
        "a captured header cannot be replayed as the same request with a different body"
    );
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// One outbox row, as `runtime::share` writes it: the delivery item itself, with the sealed record
/// already serialised into `envelope`.
///
/// The record inside is a stand-in rather than a real seal. What the drain does with a row is read it
/// back and post it — it never opens the envelope, by design — so a real AEAD here would only make
/// the assertions harder to read. `runtime::share`'s own tests seal for real and open what they
/// sealed.
fn sealed_event_bytes(conversation_id: &str, seq: u64) -> Vec<u8> {
    let record = serde_json::json!({
        "protocolVersion": PROTOCOL_VERSION,
        "deploymentId": A,
        "conversationId": conversation_id,
        "keyGeneration": 0,
        "seq": seq,
        "kind": "event",
        "ciphertext": "ZXZlbnQtY2lwaGVydGV4dA",
    });
    serde_json::to_vec(&serde_json::json!({
        "conversationId": conversation_id,
        "seq": seq,
        "generation": 0,
        "kind": "event",
        "envelope": serde_json::to_string(&record).expect("serialise the record"),
    }))
    .expect("serialise the delivery item")
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// Keeps `Frame` and `events_path` imported for the doc links above without an `allow(unused)`.
#[test]
fn the_paths_are_the_ones_the_server_serves() {
    assert_eq!(
        commands_path(DEVICE_A),
        format!("/api/agent/devices/{DEVICE_A}/commands")
    );
    assert_eq!(
        events_path(DEVICE_A),
        format!("/api/agent/devices/{DEVICE_A}/events")
    );
    // The relayed envelope is a §2.2 frame and nothing else: the same type the loopback route parses.
    // Built here rather than borrowed from `sealed_event_bytes`, which is a *record* delivery item —
    // the two shapes are different on purpose and this test is one of the places that says so.
    let json = serde_json::json!({
        "binding": {
            "commandId": "cmd_1",
            "clientRequestId": "req_1",
            "targetDeviceId": DEVICE_A,
            "generation": 0,
        },
        "envelope": {
            "protocolVersion": PROTOCOL_VERSION,
            "deploymentId": A,
            "keyGeneration": 0,
            "senderId": BROWSER,
            "targetId": DEVICE_A,
            "conversationId": "-",
            "seq": 0,
            "expiresAtMs": 1_789_000_030_000u64,
            "direction": "browser-to-device",
            "ciphertext": "Y29tbWFuZC1jaXBoZXJ0ZXh0",
            "signature": "c2lnbmF0dXJl",
        },
    });
    let frame: Frame = serde_json::from_value(json).expect("a frame");
    assert_eq!(frame.binding.command_id, "cmd_1");
    assert_eq!(frame.envelope.conversation_id, "-", "§2.3's reserved id");
}

// ---------------------------------------------------------------------------
// Record key envelopes (RLY-4-4b)
// ---------------------------------------------------------------------------
//
// The publication rides the same drain the events do, and these tests are about the three properties
// it inherits rather than about the crypto — `tests/record_keys.rs` owns what is inside an envelope.
//
//  1. queued rather than sent, so a revocation is never held up by a server that is not answering;
//  2. removed from the queue **only on 2xx**;
//  3. abandoned after `MAX_DELIVERY_ATTEMPTS` refusals, loudly — a browser that silently never gets
//     its key looks like a decryption bug weeks later.

/// An envelope with the shape the server reads. The bytes are not opened here (that is
/// `record_keys.rs`); what matters on this path is the batching, the retry and the body.
fn test_envelope(conversation: &str, generation: u32, browser_key_id: &str) -> KeyEnvelope {
    let jwk = simple_issue_tracker_relay_lib::crypto::keys::public_to_jwk(
        &SecretKey::random(&mut OsRng).public_key(),
    );
    KeyEnvelope {
        protocol_version: PROTOCOL_VERSION,
        conversation_id: conversation.to_string(),
        key_generation: generation,
        browser_key_id: browser_key_id.to_string(),
        app_agreement_public_key: jwk.clone(),
        browser_agreement_public_key: jwk,
        nonce: URL_SAFE_NO_PAD.encode([7u8; 12]),
        ciphertext: URL_SAFE_NO_PAD.encode([9u8; 48]),
        signature: URL_SAFE_NO_PAD.encode([3u8; 64]),
    }
}

#[tokio::test]
async fn queued_envelopes_go_out_on_the_next_pass_and_leave_the_queue_only_on_success() {
    let h = Harness::new();
    // `KeyEnvelopeApi` queues; it does not send. That is what lets `browser_approval::revoke` finish
    // while a server is unreachable — the write and the session close have already happened.
    h.remote
        .put_envelopes(A, DEVICE_A, &[test_envelope("conv_1", 1, BROWSER)])
        .expect("queued");
    assert_eq!(h.remote.pending_key_envelopes(A), 1);
    assert!(
        h.api.seen().is_empty(),
        "queueing must not make a request of its own"
    );

    h.api.queue_envelopes(Err(RemoteApiError::Unreachable("offline".into())));
    h.remote.poll_once(A).await;
    assert_eq!(
        h.remote.pending_key_envelopes(A),
        1,
        "silence leaves the envelope queued — it is retried behind the backoff"
    );

    h.api.queue_envelopes(Ok(()));
    h.remote.poll_once(A).await;
    assert_eq!(h.remote.pending_key_envelopes(A), 0);

    // On the right path, with the body the server reads.
    let posted: Vec<&Seen> = h
        .api
        .seen()
        .iter()
        .filter(|seen| seen.path == key_envelopes_path(DEVICE_A))
        .cloned()
        .collect::<Vec<_>>()
        .leak()
        .iter()
        .collect();
    assert!(!posted.is_empty());
    let body: serde_json::Value =
        serde_json::from_slice(&posted.last().unwrap().body).expect("json body");
    let rows = body["envelopes"].as_array().expect("an envelopes array");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["conversationId"], "conv_1");
    assert_eq!(rows[0]["keyGeneration"], 1);
    assert_eq!(rows[0]["browserKeyId"], BROWSER);
    // D8 — the deployment is not on the wire; each end supplies its own (see `KeyEnvelope`).
    assert!(rows[0]["deploymentId"].is_null());
}

#[tokio::test]
async fn a_server_that_keeps_refusing_envelopes_is_given_up_on_and_says_so() {
    let h = Harness::new();
    h.remote
        .put_envelopes(A, DEVICE_A, &[test_envelope("conv_1", 2, BROWSER)])
        .expect("queued");

    for _ in 0..MAX_DELIVERY_ATTEMPTS {
        h.api.queue_envelopes(Err(RemoteApiError::Refused(400)));
        h.remote.poll_once(A).await;
    }

    assert_eq!(
        h.remote.pending_key_envelopes(A),
        0,
        "an answer that will never change is abandoned rather than retried forever"
    );
    // The consequence is in the log, because a silent drop reads as a decryption bug later.
    let logs = h.logs.lock().unwrap().join("\n");
    assert!(logs.contains("기록 키 봉투"), "{logs}");
    assert!(logs.contains("읽지 못합니다"), "{logs}");
}

#[tokio::test]
async fn envelopes_are_batched_and_the_oldest_are_dropped_at_the_cap() {
    let h = Harness::new();
    // Two batches' worth plus one, so the batching is visible rather than inferred.
    let many: Vec<KeyEnvelope> = (0..ENVELOPE_BATCH + 1)
        .map(|i| test_envelope(&format!("conv_{i}"), 0, BROWSER))
        .collect();
    h.remote.put_envelopes(A, DEVICE_A, &many).expect("queued");
    assert_eq!(h.remote.pending_key_envelopes(A), ENVELOPE_BATCH + 1);

    h.api.queue_envelopes(Ok(()));
    h.api.queue_envelopes(Ok(()));
    h.remote.poll_once(A).await;
    assert_eq!(h.remote.pending_key_envelopes(A), 0);

    let bodies: Vec<usize> = h
        .api
        .seen()
        .iter()
        .filter(|seen| seen.path == key_envelopes_path(DEVICE_A))
        .map(|seen| {
            serde_json::from_slice::<serde_json::Value>(&seen.body).expect("json")["envelopes"]
                .as_array()
                .expect("array")
                .len()
        })
        .collect();
    assert_eq!(bodies, vec![ENVELOPE_BATCH, 1], "capped at one batch per request");

    // The cap drops the **oldest**, the opposite of the ack queue: an envelope is recomputable from
    // `record_keys` and only the newest generation is still being sealed under.
    let overflow: Vec<KeyEnvelope> = (0..MAX_PENDING_ENVELOPES + 10)
        .map(|i| test_envelope("conv_1", i as u32, BROWSER))
        .collect();
    h.remote.put_envelopes(A, DEVICE_A, &overflow).expect("queued");
    assert_eq!(h.remote.pending_key_envelopes(A), MAX_PENDING_ENVELOPES);
}

#[tokio::test]
async fn one_servers_envelopes_never_go_to_another(){
    // D8. A record key wrapped for a browser on A is not a thing B may be told about — and the queue
    // is per server, so there is no path for it to be.
    let h = Harness::with_servers(&[(A, DEVICE_A), (B, DEVICE_B)]);
    h.remote
        .put_envelopes(A, DEVICE_A, &[test_envelope("conv_1", 0, BROWSER)])
        .expect("queued");

    assert_eq!(h.remote.pending_key_envelopes(A), 1);
    assert_eq!(h.remote.pending_key_envelopes(B), 0);

    h.api.queue_envelopes(Ok(()));
    h.remote.poll_once(B).await;
    assert_eq!(
        h.remote.pending_key_envelopes(A),
        1,
        "polling B must not drain A's queue"
    );
    assert!(h
        .api
        .seen()
        .iter()
        .all(|seen| seen.path != key_envelopes_path(DEVICE_A)));
}

#[tokio::test]
async fn an_unregistered_server_drops_the_envelopes_rather_than_growing_a_queue_for_nobody() {
    // Remote access off means there is no loop for that server and nothing on the server to read.
    // The revocation that produced these envelopes has already written `revoked_at`.
    let h = Harness::new();
    h.remote
        .put_envelopes(B, DEVICE_B, &[test_envelope("conv_1", 0, BROWSER)])
        .expect("accepted");
    assert_eq!(h.remote.pending_key_envelopes(B), 0);
}

/// The `resultEnvelope` of the first ack, parsed. Sealed bytes, so the test opens rather than reads.
fn first_result_envelope(api: &FakeApi) -> serde_json::Value {
    let ack: serde_json::Value = serde_json::from_slice(&api.acks()[0].body).expect("ack body");
    let raw = ack["resultEnvelope"].as_str().expect("a serialised envelope");
    serde_json::from_str(raw).expect("and it parses")
}

/// The nine §2.1 AAD fields off a sealed answer, as the browser would rebuild them.
fn header_of(envelope: &serde_json::Value) -> EnvelopeHeader {
    EnvelopeHeader {
        protocol_version: envelope["protocolVersion"].as_u64().expect("pv") as u8,
        deployment_id: envelope["deploymentId"].as_str().expect("deployment").to_string(),
        key_generation: envelope["keyGeneration"].as_u64().expect("generation") as u32,
        sender_id: envelope["senderId"].as_str().expect("sender").to_string(),
        target_id: envelope["targetId"].as_str().expect("target").to_string(),
        conversation_id: envelope["conversationId"].as_str().expect("conversation").to_string(),
        seq: envelope["seq"].as_u64().expect("seq"),
        expires_at_ms: envelope["expiresAtMs"].as_u64().expect("expiry"),
        direction: Direction::DeviceToBrowser,
    }
}

fn ciphertext_of(envelope: &serde_json::Value) -> Vec<u8> {
    URL_SAFE_NO_PAD
        .decode(envelope["ciphertext"].as_str().expect("ciphertext"))
        .expect("base64url")
}

#[tokio::test]
async fn a_relayed_answer_is_sealed_with_the_record_derived_key_and_not_the_session_key() {
    // The RLY-4-4b interop defect, as an assertion. Design §7.2 separates communication keys from
    // record keys, and a relayed command has no handshake to derive a session key from — so the
    // browser opens `resultEnvelope` with `deriveRecordCommandKeys(recordKey).deviceToBrowser`. If
    // this file ever goes back to the loopback session key, the answer stops opening in the browser
    // and nothing on this side notices.
    let h = Harness::new();
    h.api.queue_page(page(vec![("cmd_1", h.frame("cmd_1", 0))], "c1"));
    h.remote.poll_once(A).await;

    assert_eq!(
        ack_states(&h.api),
        vec![("cmd_1".to_string(), "completed".to_string())]
    );
    let envelope = first_result_envelope(&h.api);
    let header = header_of(&envelope);
    let ciphertext = ciphertext_of(&envelope);

    // Opens with the record-derived device→browser key...
    let browser_keys = h.browser.command_keys("-", 0);
    assert!(
        simple_issue_tracker_relay_lib::crypto::envelope::open(
            &browser_keys.device_to_browser,
            &header,
            &ciphertext,
        )
        .is_ok(),
        "the browser must open the answer with the key it derived from its record key"
    );
    // ...and not with the loopback session key, which is what this path used before RLY-4-4b.
    assert!(
        simple_issue_tracker_relay_lib::crypto::envelope::open(
            &h.browser.session_keys.device_to_browser,
            &header,
            &ciphertext,
        )
        .is_err(),
        "a loopback session key must not open a relayed answer — the two key kinds are separate"
    );
}

#[tokio::test]
async fn two_answers_under_one_record_key_never_share_a_nonce() {
    // Why the counter is a table rather than a field. A record key outlives the process, so a counter
    // that restarted beside it would put `(key, direction ‖ 0)` on two different plaintexts —
    // plaintext XOR and tag forgery in GCM, the same class as RLY-4-1 결함 1. The loopback path is
    // safe from this only because its key is renegotiated whenever its counter restarts.
    let h = Harness::new();
    h.api.queue_page(page(vec![("cmd_1", h.frame("cmd_1", 0))], "c1"));
    h.remote.poll_once(A).await;
    let first = header_of(&first_result_envelope(&h.api)).seq;

    // A second answer under the *same* record key and the same generation.
    h.api.queue_page(page(vec![("cmd_2", h.frame("cmd_2", 1))], "c2"));
    h.remote.poll_once(A).await;
    let acks = h.api.acks();
    let second: serde_json::Value =
        serde_json::from_slice(&acks[1].body).expect("the second ack body");
    let second_seq = header_of(&serde_json::from_str::<serde_json::Value>(
        second["resultEnvelope"].as_str().expect("a serialised envelope"),
    )
    .expect("parses"))
    .seq;

    assert_eq!(first, 0);
    assert_eq!(second_seq, 1, "the counter moves, so the nonce never repeats");

    // And it is the *persisted* counter that moved, so a restart resumes rather than rewinding —
    // which is the half a field could not give. Read directly, because a second `Harness` would open
    // a second temp store.
    let storage = h.ctx.storage().expect("storage");
    let next: i64 = storage
        .conn()
        .query_row(
            "SELECT next_seq FROM record_command_seq
              WHERE deployment_id = ?1 AND conversation_id = '-' AND key_generation = 0",
            rusqlite::params![A],
            |row| row.get(0),
        )
        .expect("the counter row");
    assert_eq!(next, 2, "the next value handed out survives this process");
}
