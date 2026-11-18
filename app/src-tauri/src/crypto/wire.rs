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

/// Device enrollment proof (RLY-2-1, **v2** in RLY-4-4). Signed by the long-term device identity
/// key over `lp(deploymentOrigin) ‖ lp(pairingId) ‖ lp(confirmCode) ‖ lp(browserKeyId) ‖
/// lp(browserPub SEC1)` and checked by the server in RLY-2-3. Its own label keeps an enrollment
/// signature from ever verifying as a command signature, and vice versa.
///
/// v1 covered the browser key *id* but not the browser key, so a deployment server could hand the
/// app a different public key under the same id and the signature would still verify (RLY-4-1
/// 결함 3 / C3). The layout changed, so the label changed with it — a v1 signature must not verify
/// against a v2 verifier, and there is nothing to negotiate because the app and the server are
/// released together.
pub const ENROLL_LABEL: &[u8] = b"SITKRELAY-ENROLL-v2";

/// The short authentication string the user compares between the native window and the browser
/// (RLY-4-4, C3). `SHA-256(SAS_LABEL ‖ lp(deploymentId) ‖ lp(pairingId) ‖ lp(browserPub SEC1) ‖
/// lp(devicePub SEC1))`, truncated to six decimal digits — see `device_identity::sas_code`.
pub const SAS_LABEL: &[u8] = b"SITKRELAY-SAS-v1";

/// What a proposed device signs to collect the result of its own proposal (RLY-4-11).
/// `PAIRPOLL_LABEL ‖ lp(deploymentOrigin) ‖ lp(pairingId) ‖ lp(deviceKeyId) ‖ lp(tsMs) ‖ lp(method)
/// ‖ lp(path)` — the same shape as `DEVAUTH_LABEL`'s, with the key id where the device id would be,
/// because at collection time the server has issued no device id and the key is the only name both
/// ends share. Its own label so an enrolment signature can never be presented as a collection one.
pub const PAIRPOLL_LABEL: &[u8] = b"SITKRELAY-PAIRPOLL-v1";

/// Associated data label for a record sealed with a record key (RLY-4-4). Distinct from
/// [`AAD_LABEL`] because the two use different keys for different lifetimes: a session envelope is
/// readable for as long as one handshake lasts, a record for as long as the server keeps it.
pub const RECORD_AAD_LABEL: &[u8] = b"SITKRELAY-REC-v1";

/// HKDF info and salt label for wrapping a record key for one recipient browser (RLY-4-4).
pub const RECORD_WRAP_LABEL: &[u8] = b"SITKRELAY-RECWRAP-v1";

/// HKDF salt label for the pair of **command** keys derived from a record key (RLY-4-4, for
/// RLY-4-5's relayed path).
///
/// On the relayed path there is no loopback handshake, so there is no ECDH session key: the only
/// shared secret after the SAS approval is the conversation's record key. Commands therefore travel
/// under keys derived from it — and under *derived* keys rather than under the record key itself,
/// because the command envelope is an ordinary §2.1 envelope whose nonce is
/// `u32(direction 1|2) ‖ u64(seq)`. Sealing commands under the record key would put those nonces in
/// the same key as the records' `u32(3|4) ‖ u64(seq)`, with two independent counters — the shape of
/// RLY-4-1 결함 1. One HKDF expansion makes them different keys instead, so nothing about the
/// envelope layout, the direction values or `protocolVersion` has to change.
pub const RECORD_COMMAND_LABEL: &[u8] = b"SITKRELAY-RECCMD-v1";

/// Associated data and signing label for a per-recipient key envelope (RLY-4-4).
pub const RECORD_ENVELOPE_LABEL: &[u8] = b"SITKRELAY-RECENV-v1";

/// What a browser signs with its long-term identity key to claim a record-agreement public key
/// (RLY-4-4): `lp(deploymentId) ‖ lp(browserKeyId) ‖ lp(browserAgreePub SEC1)`. Without it the app
/// would be wrapping record keys for whatever public key the deployment server offered, which is
/// the auto-trust design §7.2 forbids.
pub const RECORD_AGREEMENT_LABEL: &[u8] = b"SITKRELAY-RECAGREE-v1";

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
