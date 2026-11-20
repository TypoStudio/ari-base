// Moved from relay/spike/crypto/rust/src/vectors.rs (RLY-2-1). Vectors: desktop/spike/crypto/vectors.json
// Cross-language test vector format.
//
// The point of this file is that one JSON document drives both the Rust tests and the browser
// tests. If the two implementations ever disagree on a single byte of the AAD, the transcript or
// the nonce, a vector fails instead of a production handshake failing later with no explanation.

use serde::{Deserialize, Serialize};

use crate::crypto::envelope::EnvelopeHeader;
use crate::crypto::identity::CommandBinding;
use crate::crypto::keys::{PrivateJwk, PublicJwk};
use crate::crypto::session::Direction;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VectorFile {
    pub protocol_version: u8,
    pub suite: String,
    pub generated_by: String,
    pub note: String,
    pub session_cases: Vec<SessionCase>,
    pub envelope_cases: Vec<EnvelopeCase>,
    pub signature_cases: Vec<SignatureCase>,
    pub nonce_cases: Vec<NonceCase>,
}

impl VectorFile {
    pub fn case_count(&self) -> usize {
        self.session_cases.len()
            + self.envelope_cases.len()
            + self.signature_cases.len()
            + self.nonce_cases.len()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionCase {
    pub name: String,
    pub deployment_id: String,
    pub device_private: PrivateJwk,
    pub browser_private: PrivateJwk,
    pub pairing_id: String,
    pub key_generation: u32,
    pub expected: SessionExpected,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionExpected {
    pub transcript: String,
    pub salt: String,
    pub shared_secret: String,
    pub device_to_browser_key: String,
    pub browser_to_device_key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvelopeCase {
    pub name: String,
    pub key: String,
    pub header: EnvelopeHeader,
    pub plaintext: String,
    pub expected: EnvelopeExpected,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvelopeExpected {
    pub aad: String,
    pub nonce: String,
    pub ciphertext: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignatureCase {
    pub name: String,
    pub signer_public: PublicJwk,
    pub binding: SignatureBinding,
    pub ciphertext: String,
    pub signature: String,
    /// Expected verification outcome. The false cases carry a deliberately damaged input and exist
    /// so that a permissive implementation fails the suite instead of passing it.
    pub valid: bool,
    pub expected_payload: String,
}

/// Mirrors `identity::CommandBinding` but serialises in camelCase for the browser.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignatureBinding {
    pub deployment_id: String,
    pub command_id: String,
    pub client_request_id: String,
    pub conversation_id: String,
    pub target_device_id: String,
    pub generation: u32,
    pub seq: u64,
    pub expires_at_ms: u64,
}

impl From<&SignatureBinding> for CommandBinding {
    fn from(b: &SignatureBinding) -> Self {
        CommandBinding {
            deployment_id: b.deployment_id.clone(),
            command_id: b.command_id.clone(),
            client_request_id: b.client_request_id.clone(),
            conversation_id: b.conversation_id.clone(),
            target_device_id: b.target_device_id.clone(),
            generation: b.generation,
            seq: b.seq,
            expires_at_ms: b.expires_at_ms,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NonceCase {
    pub name: String,
    pub direction: Direction,
    pub seq: u64,
    pub expected_nonce: String,
}
