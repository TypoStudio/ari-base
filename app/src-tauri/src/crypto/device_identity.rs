// The app's long-term ECDSA P-256 identity key (RLY-2-1, decision D8).
//
// There is exactly one of these per installed app, not one per deployment server: "앱 공용: 기기
// 신원 키 1개". It signs the device half of every window's handshake and every command, and the
// install's own device id is derived from it (`shell::agent_window::local_device_id`). It lives in
// the OS credential store under `SecretScope::App` / `device-identity`, the name
// `storage/secrets.rs` reserved for it.
//
// There is no file fallback. If the protected store cannot be reached the app has no identity and
// the relay feature stops (design §7.2: "보호된 키 저장소를 사용할 수 없으면 평문 비밀 저장으로
// 대체하지 않고 해당 기능을 중단한다"). Writing the key to disk would move it out of the OS's
// protection and make every handshake it signs worthless.

use p256::ecdsa::{SigningKey, VerifyingKey};
use p256::SecretKey;
use rand_core::OsRng;
use sha2::{Digest, Sha256};

use crate::crypto::identity::{sign_command, CommandBinding, IdentityError, SIGNATURE_LEN};
use crate::crypto::keys::{b64, public_sec1, public_to_jwk, unb64, KeyError, PublicJwk};
use crate::crypto::wire::WireError;
use crate::storage::secrets::{SecretError, SecretScope, SecretStore, NAME_DEVICE_IDENTITY};

/// A P-256 private scalar is 32 bytes. Anything else in the credential store is a foreign value.
const SCALAR_LEN: usize = 32;

#[derive(Debug)]
pub enum CryptoError {
    /// The credential store itself refused. Never turns into a plaintext write.
    Store(SecretError),
    /// An entry exists under our name but is not a P-256 scalar. Reported rather than replaced:
    /// silently overwriting it would change this install's device id under every page holding the
    /// old public key.
    MalformedIdentityKey,
    Key(KeyError),
    Wire(WireError),
    Identity(IdentityError),
}

impl std::fmt::Display for CryptoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CryptoError::Store(e) => write!(f, "{e}"),
            CryptoError::MalformedIdentityKey => {
                write!(f, "the stored device identity key is not a P-256 scalar")
            }
            CryptoError::Key(e) => write!(f, "{e}"),
            CryptoError::Wire(e) => write!(f, "{e}"),
            CryptoError::Identity(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for CryptoError {}

impl From<SecretError> for CryptoError {
    fn from(e: SecretError) -> Self {
        CryptoError::Store(e)
    }
}

impl From<KeyError> for CryptoError {
    fn from(e: KeyError) -> Self {
        CryptoError::Key(e)
    }
}

impl From<WireError> for CryptoError {
    fn from(e: WireError) -> Self {
        CryptoError::Wire(e)
    }
}

impl From<IdentityError> for CryptoError {
    fn from(e: IdentityError) -> Self {
        CryptoError::Identity(e)
    }
}

pub struct DeviceIdentity {
    signing: SigningKey,
}

impl DeviceIdentity {
    /// Reads the key from the credential store, generating one on first run. The generated scalar
    /// is written before it is used, so a store that refuses the write leaves no key behind that
    /// a later run would fail to find.
    pub fn load_or_create(store: &dyn SecretStore) -> Result<DeviceIdentity, CryptoError> {
        if let Some(encoded) = store.get(SecretScope::App, NAME_DEVICE_IDENTITY)? {
            return Self::from_encoded_scalar(&encoded);
        }

        let secret = SecretKey::random(&mut OsRng);
        store.put(
            SecretScope::App,
            NAME_DEVICE_IDENTITY,
            &b64(&secret.to_bytes()),
        )?;
        Ok(DeviceIdentity {
            signing: SigningKey::from(&secret),
        })
    }

    fn from_encoded_scalar(encoded: &str) -> Result<DeviceIdentity, CryptoError> {
        let raw = unb64(encoded).map_err(|_| CryptoError::MalformedIdentityKey)?;
        if raw.len() != SCALAR_LEN {
            return Err(CryptoError::MalformedIdentityKey);
        }
        let secret = SecretKey::from_slice(&raw).map_err(|_| CryptoError::MalformedIdentityKey)?;
        Ok(DeviceIdentity {
            signing: SigningKey::from(&secret),
        })
    }

    /// The form a window's attach answer carries. JWK because the browser can import nothing else
    /// without an ASN.1 parser (see `keys.rs`).
    pub fn public_jwk(&self) -> PublicJwk {
        public_to_jwk(&p256::PublicKey::from(self.signing.verifying_key()))
    }

    pub fn verifying_key(&self) -> VerifyingKey {
        *self.signing.verifying_key()
    }

    /// The same key as a plain P-256 point, which is the form the fingerprint takes.
    pub fn public_key(&self) -> p256::PublicKey {
        p256::PublicKey::from(self.signing.verifying_key())
    }

    /// Needed by `frame::seal_command`, which signs and seals in one step.
    pub fn signing_key(&self) -> &SigningKey {
        &self.signing
    }

    pub fn sign_command(
        &self,
        binding: &CommandBinding,
        ciphertext: &[u8],
    ) -> Result<[u8; SIGNATURE_LEN], CryptoError> {
        Ok(sign_command(&self.signing, binding, ciphertext)?)
    }
}

/// How long a key fingerprint is on screen: the first 8 base64url characters of
/// `SHA-256(SEC1)`, i.e. 48 bits of the digest.
pub const FINGERPRINT_CHARS: usize = 8;

/// A short, stable name for one public key, for a screen to show.
///
/// Over the digest rather than over the key bytes, so two keys that share a coordinate prefix
/// do not share a fingerprint.
pub fn key_fingerprint(public: &p256::PublicKey) -> String {
    let digest = Sha256::digest(public_sec1(public));
    b64(&digest)[..FINGERPRINT_CHARS].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::secrets::{InMemorySecretStore, RefusingSecretStore};

    fn browser_key(fill: u8) -> p256::PublicKey {
        // Deterministic so a test can name "the same browser" twice without carrying the value.
        let scalar = [fill.max(1); 32];
        SecretKey::from_slice(&scalar).expect("valid scalar").public_key()
    }

    #[test]
    fn a_second_run_reuses_the_key_from_the_credential_store() {
        let store = InMemorySecretStore::new();

        let first = DeviceIdentity::load_or_create(&store).expect("create");
        let second = DeviceIdentity::load_or_create(&store).expect("reload");

        assert_eq!(
            first.public_jwk(),
            second.public_jwk(),
            "a restart must keep the identity, and with it the device id"
        );
        assert!(store
            .get(SecretScope::App, NAME_DEVICE_IDENTITY)
            .unwrap()
            .is_some());
    }

    #[test]
    fn two_installs_get_different_keys() {
        let a = DeviceIdentity::load_or_create(&InMemorySecretStore::new()).expect("a");
        let b = DeviceIdentity::load_or_create(&InMemorySecretStore::new()).expect("b");
        assert_ne!(a.public_jwk(), b.public_jwk());
    }

    #[test]
    fn without_a_protected_store_there_is_no_identity_at_all() {
        match DeviceIdentity::load_or_create(&RefusingSecretStore) {
            // `DeviceIdentity` has no `Debug` on purpose, so the result is matched, not unwrapped.
            Err(CryptoError::Store(_)) => {}
            Err(other) => panic!("expected a store refusal, got {other}"),
            Ok(_) => panic!("a refusing store must not yield an identity"),
        }
    }

    #[test]
    fn a_foreign_entry_is_reported_rather_than_replaced() {
        let store = InMemorySecretStore::new();
        store
            .put(SecretScope::App, NAME_DEVICE_IDENTITY, "not-a-key")
            .unwrap();

        assert!(matches!(
            DeviceIdentity::load_or_create(&store),
            Err(CryptoError::MalformedIdentityKey)
        ));
    }

    #[test]
    fn a_wrong_length_scalar_is_reported() {
        let store = InMemorySecretStore::new();
        store
            .put(SecretScope::App, NAME_DEVICE_IDENTITY, &b64(&[7u8; 31]))
            .unwrap();

        assert!(matches!(
            DeviceIdentity::load_or_create(&store),
            Err(CryptoError::MalformedIdentityKey)
        ));
    }

    #[test]
    fn a_fingerprint_is_eight_base64url_characters_of_the_keys_digest() {
        let a = key_fingerprint(&browser_key(7));
        assert_eq!(a.len(), FINGERPRINT_CHARS);
        assert!(a.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'), "{a}");
        assert_ne!(a, key_fingerprint(&browser_key(9)));
        assert_eq!(a, key_fingerprint(&browser_key(7)));
    }
}
