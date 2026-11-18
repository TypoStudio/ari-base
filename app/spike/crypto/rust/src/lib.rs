// RLY-0-2 crypto spike.
//
// Suite: ECDH P-256 + HKDF-SHA256 + AES-256-GCM for confidentiality, ECDSA P-256 with SHA-256 for
// sender authentication. Chosen because every one of those primitives is native in WebCrypto on
// all three target browsers, which is the only way the browser's private keys can be created as
// non-extractable. See docs/relay-crypto-decision.md.
//
// This crate assembles a protocol out of vetted primitives. It implements no primitive itself.
// It moves to desktop/src-tauri/src/crypto/ at RLY-2-1.

pub mod envelope;
pub mod identity;
pub mod keys;
pub mod session;
pub mod vectors;
pub mod wire;

/// Bumped whenever any byte layout in `wire.rs` changes. Peers refuse to talk across versions.
pub const PROTOCOL_VERSION: u8 = 1;

pub const SUITE: &str = "P-256-ECDH_HKDF-SHA256_AES-256-GCM_ECDSA-P-256-SHA-256";
