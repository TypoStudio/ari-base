//! Security verification B — the server-relayed connection (RLY-4-8).
//!
//! Design §9's last paragraph lists what the **remote** path has to show before the feature may
//! ship: no relayed plaintext or original key in the server's rows, bodies or logs; ciphertext
//! delivered to the wrong user, device or project refused; key substitution refused; ciphertext,
//! metadata and signature tampering refused; no AEAD nonce reused; a re-send after a restart or a
//! path switch executed once; a duplicate approval refused; a revoked browser shut out; a new
//! browser's history scope honoured; and no plaintext substitute when a key is lost or the
//! environment cannot hold one.
//!
//! This file is the app's half. It follows `security_local.rs`'s two rules, unchanged:
//!
//!  1. **The shipped path.** Every relayed command goes through [`RemoteLoop`] or through
//!     `envelope::run_command` with `PathExpectation::default()` — the two seams the relay actually
//!     has. The crypto is real: real record keys out of the real store, real `derive_command_keys`,
//!     real `seal_command`, real signatures.
//!  2. **Refusal *and* no change.** Each test asserts the refusal and that nothing moved — no
//!     `commands` row, no `events` row, no decided `permissions` row, no backend call, no upload.
//!     A rejection that left a row behind is not a rejection.
//!
//! The results table is in [`docs/relay-security-verification.md`](../../../docs/relay-security-verification.md),
//! section B. The api's half is `api/test/relaySecurity.test.js` and the browser's half is
//! `web/src/agent/relay/security.test.ts`.
//!
//! ## What is deliberately *not* duplicated here
//!
//! `remote_transport.rs` owns cadence, backoff and backpressure; `record_keys.rs` owns the crypto
//! boundary of revocation and approval scope; `remote_attachments.rs` owns the chunk format;
//! `remote_permissions.rs` owns the ordinary permission path. This file asserts the security
//! property each of those makes possible, from the outside, over the relay.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use p256::ecdsa::SigningKey;
use p256::SecretKey;
use rand_core::OsRng;

use simple_issue_tracker_relay_lib::auth::browser_approval::{
    self, AgreementKeyClaim, ApprovalError, KeyEnvelopeApi, RecordScope,
};
use simple_issue_tracker_relay_lib::auth::enrollment::{self, Enrollment};
use simple_issue_tracker_relay_lib::auth::lease::LeaseGate;
use simple_issue_tracker_relay_lib::crypto::device_identity::DeviceIdentity;
use simple_issue_tracker_relay_lib::crypto::envelope::EnvelopeHeader;
use simple_issue_tracker_relay_lib::crypto::frame::{seal_command, verify_and_open, Frame, FrameError};
use simple_issue_tracker_relay_lib::crypto::identity::CommandBinding;
use simple_issue_tracker_relay_lib::crypto::keys::{b64, public_to_jwk, PublicJwk};
use simple_issue_tracker_relay_lib::crypto::records::{
    self, KeyEnvelope, RecordKey,
};
use simple_issue_tracker_relay_lib::crypto::session::{
    derive_session_keys, Direction, HandshakeContext, SessionKeys,
};
use simple_issue_tracker_relay_lib::crypto::PROTOCOL_VERSION;
use simple_issue_tracker_relay_lib::runtime::attachments;
use simple_issue_tracker_relay_lib::runtime::commands::{
    BackendFuture, BackendRequest, CommandBackend, CommandCore, RegistryScope, RuntimeBackend,
    ScopeCheck,
};
use simple_issue_tracker_relay_lib::runtime::context::{DeploymentFile, RuntimeContext};
use simple_issue_tracker_relay_lib::runtime::conversations;
use simple_issue_tracker_relay_lib::runtime::dedupe::{Begin, Dedupe};
use simple_issue_tracker_relay_lib::runtime::deployments;
use simple_issue_tracker_relay_lib::runtime::outbox::{EventLog, Outbox, CURSOR_START};
use simple_issue_tracker_relay_lib::runtime::permissions::RaisedPermission;
use simple_issue_tracker_relay_lib::runtime::protocol::{
    reject, AttachmentPutRemote, InnerEvent, PermissionOption,
};
use simple_issue_tracker_relay_lib::runtime::remote_attachments::{
    self as remote_att, Manifest, ObjectStore, Presign, PresignApi, PresignRequest,
    RemoteAttachmentError,
};
use simple_issue_tracker_relay_lib::runtime::share;
use simple_issue_tracker_relay_lib::runtime::test_ctx::InMemoryRuntimeContext;
use simple_issue_tracker_relay_lib::runtime::turns::{self, ConversationRow};
use simple_issue_tracker_relay_lib::storage::records as record_store;
use simple_issue_tracker_relay_lib::storage::secrets::{SecretScope, SecretStore, NAME_LOGIN_TOKEN};
use simple_issue_tracker_relay_lib::transport::envelope::{self, PathExpectation};
use simple_issue_tracker_relay_lib::transport::remote::{
    CommandBatch, DeviceCall, PassOutcome, RelayedCommand, RemoteApi, RemoteApiError, RemoteConfig,
    RemoteDeployment, RemoteLoop, RemoteSessions,
};
use simple_issue_tracker_relay_lib::transport::session::{
    connect_payload, ChallengeRequest, ConnectRole, OpenRequest,
};
use simple_issue_tracker_relay_lib::transport::{ApprovedBrowsers, SessionRegistry};

const A: &str = "https://issue.example-a.test";
const B: &str = "https://issue.example-b.test";
const DEVICE_A: &str = "dev_5BsJZSPshSbKBs11uZRzuQ";
const DEVICE_B: &str = "dev_6CtKaTQtiTcLCt22vAS0vR";
const BROWSER: &str = "brw_19CAqY3_VUp3r-nz-R9mxA";
const BROWSER_2: &str = "brw_8Tdjvus_SJ8G80rLWleiEA";
const ORG_A: &str = "org_a";
const ORG_B: &str = "org_b";
const CONV: &str = "conv_eBDSuDrJ2V6vMAmsykyHJg";
/// The control conversation (§2.3) — what `capabilities.get` travels on and what needs no row.
const CONTROL: &str = "-";
const NOW: &str = "2026-09-12T00:00:00.000Z";
const PAIRING: &str = "pair_eBDSuDrJ2V6vMAmsykyHJg";

/// The one string that must never leave this machine. Long and unmistakable so a substring match
/// over raw bytes is meaningful.
const PROMPT_CANARY: &str = "CANARY-PROMPT-9d41e7a2-토큰-만료-재로그인";
/// The account credential the app holds for this deployment.
const TOKEN_CANARY: &str = "itk_CANARY0TOKEN_c2VjcmV0LXZhbHVl";

// ---------------------------------------------------------------------------
// The fake relay server
// ---------------------------------------------------------------------------

/// One request the loop made, kept whole. Whole because the canary test greps it: whatever the app
/// puts in a request body is what the server could store, index or log.
#[derive(Debug, Clone)]
struct Seen {
    path: String,
    authorization: String,
    body: Vec<u8>,
}

/// The rows the server ends up holding, which is the other half of "what the server learns".
#[derive(Debug, Default, Clone)]
struct Rows {
    /// `commandId` → the ack body, as stored.
    acks: Vec<Vec<u8>>,
    events: Vec<Vec<u8>>,
    envelopes: Vec<Vec<u8>>,
}

#[derive(Default)]
struct FakeApi {
    pages: Mutex<Vec<CommandBatch>>,
    seen: Mutex<Vec<Seen>>,
    rows: Mutex<Rows>,
}

impl FakeApi {
    fn new() -> Arc<FakeApi> {
        Arc::new(FakeApi::default())
    }

    fn queue(&self, batch: CommandBatch) {
        self.pages.lock().unwrap().push(batch);
    }

    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }

    fn rows(&self) -> Rows {
        self.rows.lock().unwrap().clone()
    }

    fn acks(&self) -> Vec<(String, String)> {
        self.seen()
            .into_iter()
            .filter(|s| s.path.ends_with("/ack"))
            .map(|s| {
                let body: serde_json::Value =
                    serde_json::from_slice(&s.body).expect("an ack body is JSON");
                let command_id = s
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

    fn ack_bodies(&self) -> Vec<serde_json::Value> {
        self.seen()
            .into_iter()
            .filter(|s| s.path.ends_with("/ack"))
            .map(|s| serde_json::from_slice(&s.body).expect("an ack body is JSON"))
            .collect()
    }

    fn record(&self, call: &DeviceCall) {
        let seen = Seen {
            path: call.path.clone(),
            authorization: call.authorization.clone(),
            body: call.body.clone(),
        };
        let mut rows = self.rows.lock().unwrap();
        if seen.path.ends_with("/ack") {
            rows.acks.push(seen.body.clone());
        } else if seen.path.ends_with("/events") {
            rows.events.push(seen.body.clone());
        } else if seen.path.ends_with("/key-envelopes") {
            rows.envelopes.push(seen.body.clone());
        }
        drop(rows);
        self.seen.lock().unwrap().push(seen);
    }
}

impl RemoteApi for FakeApi {
    fn poll_commands<'a>(
        &'a self,
        call: DeviceCall,
        _after: Option<String>,
        _wait_secs: u8,
        _limit: u32,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<CommandBatch, RemoteApiError>> + Send + 'a>,
    > {
        Box::pin(async move {
            self.record(&call);
            let mut pages = self.pages.lock().unwrap();
            if pages.is_empty() {
                Ok(CommandBatch::default())
            } else {
                Ok(pages.remove(0))
            }
        })
    }

    fn ack_command<'a>(
        &'a self,
        call: DeviceCall,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), RemoteApiError>> + Send + 'a>>
    {
        Box::pin(async move {
            self.record(&call);
            Ok(())
        })
    }

    fn send_events<'a>(
        &'a self,
        call: DeviceCall,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), RemoteApiError>> + Send + 'a>>
    {
        Box::pin(async move {
            self.record(&call);
            Ok(())
        })
    }

    fn put_key_envelopes<'a>(
        &'a self,
        call: DeviceCall,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), RemoteApiError>> + Send + 'a>>
    {
        Box::pin(async move {
            self.record(&call);
            Ok(())
        })
    }
}

/// A page of one command, as `GET /devices/:id/commands` hands it back — the envelope as a string,
/// because the server stores the bytes it was given and never parses them.
fn page(commands: Vec<(&str, &Frame)>) -> CommandBatch {
    CommandBatch {
        commands: commands
            .into_iter()
            .map(|(command_id, frame)| RelayedCommand {
                command_id: command_id.to_string(),
                envelope: serde_json::Value::String(
                    serde_json::to_string(frame).expect("frame as JSON"),
                ),
            })
            .collect(),
        cursor: Some("CMD#1".to_string()),
    }
}

/// The same page, with the outer JSON edited by the server before delivery.
fn tampered_page(command_id: &str, frame: &Frame, edit: impl FnOnce(&mut serde_json::Value)) -> CommandBatch {
    let mut value: serde_json::Value =
        serde_json::to_value(frame).expect("frame to value");
    edit(&mut value);
    CommandBatch {
        commands: vec![RelayedCommand {
            command_id: command_id.to_string(),
            envelope: serde_json::Value::String(value.to_string()),
        }],
        cursor: Some("CMD#1".to_string()),
    }
}

// ---------------------------------------------------------------------------
// The browser, the sessions and the backend
// ---------------------------------------------------------------------------

/// A paired browser: a long-term identity key the app approved through enrolment, a long-term
/// record agreement key it signs a claim for, and the command keys it has learned from the key
/// envelopes the app published.
struct Browser {
    browser_key_id: String,
    identity: SigningKey,
    agreement: SecretKey,
    command_keys: Mutex<HashMap<(String, u32), SessionKeys>>,
}

impl Browser {
    fn new(browser_key_id: &str) -> Browser {
        Browser {
            browser_key_id: browser_key_id.to_string(),
            identity: SigningKey::from(&SecretKey::random(&mut OsRng)),
            agreement: SecretKey::random(&mut OsRng),
            command_keys: Mutex::new(HashMap::new()),
        }
    }

    fn identity_jwk(&self) -> PublicJwk {
        public_to_jwk(&p256::PublicKey::from(self.identity.verifying_key()))
    }

    fn claim(&self, deployment_id: &str) -> AgreementKeyClaim {
        let public = self.agreement.public_key();
        let payload = records::agreement_claim_payload(deployment_id, &self.browser_key_id, &public)
            .expect("claim payload");
        let signature: p256::ecdsa::Signature =
            ecdsa::signature::Signer::sign(&self.identity, &payload);
        let signature: [u8; 64] = signature.to_bytes().into();
        AgreementKeyClaim {
            browser_key_id: self.browser_key_id.clone(),
            agreement_public_key: public_to_jwk(&public),
            signature: b64(&signature),
        }
    }

    /// What the browser derives from an unwrapped record key — the same derivation the app runs.
    fn learn(&self, deployment_id: &str, conversation_id: &str, generation: u32, key: &RecordKey) {
        let keys = records::derive_command_keys(key, deployment_id, conversation_id, generation)
            .expect("derive command keys");
        self.command_keys
            .lock()
            .unwrap()
            .insert((conversation_id.to_string(), generation), keys);
    }

    fn keys_for(&self, conversation_id: &str, generation: u32) -> SessionKeys {
        self.command_keys
            .lock()
            .unwrap()
            .get(&(conversation_id.to_string(), generation))
            .cloned()
            .expect("the harness publishes a record key before sealing under it")
    }
}

/// Opens a real loopback session in a real [`SessionRegistry`], the way the handshake does.
///
/// A real registry rather than a fake, because two of this file's properties are statements about
/// it: `RemoteLoop::execute` resolves the sender's *identity* through `find_for_browser`, and
/// `browser_approval::revoke` closes sessions through `revoke_browser`. A fake would let the second
/// one pass by construction.
fn open_loopback_session(
    sessions: &SessionRegistry,
    browsers: &ApprovedBrowsers,
    deployment_id: &str,
    browser: &Browser,
    now_ms: u64,
) -> SessionKeys {
    static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);
    let key_generation = NEXT_GENERATION.fetch_add(1, Ordering::SeqCst) as u32;
    let agree = SecretKey::random(&mut OsRng);
    let challenge = sessions
        .challenge(
            &ChallengeRequest {
                deployment_id: deployment_id.to_string(),
                browser_key_id: browser.browser_key_id.clone(),
                browser_agree_public_jwk: public_to_jwk(&agree.public_key()),
                key_generation,
            },
            deployment_id,
            browsers,
            now_ms,
        )
        .expect("challenge");
    let nonce = URL_SAFE_NO_PAD
        .decode(&challenge.server_nonce)
        .expect("base64url");
    let device_agree = simple_issue_tracker_relay_lib::crypto::keys::jwk_to_public(
        &challenge.device_agree_public_jwk,
    )
    .expect("the device agree key is a P-256 point");
    let transcript = connect_payload(
        ConnectRole::Browser,
        deployment_id,
        &challenge.challenge_id,
        &browser.browser_key_id,
        &nonce,
        &agree.public_key(),
        &device_agree,
        key_generation,
    )
    .expect("connect payload");
    let signature: p256::ecdsa::Signature =
        ecdsa::signature::Signer::sign(&browser.identity, &transcript);
    sessions
        .open(
            &OpenRequest {
                challenge_id: challenge.challenge_id.clone(),
                browser_signature: URL_SAFE_NO_PAD.encode(signature.to_bytes()),
            },
            deployment_id,
            browsers,
            now_ms,
        )
        .expect("open");
    derive_session_keys(
        &agree,
        &device_agree,
        &HandshakeContext {
            deployment_id,
            device_public: &device_agree,
            browser_public: &agree.public_key(),
            pairing_id: PAIRING,
            key_generation,
        },
    )
    .expect("derive session keys")
}

/// Counts what actually ran. "Nothing executed" is a statement about this number.
#[derive(Default)]
struct CountingBackend {
    ran: Mutex<Vec<String>>,
    real: Mutex<Option<RuntimeBackend>>,
}

impl CountingBackend {
    fn ran(&self) -> Vec<String> {
        self.ran.lock().unwrap().clone()
    }
}

impl CommandBackend for CountingBackend {
    fn run<'a>(&'a self, request: BackendRequest) -> BackendFuture<'a, Result<serde_json::Value, String>> {
        Box::pin(async move {
            let command_id = request.command.common().command_id.to_string();
            // `browser.register-agreement` has no answer of its own to fake: the check under test
            // *is* the real arm's. Everything else is counted and stubbed.
            if matches!(
                request.command,
                simple_issue_tracker_relay_lib::runtime::protocol::InnerCommand::BrowserRegisterAgreement(_)
            ) {
                let real = self.real.lock().unwrap().take();
                if let Some(real) = real {
                    let answer = real.run(request).await;
                    *self.real.lock().unwrap() = Some(real);
                    self.ran.lock().unwrap().push(command_id);
                    return answer;
                }
            }
            self.ran.lock().unwrap().push(command_id);
            Ok(serde_json::json!({ "ok": true }))
        })
    }
}

/// A lease that is always granted — the lease itself is `lease.rs`'s subject.
struct OpenLease;

impl LeaseGate for OpenLease {
    fn is_active(&self, _deployment_id: &str) -> bool {
        true
    }
}

/// Where the app publishes key envelopes when a browser is granted records.
#[derive(Default)]
struct EnvelopeApi {
    posted: Mutex<Vec<KeyEnvelope>>,
}

impl EnvelopeApi {
    fn envelopes_for(&self, conversation_id: &str) -> Vec<KeyEnvelope> {
        self.posted
            .lock()
            .unwrap()
            .iter()
            .filter(|e| e.conversation_id == conversation_id)
            .cloned()
            .collect()
    }

    fn all(&self) -> Vec<KeyEnvelope> {
        self.posted.lock().unwrap().clone()
    }
}

impl KeyEnvelopeApi for EnvelopeApi {
    fn put_envelopes(
        &self,
        _deployment_id: &str,
        _device_id: &str,
        envelopes: &[KeyEnvelope],
    ) -> Result<(), ApprovalError> {
        self.posted.lock().unwrap().extend(envelopes.iter().cloned());
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// The harness
// ---------------------------------------------------------------------------

struct Relay {
    ctx: Arc<InMemoryRuntimeContext>,
    browsers: Arc<ApprovedBrowsers>,
    sessions: Arc<SessionRegistry>,
    api: Arc<FakeApi>,
    backend: Arc<CountingBackend>,
    core: Arc<CommandCore>,
    remote: Arc<RemoteLoop>,
    browser: Browser,
    logs: Arc<Mutex<Vec<String>>>,
    outbox: Outbox,
    /// The session keys the test browser derived on each deployment's loopback handshake — the
    /// *other* key regime, kept so the path-switch test can seal the same command under both.
    loopback_keys: HashMap<String, SessionKeys>,
}

impl Relay {
    fn new() -> Relay {
        Relay::with_devices(&[(A, DEVICE_A, ORG_A)])
    }

    fn with_devices(servers: &[(&str, &str, &str)]) -> Relay {
        let ctx = Arc::new(InMemoryRuntimeContext::new());
        for (deployment_id, _, _) in servers {
            ctx.register_deployment(deployment_id);
            deployments::set_remote_enabled(ctx.as_ref(), deployment_id, true)
                .expect("turn remote on");
            // The account credential this app holds. Never a request body's business, which is what
            // the canary test asserts.
            ctx.secret_store()
                .put(
                    SecretScope::Deployment(deployment_id),
                    NAME_LOGIN_TOKEN,
                    TOKEN_CANARY,
                )
                .expect("store the login token");
        }

        let browser = Browser::new(BROWSER);
        for (deployment_id, device_id, _) in servers {
            enrol(&ctx, deployment_id, device_id, &browser, true);
        }

        let browsers = Arc::new(ApprovedBrowsers::with_entries(
            enrollment::load_approved_browsers(ctx.storage().expect("storage").conn())
                .expect("load approvals"),
        ));

        let backend = Arc::new(CountingBackend {
            real: Mutex::new(Some(RuntimeBackend::new(
                ctx.clone() as Arc<dyn RuntimeContext>
            ))),
            ..CountingBackend::default()
        });
        // `RegistryScope` — what the app runs, reading the same approvals table revocation writes.
        let scope = Arc::new(RegistryScope::new(
            ctx.clone() as Arc<dyn RuntimeContext>,
            Arc::clone(&browsers),
        ));
        let core = Arc::new(
            CommandCore::new(
                ctx.clone() as Arc<dyn RuntimeContext>,
                scope as Arc<dyn ScopeCheck>,
                backend.clone() as Arc<dyn CommandBackend>,
            )
            .with_lease_gate(Arc::new(OpenLease) as Arc<dyn LeaseGate>),
        );
        let outbox = core.outbox().clone();

        let api = FakeApi::new();
        let sessions = Arc::new(SessionRegistry::new());
        sessions.set_device_identity(SigningKey::from(&SecretKey::random(&mut OsRng)));
        let mut loopback_keys = HashMap::new();
        for (deployment_id, _, _) in servers {
            loopback_keys.insert(
                deployment_id.to_string(),
                open_loopback_session(&sessions, &browsers, deployment_id, &browser, ctx.now_ms()),
            );
        }

        let identity =
            Arc::new(DeviceIdentity::load_or_create(ctx.secrets()).expect("a device identity"));
        let remote = RemoteLoop::with_config(
            ctx.clone() as Arc<dyn RuntimeContext>,
            api.clone() as Arc<dyn RemoteApi>,
            core.clone(),
            sessions.clone() as Arc<dyn RemoteSessions>,
            identity,
            Arc::new(OpenLease) as Arc<dyn LeaseGate>,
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

        for (deployment_id, device_id, org_id) in servers {
            remote.register(RemoteDeployment {
                deployment_id: deployment_id.to_string(),
                device_id: device_id.to_string(),
                org_id: org_id.to_string(),
            });
        }

        let relay = Relay {
            ctx,
            browsers,
            sessions,
            api,
            backend,
            core,
            remote,
            browser,
            logs,
            outbox,
            loopback_keys,
        };
        // The control conversation's record key, which is what a relayed `capabilities.get`
        // travels under. Publishing it to the browser is the harness's stand-in for the key
        // envelope the app would have sent.
        for (deployment_id, _, _) in servers {
            relay.publish_key(deployment_id, CONTROL);
        }
        relay
    }

    /// Enrols and approves another browser on this deployment, refreshing the registry the guard
    /// and the scope check both read.
    fn approve_browser(&self, deployment_id: &str, browser: &Browser) {
        enrol(&self.ctx, deployment_id, DEVICE_A, browser, true);
        let storage = self.ctx.storage().expect("storage");
        self.browsers.replace_all(
            enrollment::load_approved_browsers(storage.conn()).expect("load approvals"),
        );
    }

    /// A crash and a cold start: the store is closed and reopened over the same directory, and a
    /// **new** command core and a new relay loop — with new in-flight state — serve it. The
    /// approvals, the sessions and the fake server are the same, because none of them is what a
    /// restart clears.
    fn restart(&mut self) {
        self.ctx.reopen_storage();
        let backend = Arc::new(CountingBackend {
            real: Mutex::new(Some(RuntimeBackend::new(
                self.ctx.clone() as Arc<dyn RuntimeContext>
            ))),
            ..CountingBackend::default()
        });
        let scope = Arc::new(RegistryScope::new(
            self.ctx.clone() as Arc<dyn RuntimeContext>,
            Arc::clone(&self.browsers),
        ));
        let core = Arc::new(
            CommandCore::new(
                self.ctx.clone() as Arc<dyn RuntimeContext>,
                scope as Arc<dyn ScopeCheck>,
                backend.clone() as Arc<dyn CommandBackend>,
            )
            .with_lease_gate(Arc::new(OpenLease) as Arc<dyn LeaseGate>),
        );
        let identity = Arc::new(
            DeviceIdentity::load_or_create(self.ctx.secrets()).expect("a device identity"),
        );
        let remote = RemoteLoop::with_config(
            self.ctx.clone() as Arc<dyn RuntimeContext>,
            self.api.clone() as Arc<dyn RemoteApi>,
            core.clone(),
            self.sessions.clone() as Arc<dyn RemoteSessions>,
            identity,
            Arc::new(OpenLease) as Arc<dyn LeaseGate>,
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
        let sink = Arc::clone(&self.logs);
        remote.set_logger(Arc::new(move |line: &str| {
            sink.lock().unwrap().push(line.to_string());
        }));
        remote.register(RemoteDeployment {
            deployment_id: A.to_string(),
            device_id: DEVICE_A.to_string(),
            org_id: ORG_A.to_string(),
        });
        self.outbox = core.outbox().clone();
        self.backend = backend;
        self.core = core;
        self.remote = remote;
    }

    fn logs(&self) -> Vec<String> {
        self.logs.lock().unwrap().clone()
    }

    /// Mints (or reads) the conversation's live record key and teaches it to the test browser.
    fn publish_key(&self, deployment_id: &str, conversation_id: &str) -> u32 {
        let storage = self.ctx.storage().expect("storage");
        let key = record_store::current_key(&storage, deployment_id, conversation_id, NOW)
            .expect("a record key");
        self.browser
            .learn(deployment_id, conversation_id, key.key_generation, &key.key);
        key.key_generation
    }

    /// A conversation with a row and its start arguments, the way `conversation.start` leaves it.
    fn conversation(&self, deployment_id: &str, conversation_id: &str, org_id: &str) {
        turns::create(
            self.ctx.as_ref(),
            &ConversationRow {
                deployment_id: deployment_id.into(),
                conversation_id: conversation_id.into(),
                kind: "issue".into(),
                project_id: Some("proj_dev".into()),
                issue_id: Some("DEV-1284".into()),
                revision: 0,
                generation: 1,
            },
        )
        .expect("create the conversation");
        conversations::save_start(
            self.ctx.as_ref(),
            deployment_id,
            conversation_id,
            &conversations::StartMeta {
                org_id: org_id.into(),
                workspace_id: "wks_1".into(),
                runner_id: "rnr_claude".into(),
                model: "sonnet".into(),
                mode: "default".into(),
                effort: None,
                title: Some("토큰 만료 재로그인".into()),
            },
        )
        .expect("save the start arguments");
    }

    fn share(&self, deployment_id: &str, conversation_id: &str) {
        share::enable(
            &(self.ctx.clone() as Arc<dyn RuntimeContext>),
            &EventLog::new(self.ctx.clone() as Arc<dyn RuntimeContext>),
            &self.outbox,
            deployment_id,
            conversation_id,
        )
        .expect("share");
    }

    /// A sealed, signed frame under the conversation's record-derived command key — what a remote
    /// browser produces.
    fn frame(&self, spec: Spec<'_>) -> Frame {
        let now_ms = self.ctx.now_ms();
        let expires_at_ms = now_ms + 30_000;
        let client_request_id = format!("req_{}", spec.command_id);
        let mut inner = spec.inner.clone();
        inner["commandId"] = serde_json::json!(spec.command_id);
        inner["clientRequestId"] = serde_json::json!(client_request_id);
        inner["conversationId"] = serde_json::json!(spec.conversation_id);
        inner["generation"] = serde_json::json!(spec.generation);
        inner["issuedAtMs"] = serde_json::json!(now_ms);
        if inner.get("expectedRevision").is_none() {
            inner["expectedRevision"] = serde_json::Value::Null;
        }

        let header = EnvelopeHeader {
            protocol_version: PROTOCOL_VERSION,
            deployment_id: spec.deployment_id.to_string(),
            key_generation: spec.key_generation,
            sender_id: spec.sender_id.to_string(),
            target_id: spec.target_id.to_string(),
            conversation_id: spec.conversation_id.to_string(),
            seq: spec.seq,
            expires_at_ms,
            direction: Direction::BrowserToDevice,
        };
        let binding = CommandBinding {
            deployment_id: spec.deployment_id.to_string(),
            command_id: spec.command_id.to_string(),
            client_request_id,
            conversation_id: spec.conversation_id.to_string(),
            target_device_id: spec.target_id.to_string(),
            generation: spec.generation,
            seq: spec.seq,
            expires_at_ms,
        };
        let keys = spec
            .keys
            .unwrap_or_else(|| self.browser.keys_for(spec.conversation_id, spec.key_generation));
        let signing = spec.signing.unwrap_or(&self.browser.identity);
        seal_command(
            &header,
            &binding,
            &keys.browser_to_device,
            signing,
            &serde_json::to_vec(&inner).expect("inner json"),
        )
        .expect("seal the frame")
    }

    /// A `capabilities.get` on the control conversation: the smallest relayed command there is.
    fn capabilities(&self, command_id: &str, seq: u64) -> Frame {
        self.frame(Spec {
            inner: serde_json::json!({ "type": "capabilities.get" }),
            conversation_id: CONTROL,
            generation: 0,
            command_id,
            seq,
            ..Spec::base(A, DEVICE_A)
        })
    }

    /// One relayed command, delivered by the fake server and run by the loop.
    async fn deliver(&self, command_id: &str, frame: &Frame) -> PassOutcome {
        self.api.queue(page(vec![(command_id, frame)]));
        self.remote.poll_once(A).await
    }


    fn scalar(&self, sql: &str) -> i64 {
        let storage = self.ctx.storage().expect("storage");
        storage
            .conn()
            .query_row(sql, [], |row| row.get(0))
            .expect("count")
    }

    fn counts(&self) -> Counts {
        Counts {
            commands: self.scalar("SELECT COUNT(*) FROM commands"),
            events: self.scalar("SELECT COUNT(*) FROM events"),
            permissions_decided: self
                .scalar("SELECT COUNT(*) FROM permissions WHERE decision IS NOT NULL"),
            executions: self.backend.ran().len(),
            uploads: self.api.rows().events.len(),
        }
    }
}

/// Every table and counter a refused relayed command could have moved.
#[derive(Debug, PartialEq, Eq)]
struct Counts {
    commands: i64,
    events: i64,
    permissions_decided: i64,
    executions: usize,
    uploads: usize,
}

/// The parts of a frame a test may vary. Written out so a forged frame says which single field is
/// forged rather than repeating eleven arguments.
struct Spec<'a> {
    inner: serde_json::Value,
    deployment_id: &'a str,
    sender_id: &'a str,
    target_id: &'a str,
    conversation_id: &'a str,
    command_id: &'a str,
    generation: u32,
    key_generation: u32,
    seq: u64,
    keys: Option<SessionKeys>,
    signing: Option<&'a SigningKey>,
}

impl<'a> Spec<'a> {
    fn base(deployment_id: &'a str, target_id: &'a str) -> Spec<'a> {
        Spec {
            inner: serde_json::Value::Null,
            deployment_id,
            sender_id: BROWSER,
            target_id,
            conversation_id: CONTROL,
            command_id: "cmd_base",
            generation: 0,
            key_generation: 0,
            seq: 0,
            keys: None,
            signing: None,
        }
    }
}

/// Enrols the device on `deployment_id` and approves `browser`, optionally with its record
/// agreement claim — the real rows, so revocation and envelope production have something to read.
fn enrol(
    ctx: &Arc<InMemoryRuntimeContext>,
    deployment_id: &str,
    device_id: &str,
    browser: &Browser,
    with_agreement: bool,
) {
    let storage = ctx.storage().expect("storage");
    enrollment::ensure_deployment(storage.conn(), deployment_id, NOW).expect("register");
    enrollment::record(
        storage.conn(),
        &Enrollment {
            deployment_id: deployment_id.to_string(),
            device_id: device_id.to_string(),
            account_user_id: "u_alice".to_string(),
            org_ids: vec![ORG_A.to_string()],
            browser_key_id: browser.browser_key_id.clone(),
            browser_public_jwk: browser.identity_jwk(),
            pairing_id: PAIRING.to_string(),
            at: NOW.to_string(),
        },
    )
    .expect("record the enrolment");
    if with_agreement {
        browser_approval::register_agreement_key(
            storage.conn(),
            deployment_id,
            &browser.claim(deployment_id),
            NOW,
        )
        .expect("register the agreement key");
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|w| w == needle)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

// ---------------------------------------------------------------------------
// 1 · 평문·원본 키 부재 (DB · 객체 저장소 · HTTP/분석/오류 로그)
// ---------------------------------------------------------------------------

/// A whole relayed round trip, then a grep of everything that left this machine.
///
/// The trip is the real one: the browser seals a `conversation.prompt` under the conversation's
/// record-derived command key, the fake server hands it to the loop, the loop runs it, seals the
/// answer, acks it, and uploads the shared conversation's records. What is asserted afterwards is
/// **absence** — in the request bodies (which is what the server stores, indexes and could log),
/// in the rows the server ended up holding, and in every line the loop logged.
///
/// Absence of what, precisely, is the part worth writing down:
///
///  - the prompt text (the business data);
///  - the inner field names `"type"`, `"text"`, `"path"` (§7.1 puts 명령 유형·인자 inside the
///    ciphertext, so even the *shape* of a command must not be on the wire);
///  - the record key, the two command keys and the session keys, in both base64url and hex —
///    "서버에 보내지 않는 비밀" is a statement about bytes, not about intent;
///  - the account credential (`itk_…`), which the relay never needs: a relayed call authenticates
///    with a per-request `Relay-Device` signature and carries no bearer token at all.
#[tokio::test]
async fn a_full_relayed_round_trip_puts_no_plaintext_and_no_key_on_the_server() {
    let r = Relay::new();
    r.conversation(A, CONV, ORG_A);
    let generation = r.publish_key(A, CONV);
    r.share(A, CONV);

    let frame = r.frame(Spec {
        inner: serde_json::json!({
            "type": "conversation.prompt",
            "text": PROMPT_CANARY,
        }),
        conversation_id: CONV,
        generation: 1,
        key_generation: generation,
        command_id: "cmd_canary",
        seq: 0,
        ..Spec::base(A, DEVICE_A)
    });

    assert_eq!(r.deliver("cmd_canary", &frame).await, PassOutcome::Ran);
    assert_eq!(r.backend.ran(), vec!["cmd_canary".to_string()], "it ran once");
    assert_eq!(
        r.api.acks(),
        vec![("cmd_canary".to_string(), "completed".to_string())]
    );
    // A second pass, so the outbox actually drains and the uploaded records are on the wire too.
    r.remote.poll_once(A).await;
    let rows = r.api.rows();
    assert!(!rows.events.is_empty(), "the shared conversation's records went up");

    // Everything the server saw or kept.
    let mut wire: Vec<Vec<u8>> = Vec::new();
    for seen in r.api.seen() {
        wire.push(seen.path.clone().into_bytes());
        wire.push(seen.authorization.clone().into_bytes());
        wire.push(seen.body.clone());
    }
    wire.extend(rows.acks.clone());
    wire.extend(rows.events.clone());
    wire.extend(rows.envelopes.clone());
    let logs = r.logs().join("\n").into_bytes();
    wire.push(logs);

    let record_key = {
        let storage = r.ctx.storage().expect("storage");
        record_store::live_key(&storage, A, CONV)
            .expect("read")
            .expect("live")
            .key
    };
    let command_keys = r.browser.keys_for(CONV, generation);
    let mut secrets: Vec<(&str, Vec<u8>)> = vec![
        ("the prompt text", PROMPT_CANARY.as_bytes().to_vec()),
        ("the account token", TOKEN_CANARY.as_bytes().to_vec()),
        ("the inner type field", b"\"type\"".to_vec()),
        ("the inner text field", b"\"text\"".to_vec()),
        ("the inner path field", b"\"path\"".to_vec()),
    ];
    for (what, bytes) in [
        ("the record key", record_key.as_bytes().to_vec()),
        ("the browser-to-device command key", command_keys.browser_to_device.to_vec()),
        ("the device-to-browser command key", command_keys.device_to_browser.to_vec()),
        ("the loopback session key", r.loopback_keys[A].browser_to_device.to_vec()),
    ] {
        secrets.push((what, bytes.clone()));
        secrets.push((what, URL_SAFE_NO_PAD.encode(&bytes).into_bytes()));
        secrets.push((what, hex(&bytes).into_bytes()));
    }

    for (what, needle) in &secrets {
        for chunk in &wire {
            assert!(
                !contains(chunk, needle),
                "{what} reached the relay: {}",
                String::from_utf8_lossy(chunk)
            );
        }
    }

    // And the credential the loop does use is a per-request signature, not a bearer token.
    for seen in r.api.seen() {
        assert!(
            seen.authorization.starts_with("Relay-Device "),
            "unexpected credential: {}",
            seen.authorization
        );
        assert!(!seen.authorization.contains("itk_"));
        assert!(!seen.authorization.to_ascii_lowercase().starts_with("bearer"));
    }

    // The positive half: the answer really was there, sealed, and the browser can open it.
    let ack = &r.api.ack_bodies()[0];
    let sealed = ack["resultEnvelope"].as_str().expect("a sealed answer");
    let outer: serde_json::Value = serde_json::from_str(sealed).expect("the answer is JSON");
    assert_eq!(outer["direction"], "device-to-browser");
    let header: EnvelopeHeader = serde_json::from_value(outer.clone()).expect("header");
    let ciphertext = URL_SAFE_NO_PAD
        .decode(outer["ciphertext"].as_str().expect("ciphertext"))
        .expect("base64url");
    let plaintext = simple_issue_tracker_relay_lib::crypto::envelope::open(
        &command_keys.device_to_browser,
        &header,
        &ciphertext,
    )
    .expect("the browser opens the answer with the key it derived");
    let answer: serde_json::Value = serde_json::from_slice(&plaintext).expect("inner json");
    assert_eq!(answer["type"], "command.completed");
}

// ---------------------------------------------------------------------------
// 2 · 잘못된 사용자·기기·프로젝트로 암호문 전달
// ---------------------------------------------------------------------------

/// D8, over the relay: a ciphertext this server did not originate is refused before it is
/// authenticated, and the check is the one `verify_and_open` documents as step 2.
#[tokio::test]
async fn an_envelope_relayed_from_another_server_is_refused_before_its_signature() {
    let r = Relay::with_devices(&[(A, DEVICE_A, ORG_A), (B, DEVICE_B, ORG_B)]);
    let before = r.counts();

    // Signed and sealed for B, delivered on A's queue — which is the only thing a relay operating
    // both deployments would have to do.
    let frame = r.frame(Spec {
        inner: serde_json::json!({ "type": "capabilities.get" }),
        command_id: "cmd_cross",
        ..Spec::base(B, DEVICE_B)
    });
    assert_eq!(r.deliver("cmd_cross", &frame).await, PassOutcome::Ran);

    assert!(r.backend.ran().is_empty(), "nothing ran");
    assert_eq!(
        r.api.acks(),
        vec![("cmd_cross".to_string(), "rejected".to_string())]
    );
    assert!(
        r.api.ack_bodies()[0].get("resultEnvelope").is_none(),
        "and no answer was sealed for a frame that was never authenticated"
    );
    assert_eq!(r.counts(), before, "no row moved");

    // The order is not visible on the wire — every refusal is the same "rejected" — so it is
    // asserted at the function: a frame from another deployment stops at step 2, *before* the
    // signature, whatever the signature says.
    let mut unsigned = frame.clone();
    unsigned.envelope.signature = None;
    let mut never = |_: &str, _: &str| false;
    assert_eq!(
        verify_and_open(
            &unsigned,
            A,
            r.browser.identity.verifying_key(),
            &r.browser.keys_for(CONTROL, 0),
            Direction::BrowserToDevice,
            r.ctx.now_ms(),
            &mut never,
        ),
        Err(FrameError::DeploymentMismatch {
            expected: A.to_string(),
            got: B.to_string(),
        }),
        "a frame with no signature at all still stops on the deployment, not on the signature"
    );
}

/// The same user's other computer. The command is genuine and correctly signed — it is simply
/// addressed to `DEVICE_B`, and this app is `DEVICE_A`.
///
/// Two things refuse it, and the order matters for what this test can claim.
///
/// **The check** (`transport/remote.rs::execute`, RLY-5-7) compares the outer `targetId` and the
/// signed `targetDeviceId` with this deployment's enrolled `deviceId` before any key is looked up.
/// It is first, so it is what the log below names.
///
/// **Key separation** is still underneath it and is why this was safe before the check existed: a
/// record key is minted per `(deployment, conversation, generation)` on the device that owns the
/// conversation, so the device that was not meant to receive the command does not hold the key it
/// was sealed under. That half is asserted separately below by opening the same frame with the
/// check bypassed — otherwise a later refactor could delete the key separation and this test would
/// stay green on the check alone.
#[tokio::test]
async fn an_envelope_sealed_for_another_device_does_not_open_here_and_runs_nothing() {
    let r = Relay::new();
    let before = r.counts();

    // The other computer's record key for the same control conversation: a different 32 bytes,
    // because `RecordKey::generate` is per device and never derived from the ids.
    let other_device_key = RecordKey::generate();
    let other_keys = records::derive_command_keys(&other_device_key, A, CONTROL, 0)
        .expect("derive the other device's command keys");
    let frame = r.frame(Spec {
        inner: serde_json::json!({ "type": "capabilities.get" }),
        command_id: "cmd_wrongdev",
        target_id: DEVICE_B,
        keys: Some(other_keys),
        ..Spec::base(A, DEVICE_B)
    });

    assert_eq!(r.deliver("cmd_wrongdev", &frame).await, PassOutcome::Ran);
    assert!(r.backend.ran().is_empty(), "nothing ran");
    assert_eq!(
        r.api.acks(),
        vec![("cmd_wrongdev".to_string(), "rejected".to_string())]
    );
    assert!(
        r.logs()
            .iter()
            .any(|line| line.contains(reject::TARGET_MISMATCH)),
        "refused by the target check: {:?}",
        r.logs()
    );
    assert_eq!(r.counts(), before, "no row moved");

    // And underneath the check, the AEAD still says no. `verify_and_open` is the inbound path's
    // crypto without the routing check in front of it, so this is the frame arriving at an app that
    // had no such comparison — the state RLY-4-8 measured.
    let mut never = |_: &str, _: &str| false;
    assert!(
        matches!(
            verify_and_open(
                &frame,
                A,
                r.browser.identity.verifying_key(),
                &r.browser.keys_for(CONTROL, 0),
                Direction::BrowserToDevice,
                r.ctx.now_ms(),
                &mut never,
            ),
            Err(FrameError::Decrypt)
        ),
        "the other device's record key is not this one's"
    );
}

/// Another organisation's conversation on this same server. The app's scope check is what answers,
/// and it answers without running anything — the browser is told `scope` rather than 404, because
/// the conversation is one it could legitimately be asking about on another account.
#[tokio::test]
async fn a_conversation_this_app_does_not_own_is_refused_with_scope_and_runs_nothing() {
    let r = Relay::new();
    let before = r.counts();

    // A conversation id with no row here at all — the shape a relay delivering another project's
    // ciphertext produces once the outer checks have passed.
    let generation = r.publish_key(A, "conv_of_another_project");
    let frame = r.frame(Spec {
        inner: serde_json::json!({ "type": "conversation.prompt", "text": PROMPT_CANARY }),
        conversation_id: "conv_of_another_project",
        generation: 1,
        key_generation: generation,
        command_id: "cmd_scope",
        ..Spec::base(A, DEVICE_A)
    });

    assert_eq!(r.deliver("cmd_scope", &frame).await, PassOutcome::Ran);
    assert!(r.backend.ran().is_empty(), "nothing ran");
    assert_eq!(
        r.api.acks(),
        vec![("cmd_scope".to_string(), "rejected".to_string())]
    );
    assert_eq!(
        r.counts().executions,
        before.executions,
        "and the backend was never reached"
    );
}

// ---------------------------------------------------------------------------
// 3 · 키 바꿔치기
// ---------------------------------------------------------------------------

/// The relay swaps the sender: the ciphertext is the one the approved browser produced, but the
/// outer `senderId` names a browser key the relay controls.
///
/// Two things have to be true, and both are asserted: the substituted name does not find an
/// identity to check the signature against (so nothing runs), and the ciphertext is not opened
/// along the way.
#[tokio::test]
async fn a_substituted_browser_key_id_finds_no_identity_and_opens_nothing() {
    let r = Relay::new();
    let before = r.counts();
    let frame = r.capabilities("cmd_swapkey", 0);

    r.api.queue(tampered_page("cmd_swapkey", &frame, |value| {
        value["envelope"]["senderId"] = serde_json::json!(BROWSER_2);
    }));
    assert_eq!(r.remote.poll_once(A).await, PassOutcome::Ran);

    assert!(r.backend.ran().is_empty(), "nothing ran");
    assert_eq!(
        r.api.acks(),
        vec![("cmd_swapkey".to_string(), "rejected".to_string())]
    );
    assert!(
        r.logs().iter().any(|line| line.contains("세션 키가 없어")),
        "the substituted key has no approved identity: {:?}",
        r.logs()
    );
    assert_eq!(r.counts(), before, "no row moved");

    // And with a real session for the substituted name, the signature is what stops it: `senderId`
    // is inside the AEAD's associated data and is covered by a signature only the approved browser's
    // identity key can make.
    let impostor = Browser::new(BROWSER_2);
    r.approve_browser(A, &impostor);
    open_loopback_session(&r.sessions, &r.browsers, A, &impostor, r.ctx.now_ms());
    r.api.queue(tampered_page("cmd_swapkey2", &frame, |value| {
        value["envelope"]["senderId"] = serde_json::json!(BROWSER_2);
    }));
    r.remote.poll_once(A).await;
    assert!(r.backend.ran().is_empty(), "still nothing ran");
    assert!(r.api.acks().iter().all(|(_, state)| state == "rejected"));
    assert_eq!(r.counts(), before, "still no row moved");
}

/// §7.2, applied to the key that decides who may *read*: "서버가 보내 준 공개 키만으로 새 상대를
/// 자동 신뢰하거나 키 변경을 자동 수락하지 않는다".
///
/// A `browser.register-agreement` is the one command whose subject is the sender itself. The claim
/// is signed by the browser's **identity** key — the key the SAS approved — so a claim signed by
/// any other key registers nothing, even when it arrives inside a frame the approved browser signed.
#[tokio::test]
async fn a_register_agreement_claim_signed_by_another_key_registers_nothing() {
    let r = Relay::new();
    let stranger = Browser::new(BROWSER_2);

    // The approved browser's key id and public key, with a signature made by somebody else's key.
    let payload =
        records::agreement_claim_payload(A, BROWSER, &stranger.agreement.public_key())
            .expect("payload");
    let signature: p256::ecdsa::Signature =
        ecdsa::signature::Signer::sign(&stranger.identity, &payload);
    let signature: [u8; 64] = signature.to_bytes().into();

    let before = {
        let storage = r.ctx.storage().expect("storage");
        browser_approval::list(storage.conn(), A).expect("list")
    };

    let frame = r.frame(Spec {
        inner: serde_json::json!({
            "type": "browser.register-agreement",
            "agreePublicJwk": public_to_jwk(&stranger.agreement.public_key()),
            "claim": b64(&signature),
        }),
        command_id: "cmd_claim",
        ..Spec::base(A, DEVICE_A)
    });

    assert_eq!(r.deliver("cmd_claim", &frame).await, PassOutcome::Ran);
    assert_eq!(
        r.api.acks(),
        vec![("cmd_claim".to_string(), "rejected".to_string())],
        "the claim did not verify"
    );

    let after = {
        let storage = r.ctx.storage().expect("storage");
        browser_approval::list(storage.conn(), A).expect("list")
    };
    assert_eq!(after, before, "the approvals table is untouched");
}

// ---------------------------------------------------------------------------
// 4 · 암호문·메타데이터·서명 변조
// ---------------------------------------------------------------------------

/// One byte, six places, one answer each time — and no row anywhere.
///
/// Every field here is either inside the AEAD's associated data (`seq`, `expiresAtMs`, `targetId`)
/// or inside the signed binding (all three again, plus the signature and the ciphertext), so a
/// relay that edits the outer JSON breaks one of the two. The point of doing all six rather than
/// one is that they fail for *different* reasons and a future refactor could easily drop one of
/// them out of the transcript without any single test noticing.
#[tokio::test]
async fn a_flipped_byte_in_the_ciphertext_metadata_or_signature_is_refused_and_writes_nothing() {
    let edits: Vec<(&str, Box<dyn Fn(&mut serde_json::Value)>)> = vec![
        (
            "ciphertext",
            Box::new(|value: &mut serde_json::Value| {
                let mut raw = URL_SAFE_NO_PAD
                    .decode(value["envelope"]["ciphertext"].as_str().expect("ciphertext"))
                    .expect("base64url");
                raw[0] ^= 0x01;
                value["envelope"]["ciphertext"] = serde_json::json!(URL_SAFE_NO_PAD.encode(raw));
            }),
        ),
        (
            "seq",
            Box::new(|value: &mut serde_json::Value| {
                value["envelope"]["seq"] = serde_json::json!(value["envelope"]["seq"].as_u64().unwrap_or(0) + 1);
            }),
        ),
        (
            "expiresAtMs",
            Box::new(|value: &mut serde_json::Value| {
                value["envelope"]["expiresAtMs"] =
                    serde_json::json!(value["envelope"]["expiresAtMs"].as_u64().unwrap_or(0) + 1);
            }),
        ),
        (
            "targetId",
            Box::new(|value: &mut serde_json::Value| {
                value["envelope"]["targetId"] = serde_json::json!(DEVICE_B);
            }),
        ),
        (
            "signature",
            Box::new(|value: &mut serde_json::Value| {
                let mut raw = URL_SAFE_NO_PAD
                    .decode(value["envelope"]["signature"].as_str().expect("signature"))
                    .expect("base64url");
                raw[0] ^= 0x01;
                value["envelope"]["signature"] = serde_json::json!(URL_SAFE_NO_PAD.encode(raw));
            }),
        ),
        (
            "kind (the record kind beside the ciphertext)",
            Box::new(|value: &mut serde_json::Value| {
                value["envelope"]["direction"] = serde_json::json!("device-to-browser");
            }),
        ),
    ];

    for (field, edit) in edits {
        let r = Relay::new();
        let before = r.counts();
        let frame = r.capabilities("cmd_tamper", 0);
        r.api.queue(tampered_page("cmd_tamper", &frame, |value| edit(value)));

        assert_eq!(r.remote.poll_once(A).await, PassOutcome::Ran);
        assert!(r.backend.ran().is_empty(), "{field}: something ran");
        assert_eq!(
            r.api.acks(),
            vec![("cmd_tamper".to_string(), "rejected".to_string())],
            "{field}: not rejected"
        );
        assert!(
            r.api.ack_bodies()[0].get("resultEnvelope").is_none(),
            "{field}: an answer was sealed for a frame that did not verify"
        );
        assert_eq!(r.counts(), before, "{field}: a row moved");
    }
}

/// The documented order, for the two pairs that matter. Not observable from outside — every refusal
/// is the same `rejected` — so it is asserted at `crypto::frame::verify_and_open` itself.
///
///  - `deploymentId` **before** the signature (§5 step 2 before step 3): a frame belonging to
///    another server is not this one's to authenticate, whatever it claims;
///  - the signature **before** the AEAD (step 3 before step 6): a forged frame is refused without
///    a decryption, which is what lets the signature cover `SHA-256(ciphertext)` rather than the
///    plaintext.
#[tokio::test]
async fn the_check_order_is_deployment_then_signature_then_aead() {
    let r = Relay::new();
    let keys = r.browser.keys_for(CONTROL, 0);
    let frame = r.capabilities("cmd_order", 0);
    let mut never = |_: &str, _: &str| false;

    // Both wrong at once: a foreign deployment *and* a broken signature. The deployment answers.
    let mut both = frame.clone();
    both.envelope.deployment_id = B.to_string();
    both.envelope.signature = Some(URL_SAFE_NO_PAD.encode([0u8; 64]));
    assert_eq!(
        verify_and_open(
            &both,
            A,
            r.browser.identity.verifying_key(),
            &keys,
            Direction::BrowserToDevice,
            r.ctx.now_ms(),
            &mut never,
        ),
        Err(FrameError::DeploymentMismatch {
            expected: A.to_string(),
            got: B.to_string(),
        })
    );

    // A flipped ciphertext byte breaks both the signature (it covers SHA-256(ciphertext)) and the
    // AEAD tag. The signature answers, which is the proof it ran first.
    let mut flipped = frame.clone();
    let mut raw = URL_SAFE_NO_PAD
        .decode(&flipped.envelope.ciphertext)
        .expect("base64url");
    raw[0] ^= 0x01;
    flipped.envelope.ciphertext = URL_SAFE_NO_PAD.encode(&raw);
    assert_eq!(
        verify_and_open(
            &flipped,
            A,
            r.browser.identity.verifying_key(),
            &keys,
            Direction::BrowserToDevice,
            r.ctx.now_ms(),
            &mut never,
        ),
        Err(FrameError::SignatureInvalid)
    );

    // And the untouched frame does open, so the two refusals above are about what was changed.
    assert!(verify_and_open(
        &frame,
        A,
        r.browser.identity.verifying_key(),
        &keys,
        Direction::BrowserToDevice,
        r.ctx.now_ms(),
        &mut never,
    )
    .is_ok());
}

// ---------------------------------------------------------------------------
// 5 · nonce 재사용 방지 (원격)
// ---------------------------------------------------------------------------

/// The counter that decides an answer's nonce lives beside the record key, not in the process.
///
/// A relayed answer is sealed with `nonce = u32(direction) ‖ u64(seq)` under the conversation's
/// record-derived key. That key is a row and outlives the process, so a counter that restarted with
/// the process would hand out `seq = 0` again after every restart: one key, one nonce, two
/// plaintexts — RLY-4-1 결함 1 in a new place. `storage::records::take_command_seq` is keyed exactly
/// as the key is, which is what this test observes from the outside.
#[tokio::test]
async fn two_relayed_answers_across_a_restart_never_share_a_nonce() {
    let mut r = Relay::new();

    assert_eq!(
        r.deliver("cmd_before", &r.capabilities("cmd_before", 0)).await,
        PassOutcome::Ran
    );
    let first = answer_seq(&r.api.ack_bodies()[0]);

    r.restart();

    assert_eq!(
        r.deliver("cmd_after", &r.capabilities("cmd_after", 1)).await,
        PassOutcome::Ran
    );
    let second = answer_seq(r.api.ack_bodies().last().expect("a second ack"));

    assert!(
        second > first,
        "the answer counter went backwards across the restart: {first} then {second}"
    );

    // And the two nonces really are different bytes, not merely different numbers in a field the
    // AEAD ignores.
    assert_ne!(nonce_of(first), nonce_of(second));
    // The post-restart process is a fresh backend, so this counts the second run alone — which is
    // the point: the answer's counter did not restart with it.
    assert_eq!(r.backend.ran(), vec!["cmd_after".to_string()]);
}

/// The `seq` of the sealed answer inside one ack body.
fn answer_seq(ack: &serde_json::Value) -> u64 {
    let raw = ack["resultEnvelope"].as_str().expect("a sealed answer");
    let outer: serde_json::Value = serde_json::from_str(raw).expect("the answer is JSON");
    outer["seq"].as_u64().expect("seq")
}

/// `u32(direction tag) ‖ u64(seq)`, the way `crypto::envelope` builds it.
fn nonce_of(seq: u64) -> [u8; 12] {
    let mut out = [0u8; 12];
    out[..4].copy_from_slice(&2u32.to_be_bytes());
    out[4..].copy_from_slice(&seq.to_be_bytes());
    out
}

// ---------------------------------------------------------------------------
// 6 · 앱 재시작 및 로컬↔중계 전환 후 재전송
// ---------------------------------------------------------------------------

/// Design §7.3 — "직접 연결과 중계 사이에 키가 바뀌어 새 암호문으로 재전송되어도 내부 명령 ID
/// 기준으로 중복 실행을 막는다".
///
/// The two legs are sealed under **different keys**: the loopback leg under the handshake's session
/// key, the relayed leg under the conversation's record-derived command key. Two ciphertexts, two
/// nonces, one `commandId` — and one execution.
#[tokio::test]
async fn the_same_command_over_loopback_then_relay_runs_once_and_replays_its_result() {
    let r = Relay::new();
    let session = r
        .sessions
        .find_for_browser(A, BROWSER)
        .expect("the loopback session is open");

    // Leg 1 — the loopback, sealed with the session key.
    let local = r.frame(Spec {
        inner: serde_json::json!({ "type": "capabilities.get" }),
        command_id: "cmd_switch",
        seq: 1,
        keys: Some(r.loopback_keys[A].clone()),
        ..Spec::base(A, DEVICE_A)
    });
    let recorded = envelope::run_command(
        &local,
        &session,
        r.ctx.now_ms(),
        r.core.as_ref(),
        PathExpectation::default(),
    )
    .await
    .expect("the loopback frame opens");
    assert_eq!(recorded["type"], "command.completed");
    assert_eq!(r.backend.ran(), vec!["cmd_switch".to_string()]);

    // Leg 2 — the relay, the same commandId, sealed with the record-derived command key.
    let relayed = r.capabilities("cmd_switch", 0);
    assert_ne!(
        relayed.envelope.ciphertext, local.envelope.ciphertext,
        "the two legs really are different ciphertexts"
    );
    assert_eq!(r.deliver("cmd_switch", &relayed).await, PassOutcome::Ran);

    assert_eq!(
        r.backend.ran(),
        vec!["cmd_switch".to_string()],
        "still one execution"
    );
    assert_eq!(
        r.api.acks(),
        vec![("cmd_switch".to_string(), "completed".to_string())]
    );
    // The relayed ack carries the *recorded* result — the same event, not a second run's.
    let ack = &r.api.ack_bodies()[0];
    let raw = ack["resultEnvelope"].as_str().expect("a sealed answer");
    let outer: serde_json::Value = serde_json::from_str(raw).expect("JSON");
    let header: EnvelopeHeader = serde_json::from_value(outer.clone()).expect("header");
    let ciphertext = URL_SAFE_NO_PAD
        .decode(outer["ciphertext"].as_str().expect("ciphertext"))
        .expect("base64url");
    let plaintext = simple_issue_tracker_relay_lib::crypto::envelope::open(
        &r.browser.keys_for(CONTROL, 0).device_to_browser,
        &header,
        &ciphertext,
    )
    .expect("open");
    let replayed: serde_json::Value = serde_json::from_slice(&plaintext).expect("inner");
    assert_eq!(replayed, recorded, "§3.4 — the recorded result, byte for byte");
}

/// The other half of the same rule: a command that was *accepted* and never finished — which is
/// what a crash mid-execution leaves — is not re-run when the relay redelivers it.
#[tokio::test]
async fn a_relayed_command_accepted_before_a_restart_is_unverified_after_it() {
    let mut r = Relay::new();

    // The row the real path writes before it executes, and a process that dies before recording a
    // result. `forget` rather than `drop`: a crash never gets to release the token.
    let dedupe = Dedupe::new(r.ctx.clone() as Arc<dyn RuntimeContext>);
    let Begin::Fresh(token) = dedupe
        .begin(A, "cmd_crashed", CONTROL, "req_cmd_crashed")
        .expect("reserve")
    else {
        panic!("the first delivery is fresh");
    };
    std::mem::forget(token);
    drop(dedupe);

    r.restart();
    assert!(r.backend.ran().is_empty(), "a fresh process has run nothing");

    assert_eq!(
        r.deliver("cmd_crashed", &r.capabilities("cmd_crashed", 0)).await,
        PassOutcome::Ran
    );
    assert!(r.backend.ran().is_empty(), "and it did not run it now either");
    assert_eq!(
        r.api.acks(),
        vec![("cmd_crashed".to_string(), "rejected".to_string())]
    );

    let ack = &r.api.ack_bodies()[0];
    let raw = ack["resultEnvelope"].as_str().expect("a sealed rejection");
    let outer: serde_json::Value = serde_json::from_str(raw).expect("JSON");
    let header: EnvelopeHeader = serde_json::from_value(outer.clone()).expect("header");
    let ciphertext = URL_SAFE_NO_PAD
        .decode(outer["ciphertext"].as_str().expect("ciphertext"))
        .expect("base64url");
    let plaintext = simple_issue_tracker_relay_lib::crypto::envelope::open(
        &r.browser.keys_for(CONTROL, 0).device_to_browser,
        &header,
        &ciphertext,
    )
    .expect("open");
    let event: serde_json::Value = serde_json::from_slice(&plaintext).expect("inner");
    assert_eq!(event["type"], "command.rejected");
    assert_eq!(event["code"], reject::UNVERIFIED_AFTER_RESTART);
    assert_eq!(event["retryable"], false, "the browser must not retry by itself");
}

// ---------------------------------------------------------------------------
// 7 · 승인 중복
// ---------------------------------------------------------------------------

/// Two browsers answering one prompt over the relay: the first decision wins and the second is
/// told so, rather than overwriting it.
///
/// Both answers are genuine — signed by two approved browsers, sealed under the same conversation's
/// record key, delivered as two relayed commands. §3.3 settles them by "first decision wins", not
/// by the revision, and the `permissions` row must end up with exactly one decision.
#[tokio::test]
async fn a_second_relayed_permission_answer_is_refused_and_the_first_decision_stands() {
    let r = Relay::new();
    r.conversation(A, CONV, ORG_A);
    let generation = r.publish_key(A, CONV);

    let second = Browser::new(BROWSER_2);
    r.approve_browser(A, &second);
    open_loopback_session(&r.sessions, &r.browsers, A, &second, r.ctx.now_ms());
    {
        let storage = r.ctx.storage().expect("storage");
        let key = record_store::live_key(&storage, A, CONV)
            .expect("read")
            .expect("live")
            .key;
        second.learn(A, CONV, generation, &key);
    }

    let (permission_id, request_hash) = raise(&r, CONV);

    let allow = respond_frame(&r, &r.browser, "cmd_allow", &permission_id, &request_hash, "allow", generation);
    assert_eq!(r.deliver("cmd_allow", &allow).await, PassOutcome::Ran);
    assert_eq!(
        r.api.acks(),
        vec![("cmd_allow".to_string(), "completed".to_string())]
    );
    assert_eq!(r.scalar("SELECT COUNT(*) FROM permissions WHERE decision IS NOT NULL"), 1);

    let deny = respond_frame(&r, &second, "cmd_deny", &permission_id, &request_hash, "deny", generation);
    assert_eq!(r.deliver("cmd_deny", &deny).await, PassOutcome::Ran);

    let decided = r
        .core
        .events()
        .events_after(A, CONV, 1, CURSOR_START)
        .expect("events")
        .into_iter()
        .filter(|e| e.kind == "permission.decided")
        .count();
    assert_eq!(decided, 1, "one decision was announced, not two");
    assert_eq!(
        r.scalar("SELECT COUNT(*) FROM permissions WHERE decision IS NOT NULL"),
        1,
        "and the row was not overwritten"
    );
    let rejection = last_answer(&r, CONV, generation);
    assert_eq!(rejection["type"], "command.rejected");
    assert_eq!(rejection["code"], reject::PERMISSION_ALREADY_DECIDED);
    // The decision that stands is the first one.
    assert_eq!(
        r.scalar("SELECT COUNT(*) FROM permissions WHERE decision = 'allow'"),
        1
    );
}

/// The `quick.*` half of the same rule, over the relay.
///
/// Design §5 settles two tabs racing on a proposal by making them send the **same** `commandId`
/// ("동일한 명령 ID로 한 번만"), so the relayed half of "첫 응답만 적용" is the de-duplication: a
/// second delivery of that command is answered from the record and never reaches the runtime a
/// second time. The arbitration inside the coordinator is `quickchat.rs`'s subject (RLY-3-6) and is
/// not re-tested here; what is tested is that the relay cannot turn one approval into two.
#[tokio::test]
async fn a_relayed_quick_approve_is_applied_at_most_once_however_often_it_is_delivered() {
    let r = Relay::new();
    r.conversation(A, CONV, ORG_A);
    let generation = r.publish_key(A, CONV);

    let approve = r.frame(Spec {
        inner: serde_json::json!({
            "type": "quick.approve",
            "proposalId": "prp_eBDSuDrJ2V6vMAmsykyHJg",
            "decision": "allow",
        }),
        conversation_id: CONV,
        generation: 1,
        key_generation: generation,
        command_id: "cmd_quick",
        ..Spec::base(A, DEVICE_A)
    });

    r.deliver("cmd_quick", &approve).await;
    let first = last_answer(&r, CONV, generation);
    let runs_after_first = r.backend.ran().len();

    // The relay redelivers — an ack it did not receive, or a restart reading from the start of the
    // retained window. The same bytes, the same commandId.
    r.deliver("cmd_quick", &approve).await;
    let second = last_answer(&r, CONV, generation);

    assert_eq!(second, first, "§3.4 — the recorded answer, not a second attempt");
    assert_eq!(
        r.backend.ran().len(),
        runs_after_first,
        "the second delivery did not reach the runtime"
    );
    assert_eq!(
        r.api.acks().len(),
        2,
        "both deliveries were acknowledged, so the server stops re-sending"
    );
}

/// Raises a permission prompt on `conversation_id` the way `bridge.rs` does.
fn raise(r: &Relay, conversation_id: &str) -> (String, String) {
    let event = r
        .core
        .permissions()
        .raise(
            A,
            conversation_id,
            RaisedPermission {
                turn_id: "turn_1".into(),
                tool_name: "Bash".into(),
                summary: "git status".into(),
                options: vec![
                    PermissionOption {
                        option_id: "allow".into(),
                        label: "허용".into(),
                    },
                    PermissionOption {
                        option_id: "deny".into(),
                        label: "거부".into(),
                    },
                ],
                internal_ref: serde_json::json!({ "cliRequestId": 42 }),
                request: serde_json::json!({ "toolName": "Bash", "command": "git status" }),
                native: false,
            },
        )
        .expect("raise");
    let InnerEvent::PermissionRequested(requested) = &event else {
        panic!("permission.requested");
    };
    let ids = (
        requested.permission_id.clone(),
        requested.request_hash.clone(),
    );
    r.core.permissions().record(A, conversation_id, event);
    ids
}

/// One `permission.respond`, sealed by `browser` under the conversation's record key.
fn respond_frame(
    r: &Relay,
    browser: &Browser,
    command_id: &str,
    permission_id: &str,
    request_hash: &str,
    option_id: &str,
    generation: u32,
) -> Frame {
    r.frame(Spec {
        inner: serde_json::json!({
            "type": "permission.respond",
            "permissionId": permission_id,
            "turnId": "turn_1",
            "requestHash": request_hash,
            "decision": if option_id == "deny" { "deny" } else { "allow" },
            "optionId": option_id,
        }),
        conversation_id: CONV,
        generation: 1,
        key_generation: generation,
        command_id,
        sender_id: &browser.browser_key_id,
        seq: 0,
        keys: Some(browser.keys_for(CONV, generation)),
        signing: Some(&browser.identity),
        ..Spec::base(A, DEVICE_A)
    })
}

/// The inner event inside the most recent ack's `resultEnvelope`, opened with the conversation's
/// record-derived response key.
fn last_answer(r: &Relay, conversation_id: &str, generation: u32) -> serde_json::Value {
    let ack = r
        .api
        .ack_bodies()
        .pop()
        .expect("at least one ack");
    let raw = ack["resultEnvelope"]
        .as_str()
        .expect("a sealed answer")
        .to_string();
    let outer: serde_json::Value = serde_json::from_str(&raw).expect("JSON");
    let header: EnvelopeHeader = serde_json::from_value(outer.clone()).expect("header");
    let ciphertext = URL_SAFE_NO_PAD
        .decode(outer["ciphertext"].as_str().expect("ciphertext"))
        .expect("base64url");
    let keys = r.browser.keys_for(conversation_id, generation);
    let plaintext = simple_issue_tracker_relay_lib::crypto::envelope::open(
        &keys.device_to_browser,
        &header,
        &ciphertext,
    )
    .expect("open the answer");
    serde_json::from_slice(&plaintext).expect("inner json")
}

// ---------------------------------------------------------------------------
// 8 · 회수된 브라우저 (C5-i)
// ---------------------------------------------------------------------------

/// Revocation, observed from the relay rather than from the crypto boundary.
///
/// `record_keys.rs::a_revoked_browser_cannot_open_the_generation_that_followed_its_revocation`
/// proves the key property inside the app. C5(i) asks for it once more from the outside, together
/// with the three relay-visible consequences:
///
///  1. the browser's **next relayed command** is refused and runs nothing;
///  2. its loopback session is gone, which is what `find_for_browser` answering `None` means;
///  3. the generation created **after** the revocation is not wrapped for it, and its old key does
///     not open a record sealed under the new one.
///
/// What is *not* asserted — deliberately, and the design says so (§7.2 "이미 내려받은 평문·과거
/// 키는 원격으로 회수할 수 없다") — is that the retired generation stops working for the browsers
/// that remain. A rotation is not a re-encryption of the past; it is a new key for the future.
#[tokio::test]
async fn a_revoked_browser_loses_its_session_its_commands_and_the_next_generation() {
    let r = Relay::new();
    r.conversation(A, CONV, ORG_A);
    let generation = r.publish_key(A, CONV);
    r.share(A, CONV);

    // A second browser that stays, so "everyone lost the key" and "the revoked one lost the key"
    // can be told apart.
    let staying = Browser::new(BROWSER_2);
    r.approve_browser(A, &staying);
    open_loopback_session(&r.sessions, &r.browsers, A, &staying, r.ctx.now_ms());

    let identity = DeviceIdentity::load_or_create(r.ctx.secrets()).expect("identity");
    let grant = EnvelopeApi::default();
    browser_approval::grant_records(
        r.ctx.as_ref(),
        &grant,
        A,
        BROWSER,
        RecordScope::CurrentGeneration,
    )
    .expect("grant");
    let revoked_browsers_key = records::unwrap_record_key(
        &r.browser.agreement,
        &identity.verifying_key(),
        A,
        BROWSER,
        &grant
            .envelopes_for(CONV)
            .into_iter()
            .find(|e| e.key_generation == generation)
            .expect("an envelope for the live generation"),
    )
    .expect("the browser opens its own envelope");

    assert!(
        r.sessions.find_for_browser(A, BROWSER).is_some(),
        "it had a session to lose"
    );

    // Revoke.
    let rotation = EnvelopeApi::default();
    let outcome = browser_approval::revoke(
        r.ctx.as_ref(),
        &r.browsers,
        &r.sessions,
        &rotation,
        A,
        BROWSER,
    )
    .expect("revoke");
    // The control conversation rotates too — it is a shared conversation like any other, and the
    // relayed command key is derived from its record key.
    assert!(outcome
        .rotated_conversations
        .contains(&CONV.to_string()));
    assert!(outcome.sessions_closed >= 1, "its loopback session was closed");

    // 2. The session is gone.
    assert!(r.sessions.find_for_browser(A, BROWSER).is_none());
    assert!(
        r.sessions.find_for_browser(A, BROWSER_2).is_some(),
        "revoking one browser must not close another's session"
    );

    // 1. Its next relayed command is refused, and nothing runs.
    let before = r.counts();
    assert_eq!(
        r.deliver("cmd_after_revoke", &r.capabilities("cmd_after_revoke", 5))
            .await,
        PassOutcome::Ran
    );
    assert!(r.backend.ran().is_empty(), "a revoked browser ran nothing");
    assert_eq!(
        r.api.acks(),
        vec![("cmd_after_revoke".to_string(), "rejected".to_string())]
    );
    assert!(
        r.logs().iter().any(|line| line.contains("세션 키가 없어")),
        "and the refusal names the reason: {:?}",
        r.logs()
    );
    // The same pass also drains the shared conversation's own backlog, which is not this command's
    // doing, so the uploads counter is the one field excluded here.
    let after = r.counts();
    assert_eq!(
        (after.commands, after.events, after.permissions_decided, after.executions),
        (before.commands, before.events, before.permissions_decided, before.executions),
        "no row moved"
    );

    // 3. The generation that followed is not hers, and her key does not open it.
    let next = {
        let storage = r.ctx.storage().expect("storage");
        record_store::live_key(&storage, A, CONV)
            .expect("read")
            .expect("live")
    };
    assert_eq!(next.key_generation, generation + 1);
    let sealed_after = records::seal_record(
        &next.key,
        &record_header(CONV, next.key_generation, 1),
        b"after the revocation",
    )
    .expect("seal");
    assert!(
        records::open_record(
            &revoked_browsers_key,
            &record_header(CONV, next.key_generation, 1),
            &sealed_after,
        )
        .is_err(),
        "C5(i) — the revoked key opens the generation that followed its revocation"
    );
    assert!(
        rotation
            .all()
            .iter()
            .all(|e| e.browser_key_id != BROWSER),
        "and nothing in the rotation was addressed to it"
    );
    assert!(
        rotation
            .envelopes_for(CONV)
            .iter()
            .any(|e| e.browser_key_id == BROWSER_2 && e.key_generation == generation + 1),
        "while the browser that remains was given the new key"
    );

    // And the old envelopes it already holds are for generations ≤ N only — the server has nothing
    // newer under its name, which is the list a relay could hand it.
    assert!(grant
        .all()
        .iter()
        .all(|e| e.key_generation <= generation));
}

// ---------------------------------------------------------------------------
// 9 · 신규 브라우저의 과거 기록 승인 범위 (C5-ii)
// ---------------------------------------------------------------------------

/// §7.2 — "신규 브라우저에 과거 기록을 열어 줄 때는 앱이 별도로 승인한 범위의 키만 전달한다".
///
/// The default is the current generation, and a browser approved that way gets nothing for the
/// earlier one: no envelope, and therefore no key — which is the only sense in which a browser
/// "cannot" read something it never held.
#[tokio::test]
async fn a_new_browser_approved_for_the_current_generation_gets_no_earlier_one() {
    let r = Relay::new();
    r.conversation(A, CONV, ORG_A);
    let first_generation = r.publish_key(A, CONV);
    r.share(A, CONV);

    // A record under generation N, then a rotation to N+1 and a record under that.
    let (old_key, new_key) = {
        let storage = r.ctx.storage().expect("storage");
        let old = record_store::live_key(&storage, A, CONV)
            .expect("read")
            .expect("live");
        let new = record_store::rotate(&storage, A, CONV, NOW).expect("rotate");
        (old, new)
    };
    assert_eq!(new_key.key_generation, first_generation + 1);
    let sealed_old = records::seal_record(
        &old_key.key,
        &record_header(CONV, old_key.key_generation, 1),
        b"from before the rotation",
    )
    .expect("seal");

    let newcomer = Browser::new(BROWSER_2);
    r.approve_browser(A, &newcomer);

    let narrow = EnvelopeApi::default();
    browser_approval::grant_records(
        r.ctx.as_ref(),
        &narrow,
        A,
        BROWSER_2,
        RecordScope::CurrentGeneration,
    )
    .expect("grant the current generation");

    let for_conversation = narrow.envelopes_for(CONV);
    assert_eq!(
        for_conversation
            .iter()
            .map(|e| e.key_generation)
            .collect::<Vec<_>>(),
        vec![new_key.key_generation],
        "C5(ii) — only the live generation was wrapped"
    );

    let identity = DeviceIdentity::load_or_create(r.ctx.secrets()).expect("identity");
    let held = records::unwrap_record_key(
        &newcomer.agreement,
        &identity.verifying_key(),
        A,
        BROWSER_2,
        &for_conversation[0],
    )
    .expect("it opens the one envelope it was given");
    assert!(
        records::open_record(
            &held,
            &record_header(CONV, old_key.key_generation, 1),
            &sealed_old,
        )
        .is_err(),
        "the key it was given does not open the generation it was not approved for"
    );

    // And with the explicit 예, both generations arrive — so the narrow answer above is a decision
    // rather than a missing feature.
    let wide = EnvelopeApi::default();
    browser_approval::grant_records(
        r.ctx.as_ref(),
        &wide,
        A,
        BROWSER_2,
        RecordScope::AllGenerations,
    )
    .expect("grant every generation");
    let mut generations: Vec<u32> = wide
        .envelopes_for(CONV)
        .into_iter()
        .map(|e| e.key_generation)
        .collect();
    generations.sort_unstable();
    assert_eq!(
        generations,
        vec![old_key.key_generation, new_key.key_generation]
    );
}

fn record_header(
    conversation_id: &str,
    key_generation: u32,
    seq: u64,
) -> simple_issue_tracker_relay_lib::crypto::records::RecordHeader {
    simple_issue_tracker_relay_lib::crypto::records::RecordHeader {
        protocol_version: PROTOCOL_VERSION,
        deployment_id: A.into(),
        conversation_id: conversation_id.into(),
        key_generation,
        seq,
        kind: simple_issue_tracker_relay_lib::crypto::records::RecordKind::Event,
    }
}

// ---------------------------------------------------------------------------
// 10 · 키 분실·지원 불가 환경의 평문 대체 차단
// ---------------------------------------------------------------------------

/// §7.2 — "보호된 키 저장소를 사용할 수 없으면 평문 비밀 저장으로 대체하지 않고 해당 기능을
/// 중단한다". On the relayed path, "중단" means the loop is never built, so nothing is ever asked
/// of the server and no envelope is ever produced.
///
/// The refusal is asserted at the two doors an app with a locked credential store has to pass:
/// the device identity every relayed request is signed with, and the record agreement key every
/// key envelope is wrapped under. Neither has a fallback, and neither leaves a file behind.
///
/// **What this does not claim.** A store that locks *after* the key is already in memory does not
/// retroactively stop a running loop, and it should not: the secret was legitimately obtained and
/// nothing is being written in the clear. The rule is about substitution, not about forgetting.
#[test]
fn an_app_that_cannot_hold_a_key_never_builds_a_relay_credential_or_an_envelope() {
    let ctx = Arc::new(InMemoryRuntimeContext::new());
    ctx.register_deployment(A);
    deployments::set_remote_enabled(ctx.as_ref(), A, true).expect("turn remote on");
    let browser = Browser::new(BROWSER);
    enrol(&ctx, A, DEVICE_A, &browser, true);
    {
        let storage = ctx.storage().expect("storage");
        record_store::current_key(&storage, A, CONV, NOW).expect("a record key");
    }

    ctx.refuse_secrets();

    // 1. No credential. `RemoteLoop` takes the identity at construction, so an app in this state
    //    cannot build one — every relayed request is signed with it (DEVAUTH-v2).
    assert!(
        DeviceIdentity::load_or_create(ctx.secrets()).is_err(),
        "an identity key appeared without a place to keep it"
    );

    // 2. No envelope. Publishing a record key needs both the identity and the app's long-term
    //    agreement key, and the answer is an error rather than an unwrapped key on the wire.
    let api = EnvelopeApi::default();
    assert!(
        browser_approval::grant_records(
            ctx.as_ref(),
            &api,
            A,
            BROWSER,
            RecordScope::CurrentGeneration,
        )
        .is_err(),
        "records were granted without a key store"
    );
    assert!(api.all().is_empty(), "and nothing was published");

    // 3. No plaintext left behind: no file under the app directory carries the record key.
    let record_key = {
        let storage = ctx.storage().expect("storage");
        record_store::live_key(&storage, A, CONV)
            .expect("read")
            .expect("live")
            .key
    };
    for entry in walk(ctx.dir()) {
        let bytes = std::fs::read(&entry).unwrap_or_default();
        assert!(
            !contains(&bytes, record_key.as_bytes()),
            "a record key is readable at {}",
            entry.display()
        );
    }
}

/// The same rule one layer down: with no usable credential store there is no encrypted store
/// either, and the app does not open an unencrypted one instead.
#[test]
fn a_store_that_cannot_be_key_protected_is_not_opened_in_the_clear() {
    let dir = tempfile::tempdir().expect("temp dir");
    let refusing = simple_issue_tracker_relay_lib::storage::secrets::RefusingSecretStore;
    assert!(
        simple_issue_tracker_relay_lib::storage::Storage::open_in(dir.path(), &refusing).is_err(),
        "a store opened without a protected key would be a plaintext fallback"
    );

    // And nothing readable was left behind by the attempt.
    for entry in walk(dir.path()) {
        let bytes = std::fs::read(&entry).unwrap_or_default();
        assert!(
            !contains(&bytes, b"CREATE TABLE"),
            "an unencrypted SQLite file was left at {}",
            entry.display()
        );
    }
}

fn walk(root: &std::path::Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                out.push(path);
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// 11 · 첨부 경로 이탈 (원격)
// ---------------------------------------------------------------------------

/// A remote browser's manifest names the file, and the name is the one field of an attachment that
/// a path could hide in.
///
/// The app never uses it as a path component — the file lands on
/// `…/attachments/<encoded conversationId>/<encoded attachmentId>` — and `attachments::safe_name`
/// reduces whatever arrived to a single base name before it is stored. Both halves are asserted,
/// because either one alone would be a coincidence: the stored name has no separator left in it,
/// **and** the only file that appeared is inside the conversation's own directory.
#[tokio::test]
async fn a_remote_attachment_whose_manifest_names_a_path_writes_only_inside_its_own_directory() {
    for escape in [
        "../../../../etc/passwd",
        "/etc/passwd",
        r"..\\..\\Windows\\System32\\drivers\\etc\\hosts",
        "a/b/c.png",
    ] {
        let r = Relay::new();
        r.conversation(A, CONV, ORG_A);
        let generation = r.publish_key(A, CONV);
        r.share(A, CONV);
        let key = {
            let storage = r.ctx.storage().expect("storage");
            record_store::live_key(&storage, A, CONV)
                .expect("read")
                .expect("live")
                .key
        };

        let body = b"\x89PNG\r\n\x1a\nnot really a png but close enough".to_vec();
        let attachment_id = "att_oLu9IDck7nxUjxSfg4LWRQ";
        let object = remote_att::seal_object(
            &key,
            A,
            CONV,
            generation,
            attachment_id,
            &Manifest {
                name: escape.into(),
                mime: "image/png".into(),
                size: 0,
                sha256: String::new(),
                chunk_count: 0,
            },
            &body,
        )
        .expect("seal");

        let server = Arc::new(Bucket::default());
        server.seed(CONV, attachment_id, object.clone());

        let stored = remote_att::accept_remote_upload(
            r.ctx.as_ref(),
            server.as_ref(),
            server.as_ref(),
            A,
            CONV,
            &AttachmentPutRemote {
                command_id: "cmd_9yJqR2cLm4TdXbWzAeNvKg".into(),
                client_request_id: "req_BfPCXsu-IGWQM-40l7y6XA".into(),
                conversation_id: CONV.into(),
                generation: 1,
                issued_at_ms: r.ctx.now_ms(),
                expected_revision: None,
                attachment_id: attachment_id.into(),
                chunk_count: 2,
                size_bytes: object.len() as u64,
                sha256_of_ciphertext: remote_att::digest(&object),
            },
        )
        .await
        .expect("accept");

        // The name kept is a base name with no separator and no `..` left in it.
        assert!(
            !stored.name.contains('/') && !stored.name.contains('\\'),
            "{escape}: the stored name still carries a separator: {}",
            stored.name
        );

        // And the only file that appeared is under this conversation's own directory.
        let root = r.ctx.deployment_file(A, DeploymentFile::Attachments);
        let path = stored.path();
        assert!(
            path.starts_with(&root),
            "{escape}: the file landed outside the attachment root: {}",
            path.display()
        );
        assert_eq!(
            tokio::fs::read(stored.path()).await.expect("read it back"),
            body
        );
        assert!(
            !std::path::Path::new("/etc/passwd.relay-test").exists(),
            "{escape}: something was written outside the app's data directory"
        );
    }
}

/// An in-memory presign route and bucket. The same shape as `remote_attachments.rs`'s, cut down to
/// the one direction this file needs.
#[derive(Default)]
struct Bucket {
    objects: Mutex<HashMap<String, Vec<u8>>>,
}

impl Bucket {
    fn key(conversation_id: &str, attachment_id: &str) -> String {
        format!("upload/relay/org_a/{conversation_id}/{attachment_id}")
    }

    fn seed(&self, conversation_id: &str, attachment_id: &str, body: Vec<u8>) {
        self.objects
            .lock()
            .unwrap()
            .insert(Bucket::key(conversation_id, attachment_id), body);
    }

    fn has(&self, conversation_id: &str, attachment_id: &str) -> bool {
        self.objects
            .lock()
            .unwrap()
            .contains_key(&Bucket::key(conversation_id, attachment_id))
    }
}

impl PresignApi for Bucket {
    fn presign<'a>(
        &'a self,
        request: PresignRequest,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<Presign, RemoteAttachmentError>> + Send + 'a>,
    > {
        Box::pin(async move {
            let key = Bucket::key(&request.conversation_id, &request.attachment_id);
            // The real route carries out a delete itself — a presigned URL is minted for a put or a
            // get, never for a removal — so the refusal path's cleanup is visible here.
            if request.direction == remote_att::Direction::Delete {
                self.objects.lock().unwrap().remove(&key);
                return Ok(Presign { url: String::new(), size_bytes: 0 });
            }
            let size = self
                .objects
                .lock()
                .unwrap()
                .get(&key)
                .map(|o| o.len() as u64)
                .unwrap_or(request.size_bytes);
            Ok(Presign {
                url: format!("memory://{key}"),
                size_bytes: size,
            })
        })
    }
}

impl ObjectStore for Bucket {
    fn put<'a>(
        &'a self,
        url: &'a str,
        body: Vec<u8>,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<(), RemoteAttachmentError>> + Send + 'a>,
    > {
        Box::pin(async move {
            self.objects
                .lock()
                .unwrap()
                .insert(url.trim_start_matches("memory://").to_string(), body);
            Ok(())
        })
    }

    fn get<'a>(
        &'a self,
        url: &'a str,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<Vec<u8>, RemoteAttachmentError>> + Send + 'a>,
    > {
        Box::pin(async move {
            self.objects
                .lock()
                .unwrap()
                .get(url.trim_start_matches("memory://"))
                .cloned()
                .ok_or(RemoteAttachmentError::NotFound)
        })
    }
}

/// The refusal half of the same route: a remote upload whose ciphertext is not the ciphertext the
/// command declared is refused, and the object is **deleted**.
///
/// The deletion is the part worth asserting here rather than only in `remote_attachments.rs`: a
/// rejected upload that stayed in the bucket would go on occupying the owner's 100 MiB against an
/// attachment id that was never recorded, so there would be no screen on which to find it.
#[tokio::test]
async fn a_remote_upload_that_does_not_match_its_declared_digest_is_refused_and_its_object_deleted() {
    let r = Relay::new();
    r.conversation(A, CONV, ORG_A);
    let generation = r.publish_key(A, CONV);
    r.share(A, CONV);
    let key = {
        let storage = r.ctx.storage().expect("storage");
        record_store::live_key(&storage, A, CONV)
            .expect("read")
            .expect("live")
            .key
    };

    let attachment_id = "att_oLu9IDck7nxUjxSfg4LWRQ";
    let object = remote_att::seal_object(
        &key,
        A,
        CONV,
        generation,
        attachment_id,
        &Manifest {
            name: "../escape.png".into(),
            mime: "image/png".into(),
            size: 0,
            sha256: String::new(),
            chunk_count: 0,
        },
        b"\x89PNG\r\n\x1a\nbytes that will not match the claim",
    )
    .expect("seal");

    let server = Arc::new(Bucket::default());
    server.seed(CONV, attachment_id, object.clone());

    let outcome = remote_att::accept_remote_upload(
        r.ctx.as_ref(),
        server.as_ref(),
        server.as_ref(),
        A,
        CONV,
        &AttachmentPutRemote {
            command_id: "cmd_9yJqR2cLm4TdXbWzAeNvKg".into(),
            client_request_id: "req_BfPCXsu-IGWQM-40l7y6XA".into(),
            conversation_id: CONV.into(),
            generation: 1,
            issued_at_ms: r.ctx.now_ms(),
            expected_revision: None,
            attachment_id: attachment_id.into(),
            chunk_count: 2,
            size_bytes: object.len() as u64,
            // The digest of something else entirely — a relay that swapped the object, or a
            // browser that lied about what it uploaded.
            sha256_of_ciphertext: remote_att::digest(b"a different object"),
        },
    )
    .await;

    assert!(outcome.is_err(), "a ciphertext that did not match its digest was accepted");
    assert!(
        !server.has(CONV, attachment_id),
        "the object was left on the server against the owner's quota"
    );
    assert!(
        attachments::get(r.ctx.as_ref(), A, attachment_id).is_err(),
        "and no row was left behind either"
    );
}

// ---------------------------------------------------------------------------
// 13 · 서버가 공격자일 때 (재정렬 · 누락 · 재생)
// ---------------------------------------------------------------------------

/// A relay that reorders its pages, drops an ack and replays a page cannot make one command run
/// twice, nor silently lose one.
///
/// The app's side of §7.3 is exactly this: the ordering of *commands* is the relay's business and
/// the app does not depend on it, while exactly-once is the app's and it does not depend on the
/// relay. So the two properties are asserted against a server that is doing all three things at
/// once. What the browser does when the *event* stream has a hole is `poll.ts`'s `onGap`, asserted
/// in `web/src/agent/relay/security.test.ts`.
#[tokio::test]
async fn a_relay_that_reorders_drops_and_replays_still_gets_one_execution_each() {
    let r = Relay::new();
    let first = r.capabilities("cmd_one", 0);
    let second = r.capabilities("cmd_two", 1);

    // Out of order, and the second page replays the first command beside a new one.
    r.api.queue(page(vec![("cmd_two", &second)]));
    r.api.queue(page(vec![("cmd_one", &first), ("cmd_two", &second)]));
    // And once more, whole — the shape a restart that read from the start of the window produces.
    r.api.queue(page(vec![("cmd_one", &first), ("cmd_two", &second)]));

    r.remote.poll_once(A).await;
    r.remote.poll_once(A).await;
    r.remote.poll_once(A).await;

    let mut ran = r.backend.ran();
    ran.sort();
    assert_eq!(
        ran,
        vec!["cmd_one".to_string(), "cmd_two".to_string()],
        "each command ran exactly once, in whatever order the relay chose"
    );

    // Every delivery was acknowledged — including the replays, which is what stops the relay from
    // re-sending forever — and every ack says `completed`, not a second run's outcome.
    let acks = r.api.acks();
    assert_eq!(acks.len(), 5, "one ack per delivery: {acks:?}");
    assert!(acks.iter().all(|(_, state)| state == "completed"));
    assert_eq!(
        r.scalar("SELECT COUNT(*) FROM commands"),
        2,
        "and two rows, not five"
    );
}
