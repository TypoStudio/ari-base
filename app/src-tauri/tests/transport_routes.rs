//! The conversation, event, capability and permission routes, over a real socket (RLY-2-7).
//!
//! `transport_local.rs` covers the guard — `Host`, `Origin`, method, size, the handshake. This file
//! starts where that one stops: a session is open, a command core is attached to a real store, and
//! what is under test is what the `/v1` routes *answer*.
//!
//! Every assertion is made against the **sealed** body, opened with the keys the browser derived,
//! for the same reason D2 gives: on this transport the envelope is the only thing protecting the
//! answer, so a test that checked the plaintext the handler built would not be checking what the
//! browser receives.

mod common;

use std::sync::Arc;

use common::{open_sealed, send, FrameSpec, Reply, TestBrowser};

use simple_issue_tracker_relay_lib::capabilities;
use simple_issue_tracker_relay_lib::crypto::frame::Frame;
use simple_issue_tracker_relay_lib::crypto::session::SessionKeys;
use simple_issue_tracker_relay_lib::runtime::bridge::Bridge;
use simple_issue_tracker_relay_lib::runtime::commands::{
    BackendFuture, BackendRequest, CommandBackend, CommandCore, RegistryScope, RuntimeBackend,
    ScopeCheck,
};
use simple_issue_tracker_relay_lib::runtime::context::{EventScope, RuntimeContext};
use simple_issue_tracker_relay_lib::runtime::conversations;
use simple_issue_tracker_relay_lib::runtime::events::RuntimeEvent;
use simple_issue_tracker_relay_lib::runtime::permissions::{
    PermissionTable, RaisedPermission,
};
use simple_issue_tracker_relay_lib::runtime::protocol::{InnerEvent, PermissionOption};
use simple_issue_tracker_relay_lib::runtime::sessions;
use simple_issue_tracker_relay_lib::runtime::test_ctx::InMemoryRuntimeContext;
use simple_issue_tracker_relay_lib::runtime::turns::{self, ConversationRow};
use simple_issue_tracker_relay_lib::transport::{
    ApprovedBrowsers, InMemoryHost, LocalTransportConfig, LocalTransportHandle, TransportHost,
};

const DEPLOYMENT_A: &str = "https://issue.example-a.test";
const DEPLOYMENT_B: &str = "https://issue.example-b.test";
const BROWSER_KEY_ID: &str = "brw_19CAqY3_VUp3r-nz-R9mxA";
const PAIRING_ID: &str = "pair_eBDSuDrJ2V6vMAmsykyHJg";
const DEVICE_ID: &str = "dev_5BsJZSPshSbKBs11uZRzuQ";
const CONVERSATION_ID: &str = "conv_eBDSuDrJ2V6vMAmsykyHJg";
const OTHER_CONVERSATION_ID: &str = "conv_bbbbbbbbbbbbbbbbbbbbbb";
const CLIENT_REQUEST_ID: &str = "req_8Tdjvus_SJ8G80rLWleiEA";
const SESSION_ID: &str = "8b1d-cli-session";
/// Short enough that "nothing happened" is a fast assertion rather than a 25 second one.
const LONG_POLL_MS: u64 = 400;

// ---------------------------------------------------------------------------
// The app under test. The client, the browser double and the handshake are in `tests/common`.
// ---------------------------------------------------------------------------

/// A backend that runs nothing and remembers what it was asked, plus the CLI request id it read
/// back out of the permission table — which is the one thing `RuntimeBackend` does with an answer
/// that a fake can observe.
#[derive(Default)]
struct FakeBackend {
    table: std::sync::Mutex<Option<PermissionTable>>,
    seen: std::sync::Mutex<Vec<String>>,
    cli_refs: std::sync::Mutex<Vec<serde_json::Value>>,
    /// The real backend, for the one command whose *answer shape* is under test rather than its
    /// effect: `runners.list`. Everything else would spawn a CLI child.
    real: Option<RuntimeBackend>,
    /// What the session store would say about a conversation's child (RLY-5-119). `None` is "no
    /// live session", which leaves the transcript's answer.
    live_state: std::sync::Mutex<Option<String>>,
}

impl FakeBackend {
    fn new(ctx: Arc<dyn RuntimeContext>) -> FakeBackend {
        FakeBackend {
            table: std::sync::Mutex::new(Some(PermissionTable::new(Arc::clone(&ctx)))),
            real: Some(RuntimeBackend::new(ctx)),
            ..FakeBackend::default()
        }
    }

    fn seen(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }

    fn cli_refs(&self) -> Vec<serde_json::Value> {
        self.cli_refs.lock().unwrap().clone()
    }
}

impl CommandBackend for FakeBackend {
    fn run<'a>(
        &'a self,
        request: BackendRequest,
    ) -> BackendFuture<'a, Result<serde_json::Value, String>> {
        Box::pin(async move {
            self.seen
                .lock()
                .unwrap()
                .push(request.command.type_name().to_string());
            if matches!(
                request.command,
                simple_issue_tracker_relay_lib::runtime::protocol::InnerCommand::RunnersList(_)
            ) {
                if let Some(real) = self.real.as_ref() {
                    return real.run(request).await;
                }
            }
            if let simple_issue_tracker_relay_lib::runtime::protocol::InnerCommand::PermissionRespond(
                respond,
            ) = &request.command
            {
                // Exactly what `RuntimeBackend` does here: the opaque id is mapped back to the
                // CLI's own request id, and only then is the agent answered.
                let table = self.table.lock().unwrap().clone();
                if let Some(table) = table {
                    let cli = table
                        .internal_ref(
                            &request.deployment_id,
                            &respond.conversation_id,
                            &respond.permission_id,
                        )
                        .expect("read the permission row")
                        .expect("the CLI request id is still there");
                    self.cli_refs.lock().unwrap().push(cli);
                }
            }
            Ok(serde_json::json!({ "ran": request.command.type_name() }))
        })
    }

    fn conversation_state<'a>(
        &'a self,
        _deployment_id: &'a str,
        _conversation_id: &'a str,
    ) -> BackendFuture<'a, Option<String>> {
        let live = self.live_state.lock().unwrap().clone();
        Box::pin(async move { live })
    }
}

struct Harness {
    handle: LocalTransportHandle,
    ctx: Arc<InMemoryRuntimeContext>,
    backend: Arc<FakeBackend>,
    browser: TestBrowser,
    session_id: String,
    keys: SessionKeys,
    outbound_seq: std::cell::Cell<u64>,
}

impl Harness {
    fn port(&self) -> u16 {
        self.handle.port()
    }

    fn headers(&self) -> Vec<(&str, &str)> {
        vec![
            ("Origin", DEPLOYMENT_A),
            ("X-Relay-Session", self.session_id.as_str()),
            ("Content-Type", "application/json"),
        ]
    }

    async fn get(&self, path: &str) -> Reply {
        send(self.port(), "GET", path, &self.headers(), None).await
    }

    /// The sealed body of a 200, as the browser opens it.
    fn opened(&self, reply: &Reply) -> serde_json::Value {
        open_sealed(&self.keys, reply)
    }

    fn next_seq(&self) -> u64 {
        let seq = self.outbound_seq.get() + 1;
        self.outbound_seq.set(seq);
        seq
    }

    /// A signed, sealed frame carrying `inner`.
    fn frame(&self, command_id: &str, inner: serde_json::Value) -> Frame {
        let seq = self.next_seq();
        let conversation_id = inner["conversationId"].as_str().unwrap().to_string();
        let spec = FrameSpec {
            generation: inner["generation"].as_u64().unwrap_or(0) as u32,
            ..FrameSpec::new(
                DEPLOYMENT_A,
                BROWSER_KEY_ID,
                DEVICE_ID,
                &conversation_id,
                command_id,
                CLIENT_REQUEST_ID,
                seq,
                self.handle.transport().host.now_ms(),
            )
        };
        common::seal(&spec, &self.keys, &self.browser.identity, &inner)
    }

    async fn post_frame(&self, path: &str, frame: &Frame) -> Reply {
        send(
            self.port(),
            "POST",
            path,
            &self.headers(),
            Some(serde_json::to_vec(frame).unwrap().as_slice()),
        )
        .await
    }

    fn conversation(&self, deployment: &str, conversation_id: &str, revision: u32) {
        turns::create(
            self.ctx.as_ref(),
            &ConversationRow {
                deployment_id: deployment.into(),
                conversation_id: conversation_id.into(),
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
            deployment,
            conversation_id,
            &conversations::StartMeta {
                org_id: "org_9f3c21".into(),
                workspace_id: "wks_1".into(),
                runner_id: "rnr_claude".into(),
                model: "sonnet".into(),
                mode: "default".into(),
                effort: None,
                title: Some("토큰 만료 재로그인".into()),
            },
        )
        .expect("save start");
    }

    fn table(&self) -> PermissionTable {
        PermissionTable::new(self.ctx.clone() as Arc<dyn RuntimeContext>)
    }

    fn log(&self) -> simple_issue_tracker_relay_lib::runtime::outbox::EventLog {
        simple_issue_tracker_relay_lib::runtime::outbox::EventLog::new(
            self.ctx.clone() as Arc<dyn RuntimeContext>
        )
    }
}

/// A listener with a session already open and a core attached to a real store.
async fn boot() -> Harness {
    let ctx = Arc::new(InMemoryRuntimeContext::new());
    ctx.register_deployment(DEPLOYMENT_A);
    ctx.register_deployment(DEPLOYMENT_B);

    let backend = Arc::new(FakeBackend::new(ctx.clone() as Arc<dyn RuntimeContext>));
    let browser = TestBrowser::new();
    let browsers = Arc::new(ApprovedBrowsers::with_entries(vec![
        browser.approval(DEPLOYMENT_A, BROWSER_KEY_ID, PAIRING_ID, DEVICE_ID),
        browser.approval(DEPLOYMENT_B, BROWSER_KEY_ID, PAIRING_ID, DEVICE_ID),
    ]));
    // The scope the app runs (RLY-2-7): one registry for the browser keys, the `conversations`
    // table for ownership. A test that approved a second, independent list would not be testing
    // what ships.
    let scope = Arc::new(RegistryScope::new(
        ctx.clone() as Arc<dyn RuntimeContext>,
        Arc::clone(&browsers),
    ));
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
    // An app with no identity key cannot sign the challenge transcript, so the handshake answers 503
    // (RLY-4-1 결함 4). Every harness installs one right after the listener comes up.
    common::install_device_identity(&handle);
    assert!(handle.attach_core(core));

    let (session_id, keys) = open_session(&handle, &browser).await;
    Harness {
        handle,
        ctx,
        backend,
        browser,
        session_id,
        keys,
        outbound_seq: std::cell::Cell::new(0),
    }
}

/// The handshake, run against this file's listener. The steps are in `tests/common`; this only
/// supplies the ids `boot` paired with.
async fn open_session(
    handle: &LocalTransportHandle,
    browser: &TestBrowser,
) -> (String, SessionKeys) {
    common::open_session(
        handle.port(),
        browser,
        DEPLOYMENT_A,
        BROWSER_KEY_ID,
        PAIRING_ID,
    )
    .await
}

// ---------------------------------------------------------------------------
// Capabilities
// ---------------------------------------------------------------------------

#[tokio::test]
async fn capabilities_answers_the_whole_feature_table_and_this_sessions_identity() {
    let harness = boot().await;
    let body = harness.opened(&harness.get("/v1/capabilities").await);

    // The table, entry for entry, against the one function that defines it.
    let expected = serde_json::to_value(capabilities::capabilities()).unwrap();
    assert_eq!(body["features"], expected["features"]);
    assert_eq!(body["protocolVersions"], expected["protocolVersions"]);
    assert_eq!(body["appVersion"], expected["appVersion"]);
    // 18 since IST-33 added `gitGraph` to RLY-5-106's seventeen. The number is
    // `Feature::ALL.len()`; it is spelled out so that adding a group is a deliberate change to what
    // the browser is told rather than a silent one.
    assert_eq!(
        body["features"].as_object().unwrap().len(),
        capabilities::Feature::ALL.len()
    );
    assert_eq!(capabilities::Feature::ALL.len(), 18);

    // And the two fields only a session knows (D8).
    assert_eq!(body["deploymentId"], DEPLOYMENT_A);
    assert_eq!(body["deviceId"], DEVICE_ID);
}

// ---------------------------------------------------------------------------
// The list and the snapshot
// ---------------------------------------------------------------------------

#[tokio::test]
async fn the_list_is_this_servers_conversations_only() {
    let harness = boot().await;
    harness.conversation(DEPLOYMENT_A, CONVERSATION_ID, 3);
    harness.conversation(DEPLOYMENT_B, OTHER_CONVERSATION_ID, 1);

    let body = harness.opened(&harness.get("/v1/conversations").await);
    let list = body["conversations"].as_array().expect("a list");
    assert_eq!(list.len(), 1, "B's conversation is not A's to list: {body}");
    assert_eq!(list[0]["conversationId"], CONVERSATION_ID);
    assert_eq!(list[0]["revision"], 3);
    assert_eq!(list[0]["runnerId"], "rnr_claude");
    assert_eq!(list[0]["model"], "sonnet");
    assert_eq!(list[0]["issueCode"], "DEV-1284");
}

/// RLY-5-120. The row says up to which event its `state` is current, so a browser replaying the
/// history can tell the events the state already reflects from new ones.
#[tokio::test]
async fn a_list_row_says_which_event_its_state_reflects() {
    let harness = boot().await;
    harness.conversation(DEPLOYMENT_A, CONVERSATION_ID, 1);
    let before = harness.opened(&harness.get("/v1/conversations").await);
    let row = |body: &serde_json::Value| {
        body["conversations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["conversationId"] == CONVERSATION_ID)
            .cloned()
            .expect("the row")
    };
    assert_eq!(row(&before)["lastSeq"], -1, "no events yet");

    for text in ["첫 줄", "둘째 줄"] {
        harness.log().record(DEPLOYMENT_A, CONVERSATION_ID, delta(text)).expect("record");
    }
    let after = harness.opened(&harness.get("/v1/conversations").await);
    assert_eq!(row(&after)["lastSeq"], 1);
}

/// RLY-5-119. A conversation whose child has exited still ended its last turn normally, so the
/// transcript alone says it is idle — the dialog drew 대기 and a 세션 종료 button that could stop
/// nothing. The snapshot says what the session store says, as the list already did.
#[tokio::test]
async fn a_snapshot_reports_the_live_session_state_over_the_transcript() {
    let harness = boot().await;
    harness.conversation(DEPLOYMENT_A, CONVERSATION_ID, 1);
    harness
        .log()
        .record(DEPLOYMENT_A, CONVERSATION_ID, delta("답"))
        .expect("record");

    let path = format!("/v1/conversations/{CONVERSATION_ID}");
    // The negative control first: with no live session, the transcript's answer stands.
    let transcript = harness.opened(&harness.get(&path).await);
    assert_ne!(transcript["snapshot"]["state"], "exited");

    *harness.backend.live_state.lock().unwrap() = Some("exited".into());
    let live = harness.opened(&harness.get(&path).await);
    assert_eq!(live["snapshot"]["state"], "exited");
}

#[tokio::test]
async fn a_snapshot_comes_with_the_cursor_it_was_read_with() {
    let harness = boot().await;
    harness.conversation(DEPLOYMENT_A, CONVERSATION_ID, 2);

    // Two events, so the cursor has something to point at.
    for text in ["첫 줄", "둘째 줄"] {
        harness
            .log()
            .record(DEPLOYMENT_A, CONVERSATION_ID, delta(text))
            .expect("record");
    }

    let body = harness
        .opened(&harness.get(&format!("/v1/conversations/{CONVERSATION_ID}")).await);
    let snapshot = &body["snapshot"];
    assert_eq!(snapshot["type"], "conversation.snapshot");
    assert_eq!(snapshot["revision"], 2);
    assert_eq!(snapshot["orgId"], "org_9f3c21");
    assert_eq!(snapshot["workspaceId"], "wks_1");
    assert_eq!(snapshot["mode"], "default");
    // §4.2 — the snapshot's own `seq` is the last event it reflects, and that is the cursor.
    assert_eq!(body["cursor"], 1);
    assert_eq!(snapshot["seq"], 1);
    assert!(snapshot["truncatedBeforeSeq"].is_null());
    assert_eq!(snapshot["pendingPermissionIds"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn a_start_with_a_fresh_id_creates_the_row_and_answers_with_the_recorded_event() {
    let harness = boot().await;
    let fresh = "conv_freshfreshfreshfre";

    let frame = harness.frame(
        "cmd_zGXqvyeSkOnjFVYyQRmpxw",
        serde_json::json!({
            "type": "conversation.start",
            "commandId": "cmd_zGXqvyeSkOnjFVYyQRmpxw",
            "clientRequestId": CLIENT_REQUEST_ID,
            "conversationId": fresh,
            "generation": 1,
            "issuedAtMs": 1,
            "expectedRevision": null,
            "kind": "issue",
            "orgId": "org_9f3c21",
            "workspaceId": "wks_1",
            "runnerId": "rnr_claude",
            "model": "sonnet",
            "mode": "default",
            "projectId": "proj_dev",
            "issueCode": "DEV-1284",
            "title": "토큰 만료 재로그인",
        }),
    );
    let event = harness
        .opened(&harness.post_frame(&format!("/v1/conversations/{fresh}/commands"), &frame).await);

    // §4.2 — the response frame's inner is the *recorded* terminal event, numbered as the log
    // numbered it, not a fresh acknowledgement.
    assert_eq!(event["type"], "command.completed", "{event}");
    assert_eq!(event["commandId"], "cmd_zGXqvyeSkOnjFVYyQRmpxw");
    assert_eq!(event["seq"], 1, "the acceptance was 0 and this is the next");
    assert_eq!(event["generation"], 1);

    // The row exists, and both recorded events are in the transcript.
    let list = harness.opened(&harness.get("/v1/conversations").await);
    let conversations = list["conversations"].as_array().unwrap();
    assert_eq!(conversations.len(), 1);
    assert_eq!(conversations[0]["conversationId"], fresh);

    let events = harness.opened(
        &harness
            .get(&format!("/v1/conversations/{fresh}/events?after=-1"))
            .await,
    );
    let kinds: Vec<&str> = events["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["type"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, vec!["command.accepted", "command.completed"]);
    assert_eq!(harness.backend.seen(), vec!["conversation.start"]);
}

// ---------------------------------------------------------------------------
// The event cursor
// ---------------------------------------------------------------------------

/// RLY-5-125 — `&wait=0` answers at once instead of holding the connection.
///
/// A browser reaches this app over plain-HTTP loopback and opens at most six connections to it. One
/// held poll per conversation used all six, and every command then queued in the browser until a
/// poll came back — the settings screen's lists and folder chooser appeared tens of seconds late.
/// The browser now holds only the conversations that can be producing events; this is the road the
/// others take. Without the parameter the route still holds, which is what older browsers expect.
#[tokio::test]
async fn an_empty_poll_holds_unless_the_browser_asks_it_not_to() {
    let harness = boot().await;
    harness.conversation(DEPLOYMENT_A, CONVERSATION_ID, 1);
    let path = format!("/v1/conversations/{CONVERSATION_ID}/events?after=-1");

    let started = std::time::Instant::now();
    let held = harness.opened(&harness.get(&path).await);
    let held_for = started.elapsed();
    assert_eq!(held["events"].as_array().map(Vec::len), Some(0), "{held}");
    assert!(
        held_for >= std::time::Duration::from_millis(LONG_POLL_MS * 3 / 4),
        "without `wait` the poll still holds: {held_for:?}"
    );

    let started = std::time::Instant::now();
    let answered = harness.opened(&harness.get(&format!("{path}&wait=0")).await);
    let answered_in = started.elapsed();
    assert_eq!(answered["events"].as_array().map(Vec::len), Some(0), "{answered}");
    assert_eq!(answered["cursor"], held["cursor"], "same answer, only sooner");
    assert!(
        answered_in < std::time::Duration::from_millis(LONG_POLL_MS / 2),
        "`wait=0` answers at once: {answered_in:?}"
    );
}

#[tokio::test]
async fn two_pages_of_events_have_no_gap_and_no_duplicate() {
    let harness = boot().await;
    harness.conversation(DEPLOYMENT_A, CONVERSATION_ID, 1);
    for n in 0..6 {
        harness
            .log()
            .record(DEPLOYMENT_A, CONVERSATION_ID, delta(&format!("{n}")))
            .expect("record");
    }

    let first = harness.opened(
        &harness
            .get(&format!("/v1/conversations/{CONVERSATION_ID}/events?after=-1"))
            .await,
    );
    assert_eq!(seqs(&first), vec![0, 1, 2, 3, 4, 5], "§4.3 — from 0, no gaps");
    assert_eq!(first["cursor"], 5);
    assert_eq!(first["generation"], 1);

    // Two more, then the second page from the cursor the first handed back.
    for n in 6..8 {
        harness
            .log()
            .record(DEPLOYMENT_A, CONVERSATION_ID, delta(&format!("{n}")))
            .expect("record");
    }
    let second = harness.opened(
        &harness
            .get(&format!("/v1/conversations/{CONVERSATION_ID}/events?after=5"))
            .await,
    );
    assert_eq!(seqs(&second), vec![6, 7], "no duplicate of page one");
    assert_eq!(second["cursor"], 7);
}

#[tokio::test]
async fn an_empty_poll_answers_as_soon_as_an_event_is_recorded() {
    let harness = boot().await;
    harness.conversation(DEPLOYMENT_A, CONVERSATION_ID, 1);

    let log = harness.log();
    let writer = tokio::spawn(async move {
        // Long enough that the request is certainly waiting, short enough to be well inside the
        // poll window.
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        log.record(DEPLOYMENT_A, CONVERSATION_ID, delta("늦게 도착"))
            .expect("record");
    });

    let started = std::time::Instant::now();
    let body = harness.opened(
        &harness
            .get(&format!("/v1/conversations/{CONVERSATION_ID}/events?after=-1"))
            .await,
    );
    let waited = started.elapsed();
    writer.await.unwrap();

    assert_eq!(seqs(&body), vec![0]);
    assert!(
        waited < std::time::Duration::from_millis(LONG_POLL_MS),
        "the poll returned on the event, not on the timeout: {waited:?}"
    );
}

#[tokio::test]
async fn an_empty_poll_answers_with_nothing_when_the_wait_runs_out() {
    let harness = boot().await;
    harness.conversation(DEPLOYMENT_A, CONVERSATION_ID, 1);

    let started = std::time::Instant::now();
    let body = harness.opened(
        &harness
            .get(&format!("/v1/conversations/{CONVERSATION_ID}/events?after=-1"))
            .await,
    );
    let waited = started.elapsed();

    assert_eq!(body["events"].as_array().unwrap().len(), 0);
    // The cursor does not move when nothing happened, so the next poll asks the same question.
    assert_eq!(body["cursor"], -1);
    assert!(
        waited >= std::time::Duration::from_millis(LONG_POLL_MS),
        "it waited: {waited:?}"
    );
}

// ---------------------------------------------------------------------------
// D8 — another server's conversation
// ---------------------------------------------------------------------------

#[tokio::test]
async fn another_servers_conversation_is_a_404_on_every_read_and_a_scope_refusal_on_a_command() {
    let harness = boot().await;
    // The conversation exists — on the other server. This session speaks for A.
    harness.conversation(DEPLOYMENT_B, OTHER_CONVERSATION_ID, 1);

    for path in [
        format!("/v1/conversations/{OTHER_CONVERSATION_ID}"),
        format!("/v1/conversations/{OTHER_CONVERSATION_ID}/events?after=-1"),
    ] {
        let reply = harness.get(&path).await;
        assert_eq!(reply.status, 404, "{path}");
        assert!(reply.body.is_empty(), "a 404 carries no body: {path}");
    }

    let frame = harness.frame(
        "cmd_zGXqvyeSkOnjFVYyQRmpxw",
        serde_json::json!({
            "type": "permission.respond",
            "commandId": "cmd_zGXqvyeSkOnjFVYyQRmpxw",
            "clientRequestId": CLIENT_REQUEST_ID,
            "conversationId": OTHER_CONVERSATION_ID,
            "generation": 1,
            "issuedAtMs": 1,
            "expectedRevision": null,
            "permissionId": "perm_nosuchthing________",
            "turnId": "turn_1",
            "requestHash": "x",
            "decision": "allow",
            "optionId": "allow",
        }),
    );
    let reply = harness
        .post_frame(
            &format!("/v1/conversations/{OTHER_CONVERSATION_ID}/permissions/perm_nosuchthing________/respond"),
            &frame,
        )
        .await;
    assert_eq!(reply.status, 404, "a prompt of another server's conversation");

    // `POST /…/commands` is the exception the routes module documents: `conversation.start` names
    // a conversation with no row yet, so the refusal has to be the recorded, replayable one.
    let frame = harness.frame(
        "cmd_aaaaaaaaaaaaaaaaaaaaaa",
        serde_json::json!({
            "type": "conversation.prompt",
            "commandId": "cmd_aaaaaaaaaaaaaaaaaaaaaa",
            "clientRequestId": CLIENT_REQUEST_ID,
            "conversationId": OTHER_CONVERSATION_ID,
            "generation": 1,
            "issuedAtMs": 1,
            "expectedRevision": 1,
            "text": "hello",
        }),
    );
    let reply = harness
        .post_frame(
            &format!("/v1/conversations/{OTHER_CONVERSATION_ID}/commands"),
            &frame,
        )
        .await;
    let event = harness.opened(&reply);
    assert_eq!(event["type"], "command.rejected");
    assert_eq!(event["code"], "scope");
}

// ---------------------------------------------------------------------------
// Permissions
// ---------------------------------------------------------------------------

/// Raises a prompt the way the bridge does and returns `(permissionId, requestHash)`.
fn raise(harness: &Harness) -> (String, String) {
    let event = harness
        .table()
        .raise(
            DEPLOYMENT_A,
            CONVERSATION_ID,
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
    (
        requested.permission_id.clone(),
        requested.request_hash.clone(),
    )
}

fn respond_frame(
    harness: &Harness,
    command_id: &str,
    permission_id: &str,
    request_hash: &str,
    option_id: &str,
) -> Frame {
    harness.frame(
        command_id,
        serde_json::json!({
            "type": "permission.respond",
            "commandId": command_id,
            "clientRequestId": CLIENT_REQUEST_ID,
            "conversationId": CONVERSATION_ID,
            "generation": 1,
            "issuedAtMs": 1,
            "expectedRevision": null,
            "permissionId": permission_id,
            "turnId": "turn_1",
            "requestHash": request_hash,
            "decision": if option_id == "deny" { "deny" } else { "allow" },
            "optionId": option_id,
        }),
    )
}

async fn respond(harness: &Harness, frame: &Frame, permission_id: &str) -> serde_json::Value {
    let reply = harness
        .post_frame(
            &format!("/v1/conversations/{CONVERSATION_ID}/permissions/{permission_id}/respond"),
            frame,
        )
        .await;
    harness.opened(&reply)
}

#[tokio::test]
async fn a_permission_answer_reaches_the_cli_id_and_is_announced_to_every_tab() {
    let harness = boot().await;
    harness.conversation(DEPLOYMENT_A, CONVERSATION_ID, 1);
    let (permission_id, hash) = raise(&harness);

    // It is pending before the answer, and the snapshot says so.
    let snapshot = harness
        .opened(&harness.get(&format!("/v1/conversations/{CONVERSATION_ID}")).await);
    assert_eq!(
        snapshot["snapshot"]["pendingPermissionIds"]
            .as_array()
            .unwrap(),
        &vec![serde_json::json!(permission_id)]
    );

    let frame = respond_frame(&harness, "cmd_zGXqvyeSkOnjFVYyQRmpxw", &permission_id, &hash, "allow");
    let event = respond(&harness, &frame, &permission_id).await;
    assert_eq!(event["type"], "command.completed", "{event}");

    // The backend saw the answer, and what it read back was the CLI's own id — never the opaque
    // one the browser holds (§4.2).
    assert_eq!(harness.backend.seen(), vec!["permission.respond"]);
    assert_eq!(
        harness.backend.cli_refs(),
        vec![serde_json::json!({ "cliRequestId": 42 })]
    );

    // §3.3 — every tab learns the decision, and it is in the transcript.
    let events = harness.opened(
        &harness
            .get(&format!("/v1/conversations/{CONVERSATION_ID}/events?after=-1"))
            .await,
    );
    let decided = events["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["type"] == "permission.decided")
        .expect("permission.decided was recorded");
    assert_eq!(decided["permissionId"], permission_id.as_str());
    assert_eq!(decided["decision"], "allow");
    assert_eq!(decided["optionId"], "allow");
    assert_eq!(decided["decidedBy"], BROWSER_KEY_ID);
    assert_eq!(decided["commandId"], "cmd_zGXqvyeSkOnjFVYyQRmpxw");

    // And it is no longer pending.
    let snapshot = harness
        .opened(&harness.get(&format!("/v1/conversations/{CONVERSATION_ID}")).await);
    assert_eq!(
        snapshot["snapshot"]["pendingPermissionIds"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
}

#[tokio::test]
async fn the_second_answer_is_refused_and_nothing_runs_twice() {
    let harness = boot().await;
    harness.conversation(DEPLOYMENT_A, CONVERSATION_ID, 1);
    let (permission_id, hash) = raise(&harness);

    let first = respond_frame(&harness, "cmd_aaaaaaaaaaaaaaaaaaaaaa", &permission_id, &hash, "allow");
    assert_eq!(
        respond(&harness, &first, &permission_id).await["type"],
        "command.completed"
    );

    // A *different* command id, so this is a second answer rather than a resend.
    let second = respond_frame(&harness, "cmd_bbbbbbbbbbbbbbbbbbbbbb", &permission_id, &hash, "deny");
    let event = respond(&harness, &second, &permission_id).await;
    assert_eq!(event["type"], "command.rejected");
    assert_eq!(event["code"], "permission_already_decided");
    assert_eq!(
        harness.backend.seen(),
        vec!["permission.respond"],
        "the refused answer never reached the runtime"
    );
}

#[tokio::test]
async fn an_option_that_was_not_offered_and_an_altered_request_are_each_refused() {
    let harness = boot().await;
    harness.conversation(DEPLOYMENT_A, CONVERSATION_ID, 1);
    let (permission_id, hash) = raise(&harness);

    let frame = respond_frame(
        &harness,
        "cmd_aaaaaaaaaaaaaaaaaaaaaa",
        &permission_id,
        &hash,
        "allow_always",
    );
    let event = respond(&harness, &frame, &permission_id).await;
    assert_eq!(event["code"], "permission_option_unknown", "{event}");

    // A hash that is not the one the prompt was raised with.
    let frame = respond_frame(
        &harness,
        "cmd_bbbbbbbbbbbbbbbbbbbbbb",
        &permission_id,
        "not-the-hash",
        "allow",
    );
    assert_eq!(
        respond(&harness, &frame, &permission_id).await["code"],
        "permission_request_mismatch"
    );
    assert!(
        harness.backend.seen().is_empty(),
        "neither reached the runtime"
    );
}

#[tokio::test]
async fn the_url_has_to_name_the_prompt_the_frame_answers() {
    let harness = boot().await;
    harness.conversation(DEPLOYMENT_A, CONVERSATION_ID, 1);
    let (permission_id, hash) = raise(&harness);

    let frame = respond_frame(&harness, "cmd_aaaaaaaaaaaaaaaaaaaaaa", &permission_id, &hash, "allow");
    // The signed plaintext says one prompt, the URL says another.
    let reply = harness
        .post_frame(
            &format!("/v1/conversations/{CONVERSATION_ID}/permissions/perm_somethingelse____/respond"),
            &frame,
        )
        .await;
    assert_eq!(reply.status, 403);
    assert!(harness.backend.seen().is_empty());
}

// ---------------------------------------------------------------------------
// Runners
// ---------------------------------------------------------------------------

#[tokio::test]
async fn the_runner_list_carries_no_secret_field_but_the_env() {
    let harness = boot().await;

    // A catalogue with everything §3.2 forbids sending — an API key, a binary path — and a CLI
    // environment, which it does send (README §3.2, 러너).
    std::fs::write(
        harness.ctx.dir().join("runners.json"),
        serde_json::json!({
            "runners": [
                {
                    "kind": "cli",
                    "id": "rnr_claude",
                    "type": "claude",
                    "name": "Claude Code",
                    "binary": "/Users/someone/.local/bin/claude",
                    "argsTemplate": ["-p", "{{prompt}}"],
                    "models": ["sonnet", "opus"],
                    "env": { "ANTHROPIC_API_KEY": "sk-ant-notreal" },
                },
                {
                    "kind": "http",
                    "id": "rnr_ollama",
                    "type": "ollama",
                    "name": "Ollama",
                    "baseUrl": "http://127.0.0.1:11434",
                    "apiKey": "token-notreal",
                    "models": ["qwen3"],
                },
            ]
        })
        .to_string(),
    )
    .expect("write the runner catalogue");

    // `runners.list` travels on the control conversation (§2.3) and is answered by the real
    // backend, so what comes back is the projection the app ships.
    let frame = harness.frame(
        "cmd_zGXqvyeSkOnjFVYyQRmpxw",
        serde_json::json!({
            "type": "runners.list",
            "commandId": "cmd_zGXqvyeSkOnjFVYyQRmpxw",
            "clientRequestId": CLIENT_REQUEST_ID,
            "conversationId": "-",
            "generation": 0,
            "issuedAtMs": 1,
            "expectedRevision": null,
        }),
    );
    let reply = harness.post_frame("/v1/conversations/-/commands", &frame).await;
    let event = harness.opened(&reply);
    assert_eq!(event["type"], "command.completed", "{event}");

    // The whole sealed plaintext, not just the result field: a secret that reached any part of
    // the answer is a secret that left the machine.
    let plaintext = serde_json::to_string(&event).expect("serialise");
    for forbidden in [
        "apiKey",
        "secret",
        "token-notreal",
        "baseUrl",
        "binary",
        "/Users/someone",
        "\u{2022}",
    ] {
        assert!(
            !plaintext.contains(forbidden),
            "`{forbidden}` reached the protocol: {plaintext}"
        );
    }

    // …and what it does carry is enough to choose a runner with.
    let runners = event["result"]["runners"].as_array().expect("a list");
    assert_eq!(runners.len(), 2);
    assert_eq!(runners[0]["runnerId"], "rnr_claude");
    assert_eq!(runners[0]["kind"], "cli");
    assert_eq!(runners[0]["models"][1], "opus");
    // The environment as stored, not the settings window's placeholder.
    assert_eq!(runners[0]["env"]["ANTHROPIC_API_KEY"], "sk-ant-notreal");
    assert_eq!(runners[1]["runnerId"], "rnr_ollama");
    assert_eq!(runners[1]["kind"], "http");
}

// ---------------------------------------------------------------------------
// The session bridge
// ---------------------------------------------------------------------------

#[tokio::test]
async fn the_cli_s_own_events_reach_the_browser_as_protocol_events() {
    let harness = boot().await;
    harness.conversation(DEPLOYMENT_A, CONVERSATION_ID, 1);
    conversations::set_session_id(harness.ctx.as_ref(), DEPLOYMENT_A, CONVERSATION_ID, SESSION_ID)
        .expect("join");

    let bridge = Bridge::new(harness.ctx.clone() as Arc<dyn RuntimeContext>);
    let emit = |name: &str, payload: serde_json::Value| RuntimeEvent {
        scope: EventScope::Conversation {
            deployment_id: DEPLOYMENT_A.into(),
            conversation_id: SESSION_ID.into(),
        },
        name: name.into(),
        payload,
        seq: None,
    };

    bridge.absorb(&emit(
        sessions::EVENT_SESSION_UPDATE,
        serde_json::json!({ "status": "running" }),
    ));
    bridge.absorb(&emit(
        sessions::EVENT_SESSION_EVENT,
        serde_json::json!({
            "event": {
                "type": "assistant",
                "message": { "content": [{ "type": "text", "text": "확인했습니다" }] },
            },
        }),
    ));
    bridge.absorb(&emit(
        sessions::EVENT_SESSION_PERMISSION,
        serde_json::json!({ "requestId": 7, "params": { "toolName": "Bash" } }),
    ));
    bridge.absorb(&emit(
        sessions::EVENT_SESSION_UPDATE,
        serde_json::json!({ "status": "idle" }),
    ));

    let body = harness.opened(
        &harness
            .get(&format!("/v1/conversations/{CONVERSATION_ID}/events?after=-1"))
            .await,
    );
    let kinds: Vec<&str> = body["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["type"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        vec![
            "turn.started",
            "conversation.delta",
            "permission.requested",
            // IST-22: the turn ended with the prompt unanswered, so it is closed for every tab.
            "permission.decided",
            "turn.ended"
        ]
    );
    assert_eq!(seqs(&body), vec![0, 1, 2, 3, 4], "§4.3 — gapless");

    // And nothing in the transcript carries the CLI's own request id.
    assert!(
        !serde_json::to_string(&body).unwrap().contains("\"requestId\""),
        "the CLI request id stays app-internal"
    );
}

// ---------------------------------------------------------------------------
// Restart
// ---------------------------------------------------------------------------

#[tokio::test]
async fn the_conversation_session_join_survives_a_restart() {
    let harness = boot().await;
    harness.conversation(DEPLOYMENT_A, CONVERSATION_ID, 1);
    conversations::set_session_id(harness.ctx.as_ref(), DEPLOYMENT_A, CONVERSATION_ID, SESSION_ID)
        .expect("join");

    // A restart: the store is closed and opened again over the same directory, and the backend —
    // whose map was the only copy of the join before RLY-2-7 — is built fresh.
    harness.ctx.reopen_storage();
    let backend = RuntimeBackend::new(harness.ctx.clone() as Arc<dyn RuntimeContext>);
    let restored = backend.restore(DEPLOYMENT_A).await.expect("restore");
    assert_eq!(restored, 0, "no session index file, so no CLI sessions");

    assert_eq!(
        backend.session_for(DEPLOYMENT_A, CONVERSATION_ID),
        Some(SESSION_ID.to_string()),
        "the join came back off disk"
    );
    // D8: the same conversation id on another server has no join of its own.
    assert_eq!(backend.session_for(DEPLOYMENT_B, CONVERSATION_ID), None);
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn delta(text: &str) -> InnerEvent {
    InnerEvent::ConversationDelta(
        simple_issue_tracker_relay_lib::runtime::protocol::ConversationDelta {
            conversation_id: CONVERSATION_ID.into(),
            generation: 0,
            seq: 0,
            emitted_at_ms: 0,
            turn_id: "turn_1".into(),
            channel: "assistant".into(),
            text_delta: text.into(),
        },
    )
}

fn seqs(body: &serde_json::Value) -> Vec<u64> {
    body["events"]
        .as_array()
        .expect("events")
        .iter()
        .map(|e| e["seq"].as_u64().expect("seq"))
        .collect()
}

// ---------------------------------------------------------------------------
// The event socket — `GET /v1/ws`
//
// The long poll's contract on one connection: a pull answers with the page `GET …/events?after=`
// would, sealed the same way, as soon as there is one. What is under test is that nothing about the
// page changed, that the guard's refusals still hold at the upgrade, and that a socket does not
// outlive the approval it was opened under.
// ---------------------------------------------------------------------------

mod socket {
    use super::*;
    use futures::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    use tokio_tungstenite::tungstenite::{self, Message};

    type Ws = tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>;

    async fn connect(harness: &Harness, origin: &str, protocols: &str) -> Result<(Ws, Option<String>), tungstenite::Error> {
        let stream = tokio::net::TcpStream::connect(("127.0.0.1", harness.port())).await.unwrap();
        let mut request = format!("ws://127.0.0.1:{}/v1/ws", harness.port())
            .into_client_request()
            .unwrap();
        request.headers_mut().insert("Origin", origin.parse().unwrap());
        request.headers_mut().insert("Sec-WebSocket-Protocol", protocols.parse().unwrap());
        let (ws, response) = tokio_tungstenite::client_async(request, stream).await?;
        let chosen = response
            .headers()
            .get("sec-websocket-protocol")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        Ok((ws, chosen))
    }

    fn offer(harness: &Harness) -> String {
        format!("relay.v1, relay-session.{}", harness.session_id)
    }

    async fn open(harness: &Harness) -> Ws {
        connect(harness, DEPLOYMENT_A, &offer(harness)).await.expect("socket opens").0
    }

    async fn pull(ws: &mut Ws, conversation_id: &str, after: i64) {
        let message = serde_json::json!({ "type": "pull", "conversationId": conversation_id, "after": after });
        ws.send(Message::text(message.to_string())).await.expect("send pull");
    }

    async fn next(ws: &mut Ws) -> serde_json::Value {
        loop {
            match ws.next().await {
                Some(Ok(Message::Text(text))) => return serde_json::from_str(&text).expect("json"),
                Some(Ok(_)) => continue,
                other => panic!("the socket ended: {other:?}"),
            }
        }
    }

    /// The page inside an `events` message, opened with the browser's keys — the same check the
    /// HTTP tests make, because the envelope is what protects it on either path.
    fn page(harness: &Harness, message: &serde_json::Value) -> serde_json::Value {
        assert_eq!(message["type"], "events", "{message}");
        harness.opened(&common::Reply {
            status: 200,
            headers: Vec::new(),
            body: message["envelope"].to_string(),
        })
    }

    fn refused_status(result: Result<(Ws, Option<String>), tungstenite::Error>) -> u16 {
        match result {
            Err(tungstenite::Error::Http(response)) => response.status().as_u16(),
            Err(other) => panic!("refused, but not with an HTTP status: {other}"),
            Ok(_) => panic!("the socket opened"),
        }
    }

    #[tokio::test]
    async fn it_opens_with_the_session_in_the_subprotocol_and_answers_ours() {
        let harness = boot().await;
        let (_ws, chosen) = connect(&harness, DEPLOYMENT_A, &offer(&harness)).await.expect("opens");
        // Our protocol, never the session one — echoing that would send the id straight back.
        assert_eq!(chosen.as_deref(), Some("relay.v1"));
    }

    #[tokio::test]
    async fn the_guards_refusals_hold_at_the_upgrade() {
        let harness = boot().await;
        // No session offered.
        assert_eq!(refused_status(connect(&harness, DEPLOYMENT_A, "relay.v1").await), 401);
        // A session nobody opened.
        assert_eq!(
            refused_status(connect(&harness, DEPLOYMENT_A, "relay.v1, relay-session.ses_nobody").await),
            401
        );
        // A real session, from another server's page — D8, the case an allow-list alone lets through.
        assert_eq!(refused_status(connect(&harness, DEPLOYMENT_B, &offer(&harness)).await), 403);
        // Our session without our protocol is not an offer to this API.
        let alone = format!("relay-session.{}", harness.session_id);
        assert_eq!(refused_status(connect(&harness, DEPLOYMENT_A, &alone).await), 401);
    }

    #[tokio::test]
    async fn a_pull_carries_the_page_the_http_route_answers() {
        let harness = boot().await;
        harness.conversation(DEPLOYMENT_A, CONVERSATION_ID, 1);
        for n in 0..3 {
            harness.log().record(DEPLOYMENT_A, CONVERSATION_ID, delta(&format!("{n}"))).expect("record");
        }
        let over_http = harness.opened(
            &harness.get(&format!("/v1/conversations/{CONVERSATION_ID}/events?after=-1")).await,
        );

        let mut ws = open(&harness).await;
        pull(&mut ws, CONVERSATION_ID, -1).await;
        let message = next(&mut ws).await;
        assert_eq!(message["conversationId"], CONVERSATION_ID);
        let over_socket = page(&harness, &message);

        assert_eq!(seqs(&over_socket), vec![0, 1, 2]);
        assert_eq!(over_socket, over_http, "the same page either way");
    }

    #[tokio::test]
    async fn a_pull_answers_as_soon_as_an_event_is_recorded() {
        let harness = boot().await;
        harness.conversation(DEPLOYMENT_A, CONVERSATION_ID, 1);
        let mut ws = open(&harness).await;
        pull(&mut ws, CONVERSATION_ID, -1).await;

        let log = harness.log();
        let writer = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(80)).await;
            log.record(DEPLOYMENT_A, CONVERSATION_ID, delta("늦게 도착")).expect("record");
        });
        let started = std::time::Instant::now();
        let body = page(&harness, &next(&mut ws).await);
        writer.await.unwrap();

        assert_eq!(seqs(&body), vec![0]);
        assert!(
            started.elapsed() < std::time::Duration::from_millis(LONG_POLL_MS),
            "pushed on the event, not on the timeout: {:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn an_empty_pull_answers_with_nothing_when_the_hold_runs_out() {
        // §4.3: the empty page is how the browser hears the generation when nothing newer exists.
        let harness = boot().await;
        harness.conversation(DEPLOYMENT_A, CONVERSATION_ID, 1);
        let mut ws = open(&harness).await;
        let started = std::time::Instant::now();
        pull(&mut ws, CONVERSATION_ID, -1).await;
        let body = page(&harness, &next(&mut ws).await);

        assert_eq!(body["events"].as_array().unwrap().len(), 0);
        assert_eq!(body["cursor"], -1);
        assert_eq!(body["generation"], 1);
        assert!(started.elapsed() >= std::time::Duration::from_millis(LONG_POLL_MS));
    }

    #[tokio::test]
    async fn a_second_pull_for_a_conversation_replaces_the_first() {
        let harness = boot().await;
        harness.conversation(DEPLOYMENT_A, CONVERSATION_ID, 1);
        let mut ws = open(&harness).await;
        pull(&mut ws, CONVERSATION_ID, -1).await;
        pull(&mut ws, CONVERSATION_ID, -1).await;
        harness.log().record(DEPLOYMENT_A, CONVERSATION_ID, delta("한 번")).expect("record");

        assert_eq!(seqs(&page(&harness, &next(&mut ws).await)), vec![0]);
        // One page, not two: the first pull was dropped when the second arrived.
        let second = tokio::time::timeout(std::time::Duration::from_millis(LONG_POLL_MS / 2), next(&mut ws)).await;
        assert!(second.is_err(), "a second page arrived: {second:?}");
    }

    #[tokio::test]
    async fn another_servers_conversation_is_a_404_on_the_socket_too() {
        let harness = boot().await;
        harness.conversation(DEPLOYMENT_B, OTHER_CONVERSATION_ID, 1);
        let mut ws = open(&harness).await;
        pull(&mut ws, OTHER_CONVERSATION_ID, -1).await;
        let message = next(&mut ws).await;
        assert_eq!(message["type"], "error");
        assert_eq!(message["status"], 404);
        assert_eq!(message["reason"], "unknown-conversation");
        assert!(message.get("envelope").is_none());
    }

    #[tokio::test]
    async fn a_revoked_browser_loses_its_socket() {
        let harness = boot().await;
        let mut ws = open(&harness).await;
        harness.handle.transport().browsers.revoke(DEPLOYMENT_A, BROWSER_KEY_ID);

        // Within one heartbeat — the long-poll period, 400 ms here.
        let closed = tokio::time::timeout(std::time::Duration::from_millis(LONG_POLL_MS * 3), async {
            loop {
                match ws.next().await {
                    Some(Ok(Message::Close(frame))) => return frame.map(|f| u16::from(f.code)),
                    Some(Ok(_)) => continue,
                    _ => return None,
                }
            }
        })
        .await
        .expect("closed within a heartbeat");
        assert_eq!(closed, Some(4403));
    }
}
