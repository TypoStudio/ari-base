// Moved from relay/spike/crypto/rust/src/session.rs (RLY-2-1). Vectors: desktop/spike/crypto/vectors.json
// Session key agreement.
//
// ECDH P-256 gives the input keying material, HKDF-SHA256 splits it into one key per direction.
// Two directions means an AEAD key is never used to both send and receive, so a reflected message
// cannot be opened by its own sender and the nonce counters never collide.

use hkdf::Hkdf;
use p256::{PublicKey, SecretKey};
use sha2::{Digest, Sha256};

use crate::crypto::keys::public_sec1;
use crate::crypto::wire::{
    put_bytes, put_u32, HANDSHAKE_LABEL, KEY_INFO_BROWSER_TO_DEVICE, KEY_INFO_DEVICE_TO_BROWSER,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Direction {
    DeviceToBrowser,
    BrowserToDevice,
}

impl Direction {
    /// The first four nonce bytes. Also mixed into the AAD so a message cannot be replayed back
    /// in the opposite direction even if an implementation ever reused a key.
    pub fn tag(self) -> u32 {
        match self {
            Direction::DeviceToBrowser => 1,
            Direction::BrowserToDevice => 2,
        }
    }
}

/// Everything both sides already agreed on before deriving keys. Binding it into the HKDF salt
/// means a key generation, a pairing or a peer key swapped by the relay server produces different
/// keys and every later message fails to open.
#[derive(Debug, Clone)]
pub struct HandshakeContext<'a> {
    /// Canonical web origin of the tracker deployment this session belongs to, e.g.
    /// `https://issue.example.com`. One relay app serves several deployments, and a session
    /// keyed without it could be replayed from one deployment's relay into another's.
    pub deployment_id: &'a str,
    pub device_public: &'a PublicKey,
    pub browser_public: &'a PublicKey,
    pub pairing_id: &'a str,
    pub key_generation: u32,
}

impl<'a> HandshakeContext<'a> {
    pub fn transcript(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(HANDSHAKE_LABEL);
        put_bytes(&mut out, self.deployment_id.as_bytes()).expect("deployment id fits");
        put_bytes(&mut out, &public_sec1(self.device_public)).expect("sec1 point fits");
        put_bytes(&mut out, &public_sec1(self.browser_public)).expect("sec1 point fits");
        put_bytes(&mut out, self.pairing_id.as_bytes()).expect("pairing id fits");
        put_u32(&mut out, self.key_generation);
        out
    }

    pub fn salt(&self) -> [u8; 32] {
        let mut hasher = Sha256::new();
        hasher.update(self.transcript());
        hasher.finalize().into()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionKeys {
    pub device_to_browser: [u8; 32],
    pub browser_to_device: [u8; 32],
}

impl SessionKeys {
    pub fn for_direction(&self, direction: Direction) -> &[u8; 32] {
        match direction {
            Direction::DeviceToBrowser => &self.device_to_browser,
            Direction::BrowserToDevice => &self.browser_to_device,
        }
    }
}

#[derive(Debug)]
pub enum SessionError {
    Hkdf,
}

impl std::fmt::Display for SessionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "HKDF expansion failed")
    }
}

impl std::error::Error for SessionError {}

/// The raw ECDH output, i.e. the x coordinate of the shared point. p256 rejects the identity and
/// off-curve peer keys before this returns, so there is no all-zero shared secret to check for.
pub fn shared_secret(local: &SecretKey, peer: &PublicKey) -> [u8; 32] {
    let shared = p256::ecdh::diffie_hellman(local.to_nonzero_scalar(), peer.as_affine());
    let bytes = shared.raw_secret_bytes();
    let mut out = [0u8; 32];
    out.copy_from_slice(&bytes[..]);
    out
}

pub fn derive_session_keys(
    local: &SecretKey,
    peer: &PublicKey,
    context: &HandshakeContext<'_>,
) -> Result<SessionKeys, SessionError> {
    let ikm = shared_secret(local, peer);
    derive_from_shared(&ikm, context)
}

pub fn derive_from_shared(
    ikm: &[u8; 32],
    context: &HandshakeContext<'_>,
) -> Result<SessionKeys, SessionError> {
    let salt = context.salt();
    let hk = Hkdf::<Sha256>::new(Some(&salt), ikm);

    let mut device_to_browser = [0u8; 32];
    let mut browser_to_device = [0u8; 32];
    hk.expand(KEY_INFO_DEVICE_TO_BROWSER, &mut device_to_browser)
        .map_err(|_| SessionError::Hkdf)?;
    hk.expand(KEY_INFO_BROWSER_TO_DEVICE, &mut browser_to_device)
        .map_err(|_| SessionError::Hkdf)?;

    Ok(SessionKeys {
        device_to_browser,
        browser_to_device,
    })
}
