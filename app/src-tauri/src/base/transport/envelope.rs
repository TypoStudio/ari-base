//! The envelope boundary of the loopback transport (RLY-2-5).
//!
//! Nothing with business meaning crosses `/v1` in the clear. D2 is explicit that dropping TLS on
//! loopback does not drop the encryption: "HTTP 루프백 위에서도 업무 데이터는 D1 의 암호화 봉투
//! 안에서만 이동한다". So this file is the only place a request body becomes bytes the app acts on,
//! and the only place a response becomes bytes the browser reads.
//!
//! Inbound is a [`Frame`] and goes through [`verify_and_open`], which runs §5 steps 1–6 in that
//! exact order. Outbound is an [`OuterEnvelope`] with no signature: §2.2 — an event or response is
//! authenticated by the direction's session key, which only this device holds, and adding a
//! signature would claim a property the browser cannot check any better.
//!
//! Two things this file deliberately does not do, both RLY-2-6's: step 8 (`expectedRevision`) and
//! step 9 (ownership, scope, generation). It does do step 7's cross-check, because that one needs
//! nothing but the frame and its own plaintext, and skipping it would mean accepting a frame whose
//! routing fields say one thing and whose payload says another.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;

use crate::crypto::envelope::{seal, EnvelopeHeader};
use crate::crypto::frame::{verify_and_open, Frame, FrameError, OuterEnvelope};
use crate::crypto::session::Direction;
use crate::crypto::PROTOCOL_VERSION;
use crate::runtime::commands::{CommandCore, CommandMeta};
use crate::runtime::dedupe::Begin;
use crate::runtime::feature_protocol::IncomingCommand;
use crate::runtime::ids::ConversationId;
use crate::runtime::protocol::InnerCommand;

use super::session::Session;

/// The reserved `conversationId` for envelopes that belong to no conversation (§2.3). It is an AAD
/// field, so it cannot be omitted — capabilities, runners and templates all travel under this one.
pub const CONTROL_CONVERSATION_ID: &str = "-";

/// How long a sealed response stays acceptable. §1's suggested delivery slack for events.
pub const RESPONSE_TTL_MS: u64 = 60_000;

/// Why a frame did not become a command.
#[derive(Debug, PartialEq, Eq)]
pub enum EnvelopeError {
    /// One of §5 steps 1–6.
    Frame(FrameError),
    /// The outer `seq` did not move forward for this session — a replay of a frame whose AEAD
    /// nonce the cipher would happily accept a second time.
    ReplayedSeq,
    /// Step 7: the plaintext is not JSON.
    InnerNotJson,
    /// Step 7: a value the signature covers disagrees with the same value inside the plaintext.
    InnerMismatch { field: &'static str },
    /// Step 7: the plaintext is JSON, but not a message the §3.2 table — or the app feature's own
    /// table (§3.8) — describes: an unknown `type`, a missing required field, or a field this app
    /// does not understand (`deny_unknown_fields`, see `runtime::protocol`).
    InnerSchema,
    /// Sealing an outbound envelope failed, or the session's outbound counter is exhausted.
    Seal,
}

impl EnvelopeError {
    /// Always 403, except the one case that is not a refusal.
    ///
    /// [`FrameError::AlreadySeen`] never reaches here — §3.4 says a repeat is answered with the
    /// recorded result, so the caller handles it before building an error. Everything else is a
    /// frame this app will not act on, and telling the sender *which* check stopped it would hand a
    /// forger a search procedure. The reason goes to stderr instead.
    pub fn status(&self) -> u16 {
        403
    }

    pub fn reason(&self) -> &'static str {
        match self {
            EnvelopeError::Frame(FrameError::UnsupportedProtocolVersion { .. }) => {
                "frame-protocol-version"
            }
            EnvelopeError::Frame(FrameError::DeploymentMismatch { .. }) => "frame-deployment",
            EnvelopeError::Frame(FrameError::MissingSignature) => "frame-no-signature",
            EnvelopeError::Frame(FrameError::MalformedSignature) => "frame-bad-signature-encoding",
            EnvelopeError::Frame(FrameError::MalformedCiphertext) => "frame-bad-ciphertext",
            EnvelopeError::Frame(FrameError::SignatureInvalid) => "frame-signature-invalid",
            EnvelopeError::Frame(FrameError::Expired { .. }) => "frame-expired",
            EnvelopeError::Frame(FrameError::AlreadySeen) => "frame-duplicate",
            EnvelopeError::Frame(FrameError::DirectionMismatch { .. }) => "frame-direction",
            EnvelopeError::Frame(FrameError::Decrypt) => "frame-decrypt",
            EnvelopeError::Frame(FrameError::FieldTooLong) => "frame-field-too-long",
            EnvelopeError::Frame(FrameError::BindingMismatch { .. }) => "frame-binding-mismatch",
            EnvelopeError::ReplayedSeq => "frame-seq-replay",
            EnvelopeError::InnerNotJson => "frame-inner-not-json",
            EnvelopeError::InnerMismatch { .. } => "frame-inner-mismatch",
            EnvelopeError::InnerSchema => "frame-inner-schema",
            EnvelopeError::Seal => "response-seal-failed",
        }
    }
}

impl std::fmt::Display for EnvelopeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.reason())
    }
}

impl std::error::Error for EnvelopeError {}

impl From<FrameError> for EnvelopeError {
    fn from(e: FrameError) -> Self {
        EnvelopeError::Frame(e)
    }
}

/// §5 steps 1–6 against this session, then step 7's cross-check.
///
/// `dedupe` is the `(deploymentId, commandId)` question, answered by
/// [`TransportHost::command_seen`](super::TransportHost::command_seen). It runs inside
/// `verify_and_open` — after the signature and the expiry, before the AEAD — so a retransmission
/// costs no decryption and the tuple it is keyed on is already known to be authentic.
pub fn open_command(
    frame: &Frame,
    session: &Session,
    now_ms: u64,
    dedupe: &mut dyn FnMut(&str, &str) -> bool,
) -> Result<serde_json::Value, EnvelopeError> {
    let plaintext = verify_and_open(
        frame,
        &session.deployment_id,
        &session.browser_identity,
        &session.keys,
        // This app is the device: every frame it opens is one the browser sent. Pinned rather than
        // read off the envelope — see `verify_and_open` for what the sender could do otherwise.
        Direction::BrowserToDevice,
        now_ms,
        dedupe,
    )?;

    let inner: serde_json::Value =
        serde_json::from_slice(&plaintext).map_err(|_| EnvelopeError::InnerNotJson)?;
    check_inner_binding(frame, &inner)?;
    Ok(inner)
}

/// §5 step 7 — the four frame values and the conversation id must appear unchanged inside the
/// plaintext.
///
/// §2.2: "프레임의 4개 값은 안쪽 평문에도 똑같이 들어 있다. 복호화 후 대조해서 다르면 거부한다."
/// The outer values are what a relay can see and route on; the inner values are what the app acts
/// on. Comparing them is what stops a server from delivering a command to a different conversation
/// or generation than the one the browser signed for.
pub fn check_inner_binding(frame: &Frame, inner: &serde_json::Value) -> Result<(), EnvelopeError> {
    let text = |field: &'static str, expected: &str| -> Result<(), EnvelopeError> {
        match inner.get(field).and_then(|v| v.as_str()) {
            Some(got) if got == expected => Ok(()),
            _ => Err(EnvelopeError::InnerMismatch { field }),
        }
    };

    text("commandId", &frame.binding.command_id)?;
    text("clientRequestId", &frame.binding.client_request_id)?;
    text("conversationId", &frame.envelope.conversation_id)?;

    match inner.get("generation").and_then(|v| v.as_u64()) {
        Some(got) if got == frame.binding.generation as u64 => Ok(()),
        _ => Err(EnvelopeError::InnerMismatch {
            field: "generation",
        }),
    }
}

/// Seals a response or event for this session.
///
/// `seq` comes from [`SessionRegistry::next_outbound_seq`](super::SessionRegistry::next_outbound_seq)
/// — one counter per session, shared by every conversation, because §3.1 says splitting it is how
/// a nonce gets reused under one key.
pub fn seal_for_session(
    session: &Session,
    seq: u64,
    conversation_id: &str,
    now_ms: u64,
    plaintext: &[u8],
) -> Result<OuterEnvelope, EnvelopeError> {
    let header = EnvelopeHeader {
        protocol_version: PROTOCOL_VERSION,
        deployment_id: session.deployment_id.clone(),
        key_generation: session.key_generation,
        // The device speaks; the approved browser key is the target.
        sender_id: session.device_id.clone(),
        target_id: session.browser_key_id.clone(),
        conversation_id: conversation_id.to_string(),
        seq,
        expires_at_ms: now_ms.saturating_add(RESPONSE_TTL_MS),
        direction: Direction::DeviceToBrowser,
    };

    let ciphertext = seal(&session.keys.device_to_browser, &header, plaintext)
        .map_err(|_| EnvelopeError::Seal)?;

    Ok(OuterEnvelope {
        protocol_version: header.protocol_version,
        deployment_id: header.deployment_id,
        key_generation: header.key_generation,
        sender_id: header.sender_id,
        target_id: header.target_id,
        // The app seals only for ids it has already checked; one that is not is a bug here, and
        // nothing is sent rather than a frame the page would refuse.
        conversation_id: ConversationId::parse(&header.conversation_id).map_err(|_| EnvelopeError::Seal)?,
        seq: header.seq,
        expires_at_ms: header.expires_at_ms,
        direction: header.direction,
        ciphertext: URL_SAFE_NO_PAD.encode(&ciphertext),
        // No signature: §2.2, an event carries none and is authenticated by the direction key.
        signature: None,
    })
}

/// The common case — seal a JSON value.
pub fn seal_json(
    session: &Session,
    seq: u64,
    conversation_id: &str,
    now_ms: u64,
    value: &serde_json::Value,
) -> Result<OuterEnvelope, EnvelopeError> {
    let plaintext = serde_json::to_vec(value).map_err(|_| EnvelopeError::Seal)?;
    seal_for_session(session, seq, conversation_id, now_ms, &plaintext)
}

/// One command frame, all the way from bytes to the inner event that answers it (RLY-2-6).
///
/// This is the seam between the transport and the shared command core. Everything specific to
/// *this* connection path stops here; the core below it is the same one the remote relay will call.
///
/// The de-duplication is the awkward part, and it is awkward because §5 says so. Step 5 —
/// `(deploymentId, commandId)` — runs **inside** `verify_and_open`, after the signature and before
/// the AEAD, so the pair is reserved before the plaintext exists. The closure therefore keeps the
/// [`Begin`] it got, and the branches below hand it on:
///
/// - the frame opened and parsed → the token goes to
///   [`CommandCore::handle_prepared`], which skips a second reservation;
/// - the pair was already handled → [`CommandCore::answer_duplicate`] replays the record (§3.4);
/// - the frame did **not** open → the reservation is [released](Dedupe::release). A decryption
///   failure at step 6 means a key generation the browser will renegotiate and resend the same
///   `commandId` under, and a pair left reserved would answer that resend with 확인 불가 forever.
/// What the URL said, for the routes that carry more than a conversation id in their path.
///
/// `POST /v1/conversations/:id/permissions/:permissionId/respond` is the only one today. The path
/// is not authenticated and the app acts on the plaintext, so this is not what makes the answer
/// safe — [`PermissionTable::decide`](crate::runtime::permissions::PermissionTable::decide) does
/// that, keyed on the plaintext's own id. What it catches is the same class §2.2 catches with the
/// conversation id: a frame assembled by something that could not sign the version it wanted.
#[derive(Debug, Clone, Copy, Default)]
pub struct PathExpectation<'a> {
    pub permission_id: Option<&'a str>,
    /// `POST /v1/conversations/:id/attachments` (RLY-3-5). That route is the only one whose body
    /// cap is raised past 64 KiB, so it has to be the only one that can carry a file: a frame
    /// arriving there must be an `attachment.put` and nothing else. Without this, the raise would
    /// be a raise for every command, which is the size check design §6 asks for weakened for all
    /// of them to make one of them work.
    pub attachment_upload: bool,
    /// Whether the frame came in over the **loopback** — this computer's own browser (RLY-5-55).
    ///
    /// Design §5 keeps *원격* absolute paths away from a browser; a page on the machine that owns
    /// the folder is not remote, and it is the one that just chose the folder in a dialog on that
    /// screen. So the app answers the question rather than the browser guessing: the loopback gets
    /// the root, the relayed road does not. `false` by default, because the road that has to be
    /// named is the safe one.
    pub local: bool,
}

pub async fn run_command(
    frame: &Frame,
    session: &Session,
    now_ms: u64,
    core: &CommandCore,
    path: PathExpectation<'_>,
) -> Result<serde_json::Value, EnvelopeError> {
    let conversation_id = frame.envelope.conversation_id.clone();
    let client_request_id = frame.binding.client_request_id.clone();

    let mut begun: Option<Begin> = None;
    let opened = {
        let mut dedupe = |deployment_id: &str, command_id: &str| {
            match core
                .dedupe()
                .begin(deployment_id, command_id, &conversation_id, &client_request_id)
            {
                Ok(Begin::Fresh(token)) => {
                    begun = Some(Begin::Fresh(token));
                    false
                }
                Ok(Begin::Duplicate(duplicate)) => {
                    begun = Some(Begin::Duplicate(duplicate));
                    true
                }
                // The store is closed, or the server is not registered. Not a duplicate: let the
                // frame open and let the core answer with the reason, which is a refusal the
                // browser can act on rather than a silent 403.
                Err(e) => {
                    eprintln!("[relay] command dedupe unavailable: {e}");
                    false
                }
            }
        };
        open_command(frame, session, now_ms, &mut dedupe)
    };

    let meta = CommandMeta {
        browser_key_id: session.browser_key_id.clone(),
        device_id: session.device_id.clone(),
        local: path.local,
    };

    let outcome = match opened {
        Ok(value) => {
            let inner = match IncomingCommand::decode(value, core.feature_protocol()) {
                Ok(inner) => inner,
                Err(e) => {
                    eprintln!("{}", schema_rejection_line(&e));
                    if let Some(Begin::Fresh(token)) = begun.take() {
                        // A schema failure is deterministic, so releasing costs nothing and keeps
                        // the `commands` table free of rows for messages that were never commands.
                        let _ = core.dedupe().release(token);
                    }
                    return Err(EnvelopeError::InnerSchema);
                }
            };
            if let Err(e) = check_path_binding(&inner, path) {
                if let Some(Begin::Fresh(token)) = begun.take() {
                    let _ = core.dedupe().release(token);
                }
                return Err(e);
            }
            match begun.take() {
                Some(Begin::Fresh(token)) => {
                    core.handle_prepared(&session.deployment_id, inner, meta, token)
                        .await
                }
                // The closure could not reserve anything; the core does its own step 5 and reports
                // why it failed.
                _ => core.handle(&session.deployment_id, inner, meta).await,
            }
        }
        Err(EnvelopeError::Frame(FrameError::AlreadySeen)) => {
            let Some(Begin::Duplicate(duplicate)) = begun.take() else {
                // `AlreadySeen` is only ever produced by the closure above, so this is unreachable
                // unless someone changes one without the other.
                return Err(EnvelopeError::Frame(FrameError::AlreadySeen));
            };
            if core.resend_hidden(&session.deployment_id, &frame.binding.command_id, &frame.envelope.conversation_id, &session.browser_key_id) {
                // Another account's command: the step-9 refusal, not its record.
                return serde_json::to_value(
                    core.reject_unrecorded(
                        &frame.binding.command_id,
                        &frame.binding.client_request_id,
                        &frame.envelope.conversation_id,
                        crate::runtime::protocol::reject::SCOPE,
                        "이 대화에 대한 권한이 없습니다.".into(),
                    )
                    .response,
                )
                .map_err(|_| EnvelopeError::Seal);
            }
            core.answer_duplicate(
                &frame.binding.command_id,
                &frame.binding.client_request_id,
                &frame.envelope.conversation_id,
                duplicate,
            )
        }
        Err(e) => {
            if let Some(Begin::Fresh(token)) = begun.take() {
                let _ = core.dedupe().release(token);
            }
            return Err(e);
        }
    };

    serde_json::to_value(outcome.response).map_err(|_| EnvelopeError::Seal)
}

/// The path half of §5 step 7, for a route whose URL names more than the conversation.
fn check_path_binding(
    inner: &IncomingCommand,
    path: PathExpectation<'_>,
) -> Result<(), EnvelopeError> {
    if path.attachment_upload && !matches!(inner.base(), Some(InnerCommand::AttachmentPut(_))) {
        return Err(EnvelopeError::InnerMismatch { field: "type" });
    }
    let Some(expected) = path.permission_id else {
        return Ok(());
    };
    match inner.base() {
        Some(InnerCommand::PermissionRespond(respond)) if respond.permission_id == expected => Ok(()),
        // Also the case where the URL says "answer this prompt" and the frame carries some other
        // command entirely: that is a mismatch too, and the same refusal.
        _ => Err(EnvelopeError::InnerMismatch {
            field: "permissionId",
        }),
    }
}

/// Opens an envelope this device sealed. The browser's side of [`seal_for_session`], written here
/// so the tests verify the real thing rather than a second reading of the layout.
pub fn open_sealed(
    session: &Session,
    envelope: &OuterEnvelope,
) -> Result<serde_json::Value, EnvelopeError> {
    let ciphertext = URL_SAFE_NO_PAD
        .decode(&envelope.ciphertext)
        .map_err(|_| EnvelopeError::Frame(FrameError::MalformedCiphertext))?;
    let plaintext = crate::crypto::envelope::open(
        session.keys.for_direction(envelope.direction),
        &envelope.header(),
        &ciphertext,
    )
    .map_err(|_| EnvelopeError::Frame(FrameError::Decrypt))?;
    serde_json::from_slice(&plaintext).map_err(|_| EnvelopeError::InnerNotJson)
}

/// The log line for an inner message that failed its schema. serde's text repeats a field name the
/// page chose, so it is escaped: a line break in it cannot start a forged line in the 활동 로그
/// (P3 verification F7(c)).
fn schema_rejection_line(e: &impl std::fmt::Display) -> String {
    format!("[relay] inner command rejected by schema: {}", e.to_string().escape_debug())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::frame::seal_command;
    use crate::crypto::identity::CommandBinding;
    use crate::crypto::session::{derive_session_keys, HandshakeContext};
    use p256::ecdsa::SigningKey;
    use p256::SecretKey;
    use rand_chacha::rand_core::SeedableRng;
    use rand_chacha::ChaCha20Rng;

    const DEPLOYMENT_A: &str = "https://issue.example-a.test";

    /// P3 verification F7(c): the log line for an inner message that fails its schema names the
    /// page's field escaped, so a field name with a line break cannot forge a second log line.
    #[test]
    fn a_schema_failure_is_logged_on_one_line() {
        let error = serde_json::from_value::<InnerCommand>(serde_json::json!({
            "type": "conversation.remove",
            "commandId": "cmd_Rl4sT7uV0wX3yZ6aB9cD2e",
            "clientRequestId": "req_Rl4sT7uV0wX3yZ6aB9cD2e",
            "conversationId": "conv_eBDSuDrJ2V6vMAmsykyHJg",
            "generation": 1,
            "issuedAtMs": 1,
            "expectedRevision": null,
            "x\n[relay] forged line": 1,
        }))
        .expect_err("an unknown field");
        assert!(error.to_string().contains('\n'), "the case needs a raw line break: {error}");
        let line = schema_rejection_line(&error);
        assert!(!line.contains('\n') && !line.contains('\r'), "{line}");
        assert!(line.contains("forged line"), "still says which field: {line}");
    }
    const NOW: u64 = 1_789_000_000_000;
    const EXPIRES_AT: u64 = 1_789_000_030_000;

    struct Fixture {
        session: Session,
        signing: SigningKey,
    }

    fn fixture() -> Fixture {
        let mut rng = ChaCha20Rng::from_seed([23u8; 32]);
        let device = SecretKey::random(&mut rng);
        let browser = SecretKey::random(&mut rng);
        let context = HandshakeContext {
            deployment_id: DEPLOYMENT_A,
            device_public: &device.public_key(),
            browser_public: &browser.public_key(),
            pairing_id: "pair_1",
            key_generation: 0,
        };
        let keys = derive_session_keys(&browser, &device.public_key(), &context).expect("derive");
        let signing = SigningKey::from(&browser);

        Fixture {
            session: Session {
                id: "ses_test".into(),
                deployment_id: DEPLOYMENT_A.into(),
                browser_key_id: "brw_19CAqY3_VUp3r-nz-R9mxA".into(),
                device_id: "dev_5BsJZSPshSbKBs11uZRzuQ".into(),
                key_generation: 0,
                browser_identity: *signing.verifying_key(),
                keys,
            },
            signing,
        }
    }

    fn command(f: &Fixture, inner: serde_json::Value) -> Frame {
        let header = EnvelopeHeader {
            protocol_version: PROTOCOL_VERSION,
            deployment_id: DEPLOYMENT_A.into(),
            key_generation: 0,
            sender_id: f.session.browser_key_id.clone(),
            target_id: f.session.device_id.clone(),
            conversation_id: "conv_eBDSuDrJ2V6vMAmsykyHJg".into(),
            seq: 1,
            expires_at_ms: EXPIRES_AT,
            direction: Direction::BrowserToDevice,
        };
        let binding = CommandBinding {
            deployment_id: DEPLOYMENT_A.into(),
            command_id: "cmd_zGXqvyeSkOnjFVYyQRmpxw".into(),
            client_request_id: "req_8Tdjvus_SJ8G80rLWleiEA".into(),
            conversation_id: "conv_eBDSuDrJ2V6vMAmsykyHJg".into(),
            target_device_id: f.session.device_id.clone(),
            generation: 1,
            seq: 1,
            expires_at_ms: EXPIRES_AT,
        };
        seal_command(
            &header,
            &binding,
            &f.session.keys.browser_to_device,
            &f.signing,
            &serde_json::to_vec(&inner).expect("inner"),
        )
        .expect("seal")
    }

    fn inner() -> serde_json::Value {
        serde_json::json!({
            "type": "conversation.prompt",
            "commandId": "cmd_zGXqvyeSkOnjFVYyQRmpxw",
            "clientRequestId": "req_8Tdjvus_SJ8G80rLWleiEA",
            "conversationId": "conv_eBDSuDrJ2V6vMAmsykyHJg",
            "generation": 1,
            "issuedAtMs": NOW,
            "expectedRevision": 3,
            "text": "hello"
        })
    }

    fn never_seen(_: &str, _: &str) -> bool {
        false
    }

    #[test]
    fn a_command_frame_opens_and_its_inner_binding_is_checked() {
        let f = fixture();
        let opened = open_command(&command(&f, inner()), &f.session, NOW, &mut never_seen)
            .expect("open");
        assert_eq!(opened["type"], "conversation.prompt");
        assert_eq!(opened["text"], "hello");
    }

    #[test]
    fn a_plaintext_that_disagrees_with_the_signed_frame_is_refused() {
        let f = fixture();

        for (field, mutate) in [
            ("commandId", "commandId"),
            ("clientRequestId", "clientRequestId"),
            ("conversationId", "conversationId"),
        ] {
            let mut body = inner();
            body[mutate] = serde_json::json!("cmd_somethingelse____");
            assert_eq!(
                open_command(&command(&f, body), &f.session, NOW, &mut never_seen).unwrap_err(),
                EnvelopeError::InnerMismatch { field },
                "{field}"
            );
        }

        let mut body = inner();
        body["generation"] = serde_json::json!(2);
        assert_eq!(
            open_command(&command(&f, body), &f.session, NOW, &mut never_seen).unwrap_err(),
            EnvelopeError::InnerMismatch {
                field: "generation"
            }
        );

        let mut body = inner();
        body.as_object_mut().unwrap().remove("commandId");
        assert_eq!(
            open_command(&command(&f, body), &f.session, NOW, &mut never_seen).unwrap_err(),
            EnvelopeError::InnerMismatch { field: "commandId" }
        );
    }

    #[test]
    fn a_frame_for_another_deployment_never_reaches_this_session() {
        let f = fixture();
        let mut other = f.session.clone();
        other.deployment_id = "https://issue.example-b.test".into();

        assert!(matches!(
            open_command(&command(&f, inner()), &other, NOW, &mut never_seen).unwrap_err(),
            EnvelopeError::Frame(FrameError::DeploymentMismatch { .. })
        ));
    }

    #[test]
    fn the_dedupe_closure_is_asked_with_the_deployment_command_tuple() {
        let f = fixture();
        let frame = command(&f, inner());
        let mut asked: Vec<(String, String)> = Vec::new();
        let mut seen = |deployment: &str, command: &str| {
            asked.push((deployment.to_string(), command.to_string()));
            true
        };

        assert_eq!(
            open_command(&frame, &f.session, NOW, &mut seen).unwrap_err(),
            EnvelopeError::Frame(FrameError::AlreadySeen)
        );
        assert_eq!(
            asked,
            vec![(
                DEPLOYMENT_A.to_string(),
                "cmd_zGXqvyeSkOnjFVYyQRmpxw".to_string()
            )]
        );
    }

    #[test]
    fn a_sealed_response_round_trips_and_carries_no_signature() {
        let f = fixture();
        let value = serde_json::json!({ "protocolVersions": [PROTOCOL_VERSION] });
        let envelope = seal_json(&f.session, 0, CONTROL_CONVERSATION_ID, NOW, &value).expect("seal");

        assert_eq!(envelope.direction, Direction::DeviceToBrowser);
        assert_eq!(envelope.sender_id, "dev_5BsJZSPshSbKBs11uZRzuQ");
        assert_eq!(envelope.target_id, "brw_19CAqY3_VUp3r-nz-R9mxA");
        assert_eq!(envelope.conversation_id, CONTROL_CONVERSATION_ID);
        assert_eq!(envelope.expires_at_ms, NOW + RESPONSE_TTL_MS);
        assert!(envelope.signature.is_none(), "§2.2 — events are not signed");

        // The plaintext is nowhere in the JSON that goes on the wire.
        let wire = serde_json::to_string(&envelope).expect("serialise");
        assert!(!wire.contains("protocolVersions"));
        assert!(!wire.contains("signature"));

        assert_eq!(open_sealed(&f.session, &envelope).expect("open"), value);
    }

    #[test]
    fn two_responses_of_one_session_never_share_a_counter() {
        let f = fixture();
        let value = serde_json::json!({ "ok": true });
        let first = seal_json(&f.session, 0, CONTROL_CONVERSATION_ID, NOW, &value).unwrap();
        let second = seal_json(&f.session, 1, CONTROL_CONVERSATION_ID, NOW, &value).unwrap();

        assert_ne!(
            first.ciphertext, second.ciphertext,
            "the same plaintext under the same key must not produce the same bytes"
        );
        assert_eq!(open_sealed(&f.session, &second).unwrap(), value);
    }
}
