//! Relay transport crypto, moved from the RLY-0-2 spike (`relay/spike/crypto/rust/src/lib.rs`).
//!
//! Suite: ECDH P-256 + HKDF-SHA256 + AES-256-GCM for confidentiality, ECDSA P-256 with SHA-256 for
//! sender authentication. Chosen because every one of those primitives is native in WebCrypto on
//! all three target browsers, which is the only way the browser's private keys can be created as
//! non-extractable. See `docs/relay-crypto-decision.md`.
//!
//! This module assembles a protocol out of vetted primitives. It implements no primitive itself.
//! The byte layouts are pinned by `desktop/spike/crypto/vectors.json`, which the browser suite reads
//! as well; the spike crate stays only to regenerate that file (`cargo run --bin gen-vectors`).

pub mod device_identity;
pub mod envelope;
pub mod frame;
pub mod identity;
pub mod keys;
pub mod records;
pub mod session;
pub mod vectors;
pub mod wire;

/// Bumped whenever any byte layout in `wire.rs` changes. Peers refuse to talk across versions.
pub const PROTOCOL_VERSION: u8 = 1;

pub const SUITE: &str = "P-256-ECDH_HKDF-SHA256_AES-256-GCM_ECDSA-P-256-SHA-256";
