// Moved from relay/spike/crypto/rust/src/envelope.rs (RLY-2-1). Vectors: desktop/spike/crypto/vectors.json
// The authenticated encryption envelope.
//
// Outer metadata travels in the clear because the relay server has to route and authorise on it.
// It is fed to AES-GCM as associated data, so a server that rewrites the target device, the
// organisation, the sequence number or the expiry produces a tag mismatch and the receiver drops
// the message instead of executing a redirected command.

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::aead::consts::U12;
use aes_gcm::{Aes256Gcm, Nonce};
use serde::{Deserialize, Serialize};

use crate::crypto::session::Direction;
use crate::crypto::wire::{put_bytes, put_u32, put_u64, put_u8, WireError, AAD_LABEL};

pub const NONCE_LEN: usize = 12;
pub const TAG_LEN: usize = 16;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct EnvelopeHeader {
    pub protocol_version: u8,
    /// Canonical origin of the deployment. See `session::HandshakeContext::deployment_id`.
    pub deployment_id: String,
    pub key_generation: u32,
    pub sender_id: String,
    pub target_id: String,
    pub conversation_id: String,
    pub seq: u64,
    pub expires_at_ms: u64,
    pub direction: Direction,
}

#[derive(Debug)]
pub enum EnvelopeError {
    Wire(WireError),
    Encrypt,
    Decrypt,
    NonceOverflow,
}

impl std::fmt::Display for EnvelopeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EnvelopeError::Wire(e) => write!(f, "{e}"),
            EnvelopeError::Encrypt => write!(f, "AEAD sealing failed"),
            EnvelopeError::Decrypt => write!(f, "AEAD opening failed"),
            EnvelopeError::NonceOverflow => write!(f, "sequence number exhausted for this key"),
        }
    }
}

impl std::error::Error for EnvelopeError {}

impl From<WireError> for EnvelopeError {
    fn from(e: WireError) -> Self {
        EnvelopeError::Wire(e)
    }
}

impl EnvelopeHeader {
    pub fn aad(&self) -> Result<Vec<u8>, EnvelopeError> {
        let mut out = Vec::new();
        out.extend_from_slice(AAD_LABEL);
        put_u8(&mut out, self.protocol_version);
        put_bytes(&mut out, self.deployment_id.as_bytes())?;
        put_u32(&mut out, self.key_generation);
        put_bytes(&mut out, self.sender_id.as_bytes())?;
        put_bytes(&mut out, self.target_id.as_bytes())?;
        put_bytes(&mut out, self.conversation_id.as_bytes())?;
        put_u64(&mut out, self.seq);
        put_u64(&mut out, self.expires_at_ms);
        put_u32(&mut out, self.direction.tag());
        Ok(out)
    }

    /// 4-byte direction tag followed by the 8-byte sequence number.
    ///
    /// Per-key nonce uniqueness does **not** follow from the counter on its own — both peers hold
    /// both direction keys, so a sender could otherwise seal under the receiver's sending key and
    /// land on a `tag ‖ seq` the receiver is already using (RLY-4-1 결함 1). It holds because of two
    /// things outside this function:
    ///
    ///  1. **The receiver pins the direction.** `frame::verify_and_open` takes the receiver's own
    ///     role and refuses any other, so one key only ever carries one side's counter
    ///     (`transport/envelope.rs` passes `BrowserToDevice`; the browser enforces the mirror image
    ///     in `web/src/agent/relay/client.ts`).
    ///  2. **The device agreement secret is fresh per challenge.** A repeated `keyGeneration`, or a
    ///     re-opened session, derives a *different* key — so a counter that restarts at 0 is not a
    ///     reuse. (`transport/session.rs` also refuses a `keyGeneration` that does not move
    ///     forward, which is defence in depth rather than the reason this holds.)
    pub fn nonce(&self) -> [u8; NONCE_LEN] {
        let mut out = [0u8; NONCE_LEN];
        out[..4].copy_from_slice(&self.direction.tag().to_be_bytes());
        out[4..].copy_from_slice(&self.seq.to_be_bytes());
        out
    }
}

pub fn seal(
    key: &[u8; 32],
    header: &EnvelopeHeader,
    plaintext: &[u8],
) -> Result<Vec<u8>, EnvelopeError> {
    let aad = header.aad()?;
    let cipher = Aes256Gcm::new_from_slice(key).map_err(|_| EnvelopeError::Encrypt)?;
    let nonce = Nonce::<U12>::from(header.nonce());
    cipher
        .encrypt(
            &nonce,
            Payload {
                msg: plaintext,
                aad: &aad,
            },
        )
        .map_err(|_| EnvelopeError::Encrypt)
}

pub fn open(
    key: &[u8; 32],
    header: &EnvelopeHeader,
    ciphertext: &[u8],
) -> Result<Vec<u8>, EnvelopeError> {
    if ciphertext.len() < TAG_LEN {
        return Err(EnvelopeError::Decrypt);
    }
    let aad = header.aad()?;
    let cipher = Aes256Gcm::new_from_slice(key).map_err(|_| EnvelopeError::Decrypt)?;
    let nonce = Nonce::<U12>::from(header.nonce());
    cipher
        .decrypt(
            &nonce,
            Payload {
                msg: ciphertext,
                aad: &aad,
            },
        )
        .map_err(|_| EnvelopeError::Decrypt)
}
