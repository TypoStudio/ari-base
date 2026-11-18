//! 계약 동등성 — the same command, down both roads, with the same answer (RLY-4-9).
//!
//! The ticket's completion condition is one sentence: re-run RLY-2-10's and RLY-3-10's scenarios
//! against a **remote** target and get the same result. This file is the machine half of that. It
//! takes every one of the 52 inner commands of §3.2, sends it through the **loopback** path (a real
//! listener, a real handshake, session keys) and through the **relayed** path (`RemoteLoop` over a
//! fake `RemoteApi`, record-derived command keys), and asserts that the two answers are the same
//! message.
//!
//! Three properties, and each one is a way the two roads could have drifted apart:
//!
//!  1. **The outcome.** For every command type, either an identical `command.completed` — the inner
//!     result JSON compared field for field, with the minted ids and the clock taken out — or an
//!     identical `command.rejected`: same `code`, same `retryable`, same sentence. A refusal that
//!     differs is as much a divergence as a success that differs, which is why both are compared
//!     rather than only the happy half.
//!  2. **The events.** What the app *recorded* for the conversation is the same sequence of event
//!     types on both paths. An outcome that matched while one road recorded an extra `turn.started`
//!     would be a browser showing a different transcript depending on how it connected.
//!  3. **The native-only commands refuse identically.** `runners.add`, `runners.update` and
//!     `workspace.register-root` end at a dialog on the target computer (design §3), and being
//!     remote does not make that dialog reachable. With nobody at the machine to answer,
//!     `ScriptedNativeUi` gives `Unavailable` — so both paths must answer `native_confirm_required`
//!     and store nothing. Being remote must not turn that into a silent success **or** into a
//!     different refusal.
//!
//! **Where the commands come from.** `desktop/protocol/fixtures/*.json` already holds one message per
//! §3.2 command — that is `protocol.rs`'s own contract test — so the table here is read from disk
//! rather than typed again. A command added without a fixture fails `every_fixture_inner_round_trips`
//! first; a command added *with* one lands in this file automatically.
//!
//! **What is deliberately the same on both sides.** Two `InMemoryRuntimeContext`s, each registered
//! with the same deployment, the same approved browser, the same conversation row, the same
//! [`RuntimeBackend`] and the same `RegistryScope`. The only difference between the two worlds is
//! the road a command travels on, which is the point: anything that comes out different is
//! attributable to the transport and to nothing else.
//!
//! **What is deliberately *not* faked.** The relayed side opens its frames with
//! [`envelope::run_command`] by way of `RemoteLoop::poll_once`, which is the same function the
//! loopback route calls. So this file is not asserting that two copies of a handler agree; it is
//! asserting that the two *entrances* to one handler hand it the same command and hand the same
//! answer back out.

use std::cell::Cell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use p256::ecdsa::SigningKey;
use p256::SecretKey;
use rand_core::OsRng;
use serde_json::{json, Value};

use simple_issue_tracker_relay_lib::auth::lease::LeaseGate;
use simple_issue_tracker_relay_lib::crypto::device_identity::DeviceIdentity;
use simple_issue_tracker_relay_lib::crypto::envelope::EnvelopeHeader;
use simple_issue_tracker_relay_lib::crypto::frame::seal_command;
use simple_issue_tracker_relay_lib::crypto::identity::CommandBinding;
use simple_issue_tracker_relay_lib::crypto::records::derive_command_keys;
use simple_issue_tracker_relay_lib::crypto::session::{Direction, SessionKeys};
use simple_issue_tracker_relay_lib::crypto::PROTOCOL_VERSION;
use simple_issue_tracker_relay_lib::runtime::commands::{
    CommandBackend, CommandCore, RegistryScope, RuntimeBackend, ScopeCheck,
};
use simple_issue_tracker_relay_lib::runtime::context::RuntimeContext;
use simple_issue_tracker_relay_lib::runtime::deployments;
use simple_issue_tracker_relay_lib::runtime::outbox::{EventLog, CURSOR_START};
use simple_issue_tracker_relay_lib::runtime::protocol::InnerCommand;
use simple_issue_tracker_relay_lib::runtime::test_ctx::InMemoryRuntimeContext;
use simple_issue_tracker_relay_lib::runtime::turns::{self, ConversationRow};
use simple_issue_tracker_relay_lib::storage::records as record_store;
use simple_issue_tracker_relay_lib::transport::remote::{
    CommandBatch, DeviceCall, PassOutcome, RelayedCommand, RemoteApi, RemoteApiError, RemoteConfig,
    RemoteDeployment, RemoteLoop, RemoteSessions,
};
use simple_issue_tracker_relay_lib::transport::session::Session;
use simple_issue_tracker_relay_lib::transport::{
    ApprovedBrowsers, InMemoryHost, LocalTransportConfig, LocalTransportHandle, TransportHost,
};

mod common;
use common::{open_sealed, send, FrameSpec, TestBrowser};

const DEPLOYMENT: &str = "https://issue.example-a.test";
const BROWSER_KEY_ID: &str = "brw_19CAqY3_VUp3r-nz-R9mxA";
const PAIRING_ID: &str = "pair_eBDSuDrJ2V6vMAmsykyHJg";
const DEVICE_ID: &str = "dev_5BsJZSPshSbKBs11uZRzuQ";
/// The conversation the fixtures name, pre-created in both worlds at revision 0, generation 1.
const CONVERSATION: &str = "conv_eBDSuDrJ2V6vMAmsykyHJg";
/// The control envelope (§2.3) — no row, no revision, no turn.
const CONTROL: &str = "-";
/// Where `conversation.start` is allowed to actually create something.
///
/// Not [`CONVERSATION`]: that row exists already, so a start against it would only ever be the
/// duplicate-row refusal, and "both paths refuse a duplicate the same way" is a weaker statement
/// than "both paths create the same conversation".
const FRESH_CONVERSATION: &str = "conv_rly49equivalence__";
const NOW_ISO: &str = "2026-09-12T00:00:00.000Z";

/// Long enough that reaching it means a hang rather than a slow machine.
const BUDGET: Duration = Duration::from_secs(120);

// ---------------------------------------------------------------------------
// The table
// ---------------------------------------------------------------------------

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../protocol/fixtures")
}

/// One row of the table: a §3.2 command as the contract fixture spells it.
struct Case {
    type_name: String,
    conversation_id: String,
    generation: u32,
    inner: Value,
}

/// Every command fixture, sorted by `type`, with the conversation each one is run against.
///
/// Sorted rather than read in directory order so the two worlds execute the identical sequence —
/// revisions and event sequence numbers are cumulative, so "the same commands" is only half of it;
/// they have to arrive in the same order too.
fn table() -> Vec<Case> {
    let mut cases = Vec::new();
    for entry in std::fs::read_dir(fixtures_dir()).expect("the fixture directory") {
        let path = entry.expect("a directory entry").path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let text = std::fs::read_to_string(&path).expect("read the fixture");
        let value: Value = serde_json::from_str(&text).expect("the fixture is JSON");
        let inner = value["inner"].clone();
        let type_name = inner["type"].as_str().expect("a type").to_string();
        // The directory holds events too; they have no command path to compare.
        if !InnerCommand::type_names().contains(&type_name.as_str()) {
            continue;
        }

        let conversation_id = if type_name == "conversation.start" {
            FRESH_CONVERSATION.to_string()
        } else if inner["conversationId"].as_str() == Some(CONTROL) {
            CONTROL.to_string()
        } else {
            CONVERSATION.to_string()
        };
        let generation = if conversation_id == CONTROL { 0 } else { 1 };
        cases.push(Case {
            type_name,
            conversation_id,
            generation,
            inner,
        });
    }
    cases.sort_by(|a, b| a.type_name.cmp(&b.type_name));
    assert_eq!(
        cases.len(),
        InnerCommand::type_names().len(),
        "every §3.2 command needs a fixture to be compared through"
    );
    cases
}

impl Case {
    /// The fixture, re-stamped so both worlds send the identical bytes.
    ///
    /// `expectedRevision` is set to `null` — "run unconditionally" (§3.3) — rather than to the
    /// fixture's own number, because a revision is a fact about a live conversation and the fixture
    /// was written against a different one. Pinning it would make this file a test of arithmetic
    /// rather than of equivalence, and the revision *is* still compared: it comes back on every
    /// `command.completed` and both worlds have to answer the same one.
    fn inner_at(&self, index: usize, now_ms: u64) -> Value {
        let mut inner = self.inner.clone();
        let map = inner.as_object_mut().expect("an object");
        map.insert("commandId".into(), json!(format!("cmd_eq{index:020}")));
        map.insert("clientRequestId".into(), json!(format!("req_eq{index:020}")));
        map.insert("conversationId".into(), json!(self.conversation_id));
        map.insert("generation".into(), json!(self.generation));
        map.insert("issuedAtMs".into(), json!(now_ms));
        map.insert("expectedRevision".into(), Value::Null);
        inner
    }
}

// ---------------------------------------------------------------------------
// The two worlds
// ---------------------------------------------------------------------------

/// What both roads stand on: one context, one real backend, one approval registry.
///
/// Built by one function so the two worlds cannot be configured differently by accident — which
/// would turn every difference this file reports into a difference about the fixture rather than
/// about the transport.
struct World {
    ctx: Arc<InMemoryRuntimeContext>,
    core: Arc<CommandCore>,
    browsers: Arc<ApprovedBrowsers>,
    log: EventLog,
}

fn build_world(browser_identity: &SigningKey) -> World {
    let ctx = Arc::new(InMemoryRuntimeContext::new());
    ctx.register_deployment(DEPLOYMENT);

    // The conversation the fixtures name. Revision 0, generation 1 — the state a freshly started
    // conversation is in, and the same one in both worlds.
    turns::create(
        ctx.as_ref(),
        &ConversationRow {
            deployment_id: DEPLOYMENT.into(),
            conversation_id: CONVERSATION.into(),
            kind: "issue".into(),
            project_id: Some("proj_dev".into()),
            issue_id: Some("DEV-1284".into()),
            revision: 0,
            generation: 1,
        },
    )
    .expect("create the conversation");

    let browsers = Arc::new(ApprovedBrowsers::with_entries(vec![
        simple_issue_tracker_relay_lib::transport::ApprovedBrowser {
            deployment_id: DEPLOYMENT.to_string(),
            browser_key_id: BROWSER_KEY_ID.to_string(),
            identity_public: *browser_identity.verifying_key(),
            pairing_id: PAIRING_ID.to_string(),
            device_id: DEVICE_ID.to_string(),
            account_user_id: "u_alice".into(),
        },
    ]));

    let scope = Arc::new(RegistryScope::new(
        ctx.clone() as Arc<dyn RuntimeContext>,
        Arc::clone(&browsers),
    ));
    let backend = Arc::new(RuntimeBackend::new(ctx.clone() as Arc<dyn RuntimeContext>));
    let core = Arc::new(CommandCore::new(
        ctx.clone() as Arc<dyn RuntimeContext>,
        scope as Arc<dyn ScopeCheck>,
        backend as Arc<dyn CommandBackend>,
    ));
    let log = EventLog::new(ctx.clone() as Arc<dyn RuntimeContext>);

    World {
        ctx,
        core,
        browsers,
        log,
    }
}

impl World {
    /// The event types recorded for `conversation` at `generation`, oldest first.
    fn event_kinds(&self, conversation_id: &str, generation: u32) -> Vec<String> {
        self.log
            .events_after(DEPLOYMENT, conversation_id, generation, CURSOR_START)
            .map(|rows| rows.into_iter().map(|row| row.kind).collect())
            .unwrap_or_default()
    }
}

// ---------------------------------------------------------------------------
// Road 1 — the loopback
// ---------------------------------------------------------------------------

struct Loopback {
    world: World,
    handle: LocalTransportHandle,
    browser: TestBrowser,
    session_id: String,
    keys: SessionKeys,
    seq: Cell<u64>,
}

async fn boot_loopback() -> Loopback {
    let browser = TestBrowser::new();
    let world = build_world(&browser.identity);

    let host: Arc<InMemoryHost> = Arc::new(InMemoryHost::new());
    let handle = simple_issue_tracker_relay_lib::transport::start(
        LocalTransportConfig {
            port: 0,
            bind_v6: false,
            long_poll_ms: 200,
            ..LocalTransportConfig::default()
        },
        host as Arc<dyn TransportHost>,
        Arc::clone(&world.browsers),
    )
    .expect("start the loopback transport");
    common::install_device_identity(&handle);
    assert!(handle.attach_core(Arc::clone(&world.core)));

    let (session_id, keys) =
        common::open_session(handle.port(), &browser, DEPLOYMENT, BROWSER_KEY_ID, PAIRING_ID).await;

    Loopback {
        world,
        handle,
        browser,
        session_id,
        keys,
        seq: Cell::new(0),
    }
}

impl Loopback {
    /// One command over `POST /v1/conversations/:id/commands`, answered as the browser opens it.
    ///
    /// The generic command route for every type, `attachment.put` included: the upload route beside
    /// it differs only in its body cap (`PathExpectation::attachment_upload`), and the relayed path
    /// has no second route to compare that against. Using one road on this side keeps the comparison
    /// like for like.
    async fn run(&self, case: &Case, inner: &Value) -> Value {
        let seq = self.seq.get() + 1;
        self.seq.set(seq);
        let now_ms = self.handle.transport().host.now_ms();
        let spec = FrameSpec {
            generation: case.generation,
            ..FrameSpec::new(
                DEPLOYMENT,
                BROWSER_KEY_ID,
                DEVICE_ID,
                &case.conversation_id,
                inner["commandId"].as_str().expect("a commandId"),
                inner["clientRequestId"].as_str().expect("a clientRequestId"),
                seq,
                now_ms,
            )
        };
        let frame = common::seal(&spec, &self.keys, &self.browser.identity, inner);
        let reply = send(
            self.handle.port(),
            "POST",
            &format!(
                "/v1/conversations/{}/commands",
                urlencode(&case.conversation_id)
            ),
            &[
                ("Origin", DEPLOYMENT),
                ("X-Relay-Session", self.session_id.as_str()),
                ("Content-Type", "application/json"),
            ],
            Some(serde_json::to_vec(&frame).expect("frame bytes").as_slice()),
        )
        .await;

        if reply.status != 200 {
            // A guard refusal has no sealed body to open, so it is reported as its own shape. The
            // relayed side's equivalent — an ack of `rejected` with no `resultEnvelope` — is
            // reported the same way, so the two remain comparable.
            return json!({
                "type": "transport.refused",
                "status": reply.status,
                "reason": reply.header("X-Relay-Reason").unwrap_or_default(),
            });
        }
        open_sealed(&self.keys, &reply)
    }
}

/// `%`-escapes the two characters a conversation id can contain that a path must not carry.
///
/// Written out rather than pulled in as a dependency: the ids are `<prefix>_<base64url>` and the
/// control id is `-`, so this is only ever a no-op — but a future id that needed escaping should get
/// it rather than silently producing a different route on one side.
fn urlencode(value: &str) -> String {
    value
        .chars()
        .map(|c| match c {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '-' | '_' | '.' | '~' => c.to_string(),
            other => format!("%{:02X}", other as u32),
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Road 2 — the server relay
// ---------------------------------------------------------------------------

/// One relayed page, and the acks the loop sent back. No HTTP: what is under test here is the
/// command, and a socket would add a second thing that could be wrong.
#[derive(Default)]
struct FakeApi {
    pages: Mutex<Vec<CommandBatch>>,
    acks: Mutex<Vec<Value>>,
}

impl FakeApi {
    fn queue(&self, command_id: &str, envelope: Value) {
        self.pages.lock().expect("pages").push(CommandBatch {
            commands: vec![RelayedCommand {
                command_id: command_id.to_string(),
                envelope,
            }],
            cursor: Some(format!("CMD#{command_id}")),
        });
    }

    fn take_ack(&self) -> Option<Value> {
        let mut acks = self.acks.lock().expect("acks");
        if acks.is_empty() {
            None
        } else {
            Some(acks.remove(0))
        }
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
            let mut pages = self.pages.lock().expect("pages");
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
            let body: Value = serde_json::from_slice(&call.body).unwrap_or(Value::Null);
            self.acks.lock().expect("acks").push(body);
            Ok(())
        })
    }

    fn send_events<'a>(
        &'a self,
        _call: DeviceCall,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), RemoteApiError>> + Send + 'a>>
    {
        Box::pin(async move { Ok(()) })
    }

    fn put_key_envelopes<'a>(
        &'a self,
        _call: DeviceCall,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), RemoteApiError>> + Send + 'a>>
    {
        Box::pin(async move { Ok(()) })
    }
}

/// The loopback session the relayed path borrows the browser's *identity* from (§5 step 3).
struct FakeSessions(Session);

impl RemoteSessions for FakeSessions {
    fn find_for_browser(&self, deployment_id: &str, browser_key_id: &str) -> Option<Session> {
        if deployment_id == self.0.deployment_id && browser_key_id == self.0.browser_key_id {
            Some(self.0.clone())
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

struct Relayed {
    world: World,
    api: Arc<FakeApi>,
    remote: Arc<RemoteLoop>,
    identity: SigningKey,
    /// The record-derived command keys, keyed by `(conversationId, keyGeneration)` — what the
    /// browser holds after unwrapping its key envelope (RLY-4-4b).
    command_keys: HashMap<(String, u32), SessionKeys>,
    seq: Cell<u64>,
}

fn boot_relayed() -> Relayed {
    let identity = SigningKey::from(&SecretKey::random(&mut OsRng));
    let world = build_world(&identity);
    deployments::set_remote_enabled(world.ctx.as_ref(), DEPLOYMENT, true).expect("turn remote on");

    // A relayed command travels under keys derived from the conversation's **record** key, not from
    // a handshake — there is no handshake on this road (RLY-4-4b, README §2.1). So the harness makes
    // the key the app would have made, and derives the browser's copy from it exactly as the browser
    // derives it from the key envelope it was sent.
    let mut command_keys = HashMap::new();
    {
        let storage = world.ctx.storage().expect("storage");
        for conversation in [CONTROL, CONVERSATION, FRESH_CONVERSATION] {
            let key = record_store::current_key(&storage, DEPLOYMENT, conversation, NOW_ISO)
                .expect("a record key");
            let keys = derive_command_keys(&key.key, DEPLOYMENT, conversation, key.key_generation)
                .expect("derive the command keys");
            command_keys.insert((conversation.to_string(), key.key_generation), keys);
        }
    }

    let session = Session {
        id: "ses_equivalence________".to_string(),
        deployment_id: DEPLOYMENT.to_string(),
        browser_key_id: BROWSER_KEY_ID.to_string(),
        device_id: DEVICE_ID.to_string(),
        account_user_id: "u_alice".into(),
        key_generation: 0,
        // The relayed path never uses these; only `browser_identity` below is read from here. They
        // are real keys rather than zeroes so that a regression which went back to session keys
        // fails to open rather than passing on a coincidence.
        keys: derive_command_keys(
            &record_store::current_key(
                &world.ctx.storage().expect("storage"),
                DEPLOYMENT,
                "ses-keys-are-not-record-keys",
                NOW_ISO,
            )
            .expect("a throwaway key")
            .key,
            DEPLOYMENT,
            "ses-keys-are-not-record-keys",
            0,
        )
        .expect("derive"),
        browser_identity: *identity.verifying_key(),
    };

    let api = Arc::new(FakeApi::default());
    let device_identity =
        Arc::new(DeviceIdentity::load_or_create(world.ctx.secrets()).expect("a device identity"));

    let remote = RemoteLoop::with_config(
        world.ctx.clone() as Arc<dyn RuntimeContext>,
        api.clone() as Arc<dyn RemoteApi>,
        Arc::clone(&world.core),
        Arc::new(FakeSessions(session)) as Arc<dyn RemoteSessions>,
        device_identity,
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
        org_id: "org_a".to_string(),
    });

    Relayed {
        world,
        api,
        remote,
        identity,
        command_keys,
        seq: Cell::new(0),
    }
}

impl Relayed {
    fn keys_for(&self, conversation_id: &str) -> &SessionKeys {
        self.command_keys
            .get(&(conversation_id.to_string(), 0))
            .expect("the harness made a record key for this conversation")
    }

    /// One command through the relay, answered from the ack's `resultEnvelope`.
    ///
    /// That is where a relayed outcome lives: the server is a carrier, so the answer comes back
    /// sealed under the same record-derived keys the command arrived under (README §6).
    async fn run(&self, case: &Case, inner: &Value) -> Value {
        let seq = self.seq.get() + 1;
        self.seq.set(seq);
        let now_ms = self.world.ctx.now_ms();
        let command_id = inner["commandId"].as_str().expect("a commandId").to_string();
        let client_request_id = inner["clientRequestId"]
            .as_str()
            .expect("a clientRequestId")
            .to_string();
        let keys = self.keys_for(&case.conversation_id);

        let header = EnvelopeHeader {
            protocol_version: PROTOCOL_VERSION,
            deployment_id: DEPLOYMENT.to_string(),
            key_generation: 0,
            sender_id: BROWSER_KEY_ID.to_string(),
            target_id: DEVICE_ID.to_string(),
            conversation_id: case.conversation_id.clone(),
            seq,
            expires_at_ms: now_ms + 30_000,
            direction: Direction::BrowserToDevice,
        };
        let binding = CommandBinding {
            deployment_id: DEPLOYMENT.to_string(),
            command_id: command_id.clone(),
            client_request_id,
            conversation_id: case.conversation_id.clone(),
            target_device_id: DEVICE_ID.to_string(),
            generation: case.generation,
            seq,
            expires_at_ms: header.expires_at_ms,
        };
        let frame = seal_command(
            &header,
            &binding,
            &keys.browser_to_device,
            &self.identity,
            &serde_json::to_vec(inner).expect("inner bytes"),
        )
        .expect("seal the command");
        // A string, which is how `GET /devices/:id/commands` hands an envelope back: the server
        // stores it verbatim and never parses it.
        self.api.queue(
            &command_id,
            Value::String(serde_json::to_string(&frame).expect("frame as JSON")),
        );

        assert_eq!(
            self.remote.poll_once(DEPLOYMENT).await,
            PassOutcome::Ran,
            "{}: the relay loop did not make a pass",
            case.type_name
        );

        let ack = self
            .api
            .take_ack()
            .unwrap_or_else(|| panic!("{}: the relayed command was never acked", case.type_name));
        let Some(sealed) = ack["resultEnvelope"].as_str() else {
            // A refusal before the frame opened: no envelope, only the ack state. Reported in the
            // same shape the loopback's guard refusal is, so the two stay comparable.
            return json!({
                "type": "transport.refused",
                "state": ack["state"].as_str().unwrap_or_default(),
            });
        };
        let envelope: Value = serde_json::from_str(sealed).expect("the result envelope is JSON");
        open_result(keys, &envelope)
    }
}

/// Opens a `device-to-browser` answer sealed under the record-derived keys.
fn open_result(keys: &SessionKeys, envelope: &Value) -> Value {
    let header: EnvelopeHeader =
        serde_json::from_value(envelope.clone()).expect("the envelope header");
    let ciphertext = URL_SAFE_NO_PAD
        .decode(envelope["ciphertext"].as_str().expect("ciphertext"))
        .expect("base64url");
    let plaintext = simple_issue_tracker_relay_lib::crypto::envelope::open(
        &keys.device_to_browser,
        &header,
        &ciphertext,
    )
    .expect("open the relayed answer");
    serde_json::from_slice(&plaintext).expect("the answer is JSON")
}

// ---------------------------------------------------------------------------
// Comparing two answers
// ---------------------------------------------------------------------------

/// Fields that are minted per run or read off a clock, and are therefore expected to differ.
///
/// Kept short on purpose. Every name here is a field this file has stopped comparing, so a name
/// added carelessly is a divergence this file would stop noticing. `jobId` is the only *minted*
/// one — the app mints its own rather than taking the browser's (`dispatch::dispatch`), which is
/// exactly the RLY-3-11 note about `job.dispatch` — and `sessionId` is the CLI's.
const VOLATILE: &[&str] = &[
    "commandId",
    "clientRequestId",
    "emittedAtMs",
    "issuedAtMs",
    "expiresAtMs",
    "seq",
    "jobId",
    "sessionId",
    "startedAt",
    "endedAt",
    "createdAt",
    "updatedAt",
    "modifiedAt",
    "addedAt",
];

/// Blanks the volatile fields and rewrites this world's app directory out of every string.
///
/// The directory matters: two `InMemoryRuntimeContext`s sit in two `tempfile` directories, so a
/// refusal that names a path would differ for a reason that has nothing to do with the transport.
/// Replacing it keeps the *sentence* comparable while still failing if the sentences differ.
fn scrub(value: &mut Value, dir: &str, home: &str) {
    match value {
        Value::Object(map) => {
            for (key, child) in map.iter_mut() {
                if VOLATILE.contains(&key.as_str()) {
                    *child = Value::String("<volatile>".into());
                } else {
                    scrub(child, dir, home);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                scrub(item, dir, home);
            }
        }
        Value::String(text) => {
            if text.contains(dir) {
                *text = text.replace(dir, "<appdir>");
            }
            if !home.is_empty() && text.contains(home) {
                *text = text.replace(home, "<home>");
            }
        }
        _ => {}
    }
}

fn scrubbed(value: &Value, world: &World) -> Value {
    let mut copy = value.clone();
    let dir = world.ctx.dir().to_string_lossy().into_owned();
    let home = std::env::var("HOME").unwrap_or_default();
    scrub(&mut copy, &dir, &home);
    copy
}

/// The two answers that are a *reading taken at a moment* rather than a value the transport carries.
///
/// Both roads ask the same app the same question a few milliseconds apart, so a question whose
/// answer is "what is true right now" cannot be compared by value without reporting the clock as a
/// transport difference. Two commands are like that, and no others:
///
///  - **`runners.probe`** runs the installed agent CLIs and reports what each one printed
///    (`probe::probe_all`). The first run of this file caught it: identical candidate lists except
///    `gemini`'s `version`, `"0.58.0"` on one road and `null` on the other, because that `--version`
///    answered slowly once. So the *readings* (`version`, `available`) are dropped and the **shape**
///    is kept — which runners were found, of what kind, under what name. A road that carried a
///    different set, or that let a `binaryPath` through (`runners::masked_candidates` removes it),
///    still fails.
///  - **`metrics.get`** answers the loop's own counters (RLY-5-6), which the second asker has by
///    definition moved: the relayed road is one poll and one command further along than the loopback
///    road by the time it asks. So the **key set** is compared and the numbers are not. A road that
///    reported a different set of metrics, or omitted one, still fails.
///
/// Named and narrow rather than volatile keys: `version` on any other answer stays compared, and so
/// does every number outside `metrics.get`.
fn normalise(type_name: &str, value: &mut Value) {
    match type_name {
        "runners.probe" => {
            let Some(candidates) = value["result"]["candidates"].as_array_mut() else {
                return;
            };
            for candidate in candidates {
                let Some(row) = candidate.as_object_mut() else {
                    continue;
                };
                for reading in ["version", "available"] {
                    if row.contains_key(reading) {
                        row.insert(reading.into(), Value::String("<machine reading>".into()));
                    }
                }
            }
        }
        "metrics.get" => {
            let Some(result) = value["result"].as_object_mut() else {
                return;
            };
            for (_, counter) in result.iter_mut() {
                *counter = Value::String("<counter>".into());
            }
        }
        _ => {}
    }
}

/// One row of the report this test prints: what the two roads answered, and whether they agreed.
struct Verdict {
    type_name: String,
    outcome: String,
    code: Option<String>,
    agreed: bool,
    detail: Option<String>,
}

// ---------------------------------------------------------------------------
// The test
// ---------------------------------------------------------------------------

/// The ticket, in one assertion per command: same outcome, same events, both roads.
#[tokio::test]
async fn every_command_answers_the_same_over_the_loopback_and_over_the_relay() {
    let run = tokio::time::timeout(BUDGET, async {
        let loopback = boot_loopback().await;
        let relayed = boot_relayed();

        let cases = table();
        let mut verdicts: Vec<Verdict> = Vec::new();

        for (index, case) in cases.iter().enumerate() {
            // Identical bytes down both roads — same ids, same fields, same order. The only thing
            // that differs is the envelope each one is sealed into.
            let inner = case.inner_at(index, 1_789_000_000_000 + index as u64);

            let before_local = loopback
                .world
                .event_kinds(&case.conversation_id, case.generation);
            let before_remote = relayed
                .world
                .event_kinds(&case.conversation_id, case.generation);

            let local = loopback.run(case, &inner).await;
            let remote = relayed.run(case, &inner).await;

            let after_local = loopback
                .world
                .event_kinds(&case.conversation_id, case.generation);
            let after_remote = relayed
                .world
                .event_kinds(&case.conversation_id, case.generation);
            let recorded_local = after_local[before_local.len().min(after_local.len())..].to_vec();
            let recorded_remote =
                after_remote[before_remote.len().min(after_remote.len())..].to_vec();

            let mut local_clean = scrubbed(&local, &loopback.world);
            let mut remote_clean = scrubbed(&remote, &relayed.world);
            normalise(&case.type_name, &mut local_clean);
            normalise(&case.type_name, &mut remote_clean);

            let mut detail = None;
            let mut agreed = true;
            if local_clean != remote_clean {
                agreed = false;
                detail = Some(format!(
                    "직접 {local_clean}\n              원격 {remote_clean}"
                ));
            } else if recorded_local != recorded_remote {
                agreed = false;
                detail = Some(format!(
                    "이벤트 직접 {recorded_local:?} · 원격 {recorded_remote:?}"
                ));
            }

            verdicts.push(Verdict {
                type_name: case.type_name.clone(),
                outcome: local_clean["type"].as_str().unwrap_or("?").to_string(),
                code: local_clean["code"].as_str().map(|c| c.to_string()),
                agreed,
                detail,
            });
        }

        // The report. Printed whether or not it passes — a `cargo test -- --nocapture` run is how
        // the 원격 column of `docs/relay-command-map.md` is filled in, and a table that only exists
        // on failure could not be read from.
        println!("\n== RLY-4-9 계약 동등성 ({} 명령) ==", verdicts.len());
        for verdict in &verdicts {
            println!(
                "{:<4} {:<32} {:<18} {}",
                if verdict.agreed { "동일" } else { "차이" },
                verdict.type_name,
                verdict.outcome,
                verdict.code.as_deref().unwrap_or("-")
            );
            if let Some(detail) = &verdict.detail {
                println!("       └ {detail}");
            }
        }
        let completed = verdicts
            .iter()
            .filter(|v| v.outcome == "command.completed")
            .count();
        let rejected = verdicts
            .iter()
            .filter(|v| v.outcome == "command.rejected")
            .count();
        println!("완료 {completed} · 거부 {rejected} · 합계 {}", verdicts.len());

        let differing: Vec<&Verdict> = verdicts.iter().filter(|v| !v.agreed).collect();
        assert!(
            differing.is_empty(),
            "the two paths answered differently for {} command(s): {}",
            differing.len(),
            differing
                .iter()
                .map(|v| format!(
                    "\n  {} — {}",
                    v.type_name,
                    v.detail.as_deref().unwrap_or("")
                ))
                .collect::<String>()
        );
        assert_eq!(verdicts.len(), InnerCommand::type_names().len());
    });

    run.await.expect("the equivalence sweep finished in time");
}


/// The commands whose `처리` is `네이티브` refuse identically on both roads (design §3, §8).
///
/// Split out from the sweep above because the property is not only "the answers match" but "the
/// answer is `native_confirm_required` on **both**". A relayed path that quietly succeeded here
/// would match a loopback path that also quietly succeeded, and the sweep would pass while design
/// §8's last line — 네이티브 확인이 필요한 동작은 원격 승인으로 우회하지 않는다 — was broken on both.
///
/// **Two of the four reach the dialog here and two do not, and that is the app's order rather than
/// a gap in this test.** Nothing is registered in either world, so `runners.update` finds no runner
/// and `workspace.register-root` finds no workspace, and each refuses on that before it would have
/// asked anybody anything. Their existence check is the earlier statement, so what is asserted for
/// them is that both roads make the *same* earlier statement; the dialog itself is reached in
/// `runners_routes.rs` on the loopback side and by P3-1·P3-2 of `docs/relay-e2e-manual.md` with a
/// person at the machine. `runners.add` and `attachment.pick` need no subject to exist, so they run
/// straight into `ScriptedNativeUi`'s empty queue — which is exactly what "there is nobody at that
/// computer" looks like to the app — and both roads must answer `native_confirm_required`.
#[tokio::test]
async fn a_native_only_command_is_refused_the_same_way_on_both_roads() {
    let run = tokio::time::timeout(BUDGET, async {
        let loopback = boot_loopback().await;
        let relayed = boot_relayed();

        /// `(command, the code it must answer on both roads)`.
        const NATIVE: &[(&str, &str)] = &[
            ("attachment.pick", "native_confirm_required"),
            ("runners.add", "native_confirm_required"),
            // The subject is checked first; see the note above.
            ("runners.update", "runner_not_found"),
            ("workspace.register-root", "workspace_not_found"),
            // IST-6 — no subject, so it runs straight into the empty dialog queue like the two
            // above it.
            ("workspace.pick-folder", "native_confirm_required"),
            // RLY-5-122 — the default working folder. Same empty dialog queue.
            ("settings.pick-default-cwd", "native_confirm_required"),
        ];

        let cases = table();
        let mut seen = Vec::new();
        for (index, case) in cases.iter().enumerate() {
            let Some((_, expected)) = NATIVE.iter().find(|(name, _)| *name == case.type_name) else {
                continue;
            };
            let inner = case.inner_at(index, 1_789_000_000_000 + index as u64);
            let local = loopback.run(case, &inner).await;
            let remote = relayed.run(case, &inner).await;

            assert_eq!(
                local["type"], "command.rejected",
                "{}: the loopback did not refuse a native-only command",
                case.type_name
            );
            assert_eq!(
                remote["type"], "command.rejected",
                "{}: being remote turned a native-only command into a success",
                case.type_name
            );
            assert_eq!(
                local["code"], remote["code"],
                "{}: the two roads refused with different codes",
                case.type_name
            );
            assert_eq!(
                local["code"], *expected,
                "{}: refused for a different reason than the command map records",
                case.type_name
            );
            seen.push(case.type_name.clone());
        }

        let mut want: Vec<String> = NATIVE.iter().map(|(name, _)| name.to_string()).collect();
        want.sort();
        assert_eq!(
            seen, want,
            "the native-only set changed; the command map's 처리 column has to change with it"
        );
    });

    run.await.expect("the native sweep finished in time");
}

/// §7.3 on both roads: the same command twice is answered from the record rather than run again.
///
/// De-duplication is `CommandCore`'s, so this is a statement about the two *entrances* — and the
/// relayed one is where a redelivery actually happens: a restart asks from the start of the retained
/// window and an ack this app sent may never have arrived, so the same `commandId` comes back. The
/// loopback's repeat is the ordinary two-tabs-one-button case.
///
/// `capabilities.get` because it is the one command that needs no conversation row, no revision and
/// no turn (§2.3), so a difference here is about the repeat and not about the state the first call
/// left behind. That the backend ran exactly once is `command_core.rs`'s and `remote_transport.rs`'s
/// assertion; what is added here is that the two roads **replay the same answer**.
#[tokio::test]
async fn a_repeated_command_replays_its_recorded_answer_on_both_roads() {
    let run = tokio::time::timeout(BUDGET, async {
        let loopback = boot_loopback().await;
        let relayed = boot_relayed();

        let case = table()
            .into_iter()
            .find(|c| c.type_name == "capabilities.get")
            .expect("capabilities.get has a fixture");
        let inner = case.inner_at(0, 1_789_000_000_000);

        let local_first = loopback.run(&case, &inner).await;
        let local_again = loopback.run(&case, &inner).await;
        let remote_first = relayed.run(&case, &inner).await;
        let remote_again = relayed.run(&case, &inner).await;

        assert_eq!(local_first["type"], "command.completed");
        assert_eq!(remote_first["type"], "command.completed");
        assert_eq!(
            scrubbed(&local_first, &loopback.world)["result"],
            scrubbed(&remote_first, &relayed.world)["result"],
            "capabilities.get answered a different feature table on the two roads"
        );
        assert_eq!(
            local_again["result"], local_first["result"],
            "the loopback repeat did not replay the recorded answer"
        );
        assert_eq!(
            remote_again["result"], remote_first["result"],
            "a redelivered relayed command must replay its recorded answer, not re-run"
        );
        assert_eq!(
            scrubbed(&local_again, &loopback.world),
            scrubbed(&remote_again, &relayed.world),
            "the two roads answered a repeat differently"
        );
    });

    run.await.expect("the duplicate sweep finished in time");
}
