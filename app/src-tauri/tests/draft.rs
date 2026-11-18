//! `draft.take` over the loopback, end to end (RLY-3-9).
//!
//! `src/auth/deeplink.rs`'s own tests cover the link and the store. This file covers the half
//! they cannot: **who may read a draft.** The text a third-party page handed over travels on the
//! sealed control conversation, so the only caller that can ask for it is a browser this machine
//! already approved for that deployment — which is the whole reason the text is not in the URL.
//!
//! The three properties, in the order they matter:
//!
//! 1. an approved browser gets the draft, with the source origin marked as a claim;
//! 2. the second ask is `draft_not_found` — taken means gone;
//! 3. a draft filed under another deployment is `draft_not_found` too, not "another server's" (D8).

use std::sync::Arc;

use simple_issue_tracker_relay_lib::auth::deeplink::{drafts, Draft};
use simple_issue_tracker_relay_lib::crypto::frame::Frame;
use simple_issue_tracker_relay_lib::crypto::session::SessionKeys;
use simple_issue_tracker_relay_lib::runtime::commands::{
    CommandBackend, CommandCore, RegistryScope, RuntimeBackend, ScopeCheck,
};
use simple_issue_tracker_relay_lib::runtime::context::RuntimeContext;
use simple_issue_tracker_relay_lib::runtime::test_ctx::InMemoryRuntimeContext;
use simple_issue_tracker_relay_lib::transport::{
    ApprovedBrowsers, InMemoryHost, LocalTransportConfig, LocalTransportHandle, TransportHost,
};

mod common;
use common::{json_headers, open_sealed, send, FrameSpec, Reply, TestBrowser};

const DEPLOYMENT_A: &str = "https://issue.example-a.test";
const DEPLOYMENT_B: &str = "https://issue.example-b.test";
const BROWSER_KEY_ID: &str = "brw_19CAqY3_VUp3r-nz-R9mxA";
const PAIRING_ID: &str = "pair_eBDSuDrJ2V6vMAmsykyHJg";
const DEVICE_ID: &str = "dev_5BsJZSPshSbKBs11uZRzuQ";
const CLIENT_REQUEST_ID: &str = "req_8Tdjvus_SJ8G80rLWleiEA";
/// The control conversation (§2.3) — `draft.take` belongs to no conversation.
const CONTROL: &str = "-";
const PAGE_TEXT: &str = "결제 화면에서 저장을 누르면 500 이 납니다";

struct Harness {
    handle: LocalTransportHandle,
    browser: TestBrowser,
    session_id: String,
    keys: SessionKeys,
    outbound_seq: std::cell::Cell<u64>,
    next_command: std::cell::Cell<u32>,
}

impl Harness {
    fn next_seq(&self) -> u64 {
        let seq = self.outbound_seq.get() + 1;
        self.outbound_seq.set(seq);
        seq
    }

    /// A fresh `cmd_` each call — a repeated one is a de-duplicated resend (§3.4), which is not
    /// what these tests are about.
    fn command_id(&self) -> String {
        let n = self.next_command.get() + 1;
        self.next_command.set(n);
        format!("cmd_{n:0>22}")
    }

    /// Sends one `draft.take` and returns the terminal event the browser opens.
    async fn take(&self, draft_id: &str) -> serde_json::Value {
        let command_id = self.command_id();
        let inner = serde_json::json!({
            "type": "draft.take",
            "commandId": command_id,
            "clientRequestId": CLIENT_REQUEST_ID,
            "conversationId": CONTROL,
            "generation": 0,
            "issuedAtMs": 1,
            "expectedRevision": serde_json::Value::Null,
            "draftId": draft_id,
        });

        let mut spec = FrameSpec::new(
            DEPLOYMENT_A,
            BROWSER_KEY_ID,
            DEVICE_ID,
            CONTROL,
            &command_id,
            CLIENT_REQUEST_ID,
            self.next_seq(),
            self.handle.transport().host.now_ms(),
        );
        spec.generation = 0;
        let frame: Frame = common::seal(&spec, &self.keys, &self.browser.identity, &inner);

        let reply: Reply = send(
            self.handle.port(),
            "POST",
            "/v1/conversations/-/commands",
            &json_headers(DEPLOYMENT_A, Some(self.session_id.as_str())),
            Some(serde_json::to_vec(&frame).unwrap().as_slice()),
        )
        .await;
        open_sealed(&self.keys, &reply)
    }
}

/// A listener with a session open on `DEPLOYMENT_A` and the **real** runtime backend attached.
async fn boot() -> Harness {
    let ctx = Arc::new(InMemoryRuntimeContext::new());
    ctx.register_deployment(DEPLOYMENT_A);
    ctx.register_deployment(DEPLOYMENT_B);

    let backend = Arc::new(RuntimeBackend::new(ctx.clone() as Arc<dyn RuntimeContext>));
    let browser = TestBrowser::new();
    let browsers = Arc::new(ApprovedBrowsers::with_entries(vec![
        browser.approval(DEPLOYMENT_A, BROWSER_KEY_ID, PAIRING_ID, DEVICE_ID),
    ]));
    let scope = Arc::new(RegistryScope::new(
        ctx.clone() as Arc<dyn RuntimeContext>,
        Arc::clone(&browsers),
    ));
    let core = Arc::new(CommandCore::new(
        ctx.clone() as Arc<dyn RuntimeContext>,
        scope as Arc<dyn ScopeCheck>,
        backend as Arc<dyn CommandBackend>,
    ));
    let host: Arc<InMemoryHost> = Arc::new(InMemoryHost::new());

    let handle = simple_issue_tracker_relay_lib::transport::start(
        LocalTransportConfig {
            port: 0,
            bind_v6: false,
            long_poll_ms: 400,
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

    let (session_id, keys) =
        common::open_session(handle.port(), &browser, DEPLOYMENT_A, BROWSER_KEY_ID, PAIRING_ID)
            .await;
    Harness {
        handle,
        browser,
        session_id,
        keys,
        outbound_seq: std::cell::Cell::new(0),
        next_command: std::cell::Cell::new(0),
    }
}

/// A draft as `handle_draft_link` would have left it.
fn store(deployment_id: &str) -> String {
    drafts().put(Draft {
        deployment_id: deployment_id.to_string(),
        issue_code: "DEV-1284".into(),
        text: PAGE_TEXT.into(),
        source_origin: Some("https://admin.customer.test".into()),
        // The wall clock, because the store's TTL runs on it: a fixed timestamp would make these
        // tests pass today and stop finding anything a year from now.
        created_at_ms: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_millis() as u64,
    })
}

#[tokio::test]
async fn an_approved_browser_takes_the_draft_once() {
    let harness = boot().await;
    let draft_id = store(DEPLOYMENT_A);

    let event = harness.take(&draft_id).await;
    assert_eq!(event["type"], "command.completed", "{event}");
    let result = &event["result"];
    assert_eq!(result["issueCode"], "DEV-1284");
    assert_eq!(result["text"], PAGE_TEXT);
    assert_eq!(result["sourceOrigin"], "https://admin.customer.test");
    assert!(result["createdAtMs"].is_number(), "{event}");

    // Taken means gone — a second tab with the same link gets nothing.
    let again = harness.take(&draft_id).await;
    assert_eq!(again["type"], "command.rejected", "{again}");
    assert_eq!(again["code"], "draft_not_found", "{again}");
}

#[tokio::test]
async fn another_deployments_draft_is_not_found_rather_than_refused() {
    let harness = boot().await;
    let draft_id = store(DEPLOYMENT_B);

    let event = harness.take(&draft_id).await;
    assert_eq!(event["type"], "command.rejected", "{event}");
    assert_eq!(event["code"], "draft_not_found", "{event}");
    assert!(
        !serde_json::to_string(&event).expect("serialise").contains("결제"),
        "the other server's text must not travel: {event}"
    );

    // And it is still there for the server it belongs to: a refused read must not consume it.
    assert!(drafts().take(DEPLOYMENT_B, &draft_id).is_some());
}

#[tokio::test]
async fn an_unknown_draft_id_is_not_found() {
    let harness = boot().await;
    let event = harness.take("dft_0000000000000000000000").await;
    assert_eq!(event["type"], "command.rejected", "{event}");
    assert_eq!(event["code"], "draft_not_found", "{event}");
}
