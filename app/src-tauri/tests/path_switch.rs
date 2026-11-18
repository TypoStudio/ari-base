//! One browser, one app, two roads (RLY-5-1).
//!
//! `transport_routes.rs` drives the loopback and `remote_transport.rs` drives the relay. Neither can
//! answer the question this file exists for, because it is a question about **both at once**: a
//! browser that switches between `이 컴퓨터 · 직접 연결` and `서버 경유` mid-conversation keeps its
//! `deviceId`, its `conversationId`, its command ids and its event cursor (design §2), and the app is
//! supposed to be unable to tell the difference.
//!
//! So this harness boots one `CommandCore` and hangs **both** transports off it: a real listener on a
//! real loopback port, and a `RemoteLoop` against a fake `RemoteApi`. Everything downstream of the
//! two — dedupe, lanes, the event log, the outbox — is one instance, shared, which is what makes the
//! four properties below assertions about the app rather than about this file.
//!
//! The keys really are different on the two paths, and that is the point of §7.3's sentence: a
//! loopback frame is sealed with the handshake's session keys and a relayed frame with keys derived
//! from the conversation's record key, so the same command arrives as two unrelated ciphertexts. What
//! stops it running twice is the `(deploymentId, commandId)` pair and nothing about the bytes.
//!
//! What is *not* here is the browser's half of the switch — which poller stops, which cursor the next
//! one starts from. That is `web/src/components/__tests__/relay-path-switch.test.ts`; this file is the
//! app's half, and the app's half is that both roads land in the same place.

mod common;

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use p256::SecretKey;
use rand_core::OsRng;

use common::{open_sealed, send, FrameSpec, Reply, TestBrowser};

use simple_issue_tracker_relay_lib::auth::lease::LeaseGate;
use simple_issue_tracker_relay_lib::crypto::device_identity::DeviceIdentity;
use simple_issue_tracker_relay_lib::crypto::envelope::EnvelopeHeader;
use simple_issue_tracker_relay_lib::crypto::frame::{seal_command, Frame};
use simple_issue_tracker_relay_lib::crypto::identity::CommandBinding;
use simple_issue_tracker_relay_lib::crypto::records::derive_command_keys;
use simple_issue_tracker_relay_lib::crypto::session::{
    derive_session_keys, Direction, HandshakeContext, SessionKeys,
};
use simple_issue_tracker_relay_lib::crypto::PROTOCOL_VERSION;
use simple_issue_tracker_relay_lib::runtime::commands::{
    BackendFuture, BackendRequest, CommandBackend, CommandCore, RegistryScope, ScopeCheck,
};
use simple_issue_tracker_relay_lib::runtime::context::RuntimeContext;
use simple_issue_tracker_relay_lib::runtime::conversations;
use simple_issue_tracker_relay_lib::runtime::deployments;
use simple_issue_tracker_relay_lib::runtime::share;
use simple_issue_tracker_relay_lib::runtime::test_ctx::InMemoryRuntimeContext;
use simple_issue_tracker_relay_lib::runtime::turns::{self, ConversationRow};
use simple_issue_tracker_relay_lib::transport::remote::{
    CommandBatch, DeviceCall, PassOutcome, RelayedCommand, RemoteApi, RemoteApiError, RemoteConfig,
    RemoteDeployment, RemoteLoop, RemoteSessions,
};
use simple_issue_tracker_relay_lib::transport::session::Session;
use simple_issue_tracker_relay_lib::transport::{
    ApprovedBrowsers, InMemoryHost, LocalTransportConfig, LocalTransportHandle, TransportHost,
};

const DEPLOYMENT: &str = "https://issue.example-a.test";
const BROWSER_KEY_ID: &str = "brw_19CAqY3_VUp3r-nz-R9mxA";
const PAIRING_ID: &str = "pair_eBDSuDrJ2V6vMAmsykyHJg";
const DEVICE_ID: &str = "dev_5BsJZSPshSbKBs11uZRzuQ";
const CONVERSATION: &str = "conv_eBDSuDrJ2V6vMAmsykyHJg";
/// README §2.3's reserved id — what a command about the app rather than about a conversation uses.
const CONTROL: &str = "-";
const CLIENT_REQUEST_ID: &str = "req_8Tdjvus_SJ8G80rLWleiEA";
const ORG: &str = "org_a";
const SESSION_ID: &str = "ses_path_switch_______";
const LONG_POLL_MS: u64 = 200;

// ---------------------------------------------------------------------------
// The backend
// ---------------------------------------------------------------------------

/// Counts what actually ran, in order, and can be made to hold one command open.
///
/// The ordering half is what the lane test reads: "serialised across paths" is the statement that no
/// `Start` appears between another command's `Start` and its `End`.
#[derive(Default)]
struct RecordingBackend {
    marks: Mutex<Vec<String>>,
    /// While set, a command whose id is this one waits for the sender before finishing.
    hold: Mutex<Option<(String, tokio::sync::watch::Receiver<bool>)>>,
}

impl RecordingBackend {
    fn marks(&self) -> Vec<String> {
        self.marks.lock().unwrap().clone()
    }

    /// How many times a command id reached the backend. "Exactly once" is a claim about this.
    fn runs(&self, command_id: &str) -> usize {
        self.marks()
            .iter()
            .filter(|mark| mark.as_str() == format!("start {command_id}"))
            .count()
    }

    fn hold(&self, command_id: &str) -> tokio::sync::watch::Sender<bool> {
        let (tx, rx) = tokio::sync::watch::channel(false);
        *self.hold.lock().unwrap() = Some((command_id.to_string(), rx));
        tx
    }
}

impl CommandBackend for RecordingBackend {
    fn run<'a>(
        &'a self,
        request: BackendRequest,
    ) -> BackendFuture<'a, Result<serde_json::Value, String>> {
        Box::pin(async move {
            let command_id = request.command.common().command_id.to_string();
            self.marks.lock().unwrap().push(format!("start {command_id}"));

            let waiting = {
                let held = self.hold.lock().unwrap();
                match held.as_ref() {
                    Some((id, rx)) if *id == command_id => Some(rx.clone()),
                    _ => None,
                }
            };
            if let Some(mut rx) = waiting {
                while !*rx.borrow() {
                    if rx.changed().await.is_err() {
                        break;
                    }
                }
            }

            self.marks.lock().unwrap().push(format!("end {command_id}"));
            Ok(serde_json::json!({ "ok": true }))
        })
    }
}

// ---------------------------------------------------------------------------
// The fake server, kept to the three calls this file makes
// ---------------------------------------------------------------------------

#[derive(Default)]
struct FakeApi {
    pages: Mutex<Vec<CommandBatch>>,
    acks: Mutex<Vec<(String, serde_json::Value)>>,
    uploads: Mutex<Vec<serde_json::Value>>,
}

impl FakeApi {
    fn new() -> Arc<FakeApi> {
        Arc::new(FakeApi::default())
    }

    fn queue(&self, command_id: &str, envelope: serde_json::Value) {
        self.pages.lock().unwrap().push(CommandBatch {
            commands: vec![RelayedCommand {
                command_id: command_id.to_string(),
                envelope,
            }],
            cursor: Some(format!("CMD#{command_id}")),
        });
    }

    /// The ack for one command, as `(state, resultEnvelope)`.
    fn ack(&self, command_id: &str) -> (String, String) {
        let acks = self.acks.lock().unwrap();
        let (_, body) = acks
            .iter()
            .find(|(id, _)| id == command_id)
            .unwrap_or_else(|| panic!("no ack for {command_id}; saw {:?}", acks));
        (
            body["state"].as_str().unwrap_or_default().to_string(),
            body["resultEnvelope"]
                .as_str()
                .unwrap_or_else(|| panic!("ack for {command_id} carries no resultEnvelope"))
                .to_string(),
        )
    }

    /// Every record this app uploaded, flattened, in the order it went out.
    fn uploaded(&self) -> Vec<serde_json::Value> {
        self.uploads
            .lock()
            .unwrap()
            .iter()
            .flat_map(|batch| batch.as_array().cloned().unwrap_or_default())
            .collect()
    }
}

impl RemoteApi for FakeApi {
    fn poll_commands<'a>(
        &'a self,
        _call: DeviceCall,
        _after: Option<String>,
        _wait_secs: u8,
        _limit: u32,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<CommandBatch, RemoteApiError>> + Send + 'a>,
    > {
        Box::pin(async move {
            let mut pages = self.pages.lock().unwrap();
            Ok(if pages.is_empty() {
                CommandBatch::default()
            } else {
                pages.remove(0)
            })
        })
    }

    fn ack_command<'a>(
        &'a self,
        call: DeviceCall,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), RemoteApiError>> + Send + 'a>>
    {
        Box::pin(async move {
            let command_id = call
                .path
                .trim_end_matches("/ack")
                .rsplit('/')
                .next()
                .unwrap_or_default()
                .to_string();
            let body = serde_json::from_slice(&call.body).unwrap_or(serde_json::Value::Null);
            self.acks.lock().unwrap().push((command_id, body));
            Ok(())
        })
    }

    fn send_events<'a>(
        &'a self,
        call: DeviceCall,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), RemoteApiError>> + Send + 'a>>
    {
        Box::pin(async move {
            let body = serde_json::from_slice(&call.body).unwrap_or(serde_json::Value::Null);
            self.uploads.lock().unwrap().push(body);
            Ok(())
        })
    }

    fn put_key_envelopes<'a>(
        &'a self,
        _call: DeviceCall,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), RemoteApiError>> + Send + 'a>>
    {
        Box::pin(async move { Ok(()) })
    }
}

// ---------------------------------------------------------------------------
// The sessions the relayed path resolves an identity against
// ---------------------------------------------------------------------------

/// The relayed path needs the browser's **identity** key to check a frame's signature, and it reads
/// it out of a `Session`. This one is built by hand around the very browser that opened the loopback
/// session — which is the whole premise: one browser, two roads.
struct SameBrowserSessions {
    session: Session,
    lookups: AtomicU64,
}

impl RemoteSessions for SameBrowserSessions {
    fn find_for_browser(&self, deployment_id: &str, browser_key_id: &str) -> Option<Session> {
        self.lookups.fetch_add(1, Ordering::SeqCst);
        if deployment_id == self.session.deployment_id
            && browser_key_id == self.session.browser_key_id
        {
            Some(self.session.clone())
        } else {
            None
        }
    }
}

struct AlwaysLeased;

impl LeaseGate for AlwaysLeased {
    fn is_active(&self, _deployment_id: &str) -> bool {
        true
    }
}

// ---------------------------------------------------------------------------
// The harness
// ---------------------------------------------------------------------------

struct Harness {
    ctx: Arc<InMemoryRuntimeContext>,
    core: Arc<CommandCore>,
    handle: LocalTransportHandle,
    api: Arc<FakeApi>,
    remote: Arc<RemoteLoop>,
    backend: Arc<RecordingBackend>,
    browser: TestBrowser,
    session_id: String,
    /// The keys the **loopback** seals with. Different material from [`Harness::record_keys`].
    session_keys: SessionKeys,
    loopback_seq: AtomicU64,
    relay_seq: AtomicU64,
    /// `(conversation, generation)` → the keys the **relay** seals with.
    record_keys: Mutex<HashMap<(String, u32), SessionKeys>>,
}

impl Harness {
    async fn boot() -> Harness {
        let ctx = Arc::new(InMemoryRuntimeContext::new());
        ctx.register_deployment(DEPLOYMENT);
        deployments::set_remote_enabled(ctx.as_ref(), DEPLOYMENT, true).expect("remote on");

        let browser = TestBrowser::new();
        let browsers = Arc::new(ApprovedBrowsers::with_entries(vec![browser.approval(
            DEPLOYMENT,
            BROWSER_KEY_ID,
            PAIRING_ID,
            DEVICE_ID,
        )]));
        let backend = Arc::new(RecordingBackend::default());
        let scope = Arc::new(RegistryScope::new(
            ctx.clone() as Arc<dyn RuntimeContext>,
            Arc::clone(&browsers),
        ));
        // **One** core. Everything this file asserts follows from the two transports sharing it.
        let core = Arc::new(CommandCore::new(
            ctx.clone() as Arc<dyn RuntimeContext>,
            scope as Arc<dyn ScopeCheck>,
            backend.clone() as Arc<dyn CommandBackend>,
        ));

        let host: Arc<InMemoryHost> = Arc::new(InMemoryHost::new());
        let handle = simple_issue_tracker_relay_lib::transport::start(
            LocalTransportConfig {
                port: 0,
                bind_v6: false,
                long_poll_ms: LONG_POLL_MS,
                ..LocalTransportConfig::default()
            },
            host as Arc<dyn TransportHost>,
            browsers,
        )
        .expect("start the loopback transport");
        common::install_device_identity(&handle);
        assert!(handle.attach_core(Arc::clone(&core)));

        let (session_id, session_keys) = common::open_session(
            handle.port(),
            &browser,
            DEPLOYMENT,
            BROWSER_KEY_ID,
            PAIRING_ID,
        )
        .await;

        // A throwaway pair for the `Session` the relayed path reads the identity out of. Deliberately
        // *not* the loopback's: nothing on the relayed road uses session keys, and lending it the
        // real ones would let a regression that went back to them pass.
        let device_agree = SecretKey::random(&mut OsRng);
        let browser_agree = SecretKey::random(&mut OsRng);
        let unrelated = derive_session_keys(
            &browser_agree,
            &device_agree.public_key(),
            &HandshakeContext {
                deployment_id: DEPLOYMENT,
                device_public: &device_agree.public_key(),
                browser_public: &browser_agree.public_key(),
                pairing_id: PAIRING_ID,
                key_generation: 0,
            },
        )
        .expect("derive session keys");
        let sessions = Arc::new(SameBrowserSessions {
            session: Session {
                id: SESSION_ID.to_string(),
                deployment_id: DEPLOYMENT.to_string(),
                browser_key_id: BROWSER_KEY_ID.to_string(),
                device_id: DEVICE_ID.to_string(),
                account_user_id: "u_alice".into(),
                key_generation: 0,
                keys: unrelated,
                browser_identity: *browser.identity.verifying_key(),
            },
            lookups: AtomicU64::new(0),
        });

        let api = FakeApi::new();
        let identity =
            Arc::new(DeviceIdentity::load_or_create(ctx.secrets()).expect("a device identity"));
        let remote = RemoteLoop::with_config(
            ctx.clone() as Arc<dyn RuntimeContext>,
            api.clone() as Arc<dyn RemoteApi>,
            Arc::clone(&core),
            sessions as Arc<dyn RemoteSessions>,
            identity,
            Arc::new(AlwaysLeased) as Arc<dyn LeaseGate>,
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
        remote.register(RemoteDeployment {
            deployment_id: DEPLOYMENT.to_string(),
            device_id: DEVICE_ID.to_string(),
            org_id: ORG.to_string(),
        });

        Harness {
            ctx,
            core,
            handle,
            api,
            remote,
            backend,
            browser,
            session_id,
            session_keys,
            loopback_seq: AtomicU64::new(0),
            relay_seq: AtomicU64::new(0),
            record_keys: Mutex::new(HashMap::new()),
        }
    }

    fn now_ms(&self) -> u64 {
        self.handle.transport().host.now_ms()
    }

    /// The keys a relayed frame for one conversation is sealed with, derived from the record key the
    /// app itself stores — the browser's side of the key envelope it was sent (README §2.1).
    fn record_keys(&self, conversation_id: &str, generation: u32) -> SessionKeys {
        let mut cache = self.record_keys.lock().unwrap();
        cache
            .entry((conversation_id.to_string(), generation))
            .or_insert_with(|| {
                let storage = self.ctx.storage().expect("storage");
                let key = simple_issue_tracker_relay_lib::storage::records::current_key(
                    &storage,
                    DEPLOYMENT,
                    conversation_id,
                    "2026-09-12T00:00:00.000Z",
                )
                .expect("a record key");
                derive_command_keys(&key.key, DEPLOYMENT, conversation_id, generation)
                    .expect("derive command keys")
            })
            .clone()
    }

    /// The next outbound record `seq` for a conversation, taken as the relayed path takes it.
    fn take_record_seq(&self, conversation_id: &str) -> u64 {
        let storage = self.ctx.storage().expect("storage");
        simple_issue_tracker_relay_lib::storage::records::take_command_seq(
            &storage,
            DEPLOYMENT,
            conversation_id,
            0,
        )
        .expect("take a command seq")
    }

    fn conversation(&self, revision: u32) {
        turns::create(
            self.ctx.as_ref(),
            &ConversationRow {
                deployment_id: DEPLOYMENT.into(),
                conversation_id: CONVERSATION.into(),
                kind: "issue".into(),
                project_id: Some("proj_dev".into()),
                issue_id: Some("DEV-1284".into()),
                revision,
                generation: 1,
            },
        )
        .expect("create conversation");
        conversations::save_start(
            self.ctx.as_ref(),
            DEPLOYMENT,
            CONVERSATION,
            &conversations::StartMeta {
                org_id: ORG.into(),
                workspace_id: "wks_1".into(),
                runner_id: "rnr_claude".into(),
                model: "sonnet".into(),
                mode: "default".into(),
                effort: None,
                title: Some("경로 전환".into()),
            },
        )
        .expect("save start");
    }

    // ── the loopback road ──────────────────────────────────────────────────

    /// Seals `inner` with the **session** keys and posts it to `POST /v1/conversations/:id/commands`.
    async fn over_loopback(&self, command_id: &str, inner: serde_json::Value) -> Reply {
        let conversation_id = inner["conversationId"].as_str().expect("conversationId");
        let spec = FrameSpec {
            generation: inner["generation"].as_u64().unwrap_or(0) as u32,
            ..FrameSpec::new(
                DEPLOYMENT,
                BROWSER_KEY_ID,
                DEVICE_ID,
                conversation_id,
                command_id,
                CLIENT_REQUEST_ID,
                self.loopback_seq.fetch_add(1, Ordering::SeqCst) + 1,
                self.now_ms(),
            )
        };
        let frame = common::seal(&spec, &self.session_keys, &self.browser.identity, &inner);
        send(
            self.handle.port(),
            "POST",
            &format!("/v1/conversations/{conversation_id}/commands"),
            &[
                ("Origin", DEPLOYMENT),
                ("X-Relay-Session", self.session_id.as_str()),
                ("Content-Type", "application/json"),
            ],
            Some(serde_json::to_vec(&frame).unwrap().as_slice()),
        )
        .await
    }

    /// `GET /v1/commands/:commandId` (RLY-5-1), opened.
    async fn loopback_status(&self, command_id: &str) -> serde_json::Value {
        let reply = send(
            self.handle.port(),
            "GET",
            &format!("/v1/commands/{command_id}"),
            &[
                ("Origin", DEPLOYMENT),
                ("X-Relay-Session", self.session_id.as_str()),
            ],
            None,
        )
        .await;
        open_sealed(&self.session_keys, &reply)
    }

    fn opened(&self, reply: &Reply) -> serde_json::Value {
        open_sealed(&self.session_keys, reply)
    }

    // ── the relayed road ───────────────────────────────────────────────────

    /// The same inner command, sealed with the **record** keys — a completely different ciphertext,
    /// which is §7.3's "키가 바뀌어 새 암호문으로 재전송되어도".
    fn relay_frame(&self, command_id: &str, inner: &serde_json::Value) -> serde_json::Value {
        let conversation_id = inner["conversationId"].as_str().expect("conversationId");
        let seq = self.relay_seq.fetch_add(1, Ordering::SeqCst);
        let now_ms = self.now_ms();
        let expires_at_ms = now_ms + 30_000;
        let header = EnvelopeHeader {
            protocol_version: PROTOCOL_VERSION,
            deployment_id: DEPLOYMENT.to_string(),
            key_generation: 0,
            sender_id: BROWSER_KEY_ID.to_string(),
            target_id: DEVICE_ID.to_string(),
            conversation_id: conversation_id.to_string(),
            seq,
            expires_at_ms,
            direction: Direction::BrowserToDevice,
        };
        let binding = CommandBinding {
            deployment_id: DEPLOYMENT.to_string(),
            command_id: command_id.to_string(),
            client_request_id: CLIENT_REQUEST_ID.to_string(),
            conversation_id: conversation_id.to_string(),
            target_device_id: DEVICE_ID.to_string(),
            generation: inner["generation"].as_u64().unwrap_or(0) as u32,
            seq,
            expires_at_ms,
        };
        let frame: Frame = seal_command(
            &header,
            &binding,
            &self.record_keys(conversation_id, 0).browser_to_device,
            &self.browser.identity,
            &serde_json::to_vec(inner).expect("inner json"),
        )
        .expect("seal the relayed frame");
        // A string, which is how `GET /devices/:id/commands` hands it back.
        serde_json::Value::String(serde_json::to_string(&frame).expect("frame as JSON"))
    }

    /// Opens one ack's `resultEnvelope` the way the browser does — the `device-to-browser` half of
    /// the same record-derived pair, no signature (README §2.2).
    fn open_ack(&self, serialised: &str) -> serde_json::Value {
        let outer: serde_json::Value = serde_json::from_str(serialised).expect("result envelope");
        let conversation_id = outer["conversationId"].as_str().expect("conversationId");
        let header = EnvelopeHeader {
            protocol_version: outer["protocolVersion"].as_u64().unwrap() as u8,
            deployment_id: DEPLOYMENT.to_string(),
            key_generation: outer["keyGeneration"].as_u64().unwrap() as u32,
            sender_id: outer["senderId"].as_str().unwrap().to_string(),
            target_id: outer["targetId"].as_str().unwrap().to_string(),
            conversation_id: conversation_id.to_string(),
            seq: outer["seq"].as_u64().unwrap(),
            expires_at_ms: outer["expiresAtMs"].as_u64().unwrap(),
            direction: Direction::DeviceToBrowser,
        };
        let ciphertext = URL_SAFE_NO_PAD
            .decode(outer["ciphertext"].as_str().unwrap())
            .expect("base64url");
        let plaintext = simple_issue_tracker_relay_lib::crypto::envelope::open(
            &self
                .record_keys(conversation_id, header.key_generation)
                .device_to_browser,
            &header,
            &ciphertext,
        )
        .expect("open the acked result");
        serde_json::from_slice(&plaintext).expect("inner json")
    }
}

/// A `capabilities.get` — the command with no conversation, no revision and no turn, which is what
/// makes it the right subject for the de-duplication tests.
fn capabilities(command_id: &str, now_ms: u64) -> serde_json::Value {
    serde_json::json!({
        "type": "capabilities.get",
        "commandId": command_id,
        "clientRequestId": CLIENT_REQUEST_ID,
        "conversationId": CONTROL,
        "generation": 0,
        "issuedAtMs": now_ms,
        "expectedRevision": serde_json::Value::Null,
    })
}

fn prompt(command_id: &str, text: &str, revision: u32, now_ms: u64) -> serde_json::Value {
    serde_json::json!({
        "type": "conversation.prompt",
        "commandId": command_id,
        "clientRequestId": CLIENT_REQUEST_ID,
        "conversationId": CONVERSATION,
        "generation": 1,
        "issuedAtMs": now_ms,
        "expectedRevision": revision,
        "text": text,
    })
}

/// The three numbers that make a recorded event *that* event (§3.4).
fn stamp(event: &serde_json::Value) -> (u64, u64, u64) {
    (
        event["generation"].as_u64().unwrap_or_default(),
        event["seq"].as_u64().unwrap_or_default(),
        event["emittedAtMs"].as_u64().unwrap_or_default(),
    )
}

// ---------------------------------------------------------------------------
// 1. The same command id on both roads
// ---------------------------------------------------------------------------

/// Design §2 and §7.3 together: the browser switched path and resent the same `commandId` under new
/// keys, and the app must run it once and hand the *recorded* answer back on the second road.
#[tokio::test]
async fn a_command_sent_over_the_loopback_then_the_relay_runs_once_and_both_get_the_same_answer() {
    let h = Harness::boot().await;
    let command_id = "cmd_switch_local_first";
    let inner = capabilities(command_id, h.now_ms());

    let direct = h.opened(&h.over_loopback(command_id, inner.clone()).await);
    assert_eq!(direct["type"], "command.completed", "{direct}");

    h.api.queue(command_id, h.relay_frame(command_id, &inner));
    assert_eq!(h.remote.poll_once(DEPLOYMENT).await, PassOutcome::Ran);

    assert_eq!(
        h.backend.runs(command_id),
        1,
        "one execution, two roads: {:?}",
        h.backend.marks()
    );
    let (state, sealed) = h.api.ack(command_id);
    assert_eq!(state, "completed");
    let relayed = h.open_ack(&sealed);
    // Not merely "also completed": §3.4 says the record is returned 그대로, and an event's identity
    // is its `(generation, seq, emittedAtMs)`. Rebuilding it with fresh numbers would put the same
    // fact in the transcript twice under a sequence number that was never issued.
    assert_eq!(relayed["type"], "command.completed");
    assert_eq!(relayed["commandId"], command_id);
    assert_eq!(stamp(&relayed), stamp(&direct), "{relayed} vs {direct}");
}

/// The other direction, which is not the same test: the relayed delivery reserves and records the
/// pair, and the loopback's step-5 hook has to find it *before* the frame is opened — a different
/// code path (`FrameError::AlreadySeen` → `answer_duplicate`) reaching the same record.
#[tokio::test]
async fn a_command_sent_over_the_relay_then_the_loopback_runs_once_and_both_get_the_same_answer() {
    let h = Harness::boot().await;
    let command_id = "cmd_switch_relay_first";
    let inner = capabilities(command_id, h.now_ms());

    h.api.queue(command_id, h.relay_frame(command_id, &inner));
    assert_eq!(h.remote.poll_once(DEPLOYMENT).await, PassOutcome::Ran);
    let (_, sealed) = h.api.ack(command_id);
    let relayed = h.open_ack(&sealed);
    assert_eq!(relayed["type"], "command.completed", "{relayed}");

    let direct = h.opened(&h.over_loopback(command_id, inner).await);

    assert_eq!(
        h.backend.runs(command_id),
        1,
        "one execution, two roads: {:?}",
        h.backend.marks()
    );
    assert_eq!(direct["type"], "command.completed");
    assert_eq!(stamp(&direct), stamp(&relayed), "{direct} vs {relayed}");
}

/// The ciphertexts really are different, which is what makes the two tests above statements about
/// the `(deployment, commandId)` pair rather than about a byte comparison.
#[tokio::test]
async fn the_two_roads_carry_the_same_command_as_two_different_ciphertexts() {
    let h = Harness::boot().await;
    let command_id = "cmd_two_ciphertexts___";
    let inner = capabilities(command_id, h.now_ms());

    let relayed: serde_json::Value =
        serde_json::from_str(h.relay_frame(command_id, &inner).as_str().unwrap()).unwrap();
    let spec = FrameSpec {
        generation: 0,
        ..FrameSpec::new(
            DEPLOYMENT,
            BROWSER_KEY_ID,
            DEVICE_ID,
            CONTROL,
            command_id,
            CLIENT_REQUEST_ID,
            1,
            h.now_ms(),
        )
    };
    let direct = common::seal(&spec, &h.session_keys, &h.browser.identity, &inner);
    let direct = serde_json::to_value(&direct).unwrap();

    assert_eq!(
        direct["binding"]["commandId"], relayed["binding"]["commandId"],
        "the id is the thing that stays"
    );
    assert_ne!(
        direct["envelope"]["ciphertext"], relayed["envelope"]["ciphertext"],
        "and the bytes are the thing that changes"
    );
}

// ---------------------------------------------------------------------------
// 2. The status route the browser asks before it resends
// ---------------------------------------------------------------------------

/// `GET /v1/commands/:commandId` — the loopback twin of the relay's command row, which is what lets
/// one ack-loss rule serve both paths.
#[tokio::test]
async fn the_command_status_route_answers_unknown_done_and_never_reserves() {
    let h = Harness::boot().await;
    let command_id = "cmd_status_probe______";

    let before = h.loopback_status(command_id).await;
    assert_eq!(before["state"], "unknown", "{before}");
    assert!(before["event"].is_null());

    // The probe must not have created a row: if it had, the real delivery below would be answered
    // `unverified_after_restart` by a reservation this read left behind.
    let inner = capabilities(command_id, h.now_ms());
    let direct = h.opened(&h.over_loopback(command_id, inner).await);
    assert_eq!(direct["type"], "command.completed", "{direct}");

    let after = h.loopback_status(command_id).await;
    assert_eq!(after["state"], "done", "{after}");
    assert_eq!(after["event"]["type"], "command.completed");
    // The same record the resend would get, numbers and all.
    assert_eq!(stamp(&after["event"]), stamp(&direct));
    assert_eq!(h.backend.runs(command_id), 1);

    // And it consumed no outbound record `seq` either. Harmless today — nothing on this route seals
    // a command — but `record_command_seq` is what keeps the relayed path's AEAD nonces apart
    // (`storage::records::take_command_seq`), and a read that quietly took a number from it is the
    // shape of a nonce bug rather than an inefficiency. Two takes either side of a probe: if the
    // probe consumed one, they would not be consecutive.
    let seq_before = h.take_record_seq(CONTROL);
    h.loopback_status(command_id).await;
    h.loopback_status("cmd_never_arrived_____").await;
    assert_eq!(
        h.take_record_seq(CONTROL),
        seq_before + 1,
        "a status read must not move the record command counter"
    );
}

/// A command id that is not this deployment's is simply absent (D8), and one with a `/` in it is a
/// 404 rather than a match on a truncated key.
#[tokio::test]
async fn the_command_status_route_is_session_bound_and_unforgiving_about_the_id() {
    let h = Harness::boot().await;

    let no_session = send(
        h.handle.port(),
        "GET",
        "/v1/commands/cmd_anything________",
        &[("Origin", DEPLOYMENT)],
        None,
    )
    .await;
    assert_eq!(no_session.status, 401, "{}", no_session.body);

    let sliced = send(
        h.handle.port(),
        "GET",
        "/v1/commands/cmd_a/cmd_b",
        &[
            ("Origin", DEPLOYMENT),
            ("X-Relay-Session", h.session_id.as_str()),
        ],
        None,
    )
    .await;
    assert_eq!(sliced.status, 404, "{}", sliced.body);
}

// ---------------------------------------------------------------------------
// 3. The cursor survives the switch
// ---------------------------------------------------------------------------

/// Design §2: "전송 경로가 바뀌어도 프로세스와 대화는 그대로 유지한다."
///
/// The browser read up to some `seq` over the loopback and then switched. What it asks the relay for
/// is everything after that cursor — so what the app uploads has to continue from exactly there, with
/// nothing missing (it would be a §4.3 gap and the browser re-reads the snapshot) and nothing repeated
/// (it would be the same turn twice in the transcript).
#[tokio::test]
async fn events_recorded_during_a_loopback_turn_continue_the_relay_stream_with_no_gap_or_duplicate()
{
    let h = Harness::boot().await;
    h.conversation(0);
    share::enable(
        &(h.ctx.clone() as Arc<dyn RuntimeContext>),
        h.core.events(),
        h.core.outbox(),
        DEPLOYMENT,
        CONVERSATION,
    )
    .expect("share this conversation");

    // Everything the browser has already seen goes out first, so that what follows is precisely
    // "what happened after the cursor".
    h.remote.poll_once(DEPLOYMENT).await;
    let seen: Vec<u64> = h
        .api
        .uploaded()
        .iter()
        .filter(|row| row["kind"] == "event")
        .map(|row| row["seq"].as_u64().unwrap_or_default())
        .collect();
    let cursor = seen.iter().copied().max().map(|s| s as i64).unwrap_or(-1);

    // One turn, taken on the loopback — the path the browser is about to leave.
    let direct = h
        .opened(&h.over_loopback("cmd_turn_before_switch", prompt("cmd_turn_before_switch", "안녕", 0, h.now_ms())).await);
    assert_eq!(direct["type"], "command.completed", "{direct}");

    // …and now read over the relay, which is the browser having switched.
    h.remote.poll_once(DEPLOYMENT).await;

    let after: Vec<u64> = h
        .api
        .uploaded()
        .iter()
        .filter(|row| row["kind"] == "event")
        .map(|row| row["seq"].as_u64().unwrap_or_default())
        .filter(|seq| (*seq as i64) > cursor)
        .collect();

    assert!(
        !after.is_empty(),
        "the loopback turn's events reached the relay at all"
    );
    let mut sorted = after.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(sorted.len(), after.len(), "no record went up twice: {after:?}");
    assert_eq!(
        sorted.first().copied(),
        Some((cursor + 1) as u64),
        "the stream continues at the cursor, not past it: {after:?} after {cursor}"
    );
    for pair in sorted.windows(2) {
        assert_eq!(pair[1], pair[0] + 1, "a hole is loss (§4.3): {sorted:?}");
    }
    // The terminal event of that turn is in there, which is what makes this a transcript rather
    // than a heartbeat.
    assert_eq!(
        h.backend.runs("cmd_turn_before_switch"),
        1,
        "{:?}",
        h.backend.marks()
    );
}

// ---------------------------------------------------------------------------
// 4. One lane, both roads
// ---------------------------------------------------------------------------

/// Turn serialisation is a property of the conversation, not of the connection.
///
/// A relayed prompt arriving while a loopback turn is running on the same conversation waits for it,
/// because both go through the one `ConversationLanes` of the one `CommandCore`. If they did not, a
/// user who switched path mid-answer would have two agents writing into one checkout.
#[tokio::test]
async fn a_relayed_command_waits_behind_a_loopback_turn_on_the_same_conversation() {
    let h = Arc::new(Harness::boot().await);
    h.conversation(0);

    let release = h.backend.hold("cmd_loopback_turn_____");
    let first = {
        let h = Arc::clone(&h);
        tokio::spawn(async move {
            h.opened(
                &h.over_loopback(
                    "cmd_loopback_turn_____",
                    prompt("cmd_loopback_turn_____", "먼저", 0, h.now_ms()),
                )
                .await,
            )
        })
    };

    // Wait until the loopback turn is actually inside the backend, so that "the relayed one waited"
    // is a statement about the lane rather than about which task the runtime happened to poll.
    for _ in 0..200 {
        if h.backend.runs("cmd_loopback_turn_____") == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(h.backend.runs("cmd_loopback_turn_____"), 1, "the first turn started");

    let now_ms = h.now_ms();
    let relayed = h.relay_frame(
        "cmd_relayed_turn______",
        &prompt("cmd_relayed_turn______", "나중", 1, now_ms),
    );
    h.api.queue("cmd_relayed_turn______", relayed);
    let second = {
        let h = Arc::clone(&h);
        tokio::spawn(async move { h.remote.poll_once(DEPLOYMENT).await })
    };

    // Long enough that a lane-free path would have run it.
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(
        h.backend.runs("cmd_relayed_turn______"),
        0,
        "the relayed prompt is waiting for the lane: {:?}",
        h.backend.marks()
    );

    let _ = release.send(true);
    let direct = first.await.expect("the loopback turn finished");
    assert_eq!(direct["type"], "command.completed", "{direct}");
    assert_eq!(second.await.expect("the relayed pass finished"), PassOutcome::Ran);

    // No `start` between another command's `start` and its `end` — which is what one lane means.
    let marks = h.backend.marks();
    let position = |mark: &str| marks.iter().position(|m| m == mark).expect(mark);
    assert!(
        position("end cmd_loopback_turn_____") < position("start cmd_relayed_turn______"),
        "{marks:?}"
    );
}
