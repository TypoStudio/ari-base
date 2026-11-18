//! Encrypted attachments over the relay (RLY-4-6).
//!
//! RLY-3-5 gave a conversation an attachment store: bytes on this disk, an `att_` id on the wire,
//! and no path in either direction. This module is what happens to that store when the browser is
//! on another computer — design §7's "해당 대화의 스냅샷·이벤트·**필요한 첨부**를 단말에서 암호화한
//! 뒤 암호문만 서버에 동기화한다".
//!
//! ## Why not `attachment.put`
//!
//! Over the loopback a file rides in the frame: 256 KiB of base64url per command, appended in order
//! (`attachments::put`). Over the relay the same arrangement would push a 25 MiB file through a
//! command queue whose envelope cap is 256 KiB — a hundred queued commands, each one a row in
//! somebody's quota, each one waiting on a poll. So the bytes go to the object store instead and the
//! command carries only the *shape* of what is waiting.
//!
//! ## The object
//!
//! One S3 object per attachment, at `upload/relay/<orgId>/<conversationId>/<attachmentId>`, and its
//! bytes are:
//!
//! ```text
//! object := chunk(0) ‖ chunk(1) ‖ … ‖ chunk(n-1)
//! chunk(i) := u32(len of ciphertext, big endian) ‖ ciphertext(i)
//! ciphertext(i) := AES-256-GCM(recordKey, nonce(i), aad(i), plaintext(i)) ‖ 16-byte tag
//! nonce(i) := u32(5) ‖ u64(i)
//! aad(i) := "SITKRELAY-REC-v1" ‖ u8(pv) ‖ lp(deploymentId) ‖ lp(conversationId)
//!           ‖ u32(keyGeneration) ‖ u64(i) ‖ lp("attachment") ‖ lp(attachmentId) ‖ u32(i)
//! plaintext(0) := the manifest, JSON: {"name","mime","size","sha256","chunkCount"}
//! plaintext(i>0) := bytes [ (i-1)·1MiB, i·1MiB ) of the file
//! ```
//!
//! Three things follow from that layout, and each is the reason for a line of it:
//!
//!  - **The name is chunk 0.** It is plaintext *inside* the sealed manifest, so the server stores
//!    `{attachmentId, sizeBytes, createdAt}` and could not store a name if it wanted to — design
//!    §7.1's 첨부 본문·파일명 both sit on the end-to-end side of the table.
//!  - **The length prefixes are the only unauthenticated bytes**, and they are safe to be: a wrong
//!    length produces a wrong slice, and a wrong slice does not open. They exist because chunk 0 and
//!    the last data chunk are both variable-length, so a reader cannot find the boundaries from the
//!    chunk size alone.
//!  - **`attachmentId` is in the associated data.** Two files of one conversation are two streams of
//!    chunk indices under *one* record key; without the id, chunk 3 of A and chunk 3 of B are
//!    interchangeable to the AEAD and a relay could splice one into the other.
//!
//! ## Both directions, and the asymmetry between them
//!
//! **App → browser** ([`share_attachment`]). The app seals a file it already holds, uploads it with a
//! presign from its own device route, and records `attachment.shared` — which, because the
//! conversation is shared, is itself sealed and queued by `share::record_event`. The browser learns
//! the id exists from the event stream and downloads when it wants to draw the chip.
//!
//! **Browser → app** ([`accept_remote_upload`]). The browser seals, presigns, uploads, and then sends
//! `attachment.put-remote`. Everything about that sentence is untrusted, so the app downloads the
//! object itself and **re-runs every RLY-3-5 check** against the plaintext before a byte reaches the
//! store: the declared ciphertext size, the ciphertext digest, the manifest's own size and digest,
//! the media type (sniffed, not believed), and then the 10 files / 25 MiB / 100 MiB ceilings by
//! feeding the plaintext back through [`attachments::put`] itself rather than a copy of its rules.
//! Design §7.1: 크기·형식·경로 검사는 복호화하는 앱에서 다시 수행한다.
//!
//! A refusal **deletes the object**. A rejected upload that stayed in the bucket would go on costing
//! its owner's 100 MiB, and the owner has no screen on which to find it — the id was never recorded.

use std::future::Future;
use std::pin::Pin;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::crypto::records::{
    open_attachment_chunk, seal_attachment_chunk, AttachmentChunkHeader, RecordKey,
};
use crate::crypto::PROTOCOL_VERSION;
use crate::storage::records as record_store;

use super::attachments::{self, Attachment, AttachmentError, MAX_CHUNK_BYTES, MAX_FILE_BYTES};
use super::context::{RuntimeContext, RuntimeError};
use super::outbox::EventLog;
use super::protocol::{reject, AttachmentPutRemote, AttachmentShared, InnerEvent};

/// Plaintext bytes per sealed data chunk.
///
/// 1 MiB rather than RLY-3-5's 256 KiB because nothing here is bounded by an envelope: the chunking
/// exists to keep a 25 MiB file out of one AEAD call and to give the nonce a counter, not to fit in a
/// request. Larger chunks mean fewer tags (16 bytes each) and fewer nonces.
pub const CHUNK_BYTES: usize = 1024 * 1024;

/// The most the sealed manifest may be, as plaintext. Names are capped at 200 characters by
/// `attachments::safe_name` and a media type at 100, so this is roomy by an order of magnitude and
/// still small enough that a manifest cannot be used to smuggle a payload.
pub const MAX_MANIFEST_BYTES: usize = 4096;

/// Most chunks one object may declare: the manifest plus one per megabyte of the 25 MiB ceiling.
///
/// Checked **before** anything is downloaded, because `chunkCount` is a number a remote page chose
/// and the loop that opens chunks is bounded by it.
pub const MAX_CHUNKS: u32 = 1 + (MAX_FILE_BYTES as u32).div_ceil(CHUNK_BYTES as u32);

/// Most ciphertext bytes one object may be. Mirrors the server's own per-file cap
/// (`api/src/config/relay.js::maxAttachmentBytes`): the plaintext ceiling, a tag per chunk, the
/// manifest and its tag. The two are checked independently on purpose — the server bounds what it
/// stores and the app bounds what it downloads, and neither is trusting the other's arithmetic.
pub const MAX_OBJECT_BYTES: u64 =
    MAX_FILE_BYTES + 16 * (MAX_CHUNKS as u64) + MAX_MANIFEST_BYTES as u64 + 16;

/// The four bytes in front of each chunk's ciphertext.
const LEN_PREFIX: usize = 4;

// ---------------------------------------------------------------------------
// The manifest
// ---------------------------------------------------------------------------

/// Chunk 0: everything about the file that the server must not learn.
///
/// `size` and `sha256` are *claims*, not facts — they are re-derived from the plaintext that is
/// actually assembled, and a mismatch is a refusal. They are in the manifest at all because the
/// checks are cheaper with something to compare against and because `attachments::put` wants the
/// same two values the loopback path gives it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    pub name: String,
    pub mime: String,
    /// Plaintext bytes of the file.
    pub size: u64,
    /// base64url, no padding, of SHA-256 over the **plaintext**.
    pub sha256: String,
    /// Including this chunk. `1 + ceil(size / CHUNK_BYTES)`.
    pub chunk_count: u32,
}

impl Manifest {
    fn chunks_for(size: u64) -> u32 {
        1 + (size as usize).div_ceil(CHUNK_BYTES) as u32
    }
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub enum RemoteAttachmentError {
    /// A ceiling would have been passed — the object's declared size, the chunk count, the manifest,
    /// or one of RLY-3-5's three. Nothing is stored.
    Limit(String),
    /// What arrived is not what was declared: the ciphertext digest, the object's length, the
    /// plaintext digest, or a chunk that would not open. One code, because the answer to all four is
    /// the same — upload it again.
    ChecksumMismatch,
    /// No such attachment on this machine, or the conversation is not shared. Also another
    /// deployment's id (D8).
    NotFound,
    /// The conversation is not shared, so there is nothing on the server to put an attachment beside.
    NotShared,
    /// The network, the presign route or the bucket. Retryable, and said so.
    Unreachable(String),
    /// Sealing or opening failed for a reason that is not the sender's — a key that will not load.
    /// Never becomes a plaintext upload (design §7.3).
    Crypto(String),
    Runtime(String),
}

impl RemoteAttachmentError {
    /// The `command.rejected.code` a browser sees. Deliberately the RLY-3-5 vocabulary: a browser
    /// that already knows what to do about `attachment_limit` should not have to learn a second
    /// spelling of it because the file took a different road.
    pub fn code(&self) -> &'static str {
        match self {
            RemoteAttachmentError::Limit(_) => reject::ATTACHMENT_LIMIT,
            RemoteAttachmentError::ChecksumMismatch => reject::ATTACHMENT_CHECKSUM_MISMATCH,
            RemoteAttachmentError::NotFound | RemoteAttachmentError::NotShared => {
                reject::ATTACHMENT_NOT_FOUND
            }
            RemoteAttachmentError::Unreachable(_) => reject::STORAGE_UNAVAILABLE,
            RemoteAttachmentError::Crypto(_) | RemoteAttachmentError::Runtime(_) => reject::RUNTIME,
        }
    }

    pub fn message(&self) -> String {
        match self {
            RemoteAttachmentError::Limit(m) => m.clone(),
            RemoteAttachmentError::ChecksumMismatch => {
                "첨부 파일이 전송 중 손상되었습니다. 다시 첨부해 주세요.".to_string()
            }
            RemoteAttachmentError::NotFound => "첨부 파일을 찾을 수 없습니다.".to_string(),
            RemoteAttachmentError::NotShared => {
                "이 대화는 공유 중이 아니라 첨부를 올릴 수 없습니다.".to_string()
            }
            RemoteAttachmentError::Unreachable(why) => format!("첨부 저장소에 연결할 수 없습니다: {why}"),
            RemoteAttachmentError::Crypto(why) => format!("첨부를 봉인하지 못했습니다: {why}"),
            RemoteAttachmentError::Runtime(why) => why.clone(),
        }
    }
}

impl std::fmt::Display for RemoteAttachmentError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message())
    }
}

impl std::error::Error for RemoteAttachmentError {}

impl From<RuntimeError> for RemoteAttachmentError {
    fn from(e: RuntimeError) -> Self {
        RemoteAttachmentError::Runtime(e.to_string())
    }
}

impl From<AttachmentError> for RemoteAttachmentError {
    fn from(e: AttachmentError) -> Self {
        match e {
            AttachmentError::Limit(m) => RemoteAttachmentError::Limit(m),
            AttachmentError::ChecksumMismatch => RemoteAttachmentError::ChecksumMismatch,
            AttachmentError::NotFound => RemoteAttachmentError::NotFound,
            other => RemoteAttachmentError::Runtime(other.message()),
        }
    }
}

impl From<record_store::RecordStoreError> for RemoteAttachmentError {
    fn from(e: record_store::RecordStoreError) -> Self {
        RemoteAttachmentError::Crypto(e.to_string())
    }
}

// ---------------------------------------------------------------------------
// The two seams
// ---------------------------------------------------------------------------

type Fut<'a, T> = Pin<Box<dyn Future<Output = Result<T, RemoteAttachmentError>> + Send + 'a>>;

/// Which way an object is being moved. The strings are the server's (`api/src/services/
/// relayAttachmentService.js::DIRECTIONS`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Put,
    Get,
    /// The refusal path. Deletes the object *and* the row that counted its bytes, so a rejected
    /// upload stops costing the owner's quota.
    Delete,
}

impl Direction {
    pub fn as_str(self) -> &'static str {
        match self {
            Direction::Put => "put",
            Direction::Get => "get",
            Direction::Delete => "delete",
        }
    }
}

/// One presign request, as the device route takes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresignRequest {
    pub deployment_id: String,
    pub conversation_id: String,
    pub attachment_id: String,
    pub direction: Direction,
    /// Ciphertext bytes. Only meaningful for [`Direction::Put`].
    pub size_bytes: u64,
    /// base64url SHA-256 over the ciphertext. Offered on a put; the server does not store it.
    pub sha256_of_ciphertext: Option<String>,
}

/// What the server answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Presign {
    pub url: String,
    pub size_bytes: u64,
}

/// `POST /api/agent/devices/:id/attachments/presign`, signed with this device's own key.
///
/// A trait so the state machine can be driven without a socket. What is being tested here is the
/// sealing, the checks and the refusal path — none of which is about HTTP.
pub trait PresignApi: Send + Sync {
    fn presign<'a>(&'a self, request: PresignRequest) -> Fut<'a, Presign>;
}

/// The bucket, reached through a presigned URL and nothing else.
///
/// Deliberately not "an S3 client": this app holds no bucket credentials and must not. A presigned
/// URL is a capability the server minted for one object and one verb, which is the whole of the
/// app's authority over the object store.
pub trait ObjectStore: Send + Sync {
    fn put<'a>(&'a self, url: &'a str, body: Vec<u8>) -> Fut<'a, ()>;
    fn get<'a>(&'a self, url: &'a str) -> Fut<'a, Vec<u8>>;
}

// ---------------------------------------------------------------------------
// Sealing and opening
// ---------------------------------------------------------------------------

fn header(
    deployment_id: &str,
    conversation_id: &str,
    key_generation: u32,
    attachment_id: &str,
    chunk_index: u32,
) -> AttachmentChunkHeader {
    AttachmentChunkHeader::new(
        PROTOCOL_VERSION,
        deployment_id,
        conversation_id,
        key_generation,
        attachment_id,
        chunk_index,
    )
}

/// base64url, no padding, of a SHA-256 — the spelling every digest in the contract uses.
pub fn digest(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(bytes))
}

/// Seals a manifest and a file into the object's bytes.
///
/// Public so both ends and the fixture generator build the object the same way. The chunk count in
/// the manifest is computed here rather than taken, so a manifest cannot disagree with the object it
/// describes.
pub fn seal_object(
    key: &RecordKey,
    deployment_id: &str,
    conversation_id: &str,
    key_generation: u32,
    attachment_id: &str,
    manifest: &Manifest,
    plaintext: &[u8],
) -> Result<Vec<u8>, RemoteAttachmentError> {
    let mut manifest = manifest.clone();
    manifest.size = plaintext.len() as u64;
    manifest.sha256 = digest(plaintext);
    manifest.chunk_count = Manifest::chunks_for(manifest.size);

    let manifest_bytes = serde_json::to_vec(&manifest)
        .map_err(|e| RemoteAttachmentError::Crypto(format!("manifest: {e}")))?;
    if manifest_bytes.len() > MAX_MANIFEST_BYTES {
        return Err(RemoteAttachmentError::Limit(
            "첨부 정보가 너무 깁니다.".to_string(),
        ));
    }

    let mut out = Vec::with_capacity(plaintext.len() + 1024);
    let mut append = |index: u32, body: &[u8]| -> Result<(), RemoteAttachmentError> {
        let header = header(
            deployment_id,
            conversation_id,
            key_generation,
            attachment_id,
            index,
        );
        let sealed = seal_attachment_chunk(key, &header, body)
            .map_err(|e| RemoteAttachmentError::Crypto(e.to_string()))?;
        out.extend_from_slice(&(sealed.len() as u32).to_be_bytes());
        out.extend_from_slice(&sealed);
        Ok(())
    };

    append(0, &manifest_bytes)?;
    for (n, part) in plaintext.chunks(CHUNK_BYTES).enumerate() {
        append(n as u32 + 1, part)?;
    }
    Ok(out)
}

/// Splits the object into its chunks without opening any of them.
///
/// Separate from [`open_object`] so a malformed *frame* is distinguishable from a wrong *key* — the
/// first is a refusal to report, the second is a revoked browser.
fn split(object: &[u8], chunk_count: u32) -> Result<Vec<&[u8]>, RemoteAttachmentError> {
    let mut out = Vec::with_capacity(chunk_count as usize);
    let mut at = 0usize;
    while at < object.len() {
        if out.len() as u32 >= chunk_count {
            // Trailing bytes past the declared count. Refused rather than ignored: an object that
            // carries something nobody will open is an object somebody expected to be read.
            return Err(RemoteAttachmentError::ChecksumMismatch);
        }
        if at + LEN_PREFIX > object.len() {
            return Err(RemoteAttachmentError::ChecksumMismatch);
        }
        let len = u32::from_be_bytes([
            object[at],
            object[at + 1],
            object[at + 2],
            object[at + 3],
        ]) as usize;
        at += LEN_PREFIX;
        // A length that runs past the end, or one so large it would only make sense as an attempt
        // to allocate. Both are the same answer.
        if len > object.len() - at || len > CHUNK_BYTES + MAX_MANIFEST_BYTES + 16 {
            return Err(RemoteAttachmentError::ChecksumMismatch);
        }
        out.push(&object[at..at + len]);
        at += len;
    }
    if out.len() as u32 != chunk_count {
        return Err(RemoteAttachmentError::ChecksumMismatch);
    }
    Ok(out)
}

/// Opens every chunk and reassembles the file. The manifest is chunk 0.
///
/// The plaintext is checked against the manifest it came sealed with — size and digest — because a
/// manifest that disagrees with its own file is the shape of a spliced object, and the AEAD alone
/// would not catch it: each chunk is authentic, the *set* is not the one that was sealed.
pub fn open_object(
    key: &RecordKey,
    deployment_id: &str,
    conversation_id: &str,
    key_generation: u32,
    attachment_id: &str,
    chunk_count: u32,
    object: &[u8],
) -> Result<(Manifest, Vec<u8>), RemoteAttachmentError> {
    if chunk_count == 0 || chunk_count > MAX_CHUNKS {
        return Err(RemoteAttachmentError::Limit(format!(
            "첨부 조각 수가 한도를 넘었습니다 (최대 {MAX_CHUNKS})."
        )));
    }
    let chunks = split(object, chunk_count)?;

    let open_at = |index: u32, body: &[u8]| -> Result<Vec<u8>, RemoteAttachmentError> {
        let header = header(
            deployment_id,
            conversation_id,
            key_generation,
            attachment_id,
            index,
        );
        open_attachment_chunk(key, &header, body).map_err(|_| RemoteAttachmentError::ChecksumMismatch)
    };

    let manifest_bytes = open_at(0, chunks[0])?;
    if manifest_bytes.len() > MAX_MANIFEST_BYTES {
        return Err(RemoteAttachmentError::Limit(
            "첨부 정보가 너무 깁니다.".to_string(),
        ));
    }
    let manifest: Manifest = serde_json::from_slice(&manifest_bytes)
        .map_err(|_| RemoteAttachmentError::ChecksumMismatch)?;

    // Before a byte is assembled: the declared plaintext size against RLY-3-5's per-file ceiling.
    // Checking it here rather than after reassembly is what keeps a 2 GiB claim from being allocated
    // before it is refused.
    if manifest.size > MAX_FILE_BYTES {
        return Err(RemoteAttachmentError::Limit(format!(
            "첨부 파일이 너무 큽니다 (최대 {} MiB).",
            MAX_FILE_BYTES / (1024 * 1024)
        )));
    }
    if manifest.chunk_count != chunk_count {
        return Err(RemoteAttachmentError::ChecksumMismatch);
    }

    let mut plaintext = Vec::with_capacity(manifest.size as usize);
    for (n, chunk) in chunks.iter().enumerate().skip(1) {
        plaintext.extend_from_slice(&open_at(n as u32, chunk)?);
        if plaintext.len() as u64 > manifest.size {
            return Err(RemoteAttachmentError::ChecksumMismatch);
        }
    }
    if plaintext.len() as u64 != manifest.size || digest(&plaintext) != manifest.sha256 {
        return Err(RemoteAttachmentError::ChecksumMismatch);
    }
    Ok((manifest, plaintext))
}

// ---------------------------------------------------------------------------
// Media types
// ---------------------------------------------------------------------------

/// The magic bytes of the image types RLY-3-5's preview will inline.
///
/// Only images, because `attachments::preview` only *acts* on `image/*` — it base64s the bytes into a
/// `thumbnailPng` field a browser renders. Everything else it either shows as text or refuses to
/// preview, so a wrong media type there costs nothing. A file that claims `image/png` and is not one
/// is the case worth catching, and it is caught by the file rather than by its label.
const IMAGE_MAGIC: [(&str, &[u8]); 4] = [
    ("image/png", b"\x89PNG\r\n\x1a\n"),
    ("image/jpeg", b"\xff\xd8\xff"),
    ("image/gif", b"GIF8"),
    ("image/webp", b"RIFF"),
];

/// The media type this app is willing to record for these bytes.
///
/// A claim of `image/*` has to be borne out by the first few bytes; anything else is demoted to
/// `application/octet-stream`, which is the type nothing renders. Non-image claims pass through —
/// `attachments::safe_mime` still bounds their shape, and the store does not act on them.
pub fn sniff_mime(declared: &str, bytes: &[u8]) -> String {
    let declared = declared.trim().to_ascii_lowercase();
    if !declared.starts_with("image/") {
        return declared;
    }
    for (mime, magic) in IMAGE_MAGIC {
        if bytes.starts_with(magic) && declared == mime {
            return declared;
        }
    }
    "application/octet-stream".to_string()
}

// ---------------------------------------------------------------------------
// App → browser
// ---------------------------------------------------------------------------

/// What [`share_attachment`] did, and what `attachment.shared` carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedAttachment {
    pub attachment_id: String,
    pub chunk_count: u32,
    pub size_bytes: u64,
}

/// Seals one stored attachment into its shared conversation and records the event.
///
/// The order is the property: the object is in the bucket **before** the event says it is. A browser
/// that read `attachment.shared` and then got a 404 from its presign would have no way to tell a
/// slow upload from a lost one, and nothing to retry against.
///
/// Refuses when the conversation is not shared. Uploading an attachment of a conversation whose
/// transcript is not on the server would put ciphertext there that nothing references — design §7's
/// "원격 접근을 켰다고 기존 로컬 대화를 전부 업로드하지 않는다" applies to the files as much as to the
/// transcript.
pub async fn share_attachment(
    ctx: &dyn RuntimeContext,
    events: &EventLog,
    presign: &dyn PresignApi,
    objects: &dyn ObjectStore,
    deployment_id: &str,
    conversation_id: &str,
    attachment_id: &str,
) -> Result<SharedAttachment, RemoteAttachmentError> {
    if !super::share::is_shared(ctx, deployment_id, conversation_id)? {
        return Err(RemoteAttachmentError::NotShared);
    }

    let row = attachments::get(ctx, deployment_id, attachment_id)?;
    if row.conversation_id != conversation_id || !row.complete() {
        // The same answer as another server's id: a caller learns nothing about what exists.
        return Err(RemoteAttachmentError::NotFound);
    }
    let plaintext = tokio::fs::read(row.path())
        .await
        .map_err(|e| RemoteAttachmentError::Runtime(format!("첨부 파일을 읽지 못했습니다: {e}")))?;
    if plaintext.len() as u64 > MAX_FILE_BYTES {
        return Err(RemoteAttachmentError::Limit(format!(
            "첨부 파일이 너무 큽니다 (최대 {} MiB).",
            MAX_FILE_BYTES / (1024 * 1024)
        )));
    }

    let now_iso = now_iso(ctx);
    let key = {
        let storage = ctx.storage()?;
        record_store::current_key(&storage, deployment_id, conversation_id, &now_iso)?
    };

    let manifest = Manifest {
        name: row.name.clone(),
        mime: row.mime.clone(),
        size: 0,
        sha256: String::new(),
        chunk_count: 0,
    };
    let object = seal_object(
        &key.key,
        deployment_id,
        conversation_id,
        key.key_generation,
        attachment_id,
        &manifest,
        &plaintext,
    )?;
    if object.len() as u64 > MAX_OBJECT_BYTES {
        return Err(RemoteAttachmentError::Limit(
            "첨부 암호문이 너무 큽니다.".to_string(),
        ));
    }

    let sealed_digest = digest(&object);
    let slot = presign
        .presign(PresignRequest {
            deployment_id: deployment_id.to_string(),
            conversation_id: conversation_id.to_string(),
            attachment_id: attachment_id.to_string(),
            direction: Direction::Put,
            size_bytes: object.len() as u64,
            sha256_of_ciphertext: Some(sealed_digest),
        })
        .await?;
    let size_bytes = object.len() as u64;
    let chunk_count = Manifest::chunks_for(plaintext.len() as u64);
    objects.put(&slot.url, object).await?;

    // Sealed and queued by `share::record_event`, which `EventLog::record` calls — the event is a
    // record of a shared conversation like any other, so it travels the same way.
    events
        .record(
            deployment_id,
            conversation_id,
            InnerEvent::AttachmentShared(AttachmentShared {
                conversation_id: conversation_id.to_string(),
                generation: 0,
                seq: 0,
                emitted_at_ms: 0,
                attachment_id: attachment_id.to_string(),
                chunk_count,
                size_bytes,
            }),
        )
        .map_err(|e| RemoteAttachmentError::Runtime(e.to_string()))?;

    Ok(SharedAttachment {
        attachment_id: attachment_id.to_string(),
        chunk_count,
        size_bytes,
    })
}

// ---------------------------------------------------------------------------
// Browser → app
// ---------------------------------------------------------------------------

/// Takes a remote browser's upload: downloads it, opens it, re-runs every check, stores it.
///
/// The checks, in the order they are cheap:
///
///  1. the declared chunk count and ciphertext size, **before** anything is fetched;
///  2. the downloaded length against the declared one, and its digest against the declared one —
///     which is the only thing that says the relay handed over what the browser uploaded;
///  3. every chunk under the record key, which is what says the *browser* is one this app gave a key
///     to (a revoked browser's generation does not open);
///  4. the manifest against its own file — size and plaintext digest;
///  5. the media type against the first bytes rather than against its label;
///  6. and then RLY-3-5's own ceilings, by feeding the plaintext through [`attachments::put`]
///     itself. Re-using the function rather than its rules is the point: a limit that moves there
///     moves here, and the path the file lands on is built by the same `encode_path_segment`.
///
/// Any failure from (2) onward **deletes the object**, because by then the server is storing bytes
/// against the owner's quota for a file that will never exist.
pub async fn accept_remote_upload(
    ctx: &dyn RuntimeContext,
    presign: &dyn PresignApi,
    objects: &dyn ObjectStore,
    deployment_id: &str,
    conversation_id: &str,
    command: &AttachmentPutRemote,
) -> Result<Attachment, RemoteAttachmentError> {
    let attachment_id = command.attachment_id.as_str();
    if !attachment_id.starts_with("att_") {
        return Err(RemoteAttachmentError::Runtime(
            "첨부 ID 형식이 올바르지 않습니다.".to_string(),
        ));
    }
    // (1) Before the network. `chunkCount` bounds a loop and `sizeBytes` bounds an allocation, and
    // both were chosen by a remote page.
    if command.chunk_count < 2 || command.chunk_count > MAX_CHUNKS {
        return Err(RemoteAttachmentError::Limit(format!(
            "첨부 조각 수가 올바르지 않습니다 (2~{MAX_CHUNKS})."
        )));
    }
    if command.size_bytes == 0 || command.size_bytes > MAX_OBJECT_BYTES {
        return Err(RemoteAttachmentError::Limit(
            "첨부 암호문이 너무 큽니다.".to_string(),
        ));
    }

    let result = download_and_store(
        ctx,
        presign,
        objects,
        deployment_id,
        conversation_id,
        command,
    )
    .await;

    if result.is_err() {
        // The refusal path. Best effort and never masks the refusal: an object that outlives its
        // rejection is a quota leak, but failing to delete it is not a reason to accept the file.
        if let Err(e) = presign
            .presign(PresignRequest {
                deployment_id: deployment_id.to_string(),
                conversation_id: conversation_id.to_string(),
                attachment_id: attachment_id.to_string(),
                direction: Direction::Delete,
                size_bytes: 0,
                sha256_of_ciphertext: None,
            })
            .await
        {
            eprintln!("[relay] 거부한 원격 첨부 객체를 지우지 못했습니다: {e}");
        }
    }
    result
}

async fn download_and_store(
    ctx: &dyn RuntimeContext,
    presign: &dyn PresignApi,
    objects: &dyn ObjectStore,
    deployment_id: &str,
    conversation_id: &str,
    command: &AttachmentPutRemote,
) -> Result<Attachment, RemoteAttachmentError> {
    let attachment_id = command.attachment_id.as_str();
    let slot = presign
        .presign(PresignRequest {
            deployment_id: deployment_id.to_string(),
            conversation_id: conversation_id.to_string(),
            attachment_id: attachment_id.to_string(),
            direction: Direction::Get,
            size_bytes: 0,
            sha256_of_ciphertext: None,
        })
        .await?;
    let object = objects.get(&slot.url).await?;

    // (2) What arrived, against what was promised. The length first because it is free, and because
    // a truncated download would otherwise be reported as a digest failure — the same refusal, but a
    // less useful one in a log.
    if object.len() as u64 != command.size_bytes {
        return Err(RemoteAttachmentError::ChecksumMismatch);
    }
    if digest(&object) != command.sha256_of_ciphertext {
        return Err(RemoteAttachmentError::ChecksumMismatch);
    }

    // (3) and (4). The generation is the live one: a chunk sealed under a retired generation does not
    // open, which is how a revoked browser loses the ability to upload as well as to read
    // (docs/relay-crypto-decision.md § 기록 키).
    let key = {
        let storage = ctx.storage()?;
        record_store::live_key(&storage, deployment_id, conversation_id)?
            .ok_or(RemoteAttachmentError::NotShared)?
    };
    let (manifest, plaintext) = open_object(
        &key.key,
        deployment_id,
        conversation_id,
        key.key_generation,
        attachment_id,
        command.chunk_count,
        &object,
    )?;

    // (5) The label, checked against the bytes.
    let mime = sniff_mime(&manifest.mime, &plaintext);

    // (6) RLY-3-5's own path, ceilings and all. The digest it verifies at the end is the manifest's,
    // computed over the plaintext that was actually assembled — so this is a third, independent
    // reading of the same bytes and the one the store commits to.
    store_locally(
        ctx,
        deployment_id,
        conversation_id,
        attachment_id,
        &manifest,
        &mime,
        &plaintext,
    )
    .await
}

/// Feeds the opened plaintext through [`attachments::put`], 256 KiB at a time.
///
/// The chunk size is RLY-3-5's own ([`MAX_CHUNK_BYTES`]), not this module's 1 MiB: `put` refuses a
/// larger one, and lowering that cap for a local caller would be lowering it for the remote one that
/// matters. The two chunk sizes are different numbers for different jobs — one bounds an AEAD call,
/// the other bounds what a command may carry.
async fn store_locally(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    conversation_id: &str,
    attachment_id: &str,
    manifest: &Manifest,
    mime: &str,
    plaintext: &[u8],
) -> Result<Attachment, RemoteAttachmentError> {
    let parts: Vec<&[u8]> = if plaintext.is_empty() {
        vec![&[][..]]
    } else {
        plaintext.chunks(MAX_CHUNK_BYTES).collect()
    };
    let chunk_count = parts.len() as u32;

    for (index, part) in parts.iter().enumerate() {
        attachments::put(
            ctx,
            deployment_id,
            conversation_id,
            attachments::PutChunk {
                attachment_id,
                filename: &manifest.name,
                mime_type: mime,
                byte_length: manifest.size,
                sha256: &manifest.sha256,
                chunk_index: index as u32,
                chunk_count,
                data: &URL_SAFE_NO_PAD.encode(part),
            },
        )
        .await?;
    }

    Ok(attachments::get(ctx, deployment_id, attachment_id)?)
}

fn now_iso(ctx: &dyn RuntimeContext) -> String {
    chrono::DateTime::from_timestamp_millis(ctx.now_ms() as i64)
        .unwrap_or_else(chrono::Utc::now)
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

// ---------------------------------------------------------------------------
// HTTP
// ---------------------------------------------------------------------------

/// [`ObjectStore`] over HTTPS against a presigned URL.
///
/// No credentials and no bucket name: the URL is the whole of the authority, and it was minted by the
/// server for one object and one verb.
pub struct HttpObjectStore;

/// How long one object transfer may take. Generous next to the rest of this app's timeouts, because
/// 25 MiB over a domestic uplink is minutes, not seconds.
const OBJECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);

impl HttpObjectStore {
    fn client() -> Result<reqwest::Client, RemoteAttachmentError> {
        crate::http::builder()
            .timeout(OBJECT_TIMEOUT)
            .build()
            .map_err(|e| RemoteAttachmentError::Unreachable(e.to_string()))
    }
}

impl ObjectStore for HttpObjectStore {
    fn put<'a>(&'a self, url: &'a str, body: Vec<u8>) -> Fut<'a, ()> {
        Box::pin(async move {
            let response = Self::client()?
                .put(url)
                .header("content-type", "application/octet-stream")
                .body(body)
                .send()
                .await
                .map_err(|e| RemoteAttachmentError::Unreachable(e.to_string()))?;
            let status = response.status().as_u16();
            if !(200..300).contains(&status) {
                // The body is not read: an error page from an object store can quote the URL, and
                // the URL carries a signature (design §7.1 — nothing about a request in a log).
                return Err(RemoteAttachmentError::Unreachable(format!("HTTP {status}")));
            }
            Ok(())
        })
    }

    fn get<'a>(&'a self, url: &'a str) -> Fut<'a, Vec<u8>> {
        Box::pin(async move {
            let response = Self::client()?
                .get(url)
                .send()
                .await
                .map_err(|e| RemoteAttachmentError::Unreachable(e.to_string()))?;
            let status = response.status().as_u16();
            if !(200..300).contains(&status) {
                return Err(RemoteAttachmentError::Unreachable(format!("HTTP {status}")));
            }
            let bytes = response
                .bytes()
                .await
                .map_err(|e| RemoteAttachmentError::Unreachable(e.to_string()))?;
            if bytes.len() as u64 > MAX_OBJECT_BYTES {
                return Err(RemoteAttachmentError::Limit(
                    "첨부 암호문이 너무 큽니다.".to_string(),
                ));
            }
            Ok(bytes.to_vec())
        })
    }
}

/// [`PresignApi`] over HTTPS, authenticated with this device's own signature.
///
/// The device half rather than the owner's token, unlike `share::HttpShareApi`: presigning an object
/// for a conversation this device is the target of is a machine's business, and the route is under
/// `relayDeviceAuth` for that reason.
pub struct HttpPresignApi {
    identity: std::sync::Arc<crate::crypto::device_identity::DeviceIdentity>,
    device_id: String,
    org_id: String,
}

impl HttpPresignApi {
    pub fn new(
        identity: std::sync::Arc<crate::crypto::device_identity::DeviceIdentity>,
        device_id: impl Into<String>,
        org_id: impl Into<String>,
    ) -> HttpPresignApi {
        HttpPresignApi {
            identity,
            device_id: device_id.into(),
            org_id: org_id.into(),
        }
    }
}

impl PresignApi for HttpPresignApi {
    fn presign<'a>(&'a self, request: PresignRequest) -> Fut<'a, Presign> {
        Box::pin(async move {
            let path = crate::transport::remote::attachments_presign_path(&self.device_id);
            let mut body = serde_json::Map::new();
            body.insert("conversationId".into(), request.conversation_id.clone().into());
            body.insert("attachmentId".into(), request.attachment_id.clone().into());
            body.insert("direction".into(), request.direction.as_str().into());
            if request.direction == Direction::Put {
                body.insert("sizeBytes".into(), request.size_bytes.into());
                if let Some(digest) = &request.sha256_of_ciphertext {
                    body.insert("sha256OfCiphertext".into(), digest.clone().into());
                }
            }
            // Built once and signed over exactly these bytes — a second serialisation is a second
            // set of bytes and the server hashes what arrived (결함 5).
            let body = serde_json::to_vec(&serde_json::Value::Object(body))
                .map_err(|e| RemoteAttachmentError::Runtime(e.to_string()))?;

            let ts_ms = chrono::Utc::now().timestamp_millis();
            let authorization = crate::auth::lease::device_auth_header(
                &self.identity,
                &request.deployment_id,
                &self.device_id,
                ts_ms,
                "POST",
                &path,
                &body,
            )
            .map_err(|e| RemoteAttachmentError::Runtime(e.to_string()))?;

            let base = crate::auth::pairing::HttpPairingApi::base(&request.deployment_id)
                .map_err(|e| RemoteAttachmentError::Unreachable(e.to_string()))?;
            let client = crate::http::builder()
                .timeout(std::time::Duration::from_secs(20))
                .build()
                .map_err(|e| RemoteAttachmentError::Unreachable(e.to_string()))?;
            let response = client
                .post(format!("{base}{path}"))
                .header("Authorization", authorization)
                .header("X-Org-Id", &self.org_id)
                .header("content-type", "application/json")
                .body(body)
                .send()
                .await
                .map_err(|e| RemoteAttachmentError::Unreachable(e.to_string()))?;
            let status = response.status().as_u16();
            if !(200..300).contains(&status) {
                return Err(match status {
                    404 => RemoteAttachmentError::NotFound,
                    413 => RemoteAttachmentError::Limit(format!("HTTP {status}")),
                    _ => RemoteAttachmentError::Unreachable(format!("HTTP {status}")),
                });
            }
            let payload: serde_json::Value = response
                .json()
                .await
                .map_err(|e| RemoteAttachmentError::Unreachable(e.to_string()))?;
            let data = payload.get("data").cloned().unwrap_or(serde_json::Value::Null);
            if request.direction == Direction::Delete {
                // Nothing to fetch: the server deleted the row and the object itself.
                return Ok(Presign {
                    url: String::new(),
                    size_bytes: 0,
                });
            }
            let url = data
                .get("url")
                .and_then(|v| v.as_str())
                .ok_or_else(|| RemoteAttachmentError::Unreachable("presign 응답에 URL 이 없습니다".into()))?;
            Ok(Presign {
                url: url.to_string(),
                size_bytes: data.get("sizeBytes").and_then(|v| v.as_u64()).unwrap_or(0),
            })
        })
    }
}
