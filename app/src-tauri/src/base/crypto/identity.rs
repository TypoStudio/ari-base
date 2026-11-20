// Moved from relay/spike/crypto/rust/src/identity.rs (RLY-2-1). Vectors: desktop/spike/crypto/vectors.json
// Long-term identity keys and command sender authentication.
//
// The session AEAD proves a message came from someone holding the session key. That is not enough
// for the relayed path: the design requires that a compromised relay server cannot forge a command
// even though it sits between the two peers. So every command carries an ECDSA signature from the
// sender's long-term identity key, which was approved out of band during pairing.
//
// The signature covers the outer routing fields and a hash of the ciphertext. Signing the hash
// rather than the plaintext lets a receiver reject a forged or swapped envelope before it spends
// any work on decryption.

use ecdsa::signature::{Signer, Verifier};
use p256::ecdsa::{Signature, SigningKey, VerifyingKey};
use sha2::{Digest, Sha256};

use crate::crypto::wire::{put_bytes, put_u32, put_u64, WireError, SIGNATURE_LABEL};

pub const SIGNATURE_LEN: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandBinding {
    /// Canonical origin of the deployment the command was issued under. Signed so a relay of
    /// one deployment cannot forward a browser's command into another deployment's queue.
    pub deployment_id: String,
    pub command_id: String,
    pub client_request_id: String,
    pub conversation_id: String,
    pub target_device_id: String,
    pub generation: u32,
    pub seq: u64,
    pub expires_at_ms: u64,
}

#[derive(Debug)]
pub enum IdentityError {
    Wire(WireError),
    BadSignature,
    BadKey,
}

impl std::fmt::Display for IdentityError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            IdentityError::Wire(e) => write!(f, "{e}"),
            IdentityError::BadSignature => write!(f, "command signature did not verify"),
            IdentityError::BadKey => write!(f, "invalid signing key encoding"),
        }
    }
}

impl std::error::Error for IdentityError {}

impl From<WireError> for IdentityError {
    fn from(e: WireError) -> Self {
        IdentityError::Wire(e)
    }
}

impl CommandBinding {
    pub fn signing_payload(&self, ciphertext: &[u8]) -> Result<Vec<u8>, IdentityError> {
        let mut digest = Sha256::new();
        digest.update(ciphertext);
        let ciphertext_hash = digest.finalize();

        let mut out = Vec::new();
        out.extend_from_slice(SIGNATURE_LABEL);
        put_bytes(&mut out, self.deployment_id.as_bytes())?;
        put_bytes(&mut out, self.command_id.as_bytes())?;
        put_bytes(&mut out, self.client_request_id.as_bytes())?;
        put_bytes(&mut out, self.conversation_id.as_bytes())?;
        put_bytes(&mut out, self.target_device_id.as_bytes())?;
        put_u32(&mut out, self.generation);
        put_u64(&mut out, self.seq);
        put_u64(&mut out, self.expires_at_ms);
        put_bytes(&mut out, &ciphertext_hash)?;
        Ok(out)
    }
}

/// Returns the 64-byte r||s form, which is what WebCrypto produces and consumes. DER is avoided
/// on purpose: two encodings of one signature is an interoperability trap.
pub fn sign_command(
    key: &SigningKey,
    binding: &CommandBinding,
    ciphertext: &[u8],
) -> Result<[u8; SIGNATURE_LEN], IdentityError> {
    let payload = binding.signing_payload(ciphertext)?;
    let signature: Signature = key.sign(&payload);
    Ok(signature.to_bytes().into())
}

pub fn verify_command(
    key: &VerifyingKey,
    binding: &CommandBinding,
    ciphertext: &[u8],
    signature: &[u8],
) -> Result<(), IdentityError> {
    if signature.len() != SIGNATURE_LEN {
        return Err(IdentityError::BadSignature);
    }
    let payload = binding.signing_payload(ciphertext)?;
    let sig = Signature::from_slice(signature).map_err(|_| IdentityError::BadSignature)?;
    key.verify(&payload, &sig)
        .map_err(|_| IdentityError::BadSignature)
}
