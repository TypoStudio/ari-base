// Moved from relay/spike/crypto/rust/tests/vectors.rs (RLY-2-1). Vectors: desktop/spike/crypto/vectors.json
// Every case in vectors.json and vectors-v2.json must reproduce byte for byte. The browser suite
// reads the same files.

use p256::ecdsa::VerifyingKey;
use simple_issue_tracker_relay_lib::crypto::envelope::{open, seal};
use simple_issue_tracker_relay_lib::crypto::identity::{verify_command, CommandBinding};
use simple_issue_tracker_relay_lib::crypto::keys::{b64, jwk_to_public, jwk_to_secret, unb64, PublicJwk};
use simple_issue_tracker_relay_lib::crypto::session::{derive_session_keys, shared_secret, HandshakeContext};
use simple_issue_tracker_relay_lib::crypto::vectors::VectorFile;
use simple_issue_tracker_relay_lib::crypto::{PROTOCOL_VERSION, SUITE};

fn load() -> VectorFile {
    load_file("vectors.json")
}

/// `vectors.json` is the independent byte check made by the spike's generator and stays at protocol
/// version 1 byte for byte. `vectors-v2.json` holds the same envelope cases under version 2, made by
/// `gen-v2-envelope-cases.mjs` after it reproduced the v1 cases (protocol/README.md §7).
fn load_file(name: &str) -> VectorFile {
    let path = format!("{}/../spike/crypto/{name}", env!("CARGO_MANIFEST_DIR"));
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{name} parses: {e}"))
}

#[test]
fn file_header_matches_crate() {
    let v = load();
    assert_eq!(v.protocol_version, 1, "vectors.json is the v1 file and is never regenerated");
    assert_eq!(v.suite, SUITE);
    assert!(v.case_count() >= 20, "RLY-0-2 requires at least 20 cases, got {}", v.case_count());

    let v2 = load_file("vectors-v2.json");
    assert_eq!(v2.protocol_version, PROTOCOL_VERSION, "the v2 file is the version the crate speaks");
    assert_eq!(v2.suite, SUITE);
    assert_eq!(v2.envelope_cases.len(), v.envelope_cases.len(), "the same envelope cases");
    for case in &v2.envelope_cases {
        assert_eq!(case.header.protocol_version, PROTOCOL_VERSION, "{}", case.name);
    }
}

#[test]
fn session_cases_reproduce() {
    for case in load().session_cases {
        let device = jwk_to_secret(&case.device_private).expect(&case.name);
        let browser = jwk_to_secret(&case.browser_private).expect(&case.name);
        let context = HandshakeContext {
            deployment_id: &case.deployment_id,
            device_public: &device.public_key(),
            browser_public: &browser.public_key(),
            pairing_id: &case.pairing_id,
            key_generation: case.key_generation,
        };
        assert_eq!(b64(&context.transcript()), case.expected.transcript, "{} transcript", case.name);
        assert_eq!(b64(&context.salt()), case.expected.salt, "{} salt", case.name);
        assert_eq!(
            b64(&shared_secret(&device, &browser.public_key())),
            case.expected.shared_secret,
            "{} shared secret (device side)",
            case.name
        );
        assert_eq!(
            b64(&shared_secret(&browser, &device.public_key())),
            case.expected.shared_secret,
            "{} shared secret (browser side)",
            case.name
        );
        let keys = derive_session_keys(&device, &browser.public_key(), &context).unwrap();
        assert_eq!(b64(&keys.device_to_browser), case.expected.device_to_browser_key, "{}", case.name);
        assert_eq!(b64(&keys.browser_to_device), case.expected.browser_to_device_key, "{}", case.name);
    }
}

#[test]
fn envelope_cases_reproduce_and_open() {
    let cases = load().envelope_cases.into_iter().chain(load_file("vectors-v2.json").envelope_cases);
    for case in cases {
        let key: [u8; 32] = unb64(&case.key).unwrap().try_into().unwrap();
        let plaintext = unb64(&case.plaintext).unwrap();
        assert_eq!(b64(&case.header.aad().unwrap()), case.expected.aad, "{} aad", case.name);
        assert_eq!(b64(&case.header.nonce()), case.expected.nonce, "{} nonce", case.name);
        let ciphertext = seal(&key, &case.header, &plaintext).unwrap();
        assert_eq!(b64(&ciphertext), case.expected.ciphertext, "{} ciphertext", case.name);
        let opened = open(&key, &case.header, &ciphertext).unwrap();
        assert_eq!(opened, plaintext, "{} round trip", case.name);
    }
}

#[test]
fn signature_cases_verify_as_expected() {
    for case in load().signature_cases {
        let pk = jwk_to_public(&case.signer_public).expect(&case.name);
        let vk = VerifyingKey::from(&pk);
        let binding: CommandBinding = (&case.binding).into();
        let ciphertext = unb64(&case.ciphertext).unwrap();
        let signature = unb64(&case.signature).unwrap();
        assert_eq!(
            b64(&binding.signing_payload(&ciphertext).unwrap()),
            case.expected_payload,
            "{} payload",
            case.name
        );
        let ok = verify_command(&vk, &binding, &ciphertext, &signature).is_ok();
        assert_eq!(ok, case.valid, "{} expected valid={}", case.name, case.valid);
    }
}

#[test]
fn nonce_cases_reproduce() {
    for case in load().nonce_cases {
        let header = simple_issue_tracker_relay_lib::crypto::envelope::EnvelopeHeader {
            protocol_version: PROTOCOL_VERSION,
            deployment_id: "x".into(),
            key_generation: 0,
            sender_id: "s".into(),
            target_id: "t".into(),
            conversation_id: "c".into(),
            seq: case.seq,
            expires_at_ms: 0,
            direction: case.direction,
        };
        assert_eq!(b64(&header.nonce()), case.expected_nonce, "{}", case.name);
    }
}

#[test]
fn jwk_public_rejects_wrong_curve_label() {
    let mut jwk: PublicJwk = load().signature_cases[0].signer_public.clone();
    jwk.crv = "P-384".into();
    assert!(jwk_to_public(&jwk).is_err());
}
