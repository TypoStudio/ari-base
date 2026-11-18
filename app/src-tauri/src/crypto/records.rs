//! Record keys and per-recipient key envelopes (RLY-4-4, design §7.2 fourth paragraph, C4).
//!
//! > 통신용 세션 키와 보관 기록용 키는 분리한다. 서버에 보관하는 대화·첨부는 대화와 키 세대별 키로
//! > 암호화하고, 기록 열람을 승인한 각 브라우저의 검증된 키에만 키를 암호화하여 전달한다. …
//! > 앱은 키 전달·브라우저 승인 범위를 서명 등으로 인증하고 수신자가 검증한다.
//!
//! Three distinct things live here, and the reason they are separate is the reason the design asks
//! for record keys at all:
//!
//! 1. **The record key** — 32 random bytes per `(deployment, conversation, keyGeneration)`, made by
//!    the app and never derived from anything. Everything the app uploads for that conversation and
//!    generation is sealed under it. A session key would be the wrong tool: it lasts one handshake,
//!    both peers can recompute it from a transcript, and it dies when the socket does, whereas the
//!    server keeps records for as long as the user shares the conversation.
//!
//! 2. **The key envelope** — the record key wrapped for exactly one approved browser, with ECDH
//!    P-256 against a long-term **app agreement key** plus HKDF-SHA256 and AES-256-GCM, and the
//!    whole thing signed by the app's ECDSA identity key. The signature is what design §7.2's last
//!    clause asks for: the recipient checks who wrapped it, so a relay that invents an envelope
//!    gets nowhere even though it is the one delivering them.
//!
//! 3. **The generation** — revocation does not re-wrap anything. It stops producing envelopes for
//!    the revoked browser and moves the conversation to a new generation, so that everything written
//!    *after* the revocation is under a key the revoked browser never held. What it already
//!    downloaded is gone (design §7.2: "이미 내려받은 평문·과거 키는 원격으로 회수할 수 없다").
//!
//! ## Why the app needs a second long-term key
//!
//! The identity key is ECDSA and cannot do ECDH — the two are different algorithms over the same
//! curve, and using one key for both is the kind of cross-algorithm reuse that turns a signature
//! oracle into a decryption oracle. So there is a separate long-term P-256 **agreement** key under
//! `SecretScope::App` / `record-agreement`, in the same credential store and with the same rule:
//! no file fallback (design §7.2).
//!
//! ## Why the *browser* keeps a long-term agreement key, having just stopped keeping one
//!
//! RLY-4-1 결함 6 removed the browser's persisted *session* agreement key, because keeping it meant
//! a profile compromised later could recompute every past session key from the device's
//! in-the-clear ephemeral public keys. That argument is about traffic. It does not transfer to
//! records: a record at rest on the server must still be openable by this browser after a reload,
//! which is precisely what forward secrecy denies. So the browser holds one long-term,
//! non-extractable agreement key **for record keys only**, and the honest statement of the property
//! is: forward secrecy for the transport, none for at-rest record access, by design. The
//! distinction is written down in `docs/relay-crypto-decision.md` § 기록 키 (RLY-4-4).
//!
//! ## Nonces
//!
//! A sealed record's nonce is `u32(kind tag) ‖ u64(seq)`, next to the session's `u32(1|2) ‖ u64(seq)`
//! (`crypto/envelope.rs`). Tags 1 and 2 are the two session directions; this layer starts at 3
//! ([`RecordKind::nonce_tag`]).
//!
//! **Why it cannot collide with a session nonce: the key is different.** A record key is 32 bytes
//! from the OS CSPRNG; a session key is an HKDF output over a handshake transcript. There is no
//! input under which one produces the other, so even an identical `tag ‖ seq` under the two layers
//! is not a reuse — AES-GCM's requirement is per key, not per nonce value. The distinct tag is
//! defence in depth and a reading aid: somebody looking at a captured nonce can say which layer
//! produced it, and a future layer has an obviously-unused number to take.
//!
//! **Why it cannot collide within this layer**, which is the part that does need an invariant:
//!
//!  - Each *kind* has its own tag, so a snapshot and an event at the same `seq` are different
//!    nonces. Putting the kind only in the associated data would not have been enough — AAD does
//!    not separate nonces.
//!  - Within one kind, `seq` must never repeat under one record key. For [`RecordKind::Event`] that
//!    is free: `seq` is the event's own `inner.seq`, which is part of the `events` table's primary
//!    key, so two payloads at one `seq` cannot both be written. For [`RecordKind::Snapshot`] the
//!    caller must pass the highest event `seq` the snapshot covers, and only seal a snapshot when
//!    that number has moved — a snapshot with nothing new in it is not one worth uploading, so the
//!    rule costs nothing.
//!  - **Commands do not use the record key at all.** On the relayed path there is no ECDH session
//!    key, so RLY-4-5's commands need one derived from the record key —
//!    [`derive_command_keys`]. They are a separate pair of keys rather than a third tag, because a
//!    command travels in an ordinary §2.1 envelope whose nonce is already `u32(1|2) ‖ u64(seq)`:
//!    putting that counter and the records' counter under one key is exactly the two-independent-
//!    counters shape of RLY-4-1 결함 1. One HKDF expansion avoids it and leaves the envelope layout,
//!    the direction values and `protocolVersion` untouched.
//!
//! A rotation resets `seq` to nothing in particular and that is safe, because a rotation is a new
//! key.
//!
//! The envelope's nonce is **random**, not a counter. A wrap key is derived per
//! `(deployment, conversation, generation, browser, both agreement keys)` and exactly one record key
//! is ever sealed under it, so a counter would be a constant — and a constant nonce is an invariant
//! somebody has to keep true forever. Twelve random bytes need no invariant.

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::aead::consts::U12;
use aes_gcm::{Aes256Gcm, Nonce};
use hkdf::Hkdf;
use p256::ecdsa::{SigningKey, VerifyingKey};
use p256::{PublicKey, SecretKey};
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::crypto::keys::{b64, jwk_to_public, public_sec1, public_to_jwk, unb64, KeyError, PublicJwk};
use crate::crypto::session::{shared_secret, SessionKeys};
use crate::crypto::wire::{
    put_bytes, put_u32, put_u64, put_u8, WireError, KEY_INFO_BROWSER_TO_DEVICE,
    KEY_INFO_DEVICE_TO_BROWSER, RECORD_AAD_LABEL, RECORD_AGREEMENT_LABEL, RECORD_COMMAND_LABEL,
    RECORD_ENVELOPE_LABEL, RECORD_WRAP_LABEL,
};
use crate::crypto::PROTOCOL_VERSION;
use crate::storage::secrets::{SecretError, SecretScope, SecretStore, NAME_RECORD_AGREEMENT};

/// A record key is an AES-256 key: 32 bytes, nothing else.
pub const RECORD_KEY_LEN: usize = 32;

/// What a sealed record is. The value is in the associated data *and* it picks the nonce tag, which
/// is what keeps a snapshot and an event at the same `seq` from sharing a nonce.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RecordKind {
    /// One runtime event. `seq` is its `inner.seq`.
    Event,
    /// A conversation snapshot. `seq` is the highest event `seq` it covers; see the module note on
    /// why the caller must not re-seal a snapshot at a `seq` it has already used.
    Snapshot,
    /// RLY-4-6 — one chunk of one encrypted attachment. `seq` is the **chunk index**, which is what
    /// makes the nonce `u32(5) ‖ u64(chunkIndex)`.
    ///
    /// Never sealed through [`seal_record`]: an attachment chunk binds two more fields than a
    /// record header carries, so it goes through [`seal_attachment_chunk`] and its
    /// [`AttachmentChunkHeader`]. The variant is here rather than in `runtime::remote_attachments`
    /// because the tag has to be allocated where the other tags are — a number picked somewhere
    /// else is a number that collides with the next one picked here.
    Attachment,
}

impl RecordKind {
    /// The first four nonce bytes. 1 and 2 belong to the session directions
    /// (`crypto::session::Direction::tag`), so this layer starts at 3.
    pub fn nonce_tag(self) -> u32 {
        match self {
            RecordKind::Event => 3,
            RecordKind::Snapshot => 4,
            RecordKind::Attachment => 5,
        }
    }

    /// The spelling that goes into the associated data, and onto the wire.
    pub fn as_str(self) -> &'static str {
        match self {
            RecordKind::Event => "event",
            RecordKind::Snapshot => "snapshot",
            RecordKind::Attachment => "attachment",
        }
    }
}

pub const NONCE_LEN: usize = 12;
pub const TAG_LEN: usize = 16;
pub const SIGNATURE_LEN: usize = 64;

/// A P-256 private scalar. Anything else under our credential-store name is a foreign value.
const SCALAR_LEN: usize = 32;

#[derive(Debug)]
pub enum RecordError {
    /// The credential store refused. Never becomes a plaintext write (design §7.2).
    Store(SecretError),
    /// An entry exists under `record-agreement` but is not a P-256 scalar. Reported rather than
    /// replaced: overwriting it would strand every envelope already delivered under the old key.
    MalformedAgreementKey,
    Key(KeyError),
    Wire(WireError),
    /// The AEAD refused: a wrong key, a changed field in the associated data, an edited ciphertext.
    Seal,
    Open,
    /// The envelope's signature is absent, the wrong length, or not this app's.
    Signature,
    /// The record key inside an envelope was not 32 bytes.
    KeyLength,
    /// A browser offered an agreement key without a signature its identity key would make.
    AgreementClaim,
}

impl std::fmt::Display for RecordError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RecordError::Store(e) => write!(f, "{e}"),
            RecordError::MalformedAgreementKey => {
                write!(f, "the stored record agreement key is not a P-256 scalar")
            }
            RecordError::Key(e) => write!(f, "{e}"),
            RecordError::Wire(e) => write!(f, "{e}"),
            RecordError::Seal => write!(f, "record sealing failed"),
            RecordError::Open => write!(f, "record opening failed"),
            RecordError::Signature => write!(f, "the key envelope signature did not verify"),
            RecordError::KeyLength => write!(f, "a wrapped record key is not 32 bytes"),
            RecordError::AgreementClaim => {
                write!(f, "the browser did not sign the agreement key it offered")
            }
        }
    }
}

impl std::error::Error for RecordError {}

impl From<SecretError> for RecordError {
    fn from(e: SecretError) -> Self {
        RecordError::Store(e)
    }
}

impl From<KeyError> for RecordError {
    fn from(e: KeyError) -> Self {
        RecordError::Key(e)
    }
}

impl From<WireError> for RecordError {
    fn from(e: WireError) -> Self {
        RecordError::Wire(e)
    }
}

// ---------------------------------------------------------------------------
// The record key
// ---------------------------------------------------------------------------

/// One conversation's key for one generation. `Clone` but not `Debug`: printing it into a log is
/// the one mistake this type exists to make impossible (design §7.1 — "중계 요청·이벤트의 HTTP
/// 본문과 URL·분석·오류 로그에 평문 업무 데이터나 키를 넣지 않는다").
#[derive(Clone, PartialEq, Eq)]
pub struct RecordKey([u8; RECORD_KEY_LEN]);

impl RecordKey {
    /// A fresh key from the OS CSPRNG. Not derived from the conversation id or the generation on
    /// purpose: a derived key would mean one compromised root opens every conversation, and the
    /// generation rotation below would be a relabelling rather than a new secret.
    pub fn generate() -> RecordKey {
        let mut raw = [0u8; RECORD_KEY_LEN];
        OsRng.fill_bytes(&mut raw);
        RecordKey(raw)
    }

    pub fn from_bytes(raw: &[u8]) -> Result<RecordKey, RecordError> {
        if raw.len() != RECORD_KEY_LEN {
            return Err(RecordError::KeyLength);
        }
        let mut out = [0u8; RECORD_KEY_LEN];
        out.copy_from_slice(raw);
        Ok(RecordKey(out))
    }

    /// The raw bytes, for sealing into `record_keys.key_blob` and for wrapping into an envelope.
    /// Deliberately the only way out.
    pub fn as_bytes(&self) -> &[u8; RECORD_KEY_LEN] {
        &self.0
    }
}

/// Everything a sealed record is bound to. Mirrors `envelope::EnvelopeHeader`'s job for the wire.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RecordHeader {
    pub protocol_version: u8,
    /// Canonical origin of the deployment (D8). In the associated data, so a record uploaded to one
    /// server cannot be re-presented as another's even if the key leaked.
    pub deployment_id: String,
    pub conversation_id: String,
    pub key_generation: u32,
    /// The sequence number this record is at. See [`RecordKind`] for what it counts.
    pub seq: u64,
    /// Bound so a snapshot cannot be served back as the event at that seq, and so the two get
    /// different nonces.
    pub kind: RecordKind,
}

impl RecordHeader {
    pub fn aad(&self) -> Result<Vec<u8>, RecordError> {
        let mut out = Vec::new();
        out.extend_from_slice(RECORD_AAD_LABEL);
        put_u8(&mut out, self.protocol_version);
        put_bytes(&mut out, self.deployment_id.as_bytes())?;
        put_bytes(&mut out, self.conversation_id.as_bytes())?;
        put_u32(&mut out, self.key_generation);
        put_u64(&mut out, self.seq);
        put_bytes(&mut out, self.kind.as_str().as_bytes())?;
        Ok(out)
    }

    /// `u32(kind tag) ‖ u64(seq)`. See the module note on why this cannot collide with a session
    /// nonce, nor with another kind at the same `seq`.
    pub fn nonce(&self) -> [u8; NONCE_LEN] {
        let mut out = [0u8; NONCE_LEN];
        out[..4].copy_from_slice(&self.kind.nonce_tag().to_be_bytes());
        out[4..].copy_from_slice(&self.seq.to_be_bytes());
        out
    }
}

/// The pair of AEAD keys a relayed **command** travels under, derived from the conversation's record
/// key (RLY-4-4, for RLY-4-5).
///
/// The output is a [`SessionKeys`], so a relayed command frame goes through exactly the same
/// `crypto::frame::verify_and_open` as a loopback one — including the receiver-pins-the-direction
/// check that closed RLY-4-1 결함 1 — and the browser side goes through the same
/// `crypto/envelope.ts`. Nothing about the envelope layout, the direction values or
/// `protocolVersion` changes; only where the 32 bytes came from.
///
/// Salted with the deployment, the conversation and the generation, so:
///
///  - a command sealed for one conversation cannot be replayed into another, nor from one server's
///    relay into another's (D8);
///  - the keys **rotate with the generation**, which means a revoked browser loses the ability to
///    *send* as well as to read. That falls out of the derivation rather than needing its own rule,
///    and it is the stronger reading of design §7.2's "해당 키의 새 연결과 명령을 거부한다".
pub fn derive_command_keys(
    record_key: &RecordKey,
    deployment_id: &str,
    conversation_id: &str,
    key_generation: u32,
) -> Result<SessionKeys, RecordError> {
    let mut transcript = Vec::new();
    transcript.extend_from_slice(RECORD_COMMAND_LABEL);
    put_bytes(&mut transcript, deployment_id.as_bytes())?;
    put_bytes(&mut transcript, conversation_id.as_bytes())?;
    put_u32(&mut transcript, key_generation);
    let salt: [u8; 32] = Sha256::digest(&transcript).into();

    let hk = Hkdf::<Sha256>::new(Some(&salt), record_key.as_bytes());
    let mut device_to_browser = [0u8; 32];
    let mut browser_to_device = [0u8; 32];
    hk.expand(KEY_INFO_DEVICE_TO_BROWSER, &mut device_to_browser)
        .map_err(|_| RecordError::Seal)?;
    hk.expand(KEY_INFO_BROWSER_TO_DEVICE, &mut browser_to_device)
        .map_err(|_| RecordError::Seal)?;
    Ok(SessionKeys {
        device_to_browser,
        browser_to_device,
    })
}

pub fn seal_record(
    key: &RecordKey,
    header: &RecordHeader,
    plaintext: &[u8],
) -> Result<Vec<u8>, RecordError> {
    let aad = header.aad()?;
    let cipher = Aes256Gcm::new_from_slice(key.as_bytes()).map_err(|_| RecordError::Seal)?;
    cipher
        .encrypt(
            &Nonce::<U12>::from(header.nonce()),
            Payload {
                msg: plaintext,
                aad: &aad,
            },
        )
        .map_err(|_| RecordError::Seal)
}

pub fn open_record(
    key: &RecordKey,
    header: &RecordHeader,
    ciphertext: &[u8],
) -> Result<Vec<u8>, RecordError> {
    if ciphertext.len() < TAG_LEN {
        return Err(RecordError::Open);
    }
    let aad = header.aad()?;
    let cipher = Aes256Gcm::new_from_slice(key.as_bytes()).map_err(|_| RecordError::Open)?;
    cipher
        .decrypt(
            &Nonce::<U12>::from(header.nonce()),
            Payload {
                msg: ciphertext,
                aad: &aad,
            },
        )
        .map_err(|_| RecordError::Open)
}

// ---------------------------------------------------------------------------
// Attachment chunks (RLY-4-6)
// ---------------------------------------------------------------------------

/// Everything one sealed attachment chunk is bound to.
///
/// A record header plus the two fields that make a chunk a chunk, and both are load-bearing rather
/// than descriptive:
///
///  - **`attachment_id`** stops a chunk of one file being served back as the same-numbered chunk of
///    another. Two files in one conversation are two streams of chunk indices under *one* record
///    key; without the id in the associated data, chunk 3 of A and chunk 3 of B are interchangeable
///    to the AEAD, and a relay could splice one into the other.
///  - **`chunk_index`** is in the associated data *and* in the nonce. The nonce is what keeps two
///    chunks from sharing one, and the associated data is what keeps a reordering from opening — the
///    two are not redundant, because AAD does not separate nonces and a nonce is not authenticated
///    on its own.
///
/// Chunk 0 is the sealed **manifest** (`{name, mime, size, sha256, chunkCount}`) and chunks 1..n are
/// the file's bytes. That is why the name never reaches the server: it is plaintext inside chunk 0,
/// and chunk 0 is ciphertext by the time anything leaves the machine (design §7.1).
///
/// The nonce reuse question has the same three-step answer as the module note's, with one addition:
/// within an attachment, `chunk_index` does not repeat because it is a position in a file, and
/// across attachments the id is in the AAD while the *nonce* would still repeat — which is fine and
/// worth being explicit about, because **the id does not separate nonces, the caller does**: one
/// attachment is sealed once, under one generation, and a re-upload of the same bytes must go
/// through a new generation or a new attachment id. `remote_attachments::share_attachment` mints a
/// fresh id for every upload, which is what makes that true rather than hoped for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachmentChunkHeader {
    /// `kind` is fixed at [`RecordKind::Attachment`] and `seq` at the chunk index; building it
    /// through [`AttachmentChunkHeader::new`] is what keeps those two in step.
    pub record: RecordHeader,
    pub attachment_id: String,
    pub chunk_index: u32,
}

impl AttachmentChunkHeader {
    pub fn new(
        protocol_version: u8,
        deployment_id: &str,
        conversation_id: &str,
        key_generation: u32,
        attachment_id: &str,
        chunk_index: u32,
    ) -> AttachmentChunkHeader {
        AttachmentChunkHeader {
            record: RecordHeader {
                protocol_version,
                deployment_id: deployment_id.to_string(),
                conversation_id: conversation_id.to_string(),
                key_generation,
                // The chunk index *is* the seq, which is what makes the nonce `u32(5) ‖ u64(index)`.
                seq: u64::from(chunk_index),
                kind: RecordKind::Attachment,
            },
            attachment_id: attachment_id.to_string(),
            chunk_index,
        }
    }

    /// The record associated data, then `lp(attachmentId) ‖ u32(chunkIndex)`.
    ///
    /// Appended rather than woven in, so the first half is byte-identical to what an event or a
    /// snapshot binds and a reader can compare the two layouts directly.
    pub fn aad(&self) -> Result<Vec<u8>, RecordError> {
        let mut out = self.record.aad()?;
        put_bytes(&mut out, self.attachment_id.as_bytes())?;
        put_u32(&mut out, self.chunk_index);
        Ok(out)
    }

    /// `u32(5) ‖ u64(chunkIndex)`.
    pub fn nonce(&self) -> [u8; NONCE_LEN] {
        self.record.nonce()
    }
}

pub fn seal_attachment_chunk(
    key: &RecordKey,
    header: &AttachmentChunkHeader,
    plaintext: &[u8],
) -> Result<Vec<u8>, RecordError> {
    let aad = header.aad()?;
    let cipher = Aes256Gcm::new_from_slice(key.as_bytes()).map_err(|_| RecordError::Seal)?;
    cipher
        .encrypt(
            &Nonce::<U12>::from(header.nonce()),
            Payload {
                msg: plaintext,
                aad: &aad,
            },
        )
        .map_err(|_| RecordError::Seal)
}

pub fn open_attachment_chunk(
    key: &RecordKey,
    header: &AttachmentChunkHeader,
    ciphertext: &[u8],
) -> Result<Vec<u8>, RecordError> {
    if ciphertext.len() < TAG_LEN {
        return Err(RecordError::Open);
    }
    let aad = header.aad()?;
    let cipher = Aes256Gcm::new_from_slice(key.as_bytes()).map_err(|_| RecordError::Open)?;
    cipher
        .decrypt(
            &Nonce::<U12>::from(header.nonce()),
            Payload {
                msg: ciphertext,
                aad: &aad,
            },
        )
        .map_err(|_| RecordError::Open)
}

// ---------------------------------------------------------------------------
// The app's long-term agreement key
// ---------------------------------------------------------------------------

/// The P-256 ECDH key the app wraps record keys with. One per install, like the identity key, and
/// in the same credential store under its own name.
pub struct AppAgreementKey {
    secret: SecretKey,
}

impl AppAgreementKey {
    /// Reads the key, generating one on first use. Written before it is used, so a store that
    /// refuses the write leaves nothing behind for a later run to half-find.
    pub fn load_or_create(store: &dyn SecretStore) -> Result<AppAgreementKey, RecordError> {
        if let Some(encoded) = store.get(SecretScope::App, NAME_RECORD_AGREEMENT)? {
            let raw = unb64(&encoded).map_err(|_| RecordError::MalformedAgreementKey)?;
            if raw.len() != SCALAR_LEN {
                return Err(RecordError::MalformedAgreementKey);
            }
            let secret =
                SecretKey::from_slice(&raw).map_err(|_| RecordError::MalformedAgreementKey)?;
            return Ok(AppAgreementKey { secret });
        }

        let secret = SecretKey::random(&mut OsRng);
        store.put(
            SecretScope::App,
            NAME_RECORD_AGREEMENT,
            &b64(&secret.to_bytes()),
        )?;
        Ok(AppAgreementKey { secret })
    }

    pub fn public(&self) -> PublicKey {
        self.secret.public_key()
    }

    pub fn public_jwk(&self) -> PublicJwk {
        public_to_jwk(&self.secret.public_key())
    }

    fn secret(&self) -> &SecretKey {
        &self.secret
    }
}

// ---------------------------------------------------------------------------
// The browser's claim to an agreement key
// ---------------------------------------------------------------------------

/// `"SITKRELAY-RECAGREE-v1" ‖ lp(deploymentId) ‖ lp(browserKeyId) ‖ lp(browserAgreePub SEC1)`.
pub fn agreement_claim_payload(
    deployment_id: &str,
    browser_key_id: &str,
    browser_agreement_public: &PublicKey,
) -> Result<Vec<u8>, RecordError> {
    let mut out = Vec::new();
    out.extend_from_slice(RECORD_AGREEMENT_LABEL);
    put_bytes(&mut out, deployment_id.as_bytes())?;
    put_bytes(&mut out, browser_key_id.as_bytes())?;
    put_bytes(&mut out, &public_sec1(browser_agreement_public))?;
    Ok(out)
}

/// Checks that the browser whose identity key this app approved is the one that offered this
/// agreement key.
///
/// The agreement key reaches the app through the deployment server, so it arrives from a party the
/// design explicitly does not trust with keys ("서버가 보내 준 공개 키만으로 새 상대를 자동 신뢰하지
/// 않는다"). The browser's own signature over it closes that: the identity key was approved
/// out of band during pairing, under a SAS the user compared, so a key it signed for is a key the
/// approved browser chose.
pub fn verify_agreement_claim(
    browser_identity: &VerifyingKey,
    deployment_id: &str,
    browser_key_id: &str,
    browser_agreement_public: &PublicKey,
    signature: &[u8],
) -> Result<(), RecordError> {
    if signature.len() != SIGNATURE_LEN {
        return Err(RecordError::AgreementClaim);
    }
    let payload = agreement_claim_payload(deployment_id, browser_key_id, browser_agreement_public)?;
    let parsed = p256::ecdsa::Signature::from_slice(signature)
        .map_err(|_| RecordError::AgreementClaim)?;
    ecdsa::signature::Verifier::verify(browser_identity, &payload, &parsed)
        .map_err(|_| RecordError::AgreementClaim)
}

// ---------------------------------------------------------------------------
// The key envelope
// ---------------------------------------------------------------------------

/// One record key, wrapped for one browser and signed by the app.
///
/// `deploymentId` is **not** on the wire: it is bound into the associated data and the signature,
/// and each end supplies its own (the app knows which server it is posting to; the browser knows
/// its own origin). A field the receiver takes from the sender is a field the sender chooses, and
/// D8's whole point is that the deployment is not the relay's to choose.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct KeyEnvelope {
    pub protocol_version: u8,
    pub conversation_id: String,
    pub key_generation: u32,
    /// Which browser this envelope is for. Carried so the server can hand each browser its own, and
    /// re-checked by the recipient against the key id it holds.
    pub browser_key_id: String,
    pub app_agreement_public_key: PublicJwk,
    pub browser_agreement_public_key: PublicJwk,
    /// base64url, 12 bytes.
    pub nonce: String,
    /// base64url of `wrapped record key ‖ 16-byte tag`, i.e. 48 bytes.
    pub ciphertext: String,
    /// base64url of the app identity key's 64-byte `r ‖ s` over [`envelope_signing_payload`].
    pub signature: String,
}

/// What both the AEAD and the signature bind. The two agreement public keys are in here so that a
/// relay cannot re-point an envelope at a different recipient key and have the wrap key still be
/// the one that was derived.
fn envelope_aad(
    deployment_id: &str,
    conversation_id: &str,
    key_generation: u32,
    browser_key_id: &str,
    app_agreement_public: &PublicKey,
    browser_agreement_public: &PublicKey,
) -> Result<Vec<u8>, RecordError> {
    let mut out = Vec::new();
    out.extend_from_slice(RECORD_ENVELOPE_LABEL);
    put_u8(&mut out, PROTOCOL_VERSION);
    put_bytes(&mut out, deployment_id.as_bytes())?;
    put_bytes(&mut out, conversation_id.as_bytes())?;
    put_u32(&mut out, key_generation);
    put_bytes(&mut out, browser_key_id.as_bytes())?;
    put_bytes(&mut out, &public_sec1(app_agreement_public))?;
    put_bytes(&mut out, &public_sec1(browser_agreement_public))?;
    Ok(out)
}

/// The associated data followed by `lp(nonce) ‖ lp(ciphertext)`.
///
/// The signature covers the ciphertext rather than the record key, for the same reason
/// `identity::signing_payload` covers the ciphertext of a command: the recipient checks it *before*
/// unwrapping, so a forged envelope is refused without the wrap key ever being derived.
fn envelope_signing_payload(aad: &[u8], nonce: &[u8], ciphertext: &[u8]) -> Result<Vec<u8>, RecordError> {
    let mut out = Vec::from(aad);
    put_bytes(&mut out, nonce)?;
    put_bytes(&mut out, ciphertext)?;
    Ok(out)
}

/// HKDF over the ECDH secret, salted with everything the envelope is for.
///
/// The salt is the same shape as the handshake's (`session::HandshakeContext::salt`): a SHA-256 of a
/// length-prefixed transcript. One wrap key per `(deployment, conversation, generation, browser,
/// both agreement keys)`, so the same two long-term keys never produce the same AES key twice for
/// two different record keys.
fn wrap_key(
    ikm: &[u8; 32],
    deployment_id: &str,
    conversation_id: &str,
    key_generation: u32,
    browser_key_id: &str,
    app_agreement_public: &PublicKey,
    browser_agreement_public: &PublicKey,
) -> Result<[u8; 32], RecordError> {
    let mut transcript = Vec::new();
    transcript.extend_from_slice(RECORD_WRAP_LABEL);
    put_bytes(&mut transcript, deployment_id.as_bytes())?;
    put_bytes(&mut transcript, conversation_id.as_bytes())?;
    put_u32(&mut transcript, key_generation);
    put_bytes(&mut transcript, browser_key_id.as_bytes())?;
    put_bytes(&mut transcript, &public_sec1(app_agreement_public))?;
    put_bytes(&mut transcript, &public_sec1(browser_agreement_public))?;
    let salt: [u8; 32] = Sha256::digest(&transcript).into();

    let hk = Hkdf::<Sha256>::new(Some(&salt), ikm);
    let mut out = [0u8; 32];
    hk.expand(RECORD_WRAP_LABEL, &mut out)
        .map_err(|_| RecordError::Seal)?;
    Ok(out)
}

/// Wraps one record key for one approved browser and signs the result.
///
/// The caller has already checked two things this function cannot: that the browser is approved,
/// and that `browser_agreement_public` is one the browser signed for
/// ([`verify_agreement_claim`]). Wrapping for an unverified key would hand the record key to
/// whoever the server nominated.
pub fn wrap_record_key(
    agreement: &AppAgreementKey,
    identity: &SigningKey,
    deployment_id: &str,
    conversation_id: &str,
    key_generation: u32,
    browser_key_id: &str,
    browser_agreement_public: &PublicKey,
    record_key: &RecordKey,
) -> Result<KeyEnvelope, RecordError> {
    let mut nonce = [0u8; NONCE_LEN];
    OsRng.fill_bytes(&mut nonce);
    wrap_with_nonce(
        agreement,
        identity,
        deployment_id,
        conversation_id,
        key_generation,
        browser_key_id,
        browser_agreement_public,
        record_key,
        nonce,
    )
}

/// [`wrap_record_key`] with the nonce supplied, so a fixture is byte-identical between runs.
///
/// `test-support` only, and it is not a loosening: the wrap key is derived per `(deployment,
/// conversation, generation, browser, both agreement keys)` and exactly one record key is ever sealed
/// under it, so even a constant nonce would be safe here. Production still draws a fresh one, because
/// "exactly one" is an invariant somebody has to keep true forever and twelve random bytes need no
/// invariant — see the module note.
#[cfg(any(test, feature = "test-support"))]
#[allow(clippy::too_many_arguments)]
pub fn wrap_record_key_with_nonce(
    agreement: &AppAgreementKey,
    identity: &SigningKey,
    deployment_id: &str,
    conversation_id: &str,
    key_generation: u32,
    browser_key_id: &str,
    browser_agreement_public: &PublicKey,
    record_key: &RecordKey,
    nonce: [u8; NONCE_LEN],
) -> Result<KeyEnvelope, RecordError> {
    wrap_with_nonce(
        agreement,
        identity,
        deployment_id,
        conversation_id,
        key_generation,
        browser_key_id,
        browser_agreement_public,
        record_key,
        nonce,
    )
}

#[allow(clippy::too_many_arguments)]
fn wrap_with_nonce(
    agreement: &AppAgreementKey,
    identity: &SigningKey,
    deployment_id: &str,
    conversation_id: &str,
    key_generation: u32,
    browser_key_id: &str,
    browser_agreement_public: &PublicKey,
    record_key: &RecordKey,
    nonce: [u8; NONCE_LEN],
) -> Result<KeyEnvelope, RecordError> {
    let app_public = agreement.public();
    let aad = envelope_aad(
        deployment_id,
        conversation_id,
        key_generation,
        browser_key_id,
        &app_public,
        browser_agreement_public,
    )?;

    let ikm = shared_secret(agreement.secret(), browser_agreement_public);
    let key = wrap_key(
        &ikm,
        deployment_id,
        conversation_id,
        key_generation,
        browser_key_id,
        &app_public,
        browser_agreement_public,
    )?;

    let cipher = Aes256Gcm::new_from_slice(&key).map_err(|_| RecordError::Seal)?;
    let ciphertext = cipher
        .encrypt(
            &Nonce::<U12>::from(nonce),
            Payload {
                msg: record_key.as_bytes(),
                aad: &aad,
            },
        )
        .map_err(|_| RecordError::Seal)?;

    let payload = envelope_signing_payload(&aad, &nonce, &ciphertext)?;
    let signature: p256::ecdsa::Signature = ecdsa::signature::Signer::sign(identity, &payload);
    let signature: [u8; SIGNATURE_LEN] = signature.to_bytes().into();

    Ok(KeyEnvelope {
        protocol_version: PROTOCOL_VERSION,
        conversation_id: conversation_id.to_string(),
        key_generation,
        browser_key_id: browser_key_id.to_string(),
        app_agreement_public_key: public_to_jwk(&app_public),
        browser_agreement_public_key: public_to_jwk(browser_agreement_public),
        nonce: b64(&nonce),
        ciphertext: b64(&ciphertext),
        signature: b64(&signature),
    })
}

/// Opens an envelope with the recipient's agreement secret, after checking the app's signature.
///
/// The Rust half of what `web/src/agent/relay/crypto/records.ts` does in a browser. It is here so
/// that the fixtures under `desktop/protocol/fixtures/records/` are produced and checked by the same
/// code, and so `tests/security_remote.rs` (RLY-4-8) can assert a revoked browser's failure without
/// standing up a browser.
///
/// Order: version, recipient, signature, then the AEAD — the same "verify before decrypt" order
/// `frame::verify_and_open` uses, and for the same reason.
pub fn unwrap_record_key(
    recipient_secret: &SecretKey,
    app_identity: &VerifyingKey,
    deployment_id: &str,
    browser_key_id: &str,
    envelope: &KeyEnvelope,
) -> Result<RecordKey, RecordError> {
    if envelope.protocol_version != PROTOCOL_VERSION {
        return Err(RecordError::Open);
    }
    if envelope.browser_key_id != browser_key_id {
        return Err(RecordError::Open);
    }

    let app_public = jwk_to_public(&envelope.app_agreement_public_key)?;
    let browser_public = jwk_to_public(&envelope.browser_agreement_public_key)?;
    // The recipient's own key is the one that must be named, not merely a key that happens to be on
    // the curve: an envelope addressed to another browser's agreement key must not be attempted.
    if public_sec1(&browser_public) != public_sec1(&recipient_secret.public_key()) {
        return Err(RecordError::Open);
    }

    let aad = envelope_aad(
        deployment_id,
        &envelope.conversation_id,
        envelope.key_generation,
        browser_key_id,
        &app_public,
        &browser_public,
    )?;
    let nonce = unb64(&envelope.nonce)?;
    let ciphertext = unb64(&envelope.ciphertext)?;
    if nonce.len() != NONCE_LEN {
        return Err(RecordError::Open);
    }

    let raw_signature = unb64(&envelope.signature)?;
    if raw_signature.len() != SIGNATURE_LEN {
        return Err(RecordError::Signature);
    }
    let payload = envelope_signing_payload(&aad, &nonce, &ciphertext)?;
    let parsed =
        p256::ecdsa::Signature::from_slice(&raw_signature).map_err(|_| RecordError::Signature)?;
    ecdsa::signature::Verifier::verify(app_identity, &payload, &parsed)
        .map_err(|_| RecordError::Signature)?;

    let ikm = shared_secret(recipient_secret, &app_public);
    let key = wrap_key(
        &ikm,
        deployment_id,
        &envelope.conversation_id,
        envelope.key_generation,
        browser_key_id,
        &app_public,
        &browser_public,
    )?;
    let cipher = Aes256Gcm::new_from_slice(&key).map_err(|_| RecordError::Open)?;
    let opened = cipher
        .decrypt(
            &Nonce::<U12>::from(<[u8; NONCE_LEN]>::try_from(&nonce[..]).expect("checked length")),
            Payload {
                msg: &ciphertext,
                aad: &aad,
            },
        )
        .map_err(|_| RecordError::Open)?;
    RecordKey::from_bytes(&opened)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::envelope::{self, EnvelopeHeader};
    use crate::crypto::session::Direction;
    use crate::storage::secrets::{InMemorySecretStore, RefusingSecretStore};

    const DEPLOYMENT_A: &str = "https://issue.example-a.test";
    const DEPLOYMENT_B: &str = "https://issue.example-b.test";
    const BROWSER: &str = "brw_19CAqY3_VUp3r-nz-R9mxA";

    fn header(seq: u64) -> RecordHeader {
        RecordHeader {
            protocol_version: PROTOCOL_VERSION,
            deployment_id: DEPLOYMENT_A.into(),
            conversation_id: "conv_1".into(),
            key_generation: 0,
            seq,
            kind: RecordKind::Event,
        }
    }

    fn identity() -> SigningKey {
        SigningKey::from(&SecretKey::random(&mut OsRng))
    }

    // ── The record key and its sealing ─────────────────────────────────────────────────────────

    #[test]
    fn two_record_keys_are_different_and_neither_is_derived_from_the_conversation() {
        let a = RecordKey::generate();
        let b = RecordKey::generate();
        assert_ne!(a.as_bytes(), b.as_bytes());
        assert_eq!(a.as_bytes().len(), RECORD_KEY_LEN);
    }

    #[test]
    fn a_record_round_trips_and_every_bound_field_is_load_bearing() {
        let key = RecordKey::generate();
        let sealed = seal_record(&key, &header(7), b"turn output").expect("seal");
        assert_eq!(
            open_record(&key, &header(7), &sealed).expect("open"),
            b"turn output"
        );

        // Each field of the header, moved one at a time.
        for changed in [
            RecordHeader {
                conversation_id: "conv_2".into(),
                ..header(7)
            },
            RecordHeader {
                deployment_id: DEPLOYMENT_B.into(),
                ..header(7)
            },
            RecordHeader {
                key_generation: 1,
                ..header(7)
            },
            RecordHeader {
                kind: RecordKind::Snapshot,
                ..header(7)
            },
            header(8),
        ] {
            assert!(
                matches!(open_record(&key, &changed, &sealed), Err(RecordError::Open)),
                "a record opened under a changed header: {changed:?}"
            );
        }

        // Another generation's key is another key.
        assert!(matches!(
            open_record(&RecordKey::generate(), &header(7), &sealed),
            Err(RecordError::Open)
        ));
        // A truncated blob is refused rather than panicking.
        assert!(matches!(
            open_record(&key, &header(7), &sealed[..4]),
            Err(RecordError::Open)
        ));
    }

    #[test]
    fn every_kind_has_its_own_nonce_tag_and_none_is_a_session_direction() {
        let event = header(7).nonce();
        let snapshot = RecordHeader {
            kind: RecordKind::Snapshot,
            ..header(7)
        }
        .nonce();
        let attachment = AttachmentChunkHeader::new(
            PROTOCOL_VERSION, DEPLOYMENT_A, "conv_1", 0, "att_1", 7,
        )
        .nonce();
        assert_eq!(&event[..4], &3u32.to_be_bytes());
        assert_eq!(&snapshot[..4], &4u32.to_be_bytes());
        assert_eq!(&attachment[..4], &5u32.to_be_bytes());
        // The same seq, three kinds, three nonces. The AAD alone would not have bought this.
        assert_ne!(event, snapshot);
        assert_ne!(event, attachment);
        assert_ne!(snapshot, attachment);

        let record = event;
        for direction in [Direction::DeviceToBrowser, Direction::BrowserToDevice] {
            let session = EnvelopeHeader {
                protocol_version: PROTOCOL_VERSION,
                deployment_id: DEPLOYMENT_A.into(),
                key_generation: 0,
                sender_id: "dev_1".into(),
                target_id: BROWSER.into(),
                conversation_id: "conv_1".into(),
                seq: 7,
                expires_at_ms: 0,
                direction,
            };
            assert_ne!(session.nonce(), record, "{direction:?} collided with a record nonce");
            assert_ne!(
                session.nonce(),
                attachment,
                "{direction:?} collided with an attachment chunk nonce"
            );
        }
    }

    #[test]
    fn a_record_sealed_with_a_record_key_does_not_open_as_a_session_envelope() {
        // The point of separating the two key kinds: the same 32 bytes used as a session key do not
        // open a record, because the associated data and the nonce come from different layouts.
        let key = RecordKey::generate();
        let sealed = seal_record(&key, &header(7), b"turn output").expect("seal");

        let session = EnvelopeHeader {
            protocol_version: PROTOCOL_VERSION,
            deployment_id: DEPLOYMENT_A.into(),
            key_generation: 0,
            sender_id: "dev_1".into(),
            target_id: BROWSER.into(),
            conversation_id: "conv_1".into(),
            seq: 7,
            expires_at_ms: 0,
            direction: Direction::DeviceToBrowser,
        };
        assert!(envelope::open(key.as_bytes(), &session, &sealed).is_err());
    }

    // ── The derived command keys (for RLY-4-5's relayed path) ──────────────────────────────────

    #[test]
    fn the_command_keys_are_not_the_record_key_and_not_each_other() {
        let record = RecordKey::generate();
        let keys = derive_command_keys(&record, DEPLOYMENT_A, "conv_1", 0).expect("derive");

        assert_ne!(&keys.device_to_browser, record.as_bytes());
        assert_ne!(&keys.browser_to_device, record.as_bytes());
        assert_ne!(keys.device_to_browser, keys.browser_to_device);
        // Deterministic: both ends derive the same pair from the same record key.
        assert_eq!(
            keys,
            derive_command_keys(&record, DEPLOYMENT_A, "conv_1", 0).expect("again")
        );
    }

    #[test]
    fn command_keys_are_bound_to_the_server_the_conversation_and_the_generation() {
        let record = RecordKey::generate();
        let base = derive_command_keys(&record, DEPLOYMENT_A, "conv_1", 0).expect("derive");
        for other in [
            derive_command_keys(&record, DEPLOYMENT_B, "conv_1", 0),
            derive_command_keys(&record, DEPLOYMENT_A, "conv_2", 0),
            // The rotation property: a new generation is a new record key *and* a new command key,
            // so a revoked browser loses sending as well as reading.
            derive_command_keys(&record, DEPLOYMENT_A, "conv_1", 1),
            derive_command_keys(&RecordKey::generate(), DEPLOYMENT_A, "conv_1", 0),
        ] {
            assert_ne!(base, other.expect("derive"));
        }
    }

    #[test]
    fn a_command_sealed_with_a_command_key_is_not_openable_with_the_record_key() {
        // The whole point of deriving instead of adding a third nonce tag: the two layers are
        // different keys, so neither side's counter can land on the other's nonce.
        let record = RecordKey::generate();
        let keys = derive_command_keys(&record, DEPLOYMENT_A, "conv_1", 0).expect("derive");
        let session = EnvelopeHeader {
            protocol_version: PROTOCOL_VERSION,
            deployment_id: DEPLOYMENT_A.into(),
            key_generation: 0,
            sender_id: BROWSER.into(),
            target_id: "dev_1".into(),
            conversation_id: "conv_1".into(),
            seq: 7,
            expires_at_ms: 0,
            direction: Direction::BrowserToDevice,
        };

        let sealed = envelope::seal(&keys.browser_to_device, &session, b"command").expect("seal");
        assert_eq!(
            envelope::open(&keys.browser_to_device, &session, &sealed).expect("open"),
            b"command"
        );
        assert!(envelope::open(record.as_bytes(), &session, &sealed).is_err());
        // And the record key's own records do not open with a command key.
        let as_record = seal_record(&record, &header(7), b"event").expect("seal");
        assert!(open_record(
            &RecordKey::from_bytes(&keys.browser_to_device).expect("32 bytes"),
            &header(7),
            &as_record
        )
        .is_err());
    }

    // ── The app agreement key ──────────────────────────────────────────────────────────────────

    #[test]
    fn the_agreement_key_is_kept_in_the_credential_store_and_reused() {
        let store = InMemorySecretStore::new();
        let first = AppAgreementKey::load_or_create(&store).expect("create");
        let second = AppAgreementKey::load_or_create(&store).expect("reload");
        assert_eq!(first.public_jwk(), second.public_jwk());
        assert!(store
            .get(SecretScope::App, NAME_RECORD_AGREEMENT)
            .unwrap()
            .is_some());
    }

    #[test]
    fn the_agreement_key_is_not_the_identity_key() {
        use crate::crypto::device_identity::DeviceIdentity;
        let store = InMemorySecretStore::new();
        let identity = DeviceIdentity::load_or_create(&store).expect("identity");
        let agreement = AppAgreementKey::load_or_create(&store).expect("agreement");
        assert_ne!(
            identity.public_jwk(),
            agreement.public_jwk(),
            "ECDSA and ECDH must not share one key"
        );
    }

    #[test]
    fn without_a_protected_store_there_is_no_agreement_key() {
        assert!(matches!(
            AppAgreementKey::load_or_create(&RefusingSecretStore),
            Err(RecordError::Store(_))
        ));
    }

    #[test]
    fn a_foreign_agreement_entry_is_reported_rather_than_replaced() {
        let store = InMemorySecretStore::new();
        store
            .put(SecretScope::App, NAME_RECORD_AGREEMENT, "not-a-key")
            .unwrap();
        assert!(matches!(
            AppAgreementKey::load_or_create(&store),
            Err(RecordError::MalformedAgreementKey)
        ));
    }

    // ── The browser's agreement claim ──────────────────────────────────────────────────────────

    #[test]
    fn an_agreement_key_is_only_accepted_with_the_browsers_own_signature() {
        let browser_identity = identity();
        let browser_agreement = SecretKey::random(&mut OsRng);
        let public = browser_agreement.public_key();
        let payload = agreement_claim_payload(DEPLOYMENT_A, BROWSER, &public).expect("payload");
        let signature: p256::ecdsa::Signature =
            ecdsa::signature::Signer::sign(&browser_identity, &payload);
        let signature: [u8; SIGNATURE_LEN] = signature.to_bytes().into();

        verify_agreement_claim(
            browser_identity.verifying_key(),
            DEPLOYMENT_A,
            BROWSER,
            &public,
            &signature,
        )
        .expect("the approved browser signed this key");

        // A relay that swaps the key keeps the signature, and that is what fails.
        let swapped = SecretKey::random(&mut OsRng).public_key();
        assert!(matches!(
            verify_agreement_claim(
                browser_identity.verifying_key(),
                DEPLOYMENT_A,
                BROWSER,
                &swapped,
                &signature
            ),
            Err(RecordError::AgreementClaim)
        ));
        // As does lifting it onto another deployment or another browser key id.
        assert!(verify_agreement_claim(
            browser_identity.verifying_key(),
            DEPLOYMENT_B,
            BROWSER,
            &public,
            &signature
        )
        .is_err());
        assert!(verify_agreement_claim(
            browser_identity.verifying_key(),
            DEPLOYMENT_A,
            "brw_other_____________",
            &public,
            &signature
        )
        .is_err());
        // And another browser's identity key does not vouch for it.
        assert!(verify_agreement_claim(
            identity().verifying_key(),
            DEPLOYMENT_A,
            BROWSER,
            &public,
            &signature
        )
        .is_err());
        // A short signature is refused before any curve work.
        assert!(verify_agreement_claim(
            browser_identity.verifying_key(),
            DEPLOYMENT_A,
            BROWSER,
            &public,
            &signature[..32]
        )
        .is_err());
    }

    // ── The envelope ───────────────────────────────────────────────────────────────────────────

    #[test]
    fn an_envelope_round_trips_for_the_browser_it_was_wrapped_for() {
        let store = InMemorySecretStore::new();
        let agreement = AppAgreementKey::load_or_create(&store).expect("agreement");
        let app_identity = identity();
        let browser_secret = SecretKey::random(&mut OsRng);
        let record_key = RecordKey::generate();

        let envelope = wrap_record_key(
            &agreement,
            &app_identity,
            DEPLOYMENT_A,
            "conv_1",
            3,
            BROWSER,
            &browser_secret.public_key(),
            &record_key,
        )
        .expect("wrap");

        assert_eq!(envelope.protocol_version, PROTOCOL_VERSION);
        assert_eq!(envelope.key_generation, 3);
        assert_eq!(envelope.browser_key_id, BROWSER);
        assert_eq!(unb64(&envelope.nonce).expect("nonce").len(), NONCE_LEN);
        assert_eq!(
            unb64(&envelope.ciphertext).expect("ct").len(),
            RECORD_KEY_LEN + TAG_LEN
        );
        // The key is not in the envelope in the clear.
        assert!(!unb64(&envelope.ciphertext)
            .expect("ct")
            .windows(RECORD_KEY_LEN)
            .any(|w| w == record_key.as_bytes()));

        let opened = unwrap_record_key(
            &browser_secret,
            app_identity.verifying_key(),
            DEPLOYMENT_A,
            BROWSER,
            &envelope,
        )
        .expect("unwrap");
        assert_eq!(opened.as_bytes(), record_key.as_bytes());
    }

    #[test]
    fn two_wraps_of_one_key_differ_and_both_open() {
        let store = InMemorySecretStore::new();
        let agreement = AppAgreementKey::load_or_create(&store).expect("agreement");
        let app_identity = identity();
        let browser_secret = SecretKey::random(&mut OsRng);
        let record_key = RecordKey::generate();

        let wrap = || {
            wrap_record_key(
                &agreement,
                &app_identity,
                DEPLOYMENT_A,
                "conv_1",
                0,
                BROWSER,
                &browser_secret.public_key(),
                &record_key,
            )
            .expect("wrap")
        };
        let a = wrap();
        let b = wrap();
        // Random nonce, so a re-issue is not a byte-identical envelope — and, more to the point,
        // the same nonce is never used twice under the one wrap key.
        assert_ne!(a.nonce, b.nonce);
        assert_ne!(a.ciphertext, b.ciphertext);
        for envelope in [&a, &b] {
            assert_eq!(
                unwrap_record_key(
                    &browser_secret,
                    app_identity.verifying_key(),
                    DEPLOYMENT_A,
                    BROWSER,
                    envelope
                )
                .expect("unwrap")
                .as_bytes(),
                record_key.as_bytes()
            );
        }
    }

    #[test]
    fn a_tampered_envelope_is_refused_field_by_field() {
        let store = InMemorySecretStore::new();
        let agreement = AppAgreementKey::load_or_create(&store).expect("agreement");
        let app_identity = identity();
        let browser_secret = SecretKey::random(&mut OsRng);
        let good = wrap_record_key(
            &agreement,
            &app_identity,
            DEPLOYMENT_A,
            "conv_1",
            3,
            BROWSER,
            &browser_secret.public_key(),
            &RecordKey::generate(),
        )
        .expect("wrap");

        let open = |envelope: &KeyEnvelope, deployment: &str, browser: &str| {
            unwrap_record_key(
                &browser_secret,
                app_identity.verifying_key(),
                deployment,
                browser,
                envelope,
            )
        };
        assert!(open(&good, DEPLOYMENT_A, BROWSER).is_ok());

        // The signature covers the routing fields, so each of these fails at the signature rather
        // than at the AEAD — the envelope is refused before the wrap key is derived.
        for (name, mutate) in [
            (
                "conversation",
                Box::new(|e: &mut KeyEnvelope| e.conversation_id = "conv_2".into())
                    as Box<dyn Fn(&mut KeyEnvelope)>,
            ),
            (
                "generation",
                Box::new(|e: &mut KeyEnvelope| e.key_generation = 4),
            ),
            (
                "ciphertext",
                Box::new(|e: &mut KeyEnvelope| {
                    let mut raw = unb64(&e.ciphertext).expect("ct");
                    raw[0] ^= 1;
                    e.ciphertext = b64(&raw);
                }),
            ),
            (
                "nonce",
                Box::new(|e: &mut KeyEnvelope| {
                    let mut raw = unb64(&e.nonce).expect("nonce");
                    raw[0] ^= 1;
                    e.nonce = b64(&raw);
                }),
            ),
            (
                "signature",
                Box::new(|e: &mut KeyEnvelope| {
                    let mut raw = unb64(&e.signature).expect("sig");
                    raw[0] ^= 1;
                    e.signature = b64(&raw);
                }),
            ),
            (
                "protocol version",
                Box::new(|e: &mut KeyEnvelope| e.protocol_version = PROTOCOL_VERSION + 1),
            ),
        ] {
            let mut broken = good.clone();
            mutate(&mut broken);
            assert!(
                open(&broken, DEPLOYMENT_A, BROWSER).is_err(),
                "a changed {name} was accepted"
            );
        }

        // Another deployment's path for the same envelope (D8), and another recipient's name.
        assert!(open(&good, DEPLOYMENT_B, BROWSER).is_err());
        assert!(open(&good, DEPLOYMENT_A, "brw_other_____________").is_err());

        // Another app's identity key does not vouch for it, and another browser's secret does not
        // open it even with the right signature.
        assert!(unwrap_record_key(
            &browser_secret,
            identity().verifying_key(),
            DEPLOYMENT_A,
            BROWSER,
            &good
        )
        .is_err());
        assert!(unwrap_record_key(
            &SecretKey::random(&mut OsRng),
            app_identity.verifying_key(),
            DEPLOYMENT_A,
            BROWSER,
            &good
        )
        .is_err());
    }

    #[test]
    fn an_envelope_for_another_generation_does_not_open_the_previous_ones_records() {
        // What revocation rests on: the generation is in the wrap transcript and in the record's
        // associated data, so an envelope the app issues for generation 1 carries a key that opens
        // nothing written under generation 0.
        let store = InMemorySecretStore::new();
        let agreement = AppAgreementKey::load_or_create(&store).expect("agreement");
        let app_identity = identity();
        let browser_secret = SecretKey::random(&mut OsRng);

        let gen0 = RecordKey::generate();
        let gen1 = RecordKey::generate();
        let sealed_under_gen0 = seal_record(&gen0, &header(7), b"before").expect("seal");

        let envelope = wrap_record_key(
            &agreement,
            &app_identity,
            DEPLOYMENT_A,
            "conv_1",
            1,
            BROWSER,
            &browser_secret.public_key(),
            &gen1,
        )
        .expect("wrap");
        let delivered = unwrap_record_key(
            &browser_secret,
            app_identity.verifying_key(),
            DEPLOYMENT_A,
            BROWSER,
            &envelope,
        )
        .expect("unwrap");

        assert!(matches!(
            open_record(&delivered, &header(7), &sealed_under_gen0),
            Err(RecordError::Open)
        ));
    }
}
