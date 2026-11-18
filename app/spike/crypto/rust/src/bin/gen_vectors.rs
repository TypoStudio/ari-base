// Generates desktop/spike/crypto/vectors.json.
//
// Deterministic on purpose: the keys come from a fixed ChaCha20 seed so that regenerating the file
// produces no diff unless a byte layout actually changed. These keys are test material and must
// never be used anywhere else.

use p256::ecdsa::SigningKey;
use p256::SecretKey;
use rand_chacha::rand_core::SeedableRng;
use rand_chacha::ChaCha20Rng;

use relay_crypto_spike::envelope::{seal, EnvelopeHeader};
use relay_crypto_spike::identity::{sign_command, CommandBinding};
use relay_crypto_spike::keys::{b64, jwk_to_public, jwk_to_secret, public_to_jwk, secret_to_jwk};
use relay_crypto_spike::session::{derive_session_keys, shared_secret, Direction, HandshakeContext};
use relay_crypto_spike::vectors::*;
use relay_crypto_spike::{PROTOCOL_VERSION, SUITE};

const SEED: [u8; 32] = *b"sitk-relay-spike-vectors-seed-01";

// One relay app talks to several tracker deployments (design §2.1). The canonical web origin is
// the deployment id, and the vectors alternate between an https deployment and a local docker
// origin so both shapes are pinned.
const DEPLOYMENTS: [&str; 3] = [
    "https://issue.example-a.test",
    "https://issue.example-b.test",
    "http://localhost:5173",
];

fn main() {
    let mut rng = ChaCha20Rng::from_seed(SEED);
    let mut next = || SecretKey::random(&mut rng);

    let pairs: Vec<(SecretKey, SecretKey)> =
        (0..6).map(|_| (next(), next())).collect();

    let session_cases: Vec<SessionCase> = pairs
        .iter()
        .enumerate()
        .map(|(i, (device, browser))| {
            let pairing_id = format!("pair_{:04x}", 0xa100 + i);
            let key_generation = (i as u32) % 3;
            // Alternate deployments so the vectors prove the origin is mixed into the salt.
            let deployment_id = DEPLOYMENTS[i % DEPLOYMENTS.len()];
            let context = HandshakeContext {
                deployment_id,
                device_public: &device.public_key(),
                browser_public: &browser.public_key(),
                pairing_id: &pairing_id,
                key_generation,
            };
            let keys = derive_session_keys(device, &browser.public_key(), &context)
                .expect("hkdf must succeed");
            let reverse = derive_session_keys(browser, &device.public_key(), &context)
                .expect("hkdf must succeed");
            assert_eq!(keys, reverse, "ECDH must be symmetric");

            SessionCase {
                name: format!("session-{:02}", i + 1),
                deployment_id: deployment_id.into(),
                device_private: secret_to_jwk(device),
                browser_private: secret_to_jwk(browser),
                pairing_id: pairing_id.clone(),
                key_generation,
                expected: SessionExpected {
                    transcript: b64(&context.transcript()),
                    salt: b64(&context.salt()),
                    shared_secret: b64(&shared_secret(device, &browser.public_key())),
                    device_to_browser_key: b64(&keys.device_to_browser),
                    browser_to_device_key: b64(&keys.browser_to_device),
                },
            }
        })
        .collect();

    // Payload shapes worth pinning: empty, one byte, a realistic command, and something past a
    // single AES block boundary so a block-handling mistake shows up.
    let payloads: Vec<Vec<u8>> = vec![
        Vec::new(),
        vec![0x00],
        br#"{"type":"session.prompt","text":"hello"}"#.to_vec(),
        (0..4096u32).map(|i| (i % 251) as u8).collect(),
        "한글과 絵文字 🙂 mixed".as_bytes().to_vec(),
        vec![0xff; 31],
        vec![0xff; 32],
        vec![0xff; 33],
    ];

    let session_key = {
        let (device, browser) = &pairs[0];
        let context = HandshakeContext {
            deployment_id: DEPLOYMENTS[0],
            device_public: &device.public_key(),
            browser_public: &browser.public_key(),
            pairing_id: "pair_a100",
            key_generation: 0,
        };
        derive_session_keys(device, &browser.public_key(), &context).expect("hkdf")
    };

    let envelope_cases: Vec<EnvelopeCase> = payloads
        .iter()
        .enumerate()
        .map(|(i, plaintext)| {
            let direction = if i % 2 == 0 {
                Direction::DeviceToBrowser
            } else {
                Direction::BrowserToDevice
            };
            // Sequence numbers include 0 and a value near the u64 ceiling so both ends agree on
            // the big-endian counter layout at the extremes.
            let seq = match i {
                0 => 0,
                1 => 1,
                6 => u64::MAX - 1,
                _ => (i as u64) * 7919,
            };
            let header = EnvelopeHeader {
                protocol_version: PROTOCOL_VERSION,
                deployment_id: DEPLOYMENTS[i % DEPLOYMENTS.len()].into(),
                key_generation: (i as u32) % 4,
                sender_id: format!("dev_{:04x}", 0xd000 + i),
                target_id: format!("brw_{:04x}", 0xb000 + i),
                conversation_id: format!("conv_{:04x}", 0xc000 + i),
                seq,
                expires_at_ms: 1_789_000_000_000 + (i as u64) * 1000,
                direction,
            };
            let key = *session_key.for_direction(direction);
            let ciphertext = seal(&key, &header, plaintext).expect("seal");
            EnvelopeCase {
                name: format!("envelope-{:02}", i + 1),
                key: b64(&key),
                expected: EnvelopeExpected {
                    aad: b64(&header.aad().expect("aad")),
                    nonce: b64(&header.nonce()),
                    ciphertext: b64(&ciphertext),
                },
                header,
                plaintext: b64(plaintext),
            }
        })
        .collect();

    let mut signature_cases = Vec::new();
    for i in 0..4 {
        let secret = &pairs[i].0;
        let signing = SigningKey::from(secret);
        let binding = SignatureBinding {
            deployment_id: DEPLOYMENTS[i % DEPLOYMENTS.len()].into(),
            command_id: format!("cmd_{:04x}", 0xe000 + i),
            client_request_id: format!("req_{:04x}", 0xf000 + i),
            conversation_id: format!("conv_{:04x}", 0xc000 + i),
            target_device_id: format!("dev_{:04x}", 0xd000 + i),
            generation: i as u32,
            seq: (i as u64) * 13,
            expires_at_ms: 1_789_000_500_000 + (i as u64) * 250,
        };
        let ciphertext = format!("ciphertext-body-{i}").into_bytes();
        let cb: CommandBinding = (&binding).into();
        let signature = sign_command(&signing, &cb, &ciphertext).expect("sign");
        signature_cases.push(SignatureCase {
            name: format!("signature-valid-{:02}", i + 1),
            signer_public: public_to_jwk(&secret.public_key()),
            expected_payload: b64(&cb.signing_payload(&ciphertext).expect("payload")),
            binding,
            ciphertext: b64(&ciphertext),
            signature: b64(&signature),
            valid: true,
        });
    }

    // Negative cases. Same signature, changed input. A verifier that ignores either field passes
    // the positive cases and fails here, which is the whole point.
    {
        let base = signature_cases[0].clone();
        let tampered_ciphertext = b"ciphertext-body-0-tampered".to_vec();
        let cb: CommandBinding = (&base.binding).into();
        signature_cases.push(SignatureCase {
            name: "signature-invalid-ciphertext".into(),
            expected_payload: b64(&cb.signing_payload(&tampered_ciphertext).expect("payload")),
            ciphertext: b64(&tampered_ciphertext),
            valid: false,
            ..base
        });

        let base = signature_cases[1].clone();
        let mut moved = base.binding.clone();
        moved.target_device_id = "dev_attacker".into();
        let cb: CommandBinding = (&moved).into();
        let ct = relay_crypto_spike::keys::unb64(&base.ciphertext).expect("b64");
        signature_cases.push(SignatureCase {
            name: "signature-invalid-target".into(),
            expected_payload: b64(&cb.signing_payload(&ct).expect("payload")),
            binding: moved,
            valid: false,
            ..base
        });
    }

    let nonce_cases: Vec<NonceCase> = [
        ("nonce-d2b-zero", Direction::DeviceToBrowser, 0u64),
        ("nonce-b2d-zero", Direction::BrowserToDevice, 0),
        ("nonce-d2b-one", Direction::DeviceToBrowser, 1),
        ("nonce-b2d-max", Direction::BrowserToDevice, u64::MAX),
    ]
    .iter()
    .map(|(name, direction, seq)| {
        let header = EnvelopeHeader {
            protocol_version: PROTOCOL_VERSION,
            deployment_id: DEPLOYMENTS[0].into(),
            key_generation: 0,
            sender_id: "s".into(),
            target_id: "t".into(),
            conversation_id: "c".into(),
            seq: *seq,
            expires_at_ms: 0,
            direction: *direction,
        };
        NonceCase {
            name: (*name).into(),
            direction: *direction,
            seq: *seq,
            expected_nonce: b64(&header.nonce()),
        }
    })
    .collect();

    // Round-trip every key through JWK so a coordinate padding bug cannot hide in the file.
    for case in &session_cases {
        let sk = jwk_to_secret(&case.device_private).expect("device jwk round-trips");
        assert_eq!(secret_to_jwk(&sk), case.device_private);
        let pk = jwk_to_public(&public_to_jwk(&sk.public_key())).expect("public jwk round-trips");
        assert_eq!(pk, sk.public_key());
    }

    let file = VectorFile {
        protocol_version: PROTOCOL_VERSION,
        suite: SUITE.into(),
        generated_by: "relay-crypto-spike gen-vectors (deterministic seed)".into(),
        note: "Test material only. Regenerate with `cargo run --bin gen-vectors`.".into(),
        session_cases,
        envelope_cases,
        signature_cases,
        nonce_cases,
    };

    println!("{}", serde_json::to_string_pretty(&file).expect("serialise"));
    eprintln!("{} cases", file.case_count());
}
