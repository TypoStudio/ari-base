// Moved from relay/spike/crypto/rust/tests/vectors.rs (RLY-2-1). Vectors: desktop/spike/crypto/vectors.json
// Every case in vectors.json must reproduce byte for byte. The browser suite reads the same file.

use std::path::{Path, PathBuf};

use p256::SecretKey;
use simple_issue_tracker_relay_lib::crypto::device_identity::{self, key_fingerprint, DeviceIdentity};
use simple_issue_tracker_relay_lib::crypto::keys::{public_to_jwk, secret_to_jwk, PrivateJwk};
use simple_issue_tracker_relay_lib::storage::secrets::{InMemorySecretStore, SecretStore};
use p256::ecdsa::VerifyingKey;
use simple_issue_tracker_relay_lib::crypto::envelope::{open, seal};
use simple_issue_tracker_relay_lib::crypto::identity::{verify_command, CommandBinding};
use simple_issue_tracker_relay_lib::crypto::keys::{b64, jwk_to_public, jwk_to_secret, unb64, PublicJwk};
use simple_issue_tracker_relay_lib::crypto::session::{derive_session_keys, shared_secret, HandshakeContext};
use simple_issue_tracker_relay_lib::crypto::vectors::VectorFile;
use simple_issue_tracker_relay_lib::crypto::{PROTOCOL_VERSION, SUITE};

fn load() -> VectorFile {
    let text = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../spike/crypto/vectors.json"))
        .expect("vectors.json in desktop/spike/crypto");
    serde_json::from_str(&text).expect("vectors.json parses")
}

#[test]
fn file_header_matches_crate() {
    let v = load();
    assert_eq!(v.protocol_version, PROTOCOL_VERSION);
    assert_eq!(v.suite, SUITE);
    assert!(v.case_count() >= 20, "RLY-0-2 requires at least 20 cases, got {}", v.case_count());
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
    for case in load().envelope_cases {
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

// ---------------------------------------------------------------------------
// The SAS fixtures (moved from `tests/record_keys.rs` when P1 removed record keys; pairing and the
// browser's SAS test still read `protocol/fixtures/sas/`)
// ---------------------------------------------------------------------------

const DEPLOYMENT_A: &str = "https://issue.example-a.test";
const DEPLOYMENT_B: &str = "https://issue.example-b.test";

fn fixtures_dir(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../protocol/fixtures")
        .join(name)
}

fn regen() -> bool {
    std::env::var("RELAY_REGEN_FIXTURES").as_deref() == Ok("1")
}

/// Compares one built fixture with the file on disk, or writes it when regenerating.
fn pin(dir: &Path, name: &str, built: serde_json::Value) {
    let path = dir.join(format!("{name}.json"));
    let text = format!("{}\n", serde_json::to_string_pretty(&built).expect("json"));
    if regen() {
        std::fs::create_dir_all(dir).expect("fixture dir");
        std::fs::write(&path, &text).expect("write fixture");
        return;
    }
    let on_disk = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{path:?}: {e} — run with RELAY_REGEN_FIXTURES=1"));
    let on_disk: serde_json::Value = serde_json::from_str(&on_disk).expect("fixture is json");
    assert_eq!(
        on_disk, built,
        "{name} drifted from this build — the browser reads these bytes"
    );
}

/// A test-only device identity from a fixed scalar, so the fixtures are reproducible.
fn seeded_identity(fill: u8) -> (DeviceIdentity, PrivateJwk) {
    let secret = SecretKey::from_slice(&[fill; 32]).expect("valid scalar");
    let store = InMemorySecretStore::new();
    store
        .put(
            simple_issue_tracker_relay_lib::storage::secrets::SecretScope::App,
            simple_issue_tracker_relay_lib::storage::secrets::NAME_DEVICE_IDENTITY,
            &b64(&secret.to_bytes()),
        )
        .expect("seed");
    (
        DeviceIdentity::load_or_create(&store).expect("identity"),
        secret_to_jwk(&secret),
    )
}

/// `desktop/protocol/fixtures/sas/` — the confirmation code, computed by Rust and recomputed by the
/// browser (`records.test.ts`).
///
/// Three cases: one baseline, one with the browser key swapped (the substitution design §7.2 names),
/// and one on another deployment. The second is the one that matters — it is the case where a user
/// would see two different numbers and refuse.
#[test]
fn the_sas_fixtures_match_what_this_build_produces() {
    let dir = fixtures_dir("sas");
    let (identity, device_private) = seeded_identity(0x11);
    let device_public = identity.public_key();

    let cases: [(&str, &str, &str, u8); 3] = [
        ("sas-baseline", DEPLOYMENT_A, "pair_eBDSuDrJ2V6vMAmsykyHJg", 0x22),
        // Same pairing, same device, a different browser key: the code has to differ.
        ("sas-substituted-browser-key", DEPLOYMENT_A, "pair_eBDSuDrJ2V6vMAmsykyHJg", 0x33),
        ("sas-other-deployment", DEPLOYMENT_B, "pair_eBDSuDrJ2V6vMAmsykyHJg", 0x22),
    ];

    let mut codes = Vec::new();
    for (name, deployment, pairing, browser_fill) in cases {
        let browser_secret = SecretKey::from_slice(&[browser_fill; 32]).expect("valid scalar");
        let browser_public = browser_secret.public_key();
        let code = device_identity::sas_code(deployment, pairing, &browser_public, &device_public)
            .expect("code");
        codes.push(code.clone());

        pin(
            &dir,
            name,
            serde_json::json!({
                "label": format!("SAS for {deployment} / {pairing}"),
                "deploymentId": deployment,
                "pairingId": pairing,
                // Private halves on purpose, as in fixtures/devauth: a vector nobody can re-sign is
                // a vector nobody can extend. These keys protect nothing.
                "browserPrivateJwk": secret_to_jwk(&browser_secret),
                "browserPublicJwk": public_to_jwk(&browser_public),
                "devicePrivateJwk": device_private,
                "devicePublicJwk": identity.public_jwk(),
                "confirmCode": code,
                "browserFingerprint": key_fingerprint(&browser_public),
                "deviceFingerprint": key_fingerprint(&device_public),
            }),
        );
    }

    assert_ne!(
        codes[0], codes[1],
        "a substituted browser key must not produce the same code"
    );
    assert_ne!(codes[0], codes[2], "another deployment must not share a code (D8)");
}
