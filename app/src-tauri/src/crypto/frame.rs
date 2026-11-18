// The wire frame and the receiver's verification order (RLY-2-1).
//
// `desktop/protocol/README.md` §2 fixes the JSON shape: a command travels as `{ binding, envelope }`
// because the signature has to be checked before decryption and four of the eight signed values
// are not outer envelope fields. §5 fixes the order the checks run in, and that order is itself a
// security property, so it is written out here step by step rather than left to a caller.
//
// Events are not frames: they carry no binding and no signature, and their sender is authenticated
// by the direction-specific session key alone (§2.2).

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use p256::ecdsa::{SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};

use crate::crypto::envelope::{open, seal, EnvelopeHeader};
use crate::crypto::identity::{sign_command, verify_command, CommandBinding, SIGNATURE_LEN};
use crate::crypto::session::{Direction, SessionKeys};
use crate::runtime::ids::{CommandId, ConversationId, RequestId};
use crate::crypto::PROTOCOL_VERSION;

/// How far past `expiresAtMs` a frame is still accepted, covering the clock difference between the
/// two peers (§5 step 4, "단조 시계 + 여유 시간"). Small on purpose: this is the replay window.
pub const EXPIRY_LEEWAY_MS: u64 = 2_000;

/// The outer envelope exactly as it goes over the wire (§2.1).
///
/// `deny_unknown_fields` is deliberate. The nine metadata fields are the AAD, so an added field
/// would be a byte layout change and therefore a `protocolVersion` bump (§7); accepting one
/// silently would mean opening a message whose AAD we did not reconstruct in full.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OuterEnvelope {
    pub protocol_version: u8,
    pub deployment_id: String,
    pub key_generation: u32,
    pub sender_id: String,
    pub target_id: String,
    /// Checked at decode (protocol/README.md §1): de-duplication uses it as a storage key before
    /// the inner message is opened (plan P3 §1.8, decode site 2). `EnvelopeHeader` keeps a plain
    /// string — it is the AAD input, and the vector cases put arbitrary strings there.
    pub conversation_id: ConversationId,
    pub seq: u64,
    pub expires_at_ms: u64,
    pub direction: Direction,
    /// base64url of `ct ‖ 16-byte tag`.
    pub ciphertext: String,
    /// base64url of the 64-byte `r ‖ s`. Present on commands, absent on events.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
}

impl OuterEnvelope {
    /// The AAD/nonce view of the envelope. The header is rebuilt from these fields rather than
    /// from the received JSON text, so key order and whitespace cannot matter.
    pub fn header(&self) -> EnvelopeHeader {
        EnvelopeHeader {
            protocol_version: self.protocol_version,
            deployment_id: self.deployment_id.clone(),
            key_generation: self.key_generation,
            sender_id: self.sender_id.clone(),
            target_id: self.target_id.clone(),
            conversation_id: self.conversation_id.to_string(),
            seq: self.seq,
            expires_at_ms: self.expires_at_ms,
            direction: self.direction,
        }
    }
}

/// The four signed values that have no place in the envelope (§2.2). They also appear inside the
/// plaintext and are compared there at step 7, which this module does not do.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FrameBinding {
    /// Both checked at decode, for the reason [`OuterEnvelope::conversation_id`] is.
    pub command_id: CommandId,
    pub client_request_id: RequestId,
    pub target_device_id: String,
    pub generation: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Frame {
    pub binding: FrameBinding,
    pub envelope: OuterEnvelope,
}

impl Frame {
    /// `CommandBinding` = the frame's four values + the envelope's four (§2.2).
    pub fn command_binding(&self) -> CommandBinding {
        CommandBinding {
            deployment_id: self.envelope.deployment_id.clone(),
            command_id: self.binding.command_id.to_string(),
            client_request_id: self.binding.client_request_id.to_string(),
            conversation_id: self.envelope.conversation_id.to_string(),
            target_device_id: self.binding.target_device_id.clone(),
            generation: self.binding.generation,
            seq: self.envelope.seq,
            expires_at_ms: self.envelope.expires_at_ms,
        }
    }
}

/// One variant per rejection, so a test can tell *which* check stopped a frame and therefore prove
/// the order of §5 rather than just the outcome.
#[derive(Debug, PartialEq, Eq)]
pub enum FrameError {
    /// Step 1.
    UnsupportedProtocolVersion { got: u8 },
    /// Step 2 — D8. A frame from another deployment never reaches the signature check.
    DeploymentMismatch { expected: String, got: String },
    /// Step 3.
    MissingSignature,
    MalformedSignature,
    MalformedCiphertext,
    SignatureInvalid,
    /// Step 4.
    Expired { expires_at_ms: u64, now_ms: u64 },
    /// Step 5 — not a protocol failure. §5 says the caller answers with the recorded result of the
    /// first delivery instead of running the command again.
    AlreadySeen,
    /// Step 6a — the receiver's role, not the sender's claim. A frame labelled with the direction
    /// this side *sends* would otherwise pick that direction's key, and its nonce (`tag ‖ seq`)
    /// would collide with the one this side is already using to send under the same key.
    DirectionMismatch {
        expected: Direction,
        got: Direction,
    },
    /// Step 6.
    Decrypt,
    /// A length-prefixed field was longer than the u16 prefix can describe.
    FieldTooLong,
    /// `seal_command` only: the binding disagrees with the envelope it would be sent with, or names
    /// an id the receiver would refuse at decode (protocol/README.md §1).
    BindingMismatch { field: &'static str },
}

impl std::fmt::Display for FrameError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FrameError::UnsupportedProtocolVersion { got } => {
                write!(f, "unsupported protocolVersion {got}")
            }
            FrameError::DeploymentMismatch { expected, got } => {
                write!(f, "deploymentId {got} is not this session's {expected}")
            }
            FrameError::MissingSignature => write!(f, "command frame carries no signature"),
            FrameError::MalformedSignature => write!(f, "signature is not 64 base64url bytes"),
            FrameError::MalformedCiphertext => write!(f, "ciphertext is not base64url"),
            FrameError::SignatureInvalid => write!(f, "command signature did not verify"),
            FrameError::Expired {
                expires_at_ms,
                now_ms,
            } => write!(f, "expired at {expires_at_ms}, now {now_ms}"),
            FrameError::AlreadySeen => write!(f, "(deploymentId, commandId) was already handled"),
            FrameError::DirectionMismatch { expected, got } => {
                write!(f, "inbound frame is {got:?}, this receiver only opens {expected:?}")
            }
            FrameError::Decrypt => write!(f, "AEAD opening failed"),
            FrameError::FieldTooLong => write!(f, "length-prefixed field exceeds 65535 bytes"),
            FrameError::BindingMismatch { field } => {
                write!(f, "binding.{field} does not match the envelope")
            }
        }
    }
}

impl std::error::Error for FrameError {}

/// Runs §5 steps 1–6 in that exact order and returns the plaintext.
///
/// Steps 7–9 (inner schema, outer/inner cross-check, ownership and scope) belong to the runtime,
/// which has the conversation state this module does not.
///
/// `dedupe` is called with `(deploymentId, commandId)` and answers "have I already handled this".
/// It runs after the signature and the expiry because both of those values are covered by the
/// signature, so by then the pair is trustworthy; it runs before the AEAD so a retransmission
/// costs no decryption.
///
/// `expected_direction` is **this receiver's role**, not something read off the frame: the app
/// passes [`Direction::BrowserToDevice`] for every inbound frame, the browser enforces the mirror
/// image of the same rule (`web/src/agent/relay/client.ts`). Without it the sender chooses which
/// AEAD key opens its frame, and a peer that holds both keys can seal under the *receiver's*
/// sending key — reusing `tag ‖ seq` under a key the receiver is also using to send (결함 1).
pub fn verify_and_open(
    frame: &Frame,
    expected_deployment_id: &str,
    verifying_key: &VerifyingKey,
    session_keys: &SessionKeys,
    expected_direction: Direction,
    now_ms: u64,
    dedupe: &mut dyn FnMut(&str, &str) -> bool,
) -> Result<Vec<u8>, FrameError> {
    let envelope = &frame.envelope;

    // 1. protocolVersion. No negotiation and no plaintext fallback (§7).
    if envelope.protocol_version != PROTOCOL_VERSION {
        return Err(FrameError::UnsupportedProtocolVersion {
            got: envelope.protocol_version,
        });
    }

    // 2. deploymentId is this connection session's (D8). Before the signature on purpose: a frame
    //    belonging to another server is not ours to authenticate, whatever it claims.
    if envelope.deployment_id != expected_deployment_id {
        return Err(FrameError::DeploymentMismatch {
            expected: expected_deployment_id.to_string(),
            got: envelope.deployment_id.clone(),
        });
    }

    // 3. Signature over the binding + SHA-256(ciphertext). Possible without decrypting, which is
    //    the whole reason the signature covers the ciphertext hash rather than the plaintext.
    let signature_b64 = envelope
        .signature
        .as_deref()
        .ok_or(FrameError::MissingSignature)?;
    let signature = URL_SAFE_NO_PAD
        .decode(signature_b64)
        .map_err(|_| FrameError::MalformedSignature)?;
    let ciphertext = URL_SAFE_NO_PAD
        .decode(&envelope.ciphertext)
        .map_err(|_| FrameError::MalformedCiphertext)?;
    let binding = frame.command_binding();
    verify_command(verifying_key, &binding, &ciphertext, &signature)
        .map_err(|_| FrameError::SignatureInvalid)?;

    // 4. Expiry. Signed, so it can be trusted now.
    if now_ms > envelope.expires_at_ms.saturating_add(EXPIRY_LEEWAY_MS) {
        return Err(FrameError::Expired {
            expires_at_ms: envelope.expires_at_ms,
            now_ms,
        });
    }

    // 5. Deduplication on the (deploymentId, commandId) tuple, never on commandId alone (§1).
    if dedupe(&envelope.deployment_id, &frame.binding.command_id) {
        return Err(FrameError::AlreadySeen);
    }

    // 6a. The direction is the receiver's, not the sender's. Pinned here rather than at the AEAD
    //     because picking the key from `envelope.direction` is what lets a sender aim a frame at
    //     the key this side seals its own answers with.
    if envelope.direction != expected_direction {
        return Err(FrameError::DirectionMismatch {
            expected: expected_direction,
            got: envelope.direction,
        });
    }

    // 6. AEAD. The key is the direction's; the AAD is rebuilt from the nine outer fields.
    let key = session_keys.for_direction(envelope.direction);
    open(key, &envelope.header(), &ciphertext).map_err(|_| FrameError::Decrypt)
}

/// Builds a signed, sealed command frame. The envelope header supplies the four signed values that
/// are shared with the binding; they are compared rather than copied so a caller cannot sign one
/// set of routing fields and send another.
pub fn seal_command(
    header: &EnvelopeHeader,
    binding: &CommandBinding,
    session_key: &[u8; 32],
    signing_key: &SigningKey,
    plaintext: &[u8],
) -> Result<Frame, FrameError> {
    if binding.deployment_id != header.deployment_id {
        return Err(FrameError::BindingMismatch {
            field: "deploymentId",
        });
    }
    if binding.conversation_id != header.conversation_id {
        return Err(FrameError::BindingMismatch {
            field: "conversationId",
        });
    }
    if binding.seq != header.seq {
        return Err(FrameError::BindingMismatch { field: "seq" });
    }
    if binding.expires_at_ms != header.expires_at_ms {
        return Err(FrameError::BindingMismatch {
            field: "expiresAtMs",
        });
    }

    let mismatch = |field| move |_| FrameError::BindingMismatch { field };
    let command_id = CommandId::parse(&binding.command_id).map_err(mismatch("commandId"))?;
    let client_request_id =
        RequestId::parse(&binding.client_request_id).map_err(mismatch("clientRequestId"))?;
    let conversation_id =
        ConversationId::parse(&header.conversation_id).map_err(mismatch("conversationId"))?;

    let ciphertext = seal(session_key, header, plaintext).map_err(|_| FrameError::Decrypt)?;
    let signature: [u8; SIGNATURE_LEN] =
        sign_command(signing_key, binding, &ciphertext).map_err(|_| FrameError::FieldTooLong)?;

    Ok(Frame {
        binding: FrameBinding {
            command_id,
            client_request_id,
            target_device_id: binding.target_device_id.clone(),
            generation: binding.generation,
        },
        envelope: OuterEnvelope {
            protocol_version: header.protocol_version,
            deployment_id: header.deployment_id.clone(),
            key_generation: header.key_generation,
            sender_id: header.sender_id.clone(),
            target_id: header.target_id.clone(),
            conversation_id,
            seq: header.seq,
            expires_at_ms: header.expires_at_ms,
            direction: header.direction,
            ciphertext: URL_SAFE_NO_PAD.encode(&ciphertext),
            signature: Some(URL_SAFE_NO_PAD.encode(signature)),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::session::{derive_session_keys, HandshakeContext};
    use p256::SecretKey;
    use rand_chacha::rand_core::SeedableRng;
    use rand_chacha::ChaCha20Rng;

    const DEPLOYMENT_A: &str = "https://issue.example-a.test";
    const DEPLOYMENT_B: &str = "https://issue.example-b.test";
    const EXPIRES_AT: u64 = 1_789_000_030_000;
    const NOW: u64 = 1_789_000_000_000;

    fn never_seen(_: &str, _: &str) -> bool {
        false
    }

    struct Fixture {
        keys: SessionKeys,
        signing: SigningKey,
        verifying: VerifyingKey,
    }

    fn fixture() -> Fixture {
        let mut rng = ChaCha20Rng::from_seed([11u8; 32]);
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
        let verifying = *signing.verifying_key();
        Fixture {
            keys,
            signing,
            verifying,
        }
    }

    fn header(deployment_id: &str) -> EnvelopeHeader {
        EnvelopeHeader {
            protocol_version: PROTOCOL_VERSION,
            deployment_id: deployment_id.into(),
            key_generation: 0,
            sender_id: "brw_19CAqY3_VUp3r-nz-R9mxA".into(),
            target_id: "dev_5BsJZSPshSbKBs11uZRzuQ".into(),
            conversation_id: "conv_eBDSuDrJ2V6vMAmsykyHJg".into(),
            seq: 1,
            expires_at_ms: EXPIRES_AT,
            direction: Direction::BrowserToDevice,
        }
    }

    fn binding(deployment_id: &str) -> CommandBinding {
        CommandBinding {
            deployment_id: deployment_id.into(),
            command_id: "cmd_zGXqvyeSkOnjFVYyQRmpxw".into(),
            client_request_id: "req_8Tdjvus_SJ8G80rLWleiEA".into(),
            conversation_id: "conv_eBDSuDrJ2V6vMAmsykyHJg".into(),
            target_device_id: "dev_5BsJZSPshSbKBs11uZRzuQ".into(),
            generation: 1,
            seq: 1,
            expires_at_ms: EXPIRES_AT,
        }
    }

    fn sealed(f: &Fixture, deployment_id: &str, plaintext: &[u8]) -> Frame {
        seal_command(
            &header(deployment_id),
            &binding(deployment_id),
            &f.keys.browser_to_device,
            &f.signing,
            plaintext,
        )
        .expect("seal")
    }

    #[test]
    fn a_sealed_command_opens_again() {
        let f = fixture();
        let frame = sealed(&f, DEPLOYMENT_A, b"{\"type\":\"conversation.prompt\"}");

        let opened = verify_and_open(
            &frame,
            DEPLOYMENT_A,
            &f.verifying,
            &f.keys,
            Direction::BrowserToDevice,
            NOW,
            &mut never_seen,
        )
        .expect("open");
        assert_eq!(opened, b"{\"type\":\"conversation.prompt\"}");
    }

    #[test]
    fn the_frame_serialises_as_the_protocol_spells_it() {
        let f = fixture();
        let frame = sealed(&f, DEPLOYMENT_A, b"hello");
        let json: serde_json::Value = serde_json::to_value(&frame).expect("serialise");

        assert!(json["binding"]["clientRequestId"].is_string());
        assert!(json["binding"]["targetDeviceId"].is_string());
        assert_eq!(json["envelope"]["direction"], "browser-to-device");
        assert_eq!(json["envelope"]["protocolVersion"], PROTOCOL_VERSION);
        assert!(json["envelope"]["expiresAtMs"].is_u64());
        assert!(json["envelope"]["signature"].is_string());
    }

    #[test]
    fn step_1_an_unknown_protocol_version_is_refused() {
        let f = fixture();
        let mut frame = sealed(&f, DEPLOYMENT_A, b"hello");
        frame.envelope.protocol_version = PROTOCOL_VERSION + 1;

        assert_eq!(
            verify_and_open(
                &frame,
                DEPLOYMENT_A,
                &f.verifying,
                &f.keys,
                Direction::BrowserToDevice,
                NOW,
                &mut never_seen
            ),
            Err(FrameError::UnsupportedProtocolVersion {
                got: PROTOCOL_VERSION + 1
            })
        );
    }

    #[test]
    fn step_2_another_deployments_frame_is_refused_before_the_signature() {
        let f = fixture();
        // Sealed and signed correctly for A, and then the signature is destroyed as well. A
        // receiver bound to B must still answer "wrong deployment": if the order were reversed
        // this would come back as SignatureInvalid.
        let mut frame = sealed(&f, DEPLOYMENT_A, b"hello");
        frame.envelope.signature = Some(URL_SAFE_NO_PAD.encode([0u8; SIGNATURE_LEN]));

        assert_eq!(
            verify_and_open(
                &frame,
                DEPLOYMENT_B,
                &f.verifying,
                &f.keys,
                Direction::BrowserToDevice,
                NOW,
                &mut never_seen
            ),
            Err(FrameError::DeploymentMismatch {
                expected: DEPLOYMENT_B.into(),
                got: DEPLOYMENT_A.into(),
            })
        );
    }

    #[test]
    fn step_3_a_missing_or_broken_signature_is_refused() {
        let f = fixture();

        let mut no_signature = sealed(&f, DEPLOYMENT_A, b"hello");
        no_signature.envelope.signature = None;
        assert_eq!(
            verify_and_open(
                &no_signature,
                DEPLOYMENT_A,
                &f.verifying,
                &f.keys,
                Direction::BrowserToDevice,
                NOW,
                &mut never_seen
            ),
            Err(FrameError::MissingSignature)
        );

        let mut not_base64 = sealed(&f, DEPLOYMENT_A, b"hello");
        not_base64.envelope.signature = Some("not base64!".into());
        assert_eq!(
            verify_and_open(
                &not_base64,
                DEPLOYMENT_A,
                &f.verifying,
                &f.keys,
                Direction::BrowserToDevice,
                NOW,
                &mut never_seen
            ),
            Err(FrameError::MalformedSignature)
        );

        let mut bad_ciphertext = sealed(&f, DEPLOYMENT_A, b"hello");
        bad_ciphertext.envelope.ciphertext = "not base64!".into();
        assert_eq!(
            verify_and_open(
                &bad_ciphertext,
                DEPLOYMENT_A,
                &f.verifying,
                &f.keys,
                Direction::BrowserToDevice,
                NOW,
                &mut never_seen
            ),
            Err(FrameError::MalformedCiphertext)
        );

        // A value the relay could change without touching the envelope: `generation` lives only in
        // the frame, and it is signed.
        let mut retargeted = sealed(&f, DEPLOYMENT_A, b"hello");
        retargeted.binding.generation += 1;
        assert_eq!(
            verify_and_open(
                &retargeted,
                DEPLOYMENT_A,
                &f.verifying,
                &f.keys,
                Direction::BrowserToDevice,
                NOW,
                &mut never_seen
            ),
            Err(FrameError::SignatureInvalid)
        );
    }

    #[test]
    fn step_4_an_expired_frame_is_refused_after_the_signature() {
        let f = fixture();
        let frame = sealed(&f, DEPLOYMENT_A, b"hello");
        let too_late = EXPIRES_AT + EXPIRY_LEEWAY_MS + 1;

        assert_eq!(
            verify_and_open(
                &frame,
                DEPLOYMENT_A,
                &f.verifying,
                &f.keys,
                Direction::BrowserToDevice,
                too_late,
                &mut never_seen
            ),
            Err(FrameError::Expired {
                expires_at_ms: EXPIRES_AT,
                now_ms: too_late,
            })
        );

        // Inside the leeway it still opens.
        assert!(verify_and_open(
            &frame,
            DEPLOYMENT_A,
            &f.verifying,
            &f.keys,
            Direction::BrowserToDevice,
            EXPIRES_AT + EXPIRY_LEEWAY_MS,
            &mut never_seen
        )
        .is_ok());
    }

    #[test]
    fn step_5_a_seen_command_stops_before_any_decryption() {
        let f = fixture();
        let frame = sealed(&f, DEPLOYMENT_A, b"hello");

        // The wrong direction's key: reaching step 6 with it would give Decrypt, so AlreadySeen
        // proves the AEAD was never touched.
        let unusable = SessionKeys {
            device_to_browser: f.keys.device_to_browser,
            browser_to_device: f.keys.device_to_browser,
        };
        let mut asked: Vec<(String, String)> = Vec::new();
        let mut seen = |deployment: &str, command: &str| {
            asked.push((deployment.to_string(), command.to_string()));
            true
        };

        assert_eq!(
            verify_and_open(
                &frame,
                DEPLOYMENT_A,
                &f.verifying,
                &unusable,
                Direction::BrowserToDevice,
                NOW,
                &mut seen
            ),
            Err(FrameError::AlreadySeen)
        );
        assert_eq!(
            asked,
            vec![(
                DEPLOYMENT_A.to_string(),
                "cmd_zGXqvyeSkOnjFVYyQRmpxw".to_string()
            )],
            "dedupe is keyed by the (deploymentId, commandId) tuple"
        );
    }

    #[test]
    fn step_6_the_wrong_session_key_fails_to_open() {
        let f = fixture();
        let frame = sealed(&f, DEPLOYMENT_A, b"hello");
        let reflected = SessionKeys {
            device_to_browser: f.keys.browser_to_device,
            browser_to_device: f.keys.device_to_browser,
        };

        assert_eq!(
            verify_and_open(
                &frame,
                DEPLOYMENT_A,
                &f.verifying,
                &reflected,
                Direction::BrowserToDevice,
                NOW,
                &mut never_seen
            ),
            Err(FrameError::Decrypt)
        );
    }

    /// 결함 1 (RLY-4-1). The browser holds both direction keys, so it can seal under `k_d2b` — the
    /// key the *app* uses for its own answers — and label the frame `device-to-browser`. Before the
    /// receiver pinned its own role this opened, and its nonce (`1 ‖ seq`) was one the app's
    /// independent outbound counter hands out too: the same key, the same nonce, two plaintexts.
    #[test]
    fn step_6a_a_frame_labelled_with_the_receivers_own_direction_is_refused() {
        let f = fixture();
        let mut reversed = header(DEPLOYMENT_A);
        reversed.direction = Direction::DeviceToBrowser;
        let frame = seal_command(
            &reversed,
            &binding(DEPLOYMENT_A),
            // The app's own sending key. Sealed correctly — this frame *would* open.
            &f.keys.device_to_browser,
            &f.signing,
            b"hello",
        )
        .expect("seal");

        assert_eq!(
            verify_and_open(
                &frame,
                DEPLOYMENT_A,
                &f.verifying,
                &f.keys,
                Direction::BrowserToDevice,
                NOW,
                &mut never_seen
            ),
            Err(FrameError::DirectionMismatch {
                expected: Direction::BrowserToDevice,
                got: Direction::DeviceToBrowser,
            }),
            "the sender does not get to choose which key opens its frame"
        );
    }

    #[test]
    fn a_binding_that_disagrees_with_its_envelope_is_never_sealed() {
        let f = fixture();
        let mut wrong = binding(DEPLOYMENT_A);
        wrong.seq += 1;

        assert_eq!(
            seal_command(
                &header(DEPLOYMENT_A),
                &wrong,
                &f.keys.browser_to_device,
                &f.signing,
                b"hello"
            )
            .unwrap_err(),
            FrameError::BindingMismatch { field: "seq" }
        );
    }

    #[test]
    fn every_protocol_fixture_parses_as_an_outer_envelope() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../protocol/fixtures");
        let mut count = 0;
        for entry in std::fs::read_dir(dir).expect("fixtures directory") {
            let path = entry.expect("dir entry").path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let text = std::fs::read_to_string(&path).expect("fixture is readable");
            let value: serde_json::Value = serde_json::from_str(&text).expect("fixture is JSON");
            let outer: OuterEnvelope = serde_json::from_value(value["outer"].clone())
                .unwrap_or_else(|e| panic!("{} outer: {e}", path.display()));
            assert_eq!(outer.protocol_version, PROTOCOL_VERSION);
            count += 1;
        }
        assert!(count >= 20, "expected the whole fixture set, got {count}");
    }
}
