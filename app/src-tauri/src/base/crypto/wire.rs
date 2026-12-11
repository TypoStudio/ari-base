// Moved from relay/spike/crypto/rust/src/wire.rs (RLY-2-1). Vectors: desktop/spike/crypto/vectors.json
// Canonical byte encoding shared by the Rust and browser implementations.
//
// Why not JSON: the AAD, the handshake transcript and the signing payload must be byte-identical
// on both sides. JSON gives no ordering or whitespace guarantee across languages, and a single
// differing byte turns into an authentication failure that is very hard to attribute. Every
// structure below is a fixed sequence of big-endian integers and length-prefixed byte strings.

pub const AAD_LABEL: &[u8] = b"SITKRELAY-AAD-v1";
pub const HANDSHAKE_LABEL: &[u8] = b"SITKRELAY-HS-v1";
pub const SIGNATURE_LABEL: &[u8] = b"SITKRELAY-SIG-v1";
pub const KEY_INFO_DEVICE_TO_BROWSER: &[u8] = b"SITKRELAY-KEY-v1:device-to-browser";
pub const KEY_INFO_BROWSER_TO_DEVICE: &[u8] = b"SITKRELAY-KEY-v1:browser-to-device";

/// Maximum length of a single length-prefixed field. Keeps the u16 prefix honest.
pub const MAX_FIELD_LEN: usize = u16::MAX as usize;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireError {
    FieldTooLong,
}

impl std::fmt::Display for WireError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WireError::FieldTooLong => write!(f, "length-prefixed field exceeds 65535 bytes"),
        }
    }
}

impl std::error::Error for WireError {}

pub fn put_u8(out: &mut Vec<u8>, v: u8) {
    out.push(v);
}

pub fn put_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_be_bytes());
}

pub fn put_u64(out: &mut Vec<u8>, v: u64) {
    out.extend_from_slice(&v.to_be_bytes());
}

/// u16 big-endian length prefix followed by the raw bytes.
pub fn put_bytes(out: &mut Vec<u8>, v: &[u8]) -> Result<(), WireError> {
    if v.len() > MAX_FIELD_LEN {
        return Err(WireError::FieldTooLong);
    }
    out.extend_from_slice(&(v.len() as u16).to_be_bytes());
    out.extend_from_slice(v);
    Ok(())
}

pub fn put_str(out: &mut Vec<u8>, v: &str) -> Result<(), WireError> {
    put_bytes(out, v.as_bytes())
}
