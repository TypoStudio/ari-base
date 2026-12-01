//! Answering a permission prompt over the server relay (RLY-4-7).
//!
//! ## Why this file exists at all
//!
//! The loopback has a route of its own — `POST /v1/conversations/:id/permissions/:pid/respond` —
//! and `transport_routes.rs` covers it. **The relay has no routes.** A relayed command arrives as
//! one envelope on `GET /devices/:id/commands` and the app runs every one of them through
//! `open_command` + `CommandCore::handle`, with `PathExpectation::default()`. So the question this
//! file answers is the one that route hid: does a `permission.respond` that never touched a
//! dedicated path still get design §8's re-verification — hash, turn, expiry, offered option,
//! first-answer-wins, ownership — and does it still announce `permission.decided` to every tab?
//!
//! ## The seam
//!
//! [`run_command`] with `PathExpectation::default()`, which is *literally* the call
//! `RemoteLoop::execute` makes after it has found the session keys and checked the server's routing
//! copy of the `commandId`. Driving `RemoteLoop` itself would add a fake `RemoteApi` and a polling
//! cadence to a test about permission decisions — `remote_transport.rs` owns that half — and would
//! not exercise one line more of the path under test.
//!
//! Everything below the seam is real: real ECDH session keys, a real sealed and signed frame, the
//! real `CommandCore`, the real `PermissionTable` on a real SQLite file.

use std::sync::Arc;

use p256::ecdsa::SigningKey;
use p256::SecretKey;
use rand_core::OsRng;

use ari_base_lib::crypto::envelope::EnvelopeHeader;
use ari_base_lib::crypto::frame::{seal_command, Frame};
use ari_base_lib::crypto::identity::CommandBinding;
use ari_base_lib::crypto::session::{
    derive_session_keys, Direction, HandshakeContext, SessionKeys,
};
use ari_base_lib::crypto::PROTOCOL_VERSION;
use ari_base_lib::runtime::commands::{
    BackendFuture, BackendRequest, CommandBackend, CommandCore, InMemoryScope, ScopeCheck,
};
use ari_base_lib::runtime::context::RuntimeContext;
use ari_base_lib::runtime::conversations::{self, StartMeta};
use ari_base_lib::runtime::origins::{ensure_origin, TrustKind, BUNDLED_ORIGIN};
use ari_base_lib::runtime::native::{NativeConfirmKind, NativeDecision};
use ari_base_lib::runtime::outbox::CURSOR_START;
use ari_base_lib::runtime::permissions::{Elevation, Gate, RaisedPermission};
use ari_base_lib::runtime::protocol::{InnerEvent, PermissionOption};
use ari_base_lib::runtime::test_ctx::InMemoryRuntimeContext;
use ari_base_lib::runtime::turns::{self, ConversationRow};
use ari_base_lib::transport::envelope::{run_command, PathExpectation};
use ari_base_lib::transport::session::Session;

const A: &str = "https://issue.example-a.test";
const B: &str = "https://issue.example-b.test";
const DEVICE: &str = "dev_5BsJZSPshSbKBs11uZRzuQ";
const BROWSER: &str = "brw_19CAqY3_VUp3r-nz-R9mxA";
const CONV: &str = "conv_eBDSuDrJ2V6vMAmsykyHJg";
const OTHER_CONV: &str = "conv_other___________w";
const THIRD_CONV: &str = "conv_third___________w";
const FOURTH_CONV: &str = "conv_fourth__________w";
const GENERATION: u32 = 1;

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

/// A backend that answers `ok` to whatever reached execution.
///
/// The real one maps the opaque id back to the CLI's own request id, which `bridge.rs` covers. Here
/// the subject is what happens *before* execution — every check in design §8 — so the backend only
/// has to not be the reason something failed. It keeps the elevation each command was handed.
#[derive(Default)]
struct OkBackend {
    handed: Arc<std::sync::Mutex<Vec<Elevation>>>,
}

impl CommandBackend for OkBackend {
    fn run<'a>(
        &'a self,
        request: BackendRequest,
    ) -> BackendFuture<'a, Result<serde_json::Value, String>> {
        self.handed.lock().unwrap().push(request.elevation);
        Box::pin(async move { Ok(serde_json::json!({ "ok": true })) })
    }
}

struct Harness {
    /// The deployment the session speaks for.
    deployment: String,
    ctx: Arc<InMemoryRuntimeContext>,
    core: CommandCore,
    scope: Arc<InMemoryScope>,
    session: Session,
    /// The browser's own copy of the session keys — what the frames are sealed with.
    keys: SessionKeys,
    identity: SigningKey,
    /// The elevation each command that reached the backend was handed (`BackendRequest::elevation`).
    handed: Arc<std::sync::Mutex<Vec<Elevation>>>,
}

impl Harness {
    fn new() -> Harness {
        let ctx = Arc::new(InMemoryRuntimeContext::new());
        ctx.register_deployment(A);
        ctx.register_deployment(B);
        Harness::with(ctx, A)
    }

    /// A session for a server page (T3): `A` filed as a `server` origin.
    fn server() -> Harness {
        let ctx = Arc::new(InMemoryRuntimeContext::new());
        ensure_origin(ctx.as_ref(), A, TrustKind::Server, "A").expect("server row");
        Harness::with(ctx, A)
    }

    /// A session for the app's own bundled page (T1), filed under `app://bundled`.
    fn bundled() -> Harness {
        let ctx = Arc::new(InMemoryRuntimeContext::new());
        ensure_origin(ctx.as_ref(), BUNDLED_ORIGIN, TrustKind::Bundled, "Ari").expect("bundled row");
        Harness::with(ctx, BUNDLED_ORIGIN)
    }

    fn with(ctx: Arc<InMemoryRuntimeContext>, deployment: &str) -> Harness {
        let scope = Arc::new(InMemoryScope::new());
        let backend = OkBackend::default();
        let handed = Arc::clone(&backend.handed);
        scope.approve_browser(A, BROWSER);
        scope.approve_browser(B, BROWSER);
        scope.approve_browser(deployment, BROWSER);

        let core = CommandCore::new(
            ctx.clone() as Arc<dyn RuntimeContext>,
            scope.clone() as Arc<dyn ScopeCheck>,
            Arc::new(backend) as Arc<dyn CommandBackend>,
        );

        // Built by hand rather than through the handshake — `transport_local.rs` is where the
        // handshake is the subject — but the keys are real ECDH output and the frames below really
        // are sealed and signed with them.
        let device_agree = SecretKey::random(&mut OsRng);
        let browser_agree = SecretKey::random(&mut OsRng);
        let keys = derive_session_keys(
            &browser_agree,
            &device_agree.public_key(),
            &HandshakeContext {
                deployment_id: deployment,
                device_public: &device_agree.public_key(),
                browser_public: &browser_agree.public_key(),
                pairing_id: "pair_remote",
                key_generation: 0,
            },
        )
        .expect("derive session keys");
        let identity = SigningKey::from(&SecretKey::random(&mut OsRng));

        let session = Session {
            id: "ses_remote_permissions".into(),
            deployment_id: deployment.into(),
            browser_key_id: BROWSER.into(),
            device_id: DEVICE.into(),
            key_generation: 0,
            keys: keys.clone(),
            browser_identity: *identity.verifying_key(),
        };

        Harness {
            deployment: deployment.to_string(),
            ctx,
            core,
            scope,
            session,
            keys,
            identity,
            handed,
        }
    }

    /// A conversation with a row, owned by this browser — what `conversation.start` would have left.
    fn conversation(&self, deployment_id: &str, conversation_id: &str) {
        turns::create(
            self.ctx.as_ref(),
            &ConversationRow {
                deployment_id: deployment_id.to_string(),
                conversation_id: conversation_id.to_string(),
                run_path: "resident".into(),
                revision: 0,
                generation: GENERATION,
            },
        )
        .expect("create the conversation");
        self.scope
            .remember_conversation(deployment_id, conversation_id);
    }

    /// [`conversation`](Harness::conversation) with a start record naming `runner_id`: what a grant
    /// is held for (S-01).
    fn conversation_on(&self, deployment_id: &str, conversation_id: &str, runner_id: &str) {
        self.conversation(deployment_id, conversation_id);
        let start = StartMeta { runner_id: runner_id.to_string(), ..Default::default() };
        conversations::save_start(self.ctx.as_ref(), deployment_id, conversation_id, &start).expect("save the start");
    }

    /// One `conversation.start` of `runner_id` in `mode`, sealed as a relayed frame.
    fn start_frame(&self, command_id: &str, seq: u64, conversation_id: &str, runner_id: &str, mode: &str) -> Frame {
        self.command_frame(
            command_id,
            seq,
            conversation_id,
            serde_json::json!({ "type": "conversation.start", "runnerId": runner_id, "model": "", "mode": mode }),
        )
    }

    /// Raises a prompt the way `bridge.rs` does, and answers `(permissionId, requestHash)`.
    fn raise(&self, deployment_id: &str, conversation_id: &str, gate: Gate) -> (String, String) {
        let event = self
            .core
            .permissions()
            .raise(
                deployment_id,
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
                    change: None,
                    gate,
                },
            )
            .expect("raise");
        let InnerEvent::PermissionRequested(requested) = &event else {
            panic!("permission.requested");
        };
        // Recorded, because that is what a browser reads it from — and what gives the prompt a seq.
        self.core
            .permissions()
            .record(deployment_id, conversation_id, event.clone());
        (
            requested.permission_id.clone(),
            requested.request_hash.clone(),
        )
    }

    /// One `permission.respond`, sealed as a relayed frame.
    #[allow(clippy::too_many_arguments)]
    fn respond_frame(
        &self,
        command_id: &str,
        seq: u64,
        conversation_id: &str,
        permission_id: &str,
        request_hash: &str,
        turn_id: &str,
        option_id: &str,
    ) -> Frame {
        self.command_frame(
            command_id,
            seq,
            conversation_id,
            serde_json::json!({
                "type": "permission.respond",
                "permissionId": permission_id,
                "turnId": turn_id,
                "requestHash": request_hash,
                "decision": if option_id == "deny" { "deny" } else { "allow" },
                "optionId": option_id,
            }),
        )
    }

    /// Any command, sealed as a relayed frame: `body` plus the fields every command carries.
    fn command_frame(
        &self,
        command_id: &str,
        seq: u64,
        conversation_id: &str,
        body: serde_json::Value,
    ) -> Frame {
        let mut inner = serde_json::json!({
            "commandId": command_id,
            "clientRequestId": format!("req_{command_id}"),
            "conversationId": conversation_id,
            "generation": GENERATION,
            "issuedAtMs": self.ctx.now_ms(),
            "expectedRevision": serde_json::Value::Null,
        });
        for (key, value) in body.as_object().expect("an object") {
            inner[key] = value.clone();
        }
        let now_ms = self.ctx.now_ms();
        let header = EnvelopeHeader {
            protocol_version: PROTOCOL_VERSION,
            deployment_id: self.deployment.clone(),
            key_generation: 0,
            sender_id: BROWSER.to_string(),
            target_id: DEVICE.to_string(),
            conversation_id: conversation_id.to_string(),
            seq,
            expires_at_ms: now_ms + 30_000,
            direction: Direction::BrowserToDevice,
        };
        let binding = CommandBinding {
            deployment_id: self.deployment.clone(),
            command_id: command_id.to_string(),
            client_request_id: format!("req_{command_id}"),
            conversation_id: conversation_id.to_string(),
            target_device_id: DEVICE.to_string(),
            generation: GENERATION,
            seq,
            expires_at_ms: header.expires_at_ms,
        };
        seal_command(
            &header,
            &binding,
            &self.keys.browser_to_device,
            &self.identity,
            &serde_json::to_vec(&inner).expect("serialise the inner command"),
        )
        .expect("seal the command")
    }

    /// The relayed path: no route, `PathExpectation::default()` — `RemoteLoop::execute`'s own call.
    async fn relay(&self, frame: &Frame) -> serde_json::Value {
        run_command(
            frame,
            &self.session,
            self.ctx.now_ms(),
            &self.core,
            PathExpectation::default(),
        )
        .await
        .expect("the frame opens")
    }

    /// Every event recorded on one conversation, as `(type, payload)`.
    fn events(&self, deployment_id: &str, conversation_id: &str) -> Vec<(String, serde_json::Value)> {
        self.core
            .events()
            .events_after(deployment_id, conversation_id, GENERATION, CURSOR_START)
            .expect("read events")
            .into_iter()
            .map(|e| (e.kind, e.payload))
            .collect()
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// The whole point: the relay has no `…/permissions/:id/respond`, and the answer still decides.
#[tokio::test]
async fn a_relayed_permission_respond_decides_the_prompt_and_announces_it() {
    let h = Harness::new();
    h.conversation(A, CONV);
    let (permission_id, hash) = h.raise(A, CONV, Gate::Page);

    let frame = h.respond_frame(
        "cmd_zGXqvyeSkOnjFVYyQRmpxw",
        1,
        CONV,
        &permission_id,
        &hash,
        "turn_1",
        "allow",
    );
    let event = h.relay(&frame).await;
    assert_eq!(event["type"], "command.completed", "{event}");

    // Design §3.3: the decision goes to *every* tab, not only to whoever sent the command. The ack
    // is a single-consumer channel, so the event log is the part that makes the other tabs' boxes
    // close — and it is what the browser is allowed to treat as the outcome (design §8's
    // "브라우저의 전달 완료 표시는 실행 완료와 구분한다").
    let decided: Vec<_> = h
        .events(A, CONV)
        .into_iter()
        .filter(|(kind, _)| kind == "permission.decided")
        .collect();
    assert_eq!(decided.len(), 1, "exactly one decision: {decided:?}");
    let payload = &decided[0].1;
    assert_eq!(payload["permissionId"], permission_id.as_str());
    assert_eq!(payload["decision"], "allow");
    assert_eq!(payload["optionId"], "allow");
    assert_eq!(payload["commandId"], "cmd_zGXqvyeSkOnjFVYyQRmpxw");
    assert_eq!(payload["decidedBy"], BROWSER);

    // And the prompt is no longer waiting — a tab that opens now draws no box for it.
    assert!(
        h.core
            .permissions()
            .pending(A, CONV)
            .expect("pending")
            .is_empty(),
        "the prompt is consumed"
    );
}

/// §3.3's "첫 응답만 적용", over the relay. The second tab is told, rather than silently ignored.
#[tokio::test]
async fn a_second_relayed_answer_is_told_the_prompt_was_already_decided() {
    let h = Harness::new();
    h.conversation(A, CONV);
    let (permission_id, hash) = h.raise(A, CONV, Gate::Page);

    let first = h.respond_frame(
        "cmd_zGXqvyeSkOnjFVYyQRmpxw",
        1,
        CONV,
        &permission_id,
        &hash,
        "turn_1",
        "allow",
    );
    assert_eq!(h.relay(&first).await["type"], "command.completed");

    // A different command id, because the same one would be answered from the de-duplication record
    // (§3.4) and would prove nothing about the claim.
    let second = h.respond_frame(
        "cmd_2ndTabAnswersTooAAAA",
        2,
        CONV,
        &permission_id,
        &hash,
        "turn_1",
        "deny",
    );
    let event = h.relay(&second).await;
    assert_eq!(event["type"], "command.rejected", "{event}");
    assert_eq!(event["code"], "permission_already_decided");

    // One decision announced, not two: the loser must not move any tab's box to "거부됨".
    let decided = h
        .events(A, CONV)
        .into_iter()
        .filter(|(kind, _)| kind == "permission.decided")
        .count();
    assert_eq!(decided, 1);
}

/// D8, over the relay: another conversation's prompt and another server's prompt are both
/// `permission_not_found`. Telling them apart would make the id a probe.
#[tokio::test]
async fn a_relayed_answer_for_another_conversation_or_server_is_not_found() {
    let h = Harness::new();
    h.conversation(A, CONV);
    h.conversation(A, OTHER_CONV);
    h.conversation(B, CONV);

    // Raised on `OTHER_CONV`, answered on `CONV` — the browser holds a real id that this
    // conversation has no claim to.
    let (other_conv_permission, hash) = h.raise(A, OTHER_CONV, Gate::Page);
    let frame = h.respond_frame(
        "cmd_wrongConversation_A",
        1,
        CONV,
        &other_conv_permission,
        &hash,
        "turn_1",
        "allow",
    );
    let event = h.relay(&frame).await;
    assert_eq!(event["type"], "command.rejected", "{event}");
    assert_eq!(
        event["code"], "permission_not_found",
        "another conversation's prompt"
    );

    // Raised on server B, answered through server A's session. Same id, same conversation id — the
    // only difference is which deployment the session speaks for.
    let (server_b_permission, b_hash) = h.raise(B, CONV, Gate::Page);
    let frame = h.respond_frame(
        "cmd_wrongServer_AAAAAAA",
        2,
        CONV,
        &server_b_permission,
        &b_hash,
        "turn_1",
        "allow",
    );
    let event = h.relay(&frame).await;
    assert_eq!(event["type"], "command.rejected", "{event}");
    assert_eq!(event["code"], "permission_not_found", "another server's prompt");

    // Neither prompt moved.
    assert_eq!(h.core.permissions().pending(A, OTHER_CONV).unwrap().len(), 1);
    assert_eq!(h.core.permissions().pending(B, CONV).unwrap().len(), 1);
}

/// Design §8's last line. A prompt that needs this computer's own dialog is not answerable from a
/// browser — and hiding the button is not the enforcement, this is.
#[tokio::test]
async fn a_native_only_prompt_cannot_be_answered_over_the_relay() {
    let h = Harness::new();
    h.conversation(A, CONV);
    let (permission_id, hash) = h.raise(A, CONV, Gate::NativeOnly);

    // It is drawn: the browser has to be able to say *why* there is no approve button, so the flag
    // travels with the prompt rather than the prompt being hidden.
    let requested = h
        .events(A, CONV)
        .into_iter()
        .find(|(kind, _)| kind == "permission.requested")
        .expect("the prompt was announced");
    assert_eq!(requested.1["native"], true, "{}", requested.1);

    let frame = h.respond_frame(
        "cmd_nativeBypassAttempt",
        1,
        CONV,
        &permission_id,
        &hash,
        "turn_1",
        "allow",
    );
    let event = h.relay(&frame).await;
    assert_eq!(event["type"], "command.rejected", "{event}");
    assert_eq!(event["code"], "native_confirm_required");

    // Still waiting for the machine's own dialog, and no decision was announced.
    assert_eq!(h.core.permissions().pending(A, CONV).unwrap().len(), 1);
    assert!(!h
        .events(A, CONV)
        .iter()
        .any(|(kind, _)| kind == "permission.decided"));
}

/// IST-22: a prompt does not expire. An answer given long after the question — over the relay,
/// where latency made a late answer ordinary — still decides it and reaches the agent.
#[tokio::test]
async fn a_relayed_answer_long_after_the_prompt_still_decides_it() {
    let h = Harness::new();
    h.conversation(A, CONV);
    let (permission_id, hash) = h.raise(A, CONV, Gate::Page);

    h.ctx.advance_ms(24 * 60 * 60 * 1000);

    let frame = h.respond_frame(
        "cmd_tooLateToAnswerAAAA",
        1,
        CONV,
        &permission_id,
        &hash,
        "turn_1",
        "allow",
    );
    let event = h.relay(&frame).await;
    assert_eq!(event["type"], "command.completed", "{event}");
    assert!(h.core.permissions().pending(A, CONV).unwrap().is_empty());
}

/// The prompt's own fields are re-verified on the relayed path too — a frame that echoes a hash the
/// prompt was not raised with is refused (design §8: "원본 요청·해시·턴·… 앱이 다시 검증한다").
#[tokio::test]
async fn a_relayed_answer_that_echoes_the_wrong_request_is_refused() {
    let h = Harness::new();
    h.conversation(A, CONV);
    let (permission_id, _hash) = h.raise(A, CONV, Gate::Page);

    let frame = h.respond_frame(
        "cmd_forgedHashAAAAAAAAA",
        1,
        CONV,
        &permission_id,
        "not-the-hash-it-was-raised-with",
        "turn_1",
        "allow",
    );
    let event = h.relay(&frame).await;
    assert_eq!(event["type"], "command.rejected", "{event}");
    assert_eq!(event["code"], "permission_request_mismatch");

    // And an option nobody offered, with the honest hash.
    let (second_id, hash) = h.raise(A, CONV, Gate::Page);
    let frame = h.respond_frame(
        "cmd_unknownOptionAAAAAA",
        2,
        CONV,
        &second_id,
        &hash,
        "turn_1",
        "allow-always-and-forever",
    );
    let event = h.relay(&frame).await;
    assert_eq!(event["code"], "permission_option_unknown", "{event}");
}

// ---------------------------------------------------------------------------
// S-01: the permission box
// ---------------------------------------------------------------------------

fn decided_count(h: &Harness, deployment_id: &str, conversation_id: &str) -> usize {
    h.events(deployment_id, conversation_id)
        .iter()
        .filter(|(kind, _)| kind == "permission.decided")
        .count()
}

/// S-01, security review §4.1. A page of a server origin cannot approve a write or exec tool by
/// itself: the approval asks this computer once for the conversation's runner. Nobody to ask, a no,
/// and a yes are three different outcomes; a refusal needs no window at all.
#[tokio::test]
async fn a_write_tool_cannot_be_approved_by_the_page_until_this_computer_agrees() {
    let h = Harness::new();
    h.conversation_on(A, CONV, "rnr_one");
    h.conversation_on(A, OTHER_CONV, "rnr_two");
    let asked = || h.ctx.ui_script().requests();

    // ---- nobody to ask: refused, and the prompt is still waiting.
    let (first, first_hash) = h.raise(A, CONV, Gate::Elevated);
    let event = h
        .relay(&h.respond_frame("cmd_nobodyToAskAAAAAAAA", 1, CONV, &first, &first_hash, "turn_1", "allow"))
        .await;
    assert_eq!(event["type"], "command.rejected", "{event}");
    assert_eq!(event["code"], "native_confirm_required");
    assert_eq!(asked().len(), 1, "this computer was asked");
    assert_eq!(asked()[0].kind, NativeConfirmKind::Elevation { bypass: false });
    assert_eq!(h.core.permissions().pending(A, CONV).unwrap(), vec![first.clone()]);
    assert_eq!(decided_count(&h, A, CONV), 0);

    // ---- a refusal is the page's to give, and asks nothing.
    let event = h
        .relay(&h.respond_frame("cmd_refusalNeedsNothing", 2, CONV, &first, &first_hash, "turn_1", "deny"))
        .await;
    assert_eq!(event["type"], "command.completed", "{event}");
    assert_eq!(asked().len(), 1);

    // ---- yes, in another conversation: approved, and held for that conversation's runner only.
    let (third, third_hash) = h.raise(A, OTHER_CONV, Gate::Elevated);
    h.ctx.ui_script().push_decision(NativeDecision::Approved);
    let event = h
        .relay(&h.respond_frame("cmd_thisComputerSaysOk", 3, OTHER_CONV, &third, &third_hash, "turn_1", "allow"))
        .await;
    assert_eq!(event["type"], "command.completed", "{event}");
    assert_eq!(asked().len(), 2);
    assert_eq!(decided_count(&h, A, OTHER_CONV), 1);

    let (fourth, fourth_hash) = h.raise(A, OTHER_CONV, Gate::Elevated);
    let event = h
        .relay(&h.respond_frame("cmd_heldForTheConvAAAA", 4, OTHER_CONV, &fourth, &fourth_hash, "turn_1", "allow"))
        .await;
    assert_eq!(event["type"], "command.completed", "{event}");
    assert_eq!(asked().len(), 2, "the elevation is held: no second window");

    // ---- the grant is the runner's: the conversation's stop does not end it.
    let event = h
        .relay(&h.command_frame(
            "cmd_stopKeepsElevation",
            5,
            OTHER_CONV,
            serde_json::json!({ "type": "conversation.stop", "reason": "user" }),
        ))
        .await;
    assert_eq!(event["type"], "command.completed", "{event}");
    let (fifth, fifth_hash) = h.raise(A, OTHER_CONV, Gate::Elevated);
    let event = h
        .relay(&h.respond_frame("cmd_afterTheStopAAAAAA", 6, OTHER_CONV, &fifth, &fifth_hash, "turn_1", "allow"))
        .await;
    assert_eq!(event["type"], "command.completed", "{event}");
    assert_eq!(asked().len(), 2, "not asked again after the stop");

    // ---- no: refused, the prompt still waits, and asking again at once opens no window.
    let (second, second_hash) = h.raise(A, CONV, Gate::Elevated);
    h.ctx.ui_script().push_decision(NativeDecision::Denied);
    let event = h
        .relay(&h.respond_frame("cmd_thisComputerSaysNo", 7, CONV, &second, &second_hash, "turn_1", "allow"))
        .await;
    assert_eq!(event["code"], "native_denied", "{event}");
    assert_eq!(asked().len(), 3);
    let event = h
        .relay(&h.respond_frame("cmd_askingAgainAtOnceA", 8, CONV, &second, &second_hash, "turn_1", "allow"))
        .await;
    assert_eq!(event["code"], "native_denied", "{event}");
    assert_eq!(asked().len(), 3, "a refused elevation is not asked again at once");
    assert!(h.core.permissions().pending(A, CONV).unwrap().contains(&second));
}

/// S-01 review. A no quiets the whole origin for the cooldown: a page that answers it by opening
/// a fresh conversation — with a bypass mode or with another approval — gets the refusal without a
/// window, under the same code.
#[tokio::test]
async fn a_refusal_quiets_every_conversation_of_the_origin_for_a_while() {
    let h = Harness::new();
    h.conversation(A, CONV);
    h.conversation(A, OTHER_CONV);
    let asked = || h.ctx.ui_script().requests().len();

    let (first, first_hash) = h.raise(A, CONV, Gate::Elevated);
    h.ctx.ui_script().push_decision(NativeDecision::Denied);
    let event = h
        .relay(&h.respond_frame("cmd_refusedOnConvAAAAA", 1, CONV, &first, &first_hash, "turn_1", "allow"))
        .await;
    assert_eq!(event["code"], "native_denied", "{event}");
    assert_eq!(asked(), 1);

    // Another conversation's approval: no window.
    let (other, other_hash) = h.raise(A, OTHER_CONV, Gate::Elevated);
    h.ctx.ui_script().push_decision(NativeDecision::Approved);
    let event = h
        .relay(&h.respond_frame("cmd_otherConvInCooldwn", 2, OTHER_CONV, &other, &other_hash, "turn_1", "allow"))
        .await;
    assert_eq!(event["code"], "native_denied", "{event}");
    assert_eq!(asked(), 1, "no window for another conversation of the same origin");

    // Fresh conversations asking for a bypass mode: no window either.
    for (seq, (command_id, conversation_id)) in [
        ("cmd_freshStartBypassAA", "conv_fresh_one______w"),
        ("cmd_freshStartBypassBB", "conv_fresh_two______w"),
    ]
    .into_iter()
    .enumerate()
    {
        let start = h.command_frame(
            command_id,
            3 + seq as u64,
            conversation_id,
            serde_json::json!({
                "type": "conversation.start",                 "runnerId": "rnr_none", "model": "", "mode": "bypassPermissions",
            }),
        );
        let event = h.relay(&start).await;
        assert_eq!(event["code"], "native_denied", "{event}");
    }
    assert_eq!(asked(), 1, "a fresh conversation is not a fresh question");
}

/// S-01 review. One elevation question in flight per origin: while one is on screen, a second ask
/// from the same origin — another conversation here — is refused without a window.
#[tokio::test]
async fn one_elevation_question_at_a_time_per_origin() {
    let h = Harness::new();
    h.conversation_on(A, CONV, "rnr_one");
    h.conversation_on(A, OTHER_CONV, "rnr_two");
    let (first, first_hash) = h.raise(A, CONV, Gate::Elevated);
    let (other, other_hash) = h.raise(A, OTHER_CONV, Gate::Elevated);
    let first_frame = h.respond_frame("cmd_firstQuestionUpAA", 1, CONV, &first, &first_hash, "turn_1", "allow");
    let other_frame =
        h.respond_frame("cmd_secondWhileUpAAAA", 2, OTHER_CONV, &other, &other_hash, "turn_1", "allow");

    h.ctx.ui_script().push_decision(NativeDecision::Approved);
    h.ctx.ui_script().push_decision(NativeDecision::Approved);
    h.ctx.ui_script().hold();
    let (first_event, other_event) = tokio::join!(h.relay(&first_frame), async {
        // Sent only once the first question is on screen; it is let go after this one returns.
        while h.ctx.ui_script().requests().is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        // A second window would wait on the held script forever, so it is cut off and let go.
        let event = tokio::time::timeout(std::time::Duration::from_secs(5), h.relay(&other_frame)).await;
        h.ctx.ui_script().release();
        event.unwrap_or_else(|_| serde_json::json!({ "code": "a second question was put on screen" }))
    });
    assert_eq!(first_event["type"], "command.completed", "{first_event}");
    assert_eq!(other_event["code"], "native_denied", "{other_event}");
    assert_eq!(h.ctx.ui_script().requests().len(), 1, "one window");

    // Once the first is answered, the next question may be asked.
    let again = h.respond_frame("cmd_secondAfterTheFrst", 3, OTHER_CONV, &other, &other_hash, "turn_1", "allow");
    let event = h.relay(&again).await;
    assert_eq!(event["type"], "command.completed", "{event}");
    assert_eq!(h.ctx.ui_script().requests().len(), 2);
}

/// S-01 review. The question names what set it off — the prompt's tool and its summary — and the
/// origin whose screens a yes empowers, for this agent's conversations, until the app quits.
#[tokio::test]
async fn the_elevation_question_names_the_tool_and_the_origin() {
    let h = Harness::new();
    h.conversation(A, CONV);
    let (first, first_hash) = h.raise(A, CONV, Gate::Elevated);
    let event = h
        .relay(&h.respond_frame("cmd_whatSetItOffAAAAAA", 1, CONV, &first, &first_hash, "turn_1", "allow"))
        .await;
    assert_eq!(event["code"], "native_confirm_required", "{event}");
    let asked = h.ctx.ui_script().requests();
    let detail = &asked[0].detail;
    assert!(detail.contains("Bash"), "{detail}");
    assert!(detail.contains("git status"), "{detail}");
    let meaning = detail.lines().last().unwrap_or_default();
    assert!(meaning.contains(A), "the sentence names the origin: {meaning}");
    assert!(meaning.contains("모든 화면"), "every screen of the origin, not one page: {meaning}");
    assert!(meaning.contains("이 에이전트") && meaning.contains("새 대화"), "{meaning}");
    assert!(meaning.contains("앱을 끝낼 때까지"), "{meaning}");
}

/// Owner decision Q2: the app's own bundled page (T1) approves tools with the buttons in its chat.
/// No second window.
#[tokio::test]
async fn the_apps_own_page_approves_a_write_tool_without_a_second_window() {
    let h = Harness::bundled();
    h.conversation(BUNDLED_ORIGIN, CONV);
    let (permission_id, hash) = h.raise(BUNDLED_ORIGIN, CONV, Gate::Elevated);

    let event = h
        .relay(&h.respond_frame("cmd_bundledApprovesAAA", 1, CONV, &permission_id, &hash, "turn_1", "allow"))
        .await;
    assert_eq!(event["type"], "command.completed", "{event}");
    assert!(h.ctx.ui_script().requests().is_empty(), "no native window");
    assert_eq!(decided_count(&h, BUNDLED_ORIGIN, CONV), 1);

    // Native-only stays native-only, whoever asks.
    let (native, native_hash) = h.raise(BUNDLED_ORIGIN, CONV, Gate::NativeOnly);
    let event = h
        .relay(&h.respond_frame("cmd_bundledNativeOnlyA", 2, CONV, &native, &native_hash, "turn_1", "allow"))
        .await;
    assert_eq!(event["code"], "native_confirm_required", "{event}");
}

/// Selecting a mode in the trusted bundled app is already the user's choice. Both a live change
/// and a new conversation retain their elevation without a second native question.
#[tokio::test]
async fn bundled_modes_apply_without_a_second_native_question() {
    let h = Harness::bundled();
    h.conversation(BUNDLED_ORIGIN, CONV);
    let set_mode = |command_id: &'static str, seq: u64, mode: &'static str| {
        h.command_frame(
            command_id,
            seq,
            CONV,
            serde_json::json!({ "type": "conversation.set-mode", "mode": mode }),
        )
    };

    let event = h.relay(&set_mode("cmd_bundledAcceptEdits", 1, "acceptEdits")).await;
    assert_eq!(event["type"], "command.completed", "{event}");
    assert!(h.ctx.ui_script().requests().is_empty(), "an edit-tier mode is within the baseline");

    for (id, seq, mode) in [
        ("cmd_bundledBypassMode", 2, "bypassPermissions"),
        ("cmd_bundledAutoModeAA", 3, "auto"),
        ("cmd_bundledDontAskAAA", 4, "dontAsk"),
    ] {
        let event = h.relay(&set_mode(id, seq, mode)).await;
        assert_eq!(event["type"], "command.completed", "{event}");
        assert!(h.ctx.ui_script().requests().is_empty());
    }

    // A start names its mode too, in a conversation of its own.
    let start = h.command_frame(
        "cmd_bundledStartBypass",
        5,
        OTHER_CONV,
        serde_json::json!({
            "type": "conversation.start",             "runnerId": "rnr_none", "model": "", "mode": "dontAsk",
        }),
    );
    let event = h.relay(&start).await;
    assert_eq!(event["type"], "command.completed", "{event}");
    assert!(h.ctx.ui_script().requests().is_empty());
}

/// Owner decision 2026-12-01: the app's own screens hold `Bypass` from the start — the bundled
/// page (T1) and the running Standalone server's (T2). Every mode, and a start in a bypass mode,
/// runs with no question and hands the backend `Bypass`; nothing is recorded as a grant.
#[tokio::test]
async fn the_apps_own_screens_hold_bypass_without_a_question() {
    let live_standalone = {
        let ctx = Arc::new(InMemoryRuntimeContext::new());
        ensure_origin(ctx.as_ref(), A, TrustKind::Standalone, "Standalone").expect("standalone row");
        ctx.set_standalone_live(A, true);
        Harness::with(ctx, A)
    };
    for (h, origin) in [(Harness::bundled(), BUNDLED_ORIGIN), (live_standalone, A)] {
        h.conversation(origin, CONV);
        for (seq, mode) in [(1, "bypassPermissions"), (2, "auto"), (3, "plan")] {
            let id = format!("cmd_ownScreenMode{seq:0>6}");
            let frame = h.command_frame(&id, seq, CONV, serde_json::json!({"type":"conversation.set-mode", "mode":mode}));
            let event = h.relay(&frame).await;
            assert_eq!(event["type"], "command.completed", "{origin} {mode}: {event}");
            assert_eq!(h.handed.lock().unwrap().last().copied(), Some(Elevation::Bypass), "{origin} {mode}");
        }
        let event = h.relay(&h.start_frame("cmd_ownScreenStartBypa", 4, OTHER_CONV, "rnr_any", "bypassPermissions")).await;
        assert_eq!(event["type"], "command.completed", "{origin}: {event}");
        assert_eq!(h.handed.lock().unwrap().last().copied(), Some(Elevation::Bypass));
        assert!(h.ctx.ui_script().requests().is_empty(), "{origin}: no confirm window");
        assert!(!h.core.elevations().holds(origin), "{origin}: nothing granted");
    }
}

/// A Standalone origin is the app's own only while its server runs: once it stopped, a bypass mode
/// is asked about like any server's.
#[tokio::test]
async fn a_standalone_origin_whose_server_stopped_is_asked() {
    let ctx = Arc::new(InMemoryRuntimeContext::new());
    ensure_origin(ctx.as_ref(), A, TrustKind::Standalone, "Standalone").expect("standalone row");
    ctx.set_standalone_live(A, true);
    let h = Harness::with(ctx, A);
    assert_eq!(h.relay(&h.start_frame("cmd_whileLiveAAAAAAAAA", 1, CONV, "rnr_one", "auto")).await["type"], "command.completed");
    h.ctx.set_standalone_live(A, false);
    let event = h.relay(&h.start_frame("cmd_afterStoppedAAAAAA", 2, OTHER_CONV, "rnr_one", "auto")).await;
    assert_eq!(event["code"], "native_confirm_required", "{event}");
    assert_eq!(h.ctx.ui_script().requests().len(), 1);
}

#[tokio::test]
async fn non_bundled_modes_still_require_native_confirmation() {
    for kind in [TrustKind::Server, TrustKind::Standalone] {
        let ctx = Arc::new(InMemoryRuntimeContext::new());
        ensure_origin(ctx.as_ref(), A, kind, "External").unwrap();
        let h = Harness::with(ctx, A);
        h.conversation(A, CONV);
        let frame = h.command_frame("cmd_externalAutoModeA", 1, CONV,
            serde_json::json!({"type":"conversation.set-mode", "mode":"auto"}));
        let event = h.relay(&frame).await;
        assert_eq!(event["code"], "native_confirm_required", "{event}");
        let asked = h.ctx.ui_script().requests();
        assert_eq!(asked.len(), 1);
        assert_eq!(asked[0].kind, NativeConfirmKind::Elevation { bypass: true });
        h.ctx.ui_script().push_decision(NativeDecision::Approved);
        let frame = h.command_frame("cmd_externalAutoModeB", 2, CONV,
            serde_json::json!({"type":"conversation.set-mode", "mode":"auto"}));
        assert_eq!(h.relay(&frame).await["type"], "command.completed");
        assert_eq!(h.ctx.ui_script().requests().len(), 2);
    }
}

#[tokio::test]
async fn bundled_mode_exemption_requires_stored_trust_and_approved_scope() {
    let h = Harness::bundled();
    h.conversation(BUNDLED_ORIGIN, CONV);
    // Even a frame bound to the reserved string needs the independently stored trusted kind.
    h.ctx.storage().unwrap().conn().execute(
        "UPDATE origins SET trust_kind='server' WHERE origin=?1", [BUNDLED_ORIGIN],
    ).unwrap();
    let frame = h.command_frame("cmd_untrustedBundledA", 1, CONV,
        serde_json::json!({"type":"conversation.set-mode", "mode":"auto"}));
    assert_eq!(h.relay(&frame).await["code"], "native_confirm_required");
    assert_eq!(h.ctx.ui_script().requests().len(), 1);

    let h = Harness::bundled();
    h.conversation(BUNDLED_ORIGIN, CONV);
    h.scope.revoke_browser(BUNDLED_ORIGIN, BROWSER);
    let frame = h.command_frame("cmd_unapprovedBundleA", 1, CONV,
        serde_json::json!({"type":"conversation.set-mode", "mode":"auto"}));
    assert_eq!(h.relay(&frame).await["code"], "scope");
    assert!(h.ctx.ui_script().requests().is_empty());
}

/// P2 verify P-2. The question runs outside the conversation's lane, so a stop can arrive while it
/// is on screen. The stop ends the elevation; a yes given after it must not grant one anyway — the
/// approval is refused, and the next approval in that conversation asks again.
#[tokio::test]
async fn a_stop_while_the_question_is_up_leaves_nothing_for_the_yes_to_grant() {
    let h = Harness::new();
    h.conversation(A, CONV);
    let (first, first_hash) = h.raise(A, CONV, Gate::Elevated);
    let respond = h.respond_frame("cmd_yesAfterTheStopAAA", 1, CONV, &first, &first_hash, "turn_1", "allow");
    let stop = h.command_frame(
        "cmd_stopDuringQuestion",
        2,
        CONV,
        serde_json::json!({ "type": "conversation.stop", "reason": "user" }),
    );

    h.ctx.ui_script().push_decision(NativeDecision::Approved);
    h.ctx.ui_script().hold();
    let (answered, stopped) = tokio::join!(h.relay(&respond), async {
        while h.ctx.ui_script().requests().is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        // The question is on screen; the stop goes through and only then is the yes given.
        let stopped = h.relay(&stop).await;
        h.ctx.ui_script().release();
        stopped
    });
    assert_eq!(stopped["type"], "command.completed", "{stopped}");
    assert_eq!(answered["code"], "native_confirm_required", "the yes came after the stop: {answered}");
    assert_eq!(decided_count(&h, A, CONV), 0, "nothing was approved");
    assert!(h.core.permissions().pending(A, CONV).unwrap().contains(&first));

    // Nothing is held: the next approval asks again.
    let event = h
        .relay(&h.respond_frame("cmd_askedAgainAfterAAA", 3, CONV, &first, &first_hash, "turn_1", "allow"))
        .await;
    assert_eq!(event["code"], "native_confirm_required", "{event}");
    assert_eq!(h.ctx.ui_script().requests().len(), 2, "asked again");
}

/// S-01 through the command core, owner decision 2026-12-01: a yes on a server origin is the
/// runner's — another conversation with the same runner is not asked again, one with another
/// runner is.
#[tokio::test]
async fn a_server_grant_is_the_runners_on_that_origin() {
    let h = Harness::new();
    h.conversation_on(A, CONV, "rnr_one");
    h.conversation_on(A, OTHER_CONV, "rnr_one");
    h.conversation_on(A, THIRD_CONV, "rnr_two");
    let asked = || h.ctx.ui_script().requests().len();

    let (first, first_hash) = h.raise(A, CONV, Gate::Elevated);
    h.ctx.ui_script().push_decision(NativeDecision::Approved);
    let event = h
        .relay(&h.respond_frame("cmd_grantedInConvAAAAA", 1, CONV, &first, &first_hash, "turn_1", "allow"))
        .await;
    assert_eq!(event["type"], "command.completed", "{event}");
    assert_eq!(asked(), 1);

    // The same runner in another conversation: no window.
    let (again, again_hash) = h.raise(A, OTHER_CONV, Gate::Elevated);
    let event = h
        .relay(&h.respond_frame("cmd_heldForTheRunnerAA", 2, OTHER_CONV, &again, &again_hash, "turn_1", "allow"))
        .await;
    assert_eq!(event["type"], "command.completed", "{event}");
    assert_eq!(asked(), 1);

    // Another runner: asked, nobody answers, refused.
    let (other, other_hash) = h.raise(A, THIRD_CONV, Gate::Elevated);
    let event = h
        .relay(&h.respond_frame("cmd_notHeldForOtherAAA", 3, THIRD_CONV, &other, &other_hash, "turn_1", "allow"))
        .await;
    assert_eq!(event["code"], "native_confirm_required", "{event}");
    assert_eq!(asked(), 2, "the other runner asks for itself");
    assert!(h.core.permissions().pending(A, THIRD_CONV).unwrap().contains(&other));
}

/// The bypass question of a server origin (T3): asked once for a runner, then not for a second
/// conversation of it; asked for another runner; and a no still quiets the origin for the cooldown.
#[tokio::test]
async fn a_server_bypass_is_asked_once_per_runner_and_a_no_still_cools_down() {
    let h = Harness::server();
    let asked = || h.ctx.ui_script().requests().len();

    h.ctx.ui_script().push_decision(NativeDecision::Approved);
    let event = h.relay(&h.start_frame("cmd_firstStartBypassAA", 1, CONV, "rnr_one", "bypassPermissions")).await;
    assert_eq!(event["type"], "command.completed", "{event}");
    assert_eq!(asked(), 1);
    assert_eq!(h.handed.lock().unwrap().last().copied(), Some(Elevation::Bypass));

    let event = h.relay(&h.start_frame("cmd_secondStartSameAA", 2, OTHER_CONV, "rnr_one", "bypassPermissions")).await;
    assert_eq!(event["type"], "command.completed", "{event}");
    assert_eq!(asked(), 1, "the same runner on the same origin is not asked again");
    assert_eq!(h.handed.lock().unwrap().last().copied(), Some(Elevation::Bypass));

    h.ctx.ui_script().push_decision(NativeDecision::Denied);
    let event = h.relay(&h.start_frame("cmd_otherRunnerStartA", 3, THIRD_CONV, "rnr_two", "bypassPermissions")).await;
    assert_eq!(event["code"], "native_denied", "{event}");
    assert_eq!(asked(), 2, "another runner is asked about");
    let event = h.relay(&h.start_frame("cmd_otherRunnerAgainA", 4, FOURTH_CONV, "rnr_two", "bypassPermissions")).await;
    assert_eq!(event["code"], "native_denied", "{event}");
    assert_eq!(asked(), 2, "a refused elevation is not asked again at once");

    let question = &h.ctx.ui_script().requests()[0];
    assert_eq!(question.summary, "이 에이전트를 확인 없이 실행하도록 할까요?");
    assert!(question.detail.contains("에이전트\trnr_one"), "no runner named rnr_one: the id: {}", question.detail);
    assert!(question.detail.contains("작업 폴더\t"), "{}", question.detail);
}

/// A connected page, not the app's own: the app's own screens raise no native question
/// (`the_apps_own_screens_hold_bypass_without_a_question`), so the binding is proved where the
/// question is still asked. A grant names one mode; going back to a granted mode asks nothing.
#[tokio::test]
async fn bypass_grants_name_one_mode_and_stay_for_the_runner() {
    let h = Harness::new();
    h.conversation(A, CONV);
    for (seq, mode, approve, expected_questions) in [
        (1, "dontAsk", true, 1),
        (2, "bypassPermissions", true, 2),
        (3, "plan", false, 2),
        (4, "bypassPermissions", false, 2),
    ] {
        if approve { h.ctx.ui_script().push_decision(NativeDecision::Approved); }
        let id = format!("cmd_modeBound{seq:0>12}");
        let frame = h.command_frame(&id, seq, CONV, serde_json::json!({"type":"conversation.set-mode", "mode":mode}));
        let event = h.relay(&frame).await;
        assert_eq!(event["type"], "command.completed", "{event}");
        let questions = h.ctx.ui_script().requests();
        assert_eq!(questions.len(), expected_questions, "mode {mode}");
        if approve { assert!(questions.last().unwrap().detail.contains(mode), "the native question must name {mode}"); }
    }
}
