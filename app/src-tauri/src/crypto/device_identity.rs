// The app's long-term ECDSA P-256 identity key (RLY-2-1, decision D8).
//
// There is exactly one of these per installed app, not one per deployment server: "앱 공용: 기기
// 신원 키 1개". Each server enrols the same public key and hands back its own `deviceId`, so the
// key is what ties those registrations to one machine. It lives in the OS credential store under
// `SecretScope::App` / `device-identity`, the name `storage/secrets.rs` reserved for it.
//
// There is no file fallback. If the protected store cannot be reached the app has no identity and
// the relay feature stops (design §7.2: "보호된 키 저장소를 사용할 수 없으면 평문 비밀 저장으로
// 대체하지 않고 해당 기능을 중단한다"). Writing the key to disk would move it out of the OS's
// protection and make the whole enrollment chain worthless.

use p256::ecdsa::{SigningKey, VerifyingKey};
use p256::SecretKey;
use rand_core::OsRng;
use sha2::{Digest, Sha256};

use crate::crypto::identity::{sign_command, CommandBinding, IdentityError, SIGNATURE_LEN};
use crate::crypto::keys::{b64, public_sec1, public_to_jwk, unb64, KeyError, PublicJwk};
use crate::crypto::wire::{put_bytes, WireError, ENROLL_LABEL, PAIRPOLL_LABEL, SAS_LABEL};
use crate::storage::secrets::{SecretError, SecretScope, SecretStore, NAME_DEVICE_IDENTITY};

/// A P-256 private scalar is 32 bytes. Anything else in the credential store is a foreign value.
const SCALAR_LEN: usize = 32;

#[derive(Debug)]
pub enum CryptoError {
    /// The credential store itself refused. Never turns into a plaintext write.
    Store(SecretError),
    /// An entry exists under our name but is not a P-256 scalar. Reported rather than replaced:
    /// silently overwriting it would orphan every server registration made with the old key.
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

    /// The form the enrollment request carries. JWK because the browser can import nothing else
    /// without an ASN.1 parser (see `keys.rs`).
    pub fn public_jwk(&self) -> PublicJwk {
        public_to_jwk(&p256::PublicKey::from(self.signing.verifying_key()))
    }

    pub fn verifying_key(&self) -> VerifyingKey {
        *self.signing.verifying_key()
    }

    /// The same key as a plain P-256 point, which is the form the SAS and the fingerprint take.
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

    /// Proves to the server that the machine showing the confirmation code is the machine that
    /// owns this key, and that it saw this pairing, this browser key id **and this browser public
    /// key**. Checked server-side in RLY-2-3. All five values are bound, so a relay cannot lift the
    /// signature onto another pairing, another browser key or another deployment — and, since
    /// RLY-4-4, cannot keep the id while swapping the key underneath it.
    pub fn sign_enrollment(
        &self,
        deployment_origin: &str,
        pairing_id: &str,
        confirm_code: &str,
        browser_key_id: &str,
        browser_public: &p256::PublicKey,
    ) -> Result<[u8; SIGNATURE_LEN], CryptoError> {
        let payload = enrollment_payload(
            deployment_origin,
            pairing_id,
            confirm_code,
            browser_key_id,
            browser_public,
        )?;
        let signature: p256::ecdsa::Signature =
            ecdsa::signature::Signer::sign(&self.signing, &payload);
        Ok(signature.to_bytes().into())
    }

    /// Signs the collection credential for one pairing (RLY-4-11).
    ///
    /// Fresh per request — the timestamp is inside the payload — so replaying the proposal body
    /// collects nothing, and only the holder of the proposed private key can collect what a human
    /// approved for that key.
    pub fn sign_pairing_poll(
        &self,
        deployment_origin: &str,
        pairing_id: &str,
        device_key_id: &str,
        ts_ms: i64,
        method: &str,
        path: &str,
    ) -> Result<[u8; SIGNATURE_LEN], CryptoError> {
        let payload = pairpoll_payload(
            deployment_origin,
            pairing_id,
            device_key_id,
            ts_ms,
            method,
            path,
        )?;
        let signature: p256::ecdsa::Signature =
            ecdsa::signature::Signer::sign(&self.signing, &payload);
        Ok(signature.to_bytes().into())
    }

    /// This machine's key id, as the server files a proposal under (RLY-4-11).
    pub fn device_key_id(&self) -> String {
        device_key_id(&self.public_key())
    }

    /// The six digits this app is about to put on screen, for the browser's own key and this app's.
    pub fn sas_code(
        &self,
        deployment_id: &str,
        pairing_id: &str,
        browser_public: &p256::PublicKey,
    ) -> Result<String, WireError> {
        sas_code(
            deployment_id,
            pairing_id,
            browser_public,
            &p256::PublicKey::from(self.signing.verifying_key()),
        )
    }
}

/// `"SITKRELAY-ENROLL-v2" ‖ lp(deploymentOrigin) ‖ lp(pairingId) ‖ lp(confirmCode) ‖
/// lp(browserKeyId) ‖ lp(browserPub SEC1)`. Public so the server-side check and the tests build the
/// same bytes from the same code rather than from two readings of the spec.
///
/// `confirmCode` is the derived SAS of [`sas_code`] since RLY-4-4, not a number the server drew.
/// Keeping the field and adding the key is deliberate: the key is what makes the signature
/// unforgeable across a substitution, and the code is what the *user* compared, so the signature
/// covers both the fact and the check.
pub fn enrollment_payload(
    deployment_origin: &str,
    pairing_id: &str,
    confirm_code: &str,
    browser_key_id: &str,
    browser_public: &p256::PublicKey,
) -> Result<Vec<u8>, WireError> {
    let mut out = Vec::new();
    out.extend_from_slice(ENROLL_LABEL);
    put_bytes(&mut out, deployment_origin.as_bytes())?;
    put_bytes(&mut out, pairing_id.as_bytes())?;
    put_bytes(&mut out, confirm_code.as_bytes())?;
    put_bytes(&mut out, browser_key_id.as_bytes())?;
    put_bytes(&mut out, &public_sec1(browser_public))?;
    Ok(out)
}

/// How many decimal digits the short authentication string has. Six, because that is what a user
/// will actually read off one screen and compare with another.
pub const SAS_DIGITS: u32 = 6;

/// The short authentication string both ends derive and neither end is told (RLY-4-4, C3).
///
/// `SHA-256("SITKRELAY-SAS-v1" ‖ lp(deploymentId) ‖ lp(pairingId) ‖ lp(browserPub SEC1) ‖
/// lp(devicePub SEC1))`, then the first four bytes as a big-endian u32 modulo 10^6, zero padded.
///
/// Why derived rather than issued: until RLY-4-4 the code was six digits the deployment server drew
/// and handed to both ends, so a server that substituted the browser's public key could still show
/// the user two codes that matched (RLY-4-1 결함 3). Deriving it from **both** public keys and the
/// pairing means the number on the app's window is a function of the key the app is about to trust
/// and the number in the browser is a function of the key the browser actually holds: they agree
/// only if nothing was swapped. The deployment id is in there for the same reason it is in the
/// handshake transcript — one server's code must not be reusable on another (D8).
///
/// Truncation: taking 4 bytes mod 10^6 is biased by at most 2^32 mod 10^6 / 2^32 ≈ 2.3e-7 towards
/// the low codes. That is irrelevant here because the SAS is not a secret to guess — it is a value
/// both sides compute from the same inputs and the user compares. What an attacker would need is a
/// *second* browser key whose SAS collides with the displayed one, i.e. roughly 10^6 offline
/// P-256 keygens; that is the property the six digits actually buy, and it is why the pairing also
/// expires in five minutes and is consumed once.
pub fn sas_code(
    deployment_id: &str,
    pairing_id: &str,
    browser_public: &p256::PublicKey,
    device_public: &p256::PublicKey,
) -> Result<String, WireError> {
    let mut payload = Vec::new();
    payload.extend_from_slice(SAS_LABEL);
    put_bytes(&mut payload, deployment_id.as_bytes())?;
    put_bytes(&mut payload, pairing_id.as_bytes())?;
    put_bytes(&mut payload, &public_sec1(browser_public))?;
    put_bytes(&mut payload, &public_sec1(device_public))?;

    let digest = Sha256::digest(&payload);
    let head = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]);
    let modulus = 10u32.pow(SAS_DIGITS);
    Ok(format!(
        "{:0width$}",
        head % modulus,
        width = SAS_DIGITS as usize
    ))
}

/// How long a key fingerprint is on screen: the first 8 base64url characters of
/// `SHA-256(SEC1)`, i.e. 48 bits of the digest.
pub const FINGERPRINT_CHARS: usize = 8;

/// A short, stable name for one public key, for the line under the SAS on both screens.
///
/// The fingerprint is defence in depth on top of the SAS, not a replacement: the SAS already
/// depends on both keys, but a user who is shown a mismatch has no way to tell *which* key
/// differs, and "브라우저 키 지문이 브라우저 화면과 다르다" is something they can act on.
/// Over the digest rather than over the key bytes, so two keys that share a coordinate prefix
/// do not share a fingerprint.
pub fn key_fingerprint(public: &p256::PublicKey) -> String {
    let digest = Sha256::digest(public_sec1(public));
    b64(&digest)[..FINGERPRINT_CHARS].to_string()
}

/// The full name of one public key: `dk_` ‖ base64url(`SHA-256(SEC1)`) (RLY-4-11).
///
/// The identifier a proposal is filed under and the one the browser sends back to say *which*
/// proposal the human approved, so it is the whole digest rather than a truncation — a name two keys
/// could share would be a name the server has to guess between, and this flow refuses to guess.
/// [`key_fingerprint`] is its first [`FINGERPRINT_CHARS`] characters, which is what both screens
/// show, so the value the user compares and the value the protocol carries are one string in two
/// lengths.
pub fn device_key_id(public: &p256::PublicKey) -> String {
    format!("dk_{}", b64(&Sha256::digest(public_sec1(public))))
}

/// `PAIRPOLL_LABEL ‖ lp(deploymentOrigin) ‖ lp(pairingId) ‖ lp(deviceKeyId) ‖ lp(tsMs) ‖ lp(method)
/// ‖ lp(path)`. Public so the server builds the same bytes
/// (`relayDeviceService.pairingPollPayload`) rather than from a second reading of the spec.
///
/// No body hash: the route is a GET and carries none, and a field that is always `sha256("")` says
/// nothing. Everything else is here for the reason it is in [`devauth_payload`] — the origin keeps
/// a credential signed for one deployment from working on another, the timestamp keeps it from
/// working for long, the method and path keep it from being replayed as something else.
///
/// [`devauth_payload`]: crate::auth::lease::devauth_payload
pub fn pairpoll_payload(
    deployment_origin: &str,
    pairing_id: &str,
    device_key_id: &str,
    ts_ms: i64,
    method: &str,
    path: &str,
) -> Result<Vec<u8>, WireError> {
    let mut out = Vec::new();
    out.extend_from_slice(PAIRPOLL_LABEL);
    put_bytes(&mut out, deployment_origin.as_bytes())?;
    put_bytes(&mut out, pairing_id.as_bytes())?;
    put_bytes(&mut out, device_key_id.as_bytes())?;
    put_bytes(&mut out, ts_ms.to_string().as_bytes())?;
    put_bytes(&mut out, method.as_bytes())?;
    put_bytes(&mut out, path.as_bytes())?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::secrets::{InMemorySecretStore, RefusingSecretStore};
    use ecdsa::signature::Verifier;
    use p256::ecdsa::Signature;

    fn browser_key(fill: u8) -> p256::PublicKey {
        // Deterministic so a test can name "the same browser" twice without carrying the value.
        let scalar = [fill.max(1); 32];
        SecretKey::from_slice(&scalar).expect("valid scalar").public_key()
    }

    fn verify_enrollment(
        key: &VerifyingKey,
        deployment_origin: &str,
        pairing_id: &str,
        confirm_code: &str,
        browser_key_id: &str,
        browser_public: &p256::PublicKey,
        signature: &[u8; SIGNATURE_LEN],
    ) -> bool {
        let payload = enrollment_payload(
            deployment_origin,
            pairing_id,
            confirm_code,
            browser_key_id,
            browser_public,
        )
        .expect("payload fits");
        let sig = Signature::from_slice(signature).expect("64-byte r||s");
        key.verify(&payload, &sig).is_ok()
    }

    #[test]
    fn a_second_run_reuses_the_key_from_the_credential_store() {
        let store = InMemorySecretStore::new();

        let first = DeviceIdentity::load_or_create(&store).expect("create");
        let second = DeviceIdentity::load_or_create(&store).expect("reload");

        assert_eq!(
            first.public_jwk(),
            second.public_jwk(),
            "a restart must keep the identity every server already enrolled"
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
    fn the_enrollment_signature_binds_every_field() {
        let identity = DeviceIdentity::load_or_create(&InMemorySecretStore::new()).expect("create");
        let key = identity.verifying_key();
        let browser = browser_key(7);
        let signature = identity
            .sign_enrollment(
                "https://issue.example-a.test",
                "pair_1",
                "428913",
                "brw_1",
                &browser,
            )
            .expect("sign");

        assert!(verify_enrollment(
            &key,
            "https://issue.example-a.test",
            "pair_1",
            "428913",
            "brw_1",
            &browser,
            &signature
        ));

        assert!(
            !verify_enrollment(
                &key,
                "https://issue.example-a.test",
                "pair_1",
                "428914",
                "brw_1",
                &browser,
                &signature
            ),
            "a changed confirmation code must not verify"
        );
        assert!(!verify_enrollment(
            &key,
            "https://issue.example-b.test",
            "pair_1",
            "428913",
            "brw_1",
            &browser,
            &signature
        ));
        assert!(!verify_enrollment(
            &key,
            "https://issue.example-a.test",
            "pair_2",
            "428913",
            "brw_1",
            &browser,
            &signature
        ));
        assert!(!verify_enrollment(
            &key,
            "https://issue.example-a.test",
            "pair_1",
            "428913",
            "brw_2",
            &browser,
            &signature
        ));
        // RLY-4-4 / C3: the id stayed the same and only the key moved. This is the substitution v1
        // could not see.
        assert!(
            !verify_enrollment(
                &key,
                "https://issue.example-a.test",
                "pair_1",
                "428913",
                "brw_1",
                &browser_key(9),
                &signature
            ),
            "the browser public key is inside the payload, so swapping it must not verify"
        );
    }

    #[test]
    fn an_enrollment_signature_is_not_a_command_signature() {
        let identity = DeviceIdentity::load_or_create(&InMemorySecretStore::new()).expect("create");
        let binding = CommandBinding {
            deployment_id: "https://issue.example-a.test".into(),
            command_id: "cmd_1".into(),
            client_request_id: "req_1".into(),
            conversation_id: "conv_1".into(),
            target_device_id: "dev_1".into(),
            generation: 0,
            seq: 0,
            expires_at_ms: 0,
        };
        let command = identity.sign_command(&binding, b"ct").expect("sign");
        let enrollment = identity
            .sign_enrollment(
                "https://issue.example-a.test",
                "pair_1",
                "428913",
                "brw_1",
                &browser_key(7),
            )
            .expect("sign");

        assert_ne!(
            command, enrollment,
            "the two payload labels must keep the signatures apart"
        );
    }

    // ── The SAS (RLY-4-4, C3) ──────────────────────────────────────────────────────────────────

    #[test]
    fn the_sas_is_six_digits_and_depends_on_both_public_keys() {
        let identity = DeviceIdentity::load_or_create(&InMemorySecretStore::new()).expect("create");
        let other = DeviceIdentity::load_or_create(&InMemorySecretStore::new()).expect("create");
        let browser = browser_key(7);

        let code = identity
            .sas_code("https://issue.example-a.test", "pair_1", &browser)
            .expect("code");
        assert_eq!(code.len(), SAS_DIGITS as usize);
        assert!(code.chars().all(|c| c.is_ascii_digit()), "{code}");
        // Stable: the same four inputs give the same number on every run and on both ends.
        assert_eq!(
            code,
            identity
                .sas_code("https://issue.example-a.test", "pair_1", &browser)
                .expect("again")
        );

        // A server-substituted browser key changes the code the app displays, which is the
        // comparison the user would fail (design §7.2).
        assert_ne!(
            code,
            identity
                .sas_code("https://issue.example-a.test", "pair_1", &browser_key(9))
                .expect("code")
        );
        // So does another app answering with its own identity key.
        assert_ne!(
            code,
            other
                .sas_code("https://issue.example-a.test", "pair_1", &browser)
                .expect("code")
        );
        // And the two D8 fields are in there too.
        assert_ne!(
            code,
            identity
                .sas_code("https://issue.example-b.test", "pair_1", &browser)
                .expect("code")
        );
        assert_ne!(
            code,
            identity
                .sas_code("https://issue.example-a.test", "pair_2", &browser)
                .expect("code")
        );
    }

    #[test]
    fn the_sas_does_not_depend_on_the_order_the_keys_were_written_in() {
        // The two key slots are not interchangeable: browser then device, never the other way
        // round. If they were swappable, a machine could show a code derived from its own key in
        // the browser slot and match a browser that did the mirror image.
        let browser = browser_key(7);
        let device = browser_key(9);
        assert_ne!(
            sas_code("https://a.test", "pair_1", &browser, &device).expect("code"),
            sas_code("https://a.test", "pair_1", &device, &browser).expect("code")
        );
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
