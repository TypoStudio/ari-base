// Moved from relay/spike/crypto/rust/tests/negative.rs (RLY-2-1). Vectors: desktop/spike/crypto/vectors.json
// Rejection behaviour. Each test changes exactly one thing and expects a failure, because a
// verifier that ignores any single field would still pass the positive vectors.

use p256::ecdsa::{SigningKey, VerifyingKey};
use p256::SecretKey;
use rand_chacha::rand_core::SeedableRng;
use rand_chacha::ChaCha20Rng;
use simple_issue_tracker_relay_lib::crypto::envelope::{open, seal, EnvelopeHeader};
use simple_issue_tracker_relay_lib::crypto::identity::{sign_command, verify_command, CommandBinding};
use simple_issue_tracker_relay_lib::crypto::keys::{jwk_to_public, PublicJwk};
use simple_issue_tracker_relay_lib::crypto::session::{derive_session_keys, Direction, HandshakeContext};
use simple_issue_tracker_relay_lib::crypto::PROTOCOL_VERSION;

fn keys() -> (SecretKey, SecretKey) {
    let mut rng = ChaCha20Rng::from_seed([7u8; 32]);
    (SecretKey::random(&mut rng), SecretKey::random(&mut rng))
}

fn header() -> EnvelopeHeader {
    EnvelopeHeader {
        protocol_version: PROTOCOL_VERSION,
        deployment_id: "https://issue.example-a.test".into(),
        key_generation: 3,
        sender_id: "brw_1".into(),
        target_id: "dev_1".into(),
        conversation_id: "conv_1".into(),
        seq: 42,
        expires_at_ms: 1_800_000_000_000,
        direction: Direction::BrowserToDevice,
    }
}

fn session_key() -> [u8; 32] {
    let (device, browser) = keys();
    let ctx = HandshakeContext {
        deployment_id: "https://issue.example-a.test",
        device_public: &device.public_key(),
        browser_public: &browser.public_key(),
        pairing_id: "pair_1",
        key_generation: 3,
    };
    derive_session_keys(&device, &browser.public_key(), &ctx).unwrap().browser_to_device
}

#[test]
fn tampered_ciphertext_fails() {
    let key = session_key();
    let h = header();
    let mut ct = seal(&key, &h, b"hello").unwrap();
    ct[0] ^= 0x01;
    assert!(open(&key, &h, &ct).is_err());
}

#[test]
fn tampered_tag_fails() {
    let key = session_key();
    let h = header();
    let mut ct = seal(&key, &h, b"hello").unwrap();
    let last = ct.len() - 1;
    ct[last] ^= 0x80;
    assert!(open(&key, &h, &ct).is_err());
}

#[test]
fn every_header_field_is_authenticated() {
    let key = session_key();
    let h = header();
    let ct = seal(&key, &h, b"hello").unwrap();

    let mutations: Vec<(&str, Box<dyn Fn(&mut EnvelopeHeader)>)> = vec![
        ("protocol_version", Box::new(|x| x.protocol_version += 1)),
        ("deployment_id", Box::new(|x| x.deployment_id = "https://issue.example-b.test".into())),
        ("key_generation", Box::new(|x| x.key_generation += 1)),
        ("sender_id", Box::new(|x| x.sender_id.push('x'))),
        ("target_id", Box::new(|x| x.target_id = "dev_other".into())),
        ("conversation_id", Box::new(|x| x.conversation_id = "conv_other".into())),
        ("seq", Box::new(|x| x.seq += 1)),
        ("expires_at_ms", Box::new(|x| x.expires_at_ms += 1)),
        ("direction", Box::new(|x| x.direction = Direction::DeviceToBrowser)),
    ];
    for (name, mutate) in mutations {
        let mut bad = h.clone();
        mutate(&mut bad);
        assert!(open(&key, &bad, &ct).is_err(), "changing {name} must fail to open");
    }
}

#[test]
fn wrong_direction_key_fails() {
    let (device, browser) = keys();
    let ctx = HandshakeContext {
        deployment_id: "https://issue.example-a.test",
        device_public: &device.public_key(),
        browser_public: &browser.public_key(),
        pairing_id: "pair_1",
        key_generation: 3,
    };
    let sk = derive_session_keys(&device, &browser.public_key(), &ctx).unwrap();
    let h = header(); // browser-to-device
    let ct = seal(&sk.browser_to_device, &h, b"hello").unwrap();
    assert!(open(&sk.device_to_browser, &h, &ct).is_err());
}

#[test]
fn different_deployment_or_generation_or_pairing_derives_different_keys() {
    let (device, browser) = keys();
    let base = HandshakeContext {
        deployment_id: "https://issue.example-a.test",
        device_public: &device.public_key(),
        browser_public: &browser.public_key(),
        pairing_id: "pair_1",
        key_generation: 3,
    };
    let k0 = derive_session_keys(&device, &browser.public_key(), &base).unwrap();

    let mut other = base.clone();
    other.deployment_id = "https://issue.example-b.test";
    assert_ne!(k0, derive_session_keys(&device, &browser.public_key(), &other).unwrap());

    let mut other = base.clone();
    other.key_generation = 4;
    assert_ne!(k0, derive_session_keys(&device, &browser.public_key(), &other).unwrap());

    let mut other = base.clone();
    other.pairing_id = "pair_2";
    assert_ne!(k0, derive_session_keys(&device, &browser.public_key(), &other).unwrap());
}

#[test]
fn short_ciphertext_is_rejected_before_decrypt() {
    let key = session_key();
    assert!(open(&key, &header(), &[0u8; 15]).is_err());
}

#[test]
fn off_curve_public_key_is_rejected() {
    // x = y = 1 is not on P-256.
    let jwk = PublicJwk {
        kty: "EC".into(),
        crv: "P-256".into(),
        x: "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAE".into(),
        y: "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAE".into(),
    };
    assert!(jwk_to_public(&jwk).is_err());
}

#[test]
fn wrong_length_coordinate_is_rejected() {
    let jwk = PublicJwk {
        kty: "EC".into(),
        crv: "P-256".into(),
        x: "AQID".into(),
        y: "AQID".into(),
    };
    assert!(jwk_to_public(&jwk).is_err());
}

fn binding() -> CommandBinding {
    CommandBinding {
        deployment_id: "https://issue.example-a.test".into(),
        command_id: "cmd_1".into(),
        client_request_id: "req_1".into(),
        conversation_id: "conv_1".into(),
        target_device_id: "dev_1".into(),
        generation: 2,
        seq: 9,
        expires_at_ms: 1_800_000_000_000,
    }
}

#[test]
fn signature_binds_every_field_and_the_ciphertext() {
    let (device, _) = keys();
    let signing = SigningKey::from(&device);
    let verifying = VerifyingKey::from(&signing);
    let b = binding();
    let ct = b"ciphertext".to_vec();
    let sig = sign_command(&signing, &b, &ct).unwrap();
    assert!(verify_command(&verifying, &b, &ct, &sig).is_ok());

    assert!(verify_command(&verifying, &b, b"ciphertexT", &sig).is_err());

    let mutations: Vec<(&str, Box<dyn Fn(&mut CommandBinding)>)> = vec![
        ("deployment_id", Box::new(|x| x.deployment_id = "https://issue.example-b.test".into())),
        ("command_id", Box::new(|x| x.command_id = "cmd_2".into())),
        ("client_request_id", Box::new(|x| x.client_request_id = "req_2".into())),
        ("conversation_id", Box::new(|x| x.conversation_id = "conv_2".into())),
        ("target_device_id", Box::new(|x| x.target_device_id = "dev_2".into())),
        ("generation", Box::new(|x| x.generation += 1)),
        ("seq", Box::new(|x| x.seq += 1)),
        ("expires_at_ms", Box::new(|x| x.expires_at_ms += 1)),
    ];
    for (name, mutate) in mutations {
        let mut bad = b.clone();
        mutate(&mut bad);
        assert!(verify_command(&verifying, &bad, &ct, &sig).is_err(), "changing {name} must fail");
    }
}

#[test]
fn signature_from_another_key_fails() {
    let (a, b_key) = keys();
    let b = binding();
    let sig = sign_command(&SigningKey::from(&a), &b, b"ct").unwrap();
    let other = VerifyingKey::from(&SigningKey::from(&b_key));
    assert!(verify_command(&other, &b, b"ct", &sig).is_err());
}

#[test]
fn signature_length_is_enforced() {
    let (a, _) = keys();
    let vk = VerifyingKey::from(&SigningKey::from(&a));
    assert!(verify_command(&vk, &binding(), b"ct", &[0u8; 63]).is_err());
    assert!(verify_command(&vk, &binding(), b"ct", &[0u8; 65]).is_err());
}
