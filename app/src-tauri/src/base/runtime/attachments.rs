//! The per-conversation attachment store (RLY-3-5).
//!
//! Two kinds of file end up in a conversation, and design §3 row "첨부·미리보기" keeps them apart:
//!
//!  - **The browser's computer.** A drop or a paste is bytes with no path, and the runner on this
//!    machine can only open a path. So the bytes are *uploaded* — `attachment.put`, chunked,
//!    sealed like every other command — and land in this app's own data directory. §5's second
//!    paragraph is the rule the upload exists to satisfy: a browser-side file is usable only after
//!    it has been uploaded, and it is referred to by an **attachment id**, never by a path.
//!  - **The agent's computer.** The file is already here, so nothing is uploaded; the user picks
//!    it in the native file dialog (`attachment.pick`), and what the dialog returned is still
//!    checked against the registered project roots before it is copied. "허용된 프로젝트 안에서
//!    별도로 선택" — the picker is the input, the sandbox is the boundary, and a page can supply
//!    neither.
//!
//! Both paths end in the same place: a row in `attachments`, a file under
//! `<data>/deployments/<encoded id>/attachments/<conversation>/<attachmentId>`, and an `att_` id
//! the browser holds. **No absolute path ever crosses the protocol**, in either direction — the
//! list is masked, the preview carries bytes rather than a location, and `conversation.prompt`
//! takes ids which this module resolves to paths on the way into `sessions::send_prompt`.
//!
//! ## Why the files are not in SQLite
//!
//! A screenshot is megabytes and the database is on the write path of every command. Keeping the
//! bytes beside the row costs one `remove_dir_all` at cleanup time and buys a store that does not
//! grow the file every event is appended to.
//!
//! ## Ceilings
//!
//! Per conversation: [`MAX_FILES`], [`MAX_FILE_BYTES`], [`MAX_CONVERSATION_BYTES`]. Per origin:
//! [`MAX_ORIGIN_FILES`], [`MAX_ORIGIN_BYTES`] — the page names the conversation, so a per-
//! conversation limit alone is one a page can multiply (S-31). All are checked **before the file is
//! created**, so a caller that loops on a refusal writes nothing at all.
//!
//! ## Where the files are
//!
//! `<data>/origins/<origin>/attachments/<sha256(conversationId)>/<sha256(attachmentId)>`, in
//! lower-case hex (S-31). No id the page chose is a path component, and two ids that differ only
//! in case — two rows — are two files even on a case-insensitive volume. The directories are
//! owner-only. They go with their conversation (`conversation.remove`), and every file — a
//! conversation's or the composer's bucket's — goes at the first start after it is [`TTL_MS`] old.
//!
//! ## Sealed at rest (S-18)
//!
//! The stored file is a run of frames, each a big-endian `u32` length and one chunk sealed under the
//! storage key with `(origin, attachmentId, frame index)` in its associated data — a frame moved to
//! another file or another place in this one does not open. Nothing in the store is in the clear.
//!
//! A runner opens a path, so a turn that names attachments gets plaintext copies made for it alone
//! ([`materialize`]): `0600` files in a `0700` folder of its own under the origin's `scratch/`, named
//! by a fresh UUID — where a one-shot turn already writes its output. The copies go when the turn
//! ends ([`TurnCopies`]' drop; a resident session's turn through [`hold`] and [`session_turn`]),
//! when the conversation is removed, and at start-up with the rest of `scratch/`
//! (`oneshot::sweep_scratch`). Files an earlier build stored in the clear are sealed at start-up
//! ([`seal_plaintext_files`]).

use std::path::{Path, PathBuf};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use rusqlite::OptionalExtension;
use sha2::{Digest, Sha256};

use super::context::{OriginFile, RuntimeContext, RuntimeError};
use super::protocol::reject;
use super::{picked, sandbox};

/// Most files one conversation may carry.
pub const MAX_FILES: usize = 10;
/// Most one attachment may be.
pub const MAX_FILE_BYTES: u64 = 25 * 1024 * 1024;
/// Most one conversation's attachments may be, together.
pub const MAX_CONVERSATION_BYTES: u64 = 100 * 1024 * 1024;
/// Most files one origin may hold across all its conversations (S-31).
pub const MAX_ORIGIN_FILES: usize = 200;
/// Most one origin's attachments may be, together (S-31).
pub const MAX_ORIGIN_BYTES: u64 = 500 * 1024 * 1024;
/// Most one `attachment.put` chunk may carry, after base64url decoding. The browser sends 256 KiB
/// chunks; the loopback body cap for the command route (1 MiB) is the outer bound, and this is the
/// inner one — checked **after** the frame is opened, because a cap on the ciphertext is not a cap
/// on the plaintext.
pub const MAX_CHUNK_BYTES: usize = 256 * 1024;
/// Most a preview may answer with, either as text or as base64 image bytes.
pub const MAX_PREVIEW_BYTES: u64 = 64 * 1024;
/// How long an attachment lives once its conversation is gone. The sweep is by age as well as by
/// orphanhood, because the composer's control-conversation bucket (`"-"`) has no conversation to
/// outlive.
pub const TTL_MS: u64 = 24 * 60 * 60 * 1000;

/// Why an attachment operation did not happen.
#[derive(Debug)]
pub enum AttachmentError {
    /// No such attachment under this `(deployment, attachmentId)` — including another server's id
    /// and an upload that never completed. One code for all of them (D8).
    NotFound,
    /// A ceiling would have been passed. Nothing was written.
    Limit(String),
    /// The finished file does not hash to what the sender declared. The partial is gone.
    ChecksumMismatch,
    /// The native file dialog could not be put up, or the user closed it. Design §8: this is never
    /// turned into an approval and never into a silent failure.
    NeedsTargetComputer,
    /// The runtime refused it — a malformed chunk, a file outside every registered root, an I/O
    /// failure. `message` is shown as-is.
    Rejected(String),
    Storage(RuntimeError),
}

impl AttachmentError {
    pub fn code(&self) -> &'static str {
        match self {
            AttachmentError::NotFound => reject::ATTACHMENT_NOT_FOUND,
            AttachmentError::Limit(_) => reject::ATTACHMENT_LIMIT,
            AttachmentError::ChecksumMismatch => reject::ATTACHMENT_CHECKSUM_MISMATCH,
            AttachmentError::NeedsTargetComputer => reject::NATIVE_CONFIRM_REQUIRED,
            AttachmentError::Rejected(_) => reject::RUNTIME,
            AttachmentError::Storage(_) => reject::STORAGE_UNAVAILABLE,
        }
    }

    pub fn message(&self) -> String {
        match self {
            AttachmentError::NotFound => "첨부 파일을 찾을 수 없습니다.".to_string(),
            AttachmentError::Limit(m) => m.clone(),
            AttachmentError::ChecksumMismatch => {
                "첨부 파일이 전송 중 손상되었습니다. 다시 첨부해 주세요.".to_string()
            }
            AttachmentError::NeedsTargetComputer => {
                "대상 컴퓨터에서 파일을 선택해야 합니다.".to_string()
            }
            AttachmentError::Rejected(m) => m.clone(),
            AttachmentError::Storage(e) => e.to_string(),
        }
    }
}

impl std::fmt::Display for AttachmentError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message())
    }
}

impl std::error::Error for AttachmentError {}

impl From<RuntimeError> for AttachmentError {
    fn from(e: RuntimeError) -> Self {
        AttachmentError::Storage(e)
    }
}

/// One row, as the app holds it. The path is private to this module — it is the value design §5
/// forbids on the wire, so it is not in [`Attachment::to_json`] — and the file there is sealed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attachment {
    pub attachment_id: String,
    pub conversation_id: String,
    pub name: String,
    pub mime: String,
    pub size: u64,
    pub sha256: String,
    pub received_chunks: u32,
    pub chunk_count: u32,
    path: PathBuf,
    pub created_at: String,
}

impl Attachment {
    pub fn complete(&self) -> bool {
        self.chunk_count > 0 && self.received_chunks >= self.chunk_count
    }

    /// The sealed file on this disk. Read through [`read_whole`]; a runner gets a copy
    /// ([`materialize`]).
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// One entry of `attachment.list`. No path, no digest — the browser needs to draw a chip, and
    /// a chip is a name, a type, a size and whether the upload finished.
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "attachmentId": self.attachment_id,
            "name": self.name,
            "mime": self.mime,
            "size": self.size,
            "complete": self.complete(),
        })
    }
}

/// One chunk of one upload, as `attachment.put` carries it.
pub struct PutChunk<'a> {
    pub attachment_id: &'a str,
    pub filename: &'a str,
    pub mime_type: &'a str,
    pub byte_length: u64,
    /// base64url, no padding, of the **whole file's** SHA-256. Repeated on every chunk so the last
    /// one is checked against a value that was fixed before any byte arrived.
    pub sha256: &'a str,
    pub chunk_index: u32,
    pub chunk_count: u32,
    /// base64url, no padding, of this chunk's bytes.
    pub data: &'a str,
}

/// What one `attachment.put` answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PutOutcome {
    pub attachment_id: String,
    pub complete: bool,
    pub received_chunks: u32,
}

impl PutOutcome {
    pub fn to_json(&self) -> serde_json::Value {
        if self.complete {
            serde_json::json!({ "attachmentId": self.attachment_id, "complete": true })
        } else {
            serde_json::json!({
                "attachmentId": self.attachment_id,
                "complete": false,
                "receivedChunks": self.received_chunks,
            })
        }
    }
}

// ---------------------------------------------------------------------------
// Paths
// ---------------------------------------------------------------------------

/// Lower-case hex SHA-256 of an id: the path component that stands for it (S-31).
fn digest_name(id: &str) -> String {
    Sha256::digest(id.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

/// `<data>/origins/<encoded origin>/attachments/<sha256(conversationId)>/`.
fn conversation_dir(ctx: &dyn RuntimeContext, deployment_id: &str, conversation_id: &str) -> PathBuf {
    ctx.origin_file(deployment_id, OriginFile::Attachments)
        .join(digest_name(conversation_id))
}

/// The file for one attachment: `…/<sha256(conversationId)>/<sha256(attachmentId)>`. No id the page
/// chose is a path component, whatever characters or case it carries.
fn file_path(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    conversation_id: &str,
    attachment_id: &str,
) -> PathBuf {
    conversation_dir(ctx, deployment_id, conversation_id).join(digest_name(attachment_id))
}

/// Creates the directory for `path` owner-only (S-20, S-31).
async fn create_parent(path: &Path) -> Result<(), AttachmentError> {
    let Some(parent) = path.parent() else { return Ok(()) };
    crate::storage::create_private_dir(parent)
        .map_err(|e| AttachmentError::Rejected(format!("첨부 폴더를 만들지 못했습니다: {e}")))
}

/// The ceilings an upload of `size` bytes into `conversation_id` must fit under, per conversation
/// and per origin — checked before a byte is written.
fn check_ceilings(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    conversation_id: &str,
    size: u64,
) -> Result<(), AttachmentError> {
    if size > MAX_FILE_BYTES {
        return Err(AttachmentError::Limit(format!(
            "첨부 파일이 너무 큽니다 (최대 {} MiB).",
            MAX_FILE_BYTES / (1024 * 1024)
        )));
    }
    let siblings = list(ctx, deployment_id, conversation_id)?;
    if siblings.len() >= MAX_FILES {
        return Err(AttachmentError::Limit(format!(
            "한 대화에는 첨부를 {MAX_FILES}개까지 넣을 수 있습니다."
        )));
    }
    let used: u64 = siblings.iter().map(|a| a.size).sum();
    if used + size > MAX_CONVERSATION_BYTES {
        return Err(AttachmentError::Limit(format!(
            "이 대화의 첨부 용량이 가득 찼습니다 (최대 {} MiB).",
            MAX_CONVERSATION_BYTES / (1024 * 1024)
        )));
    }
    let (files, bytes): (i64, i64) = {
        let storage = ctx.storage()?;
        storage
            .conn()
            .query_row(
                "SELECT COUNT(*), COALESCE(SUM(size), 0) FROM attachments WHERE origin = ?1",
                rusqlite::params![deployment_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(|e| sql("count origin attachments", e))?
    };
    if files.max(0) as usize >= MAX_ORIGIN_FILES || bytes.max(0) as u64 + size > MAX_ORIGIN_BYTES {
        return Err(AttachmentError::Limit(
            "이 화면의 첨부 용량이 가득 찼습니다. 쓰지 않는 대화를 삭제하세요.".to_string(),
        ));
    }
    Ok(())
}

/// A fresh `att_` id: the prefix plus 128 bits, base64url — the shape `check-fixtures.mjs`
/// enforces on every id in the contract.
pub fn new_id() -> String {
    let bytes = uuid::Uuid::new_v4().into_bytes();
    format!("att_{}", URL_SAFE_NO_PAD.encode(bytes))
}

// ---------------------------------------------------------------------------
// Reading
// ---------------------------------------------------------------------------

const COLUMNS: &str = "attachment_id, conversation_id, name_blob, mime, size, sha256, \
                       received_chunks, chunk_count, path, created_at";

/// The `attachments` table name, as used for the blob AAD.
const ATTACHMENTS_TABLE: &str = "attachments";

/// One row with its name still sealed — opening it needs the storage guard, which the row mapper
/// does not hold.
type SealedAttachment = (Attachment, Vec<u8>);

/// `offset` is where the [`COLUMNS`] start in the row.
fn read_row_at(row: &rusqlite::Row<'_>, offset: usize) -> rusqlite::Result<SealedAttachment> {
    Ok((
        Attachment {
            attachment_id: row.get(offset)?,
            conversation_id: row.get(offset + 1)?,
            name: String::new(),
            mime: row.get(offset + 3)?,
            size: row.get::<_, i64>(offset + 4)?.max(0) as u64,
            sha256: row.get(offset + 5)?,
            received_chunks: row.get::<_, i64>(offset + 6)?.max(0) as u32,
            chunk_count: row.get::<_, i64>(offset + 7)?.max(0) as u32,
            path: PathBuf::from(row.get::<_, String>(offset + 8)?),
            created_at: row.get(offset + 9)?,
        },
        row.get(offset + 2)?,
    ))
}

fn read_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<SealedAttachment> {
    read_row_at(row, 0)
}

/// Opens the sealed file name (S-18: the name the page gave is business data, like the bytes'
/// meaning). An unreadable one is shown as nameless rather than failing the read.
fn with_name(
    storage: &super::context::StorageRef<'_>,
    deployment_id: &str,
    (mut attachment, blob): SealedAttachment,
) -> Attachment {
    attachment.name = storage
        .decrypt_blob(
            ATTACHMENTS_TABLE,
            "name_blob",
            &[deployment_id, attachment.attachment_id.as_str()],
            &blob,
        )
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .unwrap_or_default();
    attachment
}

fn sql(context: &str, e: rusqlite::Error) -> AttachmentError {
    AttachmentError::Storage(RuntimeError::Storage(crate::storage::StorageError::Sqlite {
        context: context.to_string(),
        source: e,
    }))
}

/// One attachment, by the id the browser holds. The `(deployment, id)` pair is the key, never the
/// id alone (D8).
pub fn get(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    attachment_id: &str,
) -> Result<Attachment, AttachmentError> {
    let storage = ctx.storage()?;
    storage
        .conn()
        .query_row(
            &format!("SELECT {COLUMNS} FROM attachments WHERE origin = ?1 AND attachment_id = ?2"),
            rusqlite::params![deployment_id, attachment_id],
            |row| read_row(row),
        )
        .optional()
        .map_err(|e| sql("read attachment", e))?
        .map(|sealed| with_name(&storage, deployment_id, sealed))
        .ok_or(AttachmentError::NotFound)
}

/// Every attachment of one conversation, oldest first.
pub fn list(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    conversation_id: &str,
) -> Result<Vec<Attachment>, AttachmentError> {
    let storage = ctx.storage()?;
    let mut stmt = storage
        .conn()
        .prepare(&format!(
            "SELECT {COLUMNS} FROM attachments
              WHERE origin = ?1 AND conversation_id = ?2
              ORDER BY created_at, attachment_id"
        ))
        .map_err(|e| sql("prepare attachment list", e))?;
    let rows = stmt
        .query_map(rusqlite::params![deployment_id, conversation_id], |row| {
            read_row(row)
        })
        .map_err(|e| sql("query attachment list", e))?;
    let mut out = Vec::new();
    for row in rows {
        let sealed = row.map_err(|e| sql("read attachment row", e))?;
        out.push(with_name(&storage, deployment_id, sealed));
    }
    Ok(out)
}

/// The rows behind a `conversation.prompt`'s `attachmentIds`, in the order the browser named them.
///
/// Every id has to be **this server's**, **this conversation's** and **complete**; anything else is
/// [`AttachmentError::NotFound`], which is what keeps one conversation's id from reaching another's
/// bytes and a half-uploaded file from reaching a runner. For a path that reads the bytes itself (an
/// HTTP model, plan P4 §3.2, through [`read_whole`]); a runner that opens files gets
/// [`materialize`]'s copies.
pub fn rows_for(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    conversation_id: &str,
    ids: &[impl AsRef<str>],
) -> Result<Vec<Attachment>, AttachmentError> {
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        let row = get(ctx, deployment_id, id.as_ref())?;
        if row.conversation_id != conversation_id || !row.complete() {
            return Err(AttachmentError::NotFound);
        }
        if !row.path.exists() {
            return Err(AttachmentError::NotFound);
        }
        out.push(row);
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Sealed bytes (S-18)
// ---------------------------------------------------------------------------

/// The "column" a file's frames are sealed under — part of each frame's associated data, beside the
/// table and `(origin, attachmentId, frame index)`.
const FILE_AAD: &str = "file";

/// One frame: a chunk sealed for its place in its file, behind its length.
fn seal_frame(
    storage: &crate::storage::Storage,
    deployment_id: &str,
    attachment_id: &str,
    index: u64,
    plain: &[u8],
) -> Result<Vec<u8>, AttachmentError> {
    let sealed = storage
        .encrypt_blob(ATTACHMENTS_TABLE, FILE_AAD, &[deployment_id, attachment_id, &index.to_string()], plain)
        .map_err(|e| AttachmentError::Storage(RuntimeError::Storage(e)))?;
    let mut out = Vec::with_capacity(4 + sealed.len());
    out.extend_from_slice(&(sealed.len() as u32).to_be_bytes());
    out.extend_from_slice(&sealed);
    Ok(out)
}

/// The first frame of `bytes` and what follows it, or `None` when it is not a whole frame.
fn split_frame(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
    let len = u32::from_be_bytes(bytes.get(..4)?.try_into().ok()?) as usize;
    let end = 4usize.checked_add(len)?;
    Some((bytes.get(4..end)?, &bytes[end..]))
}

fn unreadable() -> AttachmentError {
    AttachmentError::Rejected("첨부 파일을 읽지 못했습니다.".to_string())
}

/// The plaintext of sealed `bytes`, at most `cap` bytes of it when given.
fn open_frames(
    storage: &crate::storage::Storage,
    deployment_id: &str,
    attachment_id: &str,
    bytes: &[u8],
    cap: Option<u64>,
) -> Result<Vec<u8>, AttachmentError> {
    let mut out = Vec::new();
    let mut rest = bytes;
    let mut index = 0u64;
    while !rest.is_empty() && cap.is_none_or(|cap| (out.len() as u64) < cap) {
        let (frame, after) = split_frame(rest).ok_or_else(unreadable)?;
        let plain = storage
            .decrypt_blob(ATTACHMENTS_TABLE, FILE_AAD, &[deployment_id, attachment_id, &index.to_string()], frame)
            .map_err(|_| unreadable())?;
        out.extend_from_slice(&plain);
        rest = after;
        index += 1;
    }
    if let Some(cap) = cap {
        out.truncate(cap as usize);
    }
    Ok(out)
}

/// How many plaintext bytes the sealed file at `path` holds, from its frame headers alone, and how
/// many frames. A missing file is empty.
fn sealed_extent(path: &Path) -> std::io::Result<(u64, u64)> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((0, 0)),
        Err(e) => return Err(e),
    };
    let (mut plain, mut frames) = (0u64, 0u64);
    let mut header = [0u8; 4];
    loop {
        match file.read_exact(&mut header) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok((plain, frames)),
            Err(e) => return Err(e),
        }
        let len = u32::from_be_bytes(header) as u64;
        plain += len.saturating_sub(crate::storage::db::SEAL_OVERHEAD as u64);
        frames += 1;
        file.seek(SeekFrom::Current(len as i64))?;
    }
}

/// Up to `cap` bytes (all of them when `None`) of one attachment, opened from its sealed file.
pub fn read_plain(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    row: &Attachment,
    cap: Option<u64>,
) -> Result<Vec<u8>, AttachmentError> {
    let bytes = std::fs::read(&row.path)
        .map_err(|e| AttachmentError::Rejected(format!("첨부 파일을 열지 못했습니다: {e}")))?;
    let storage = ctx.storage()?;
    open_frames(&storage, deployment_id, &row.attachment_id, &bytes, cap)
}

/// All of one finished attachment, checked against the size and digest it was stored under — a
/// file that lost or gained a frame, or was swapped for another, is refused rather than handed on.
pub fn read_whole(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    row: &Attachment,
) -> Result<Vec<u8>, AttachmentError> {
    let bytes = read_plain(ctx, deployment_id, row, None)?;
    if bytes.len() as u64 != row.size || URL_SAFE_NO_PAD.encode(Sha256::digest(&bytes)) != row.sha256 {
        return Err(AttachmentError::ChecksumMismatch);
    }
    Ok(bytes)
}

/// The plaintext copies of one turn's attachments, in a folder of their own; dropping this removes
/// them (S-18).
#[derive(Debug)]
pub struct TurnCopies {
    dir: PathBuf,
    paths: Vec<PathBuf>,
}

impl TurnCopies {
    /// The copies, in the order the ids were named.
    pub fn paths(&self) -> &[PathBuf] {
        &self.paths
    }
}

impl Drop for TurnCopies {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Plaintext copies of the attachments `ids` names, for one turn of a runner that opens files by
/// path: `<origin scratch>/<uuid v4>/<n>-<name>`, the folder `0700` and each file `0600`, made new.
/// The ids are checked as [`rows_for`] checks them and each file as [`read_whole`] does; a failure
/// leaves nothing behind.
pub fn materialize(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    conversation_id: &str,
    ids: &[impl AsRef<str>],
) -> Result<TurnCopies, AttachmentError> {
    let rows = rows_for(ctx, deployment_id, conversation_id, ids)?;
    let dir = ctx
        .origin_file(deployment_id, OriginFile::Scratch)
        .join(uuid::Uuid::new_v4().simple().to_string());
    let failed = |e: std::io::Error| AttachmentError::Rejected(format!("첨부 파일을 준비하지 못했습니다: {e}"));
    crate::storage::create_private_dir(&dir).map_err(failed)?;
    // Made before the first file, so a failure part-way removes what was written.
    let mut copies = TurnCopies { dir, paths: Vec::with_capacity(rows.len()) };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // The leaf's own mode, whatever the parents were made with.
        std::fs::set_permissions(&copies.dir, std::fs::Permissions::from_mode(0o700)).map_err(failed)?;
    }
    for (index, row) in rows.iter().enumerate() {
        let bytes = read_whole(ctx, deployment_id, row)?;
        // `safe_name` kept only a file name of plain characters, and the number in front keeps two
        // of one name apart and none of them `.` or `..`.
        let name = if row.name.is_empty() { "file" } else { row.name.as_str() };
        let path = copies.dir.join(format!("{}-{name}", index + 1));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        use std::io::Write;
        options.open(&path).and_then(|mut file| file.write_all(&bytes)).map_err(failed)?;
        copies.paths.push(path);
    }
    Ok(copies)
}

// ---------------------------------------------------------------------------
// A resident session's turn copies
// ---------------------------------------------------------------------------

/// One turn's copies, held for a resident session until its turn ends.
struct Held {
    token: u64,
    conversation_id: String,
    session_id: String,
    /// Whether the session has been seen running since this was held: an idle report before that
    /// (a handshake finishing while the prompt was parked) is not this turn's end.
    running: bool,
    _copies: TurnCopies,
}

/// The held copies, by the origin's scratch folder — one per context and origin, so two contexts in
/// one process (the tests) never release each other's.
fn held() -> &'static std::sync::Mutex<std::collections::HashMap<PathBuf, Vec<Held>>> {
    static HELD: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<PathBuf, Vec<Held>>>> =
        std::sync::OnceLock::new();
    HELD.get_or_init(Default::default)
}

/// Keeps `copies` until the turn of `session_id` (a resident session of `conversation_id`) that is
/// about to be prompted ends. Answers a token for [`unhold`], for a prompt that was not sent.
pub fn hold(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    conversation_id: &str,
    session_id: &str,
    copies: TurnCopies,
) -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let token = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let key = ctx.origin_file(deployment_id, OriginFile::Scratch);
    held().lock().expect("held copies").entry(key).or_default().push(Held {
        token,
        conversation_id: conversation_id.to_string(),
        session_id: session_id.to_string(),
        running: false,
        _copies: copies,
    });
    token
}

/// Lets go of what [`hold`] kept under `token`.
pub fn unhold(ctx: &dyn RuntimeContext, deployment_id: &str, token: u64) {
    let key = ctx.origin_file(deployment_id, OriginFile::Scratch);
    if let Some(list) = held().lock().expect("held copies").get_mut(&key) {
        list.retain(|h| h.token != token);
    }
}

/// Where a resident session's turn stands, as far as its copies are concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionTurn {
    /// A turn is in flight.
    Running,
    /// The session is waiting for a prompt: a turn that was running is over.
    Idle,
    /// The child exited or failed: no turn of it will read anything again.
    Gone,
}

/// A resident session's status changed (`sessions::emit_update`): its copies go when the turn they
/// were made for is over, or with the session.
pub fn session_turn(ctx: &dyn RuntimeContext, deployment_id: &str, session_id: &str, turn: SessionTurn) {
    let key = ctx.origin_file(deployment_id, OriginFile::Scratch);
    let mut all = held().lock().expect("held copies");
    let Some(list) = all.get_mut(&key) else { return };
    let gone: Vec<Held> = match turn {
        SessionTurn::Running => {
            list.iter_mut().filter(|h| h.session_id == session_id).for_each(|h| h.running = true);
            Vec::new()
        }
        SessionTurn::Idle => {
            let (gone, kept) = std::mem::take(list).into_iter().partition(|h| h.session_id == session_id && h.running);
            *list = kept;
            gone
        }
        SessionTurn::Gone => {
            let (gone, kept) = std::mem::take(list).into_iter().partition(|h| h.session_id == session_id);
            *list = kept;
            gone
        }
    };
    drop(all);
    drop(gone);
}

/// Lets go of every copy held for `conversation_id` — the conversation is being removed.
fn release_conversation(ctx: &dyn RuntimeContext, deployment_id: &str, conversation_id: &str) {
    let key = ctx.origin_file(deployment_id, OriginFile::Scratch);
    let gone: Vec<Held> = {
        let mut all = held().lock().expect("held copies");
        let Some(list) = all.get_mut(&key) else { return };
        let (gone, kept) = std::mem::take(list).into_iter().partition(|h| h.conversation_id == conversation_id);
        *list = kept;
        gone
    };
    drop(gone);
}

// ---------------------------------------------------------------------------
// Upload
// ---------------------------------------------------------------------------

/// Takes one chunk. Returns `complete: true` only on the last chunk of a file whose digest matches.
///
/// Chunks must arrive **in order**: `chunk_index` has to equal how many chunks have already landed.
/// Appending out of order would mean either holding the whole file in memory or seeking into a
/// sparse file, and both make "what is on disk" something other than "what has been verified".
pub async fn put(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    conversation_id: &str,
    chunk: PutChunk<'_>,
) -> Result<PutOutcome, AttachmentError> {
    if chunk.chunk_count == 0 || chunk.chunk_index >= chunk.chunk_count {
        return Err(AttachmentError::Rejected(
            "첨부 조각 번호가 올바르지 않습니다.".to_string(),
        ));
    }
    if !chunk.attachment_id.starts_with("att_")
        || !super::config::is_safe_component(chunk.attachment_id)
        || !super::config::is_safe_component(conversation_id)
    {
        return Err(AttachmentError::Rejected(
            "첨부 ID 형식이 올바르지 않습니다.".to_string(),
        ));
    }
    let bytes = URL_SAFE_NO_PAD
        .decode(chunk.data.as_bytes())
        .map_err(|_| AttachmentError::Rejected("첨부 조각을 읽지 못했습니다.".to_string()))?;
    // After the AEAD, not before: the transport's 1 MiB body cap bounds the ciphertext, and a
    // sender that compressed well could still hand over a much larger plaintext.
    if bytes.len() > MAX_CHUNK_BYTES {
        return Err(AttachmentError::Limit(format!(
            "첨부 조각이 너무 큽니다 (최대 {} KiB).",
            MAX_CHUNK_BYTES / 1024
        )));
    }

    let existing = match get(ctx, deployment_id, chunk.attachment_id) {
        Ok(row) => Some(row),
        Err(AttachmentError::NotFound) => None,
        Err(e) => return Err(e),
    };

    let row = match existing {
        Some(row) => {
            if row.conversation_id != conversation_id {
                // The id belongs to another conversation on this server. Same answer as another
                // server's id: the caller learns nothing about what exists.
                return Err(AttachmentError::NotFound);
            }
            if row.complete() {
                return Err(AttachmentError::Rejected(
                    "이미 업로드가 끝난 첨부입니다.".to_string(),
                ));
            }
            if chunk.chunk_index != row.received_chunks {
                return Err(AttachmentError::Rejected(format!(
                    "첨부 조각 순서가 어긋났습니다 ({}번을 기다리는 중).",
                    row.received_chunks
                )));
            }
            row
        }
        None => {
            if chunk.chunk_index != 0 {
                return Err(AttachmentError::NotFound);
            }
            create(ctx, deployment_id, conversation_id, &chunk).await?
        }
    };

    // Never past what was declared. A sender that under-declared `byteLength` to slip past the
    // quota is stopped here rather than at the digest, which is the check that costs nothing.
    let (written, frames) = sealed_extent(&row.path).unwrap_or((u64::MAX, 0));
    if written.saturating_add(bytes.len() as u64) > row.size {
        discard(ctx, deployment_id, &row);
        return Err(AttachmentError::Limit(
            "첨부 파일이 신고한 크기를 넘었습니다.".to_string(),
        ));
    }

    // Sealed before it touches the disk (S-18), as the frame after the ones already there.
    let frame = {
        let storage = ctx.storage()?;
        seal_frame(&storage, deployment_id, chunk.attachment_id, frames, &bytes)?
    };
    append(&row.path, &frame).await.map_err(|e| {
        AttachmentError::Rejected(format!("첨부 파일을 저장하지 못했습니다: {e}"))
    })?;

    let received = row.received_chunks + 1;
    bump(ctx, deployment_id, chunk.attachment_id, received)?;

    if received < chunk.chunk_count {
        return Ok(PutOutcome {
            attachment_id: chunk.attachment_id.to_string(),
            complete: false,
            received_chunks: received,
        });
    }

    // Last chunk. The digest is of what is actually on disk, so a chunk that was silently
    // truncated, reordered by a retry, or swapped for another file's bytes fails here.
    let stored = read_plain(ctx, deployment_id, &row, None);
    let matches = stored.as_ref().is_ok_and(|bytes| {
        bytes.len() as u64 == row.size && URL_SAFE_NO_PAD.encode(Sha256::digest(bytes)) == chunk.sha256
    });
    if !matches {
        discard(ctx, deployment_id, &row);
        return Err(AttachmentError::ChecksumMismatch);
    }

    Ok(PutOutcome {
        attachment_id: chunk.attachment_id.to_string(),
        complete: true,
        received_chunks: received,
    })
}

/// Checks the conversation's ceilings, then writes the row and an empty file.
///
/// The order matters: every refusal below happens before `create_dir_all`, so a rejected upload
/// leaves nothing behind — not a row, not a directory, not a zero-length file.
async fn create(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    conversation_id: &str,
    chunk: &PutChunk<'_>,
) -> Result<Attachment, AttachmentError> {
    if chunk.sha256.trim().is_empty() {
        return Err(AttachmentError::Rejected(
            "첨부 파일의 체크섬이 없습니다.".to_string(),
        ));
    }
    // Count and insert as one step (P3 verification F6): `attachment.*` commands run lane-free, so
    // without this, concurrent first chunks all count the rows before any of them is inserted and
    // together pass the ceilings. Held across the file's creation too, so the order below holds.
    static CREATING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _creating = CREATING.lock().await;
    check_ceilings(ctx, deployment_id, conversation_id, chunk.byte_length)?;

    let path = file_path(ctx, deployment_id, conversation_id, chunk.attachment_id);
    create_parent(&path).await?;
    tokio::fs::write(&path, b"")
        .await
        .map_err(|e| AttachmentError::Rejected(format!("첨부 파일을 만들지 못했습니다: {e}")))?;

    let row = Attachment {
        attachment_id: chunk.attachment_id.to_string(),
        conversation_id: conversation_id.to_string(),
        name: safe_name(chunk.filename),
        mime: safe_mime(chunk.mime_type),
        size: chunk.byte_length,
        sha256: chunk.sha256.to_string(),
        received_chunks: 0,
        chunk_count: chunk.chunk_count,
        path,
        created_at: now_iso(ctx),
    };
    insert(ctx, deployment_id, &row)?;
    Ok(row)
}

fn insert(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    row: &Attachment,
) -> Result<(), AttachmentError> {
    let storage = ctx.storage()?;
    let name_blob = storage.encrypt_blob(
        ATTACHMENTS_TABLE,
        "name_blob",
        &[deployment_id, row.attachment_id.as_str()],
        row.name.as_bytes(),
    )
    .map_err(|e| AttachmentError::Storage(RuntimeError::Storage(e)))?;
    storage
        .conn()
        .execute(
            "INSERT INTO attachments
                 (origin, attachment_id, conversation_id, name_blob, mime, size, sha256,
                  received_chunks, chunk_count, path, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, ?8, ?9, ?10)",
            rusqlite::params![
                deployment_id,
                row.attachment_id,
                row.conversation_id,
                name_blob,
                row.mime,
                row.size as i64,
                row.sha256,
                row.chunk_count as i64,
                row.path.to_string_lossy().into_owned(),
                row.created_at,
            ],
        )
        .map_err(|e| sql("insert attachment", e))?;
    Ok(())
}

fn bump(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    attachment_id: &str,
    received: u32,
) -> Result<(), AttachmentError> {
    let storage = ctx.storage()?;
    storage
        .conn()
        .execute(
            "UPDATE attachments SET received_chunks = ?3
              WHERE origin = ?1 AND attachment_id = ?2",
            rusqlite::params![deployment_id, attachment_id, received as i64],
        )
        .map_err(|e| sql("update attachment", e))?;
    Ok(())
}

/// Removes one attachment: the row and the file, in that order.
pub async fn remove(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    attachment_id: &str,
) -> Result<(), AttachmentError> {
    let row = get(ctx, deployment_id, attachment_id)?;
    discard(ctx, deployment_id, &row);
    Ok(())
}

/// The row and the bytes, both gone. Used by [`remove`], by a checksum failure, by the sweep and by
/// [`seal_plaintext_files`].
///
/// Best effort on the filesystem half: a file that cannot be deleted is logged, because leaving
/// the row would make the id keep answering for bytes nobody can vouch for.
fn discard(ctx: &dyn RuntimeContext, deployment_id: &str, row: &Attachment) {
    if let Ok(storage) = ctx.storage() {
        if let Err(e) = storage.conn().execute(
            "DELETE FROM attachments WHERE origin = ?1 AND attachment_id = ?2",
            rusqlite::params![deployment_id, row.attachment_id],
        ) {
            eprintln!("[relay] 첨부 레코드 정리 실패: {e}");
        }
    }
    if row.path.exists() {
        if let Err(e) = std::fs::remove_file(&row.path) {
            eprintln!("[relay] 첨부 파일 정리 실패 ({}): {e}", row.path.display());
        }
    }
}

// ---------------------------------------------------------------------------
// Preview
// ---------------------------------------------------------------------------

/// A text excerpt or a small image, by id — never a path, in or out.
///
/// Three answers, and the third is not a failure: text gets `text` (+ `truncated`), an image small
/// enough to inline gets `thumbnailPng`, and everything else gets `previewable: false` so the
/// composer draws a file chip instead of guessing.
pub async fn preview(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    attachment_id: &str,
    max_bytes: Option<u64>,
) -> Result<serde_json::Value, AttachmentError> {
    let row = get(ctx, deployment_id, attachment_id)?;
    if !row.complete() {
        return Err(AttachmentError::NotFound);
    }
    let cap = max_bytes.unwrap_or(MAX_PREVIEW_BYTES).min(MAX_PREVIEW_BYTES);

    if is_text(&row.mime) {
        let bytes = read_plain(ctx, deployment_id, &row, Some(cap + 1))?;
        let truncated = bytes.len() as u64 > cap;
        let kept = &bytes[..bytes.len().min(cap as usize)];
        // Lossy on purpose: a "text/*" file that is not valid UTF-8 should still show something
        // rather than turn into an error the user cannot act on.
        return Ok(serde_json::json!({
            "mime": row.mime,
            "text": String::from_utf8_lossy(kept),
            "truncated": truncated,
        }));
    }

    if row.mime.starts_with("image/") {
        // base64 is 4 bytes out per 3 in, so this is the largest file whose encoding still fits
        // under the cap. No re-encoding happens here — this app carries no image codec, and
        // pulling one in to shrink a chip preview would be a decoder on attacker-supplied bytes.
        // The field name is the contract's; the `mime` beside it says what the bytes actually are.
        let inline_limit = cap / 4 * 3;
        if row.size <= inline_limit {
            let bytes = read_plain(ctx, deployment_id, &row, Some(row.size))?;
            return Ok(serde_json::json!({
                "mime": row.mime,
                "thumbnailPng": base64::engine::general_purpose::STANDARD.encode(bytes),
                "truncated": false,
            }));
        }
        return Ok(serde_json::json!({
            "mime": row.mime,
            "previewable": false,
            "truncated": true,
        }));
    }

    Ok(serde_json::json!({ "mime": row.mime, "previewable": false, "truncated": false }))
}

fn is_text(mime: &str) -> bool {
    mime.starts_with("text/")
        || matches!(
            mime,
            "application/json" | "application/xml" | "application/javascript" | "application/x-sh"
        )
}

// ---------------------------------------------------------------------------
// Files already on this computer
// ---------------------------------------------------------------------------

/// The native file dialog, then the sandbox, then a copy into the store.
///
/// Every one of those three is load-bearing:
///
///  - the **dialog** is the only input, so a page cannot name a file (design §8);
///  - `picked::remember_file` + the **sandbox** together mean the user's choice still has to land
///    inside one of the asking origin's own folders — design §3's "허용된 프로젝트 안에서 별도로 선택". A user
///    talked into picking `~/.ssh/id_rsa` in a persuasive dialog is refused anyway;
///  - the **copy** is what keeps the attachment id from being a live handle on a file the agent
///    may rewrite between the pick and the prompt.
pub async fn pick(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    conversation_id: &str,
) -> Result<Vec<Attachment>, AttachmentError> {
    let chosen = {
        // One dialog at a time (S-14); a second request while one is up is not stacked over it.
        let Some(_slot) = picked::open_dialog(ctx) else {
            return Err(AttachmentError::NeedsTargetComputer);
        };
        ctx.ui().pick_files("대화에 첨부할 파일 선택")
    };
    // Empty covers "the user cancelled" and "no dialog could be put up", reported the same way on
    // purpose: a remote caller must not be able to tell a refusal from an absent user.
    if chosen.is_empty() {
        return Err(AttachmentError::NeedsTargetComputer);
    }

    let mut stored = Vec::new();
    let mut refused = 0usize;
    for path in chosen {
        let raw = path.to_string_lossy().into_owned();
        // Same standing as a drop this app staged itself: the user physically selected it.
        picked::remember_file(deployment_id, &raw);
        if !picked::was_picked_file(deployment_id, &raw) {
            refused += 1;
            continue;
        }
        // The one allow-list in this app for "a path this machine may touch": the asking origin's
        // own folders (S-28). A file under one passes; anything else is refused and **not copied**.
        let Ok(resolved) = sandbox::ensure_allowed_cwd(ctx, deployment_id, &raw).await else {
            refused += 1;
            continue;
        };
        match adopt(ctx, deployment_id, conversation_id, &resolved).await {
            Ok(row) => stored.push(row),
            Err(AttachmentError::Limit(m)) => return Err(AttachmentError::Limit(m)),
            Err(e) => {
                eprintln!("[relay] 첨부 복사 실패: {e}");
                refused += 1;
            }
        }
    }

    if stored.is_empty() {
        let _ = refused;
        return Err(AttachmentError::Rejected(
            "등록된 프로젝트 폴더 안의 파일만 첨부할 수 있습니다.".to_string(),
        ));
    }
    Ok(stored)
}

/// Copies one already-resolved file into the store as a finished attachment.
async fn adopt(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    conversation_id: &str,
    source: &Path,
) -> Result<Attachment, AttachmentError> {
    // Read once, at most one byte past the ceiling, so what is checked is what is stored.
    let bytes = read_at_most(source, MAX_FILE_BYTES + 1).await?;
    let size = bytes.len() as u64;
    check_ceilings(ctx, deployment_id, conversation_id, size)?;

    let name = source
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".into());
    let id = new_id();
    let path = file_path(ctx, deployment_id, conversation_id, &id);
    create_parent(&path).await?;
    {
        let storage = ctx.storage()?;
        write_sealed(&storage, deployment_id, &id, &path, &bytes)
            .map_err(|e| AttachmentError::Rejected(format!("첨부 파일을 복사하지 못했습니다: {e}")))?;
    }
    let sha256 = URL_SAFE_NO_PAD.encode(Sha256::digest(&bytes));

    let row = Attachment {
        attachment_id: id,
        conversation_id: conversation_id.to_string(),
        name: safe_name(&name),
        mime: guess_mime(source),
        size,
        sha256,
        received_chunks: 1,
        chunk_count: 1,
        path,
        created_at: now_iso(ctx),
    };
    insert(ctx, deployment_id, &row)?;
    bump(ctx, deployment_id, &row.attachment_id, 1)?;
    Ok(row)
}

// ---------------------------------------------------------------------------
// Cleanup
// ---------------------------------------------------------------------------

/// Removes every attachment of one conversation — rows and files — as `conversation.remove` does
/// (S-18): the files of a conversation that is gone are not left to the next start-up sweep.
pub fn remove_conversation(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    conversation_id: &str,
) -> Result<(), AttachmentError> {
    {
        let storage = ctx.storage()?;
        storage
            .conn()
            .execute(
                "DELETE FROM attachments WHERE origin = ?1 AND conversation_id = ?2",
                rusqlite::params![deployment_id, conversation_id],
            )
            .map_err(|e| sql("remove conversation attachments", e))?;
    }
    // A resident session's turn copies go with it too.
    release_conversation(ctx, deployment_id, conversation_id);
    let dir = conversation_dir(ctx, deployment_id, conversation_id);
    if dir.exists() {
        std::fs::remove_dir_all(&dir)
            .map_err(|e| AttachmentError::Rejected(format!("첨부 폴더를 삭제하지 못했습니다: {e}")))?;
    }
    Ok(())
}

/// Deletes attachments whose conversation is gone, and anything past [`TTL_MS`].
///
/// Two reasons rather than one. A conversation that was removed takes its files with it — the id
/// that referred to them cannot be used again. And age ends every file, whichever conversation it
/// belongs to: nothing else deletes an attachment once its prompt is delivered (a turn works from
/// its own copy), so age is what frees the per-conversation and per-origin ceilings
/// (`check_ceilings`) for a conversation that lives on — and what ends a file dropped into a
/// composer (the control conversation, `"-"`, which is never removed) that the user then closed.
///
/// Run at startup rather than on a timer. The window a stale file is alive for is already a day;
/// a background tick would add a thread to shorten it by minutes.
pub async fn sweep(ctx: &dyn RuntimeContext) {
    let rows = match all_rows(ctx) {
        Ok(rows) => rows,
        Err(e) => {
            eprintln!("[relay] 첨부 정리 건너뜀: {e}");
            return;
        }
    };
    let now = ctx.now_ms();
    for (deployment_id, row, conversation_exists) in rows {
        let expired = created_ms(&row.created_at).is_some_and(|at| now.saturating_sub(at) > TTL_MS);
        let orphaned = !conversation_exists && !is_control_bucket(&row.conversation_id);
        if expired || orphaned {
            discard(ctx, &deployment_id, &row);
        }
    }
    prune_empty_dirs(ctx);
}

/// `plain` sealed into `path` as frames of at most [`MAX_CHUNK_BYTES`]: written beside it, then moved
/// over it, so a failure leaves whatever was there before.
fn write_sealed(
    storage: &crate::storage::Storage,
    deployment_id: &str,
    attachment_id: &str,
    path: &Path,
    plain: &[u8],
) -> Result<(), AttachmentError> {
    let mut sealed = Vec::with_capacity(plain.len() + plain.len() / MAX_CHUNK_BYTES * 32 + 32);
    for (index, chunk) in plain.chunks(MAX_CHUNK_BYTES).enumerate() {
        sealed.extend(seal_frame(storage, deployment_id, attachment_id, index as u64, chunk)?);
    }
    let failed = |e: std::io::Error| AttachmentError::Rejected(e.to_string());
    let tmp = path.with_extension("sealing");
    std::fs::write(&tmp, &sealed).map_err(failed)?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        failed(e)
    })
}

/// Seals what an earlier build stored in the clear (S-18): every attachment file whose first frame
/// does not open is read as plaintext, checked against its row's size and digest, sealed in place
/// and its plaintext gone. One that does not match its row, or an upload that never finished — its
/// chunks cannot be told apart any more — is removed with its row instead. Idempotent; run at
/// start-up before anything can read a file. Answers how many files it sealed and removed.
pub fn seal_plaintext_files(ctx: &dyn RuntimeContext) -> Result<(usize, usize), AttachmentError> {
    let (mut sealed, mut removed) = (0, 0);
    for (deployment_id, row, _) in all_rows(ctx)? {
        let Ok(bytes) = std::fs::read(&row.path) else { continue };
        let opens = {
            let storage = ctx.storage()?;
            bytes.is_empty() || open_frames(&storage, &deployment_id, &row.attachment_id, &bytes, Some(1)).is_ok()
        };
        if opens {
            continue;
        }
        let intact = row.complete()
            && bytes.len() as u64 == row.size
            && URL_SAFE_NO_PAD.encode(Sha256::digest(&bytes)) == row.sha256;
        if !intact {
            discard(ctx, &deployment_id, &row);
            removed += 1;
            continue;
        }
        let written = {
            let storage = ctx.storage()?;
            write_sealed(&storage, &deployment_id, &row.attachment_id, &row.path, &bytes)
        };
        match written {
            Ok(()) => sealed += 1,
            // Not left in the clear because it could not be sealed.
            Err(_) => {
                discard(ctx, &deployment_id, &row);
                removed += 1;
            }
        }
    }
    Ok((sealed, removed))
}

/// §2.3's reserved conversation id. Repeated here rather than imported from the transport, because
/// this module is runtime-side and the transport's copy is about envelopes.
const CONTROL_CONVERSATION: &str = "-";

/// Where an upload sent on `conversation_id` is kept: a conversation's own id, or — for the control
/// conversation (`"-"`, the composer before a conversation exists, and `runners.ask`) — a bucket of
/// the sending account's (security review M1): `"-"` for the app's own account, as before, and
/// `"-<account>"` for a server account. Conversation ids are `conv_…`, so no bucket is one.
pub fn bucket_of(conversation_id: &str, principal: Option<&str>) -> String {
    if conversation_id != CONTROL_CONVERSATION {
        return conversation_id.to_string();
    }
    match super::permissions::account_of(principal) {
        super::origins::LOCAL_ACCOUNT => CONTROL_CONVERSATION.to_string(),
        account => format!("{CONTROL_CONVERSATION}{account}"),
    }
}

/// Whether `conversation_id` names a control bucket ([`bucket_of`]) rather than a conversation.
pub fn is_control_bucket(conversation_id: &str) -> bool {
    conversation_id.starts_with(CONTROL_CONVERSATION)
}

/// Whether a page acting as `principal` may reach attachment `attachment_id` by its id alone
/// (`attachment.preview`, `attachment.remove`): it is in that account's control bucket, or in a
/// conversation that account may see (`conversations::visible_to`). Another account's attachment
/// answers like a missing one.
pub fn reachable_by(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    attachment_id: &str,
    principal: Option<&str>,
) -> Result<(), AttachmentError> {
    let row = get(ctx, deployment_id, attachment_id)?;
    let reachable = if is_control_bucket(&row.conversation_id) {
        row.conversation_id == bucket_of(CONTROL_CONVERSATION, principal)
    } else {
        super::conversations::visible_to(
            ctx,
            deployment_id,
            &row.conversation_id,
            super::permissions::account_of(principal),
        )
        .unwrap_or(false)
    };
    if reachable { Ok(()) } else { Err(AttachmentError::NotFound) }
}

type SweepRow = (String, Attachment, bool);

fn all_rows(ctx: &dyn RuntimeContext) -> Result<Vec<SweepRow>, AttachmentError> {
    let storage = ctx.storage()?;
    let mut stmt = storage
        .conn()
        .prepare(&format!(
            "SELECT origin, {COLUMNS},
                    EXISTS (SELECT 1 FROM conversations c
                             WHERE c.origin = attachments.origin
                               AND c.conversation_id = attachments.conversation_id)
               FROM attachments"
        ))
        .map_err(|e| sql("prepare attachment sweep", e))?;
    let rows = stmt
        .query_map([], |row| {
            let deployment_id: String = row.get(0)?;
            // The sweep needs the path and the conversation, never the name: left sealed.
            let (attachment, _name) = read_row_at(row, 1)?;
            let exists: i64 = row.get(11)?;
            Ok((deployment_id, attachment, exists != 0))
        })
        .map_err(|e| sql("query attachment sweep", e))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|e| sql("read attachment sweep row", e))?);
    }
    Ok(out)
}

/// Removes conversation directories that hold nothing. Cheap, and it keeps the store from growing
/// one empty folder per conversation the user ever opened.
fn prune_empty_dirs(ctx: &dyn RuntimeContext) {
    let Ok(storage) = ctx.storage() else { return };
    let mut stmt = match storage
        .conn()
        .prepare("SELECT DISTINCT origin FROM origins")
    {
        Ok(stmt) => stmt,
        Err(_) => return,
    };
    let ids: Vec<String> = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .map(|rows| rows.filter_map(Result::ok).collect())
        .unwrap_or_default();
    drop(stmt);
    drop(storage);

    for deployment_id in ids {
        let root = ctx.origin_file(&deployment_id, OriginFile::Attachments);
        let Ok(entries) = std::fs::read_dir(&root) else { continue };
        for entry in entries.flatten() {
            if entry.path().is_dir()
                && std::fs::read_dir(entry.path()).is_ok_and(|mut d| d.next().is_none())
            {
                let _ = std::fs::remove_dir(entry.path());
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------

async fn append(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use tokio::io::AsyncWriteExt;
    let mut file = tokio::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .await?;
    file.write_all(bytes).await?;
    file.flush().await
}

async fn read_at_most(path: &Path, cap: u64) -> Result<Vec<u8>, AttachmentError> {
    use tokio::io::AsyncReadExt;
    let file = tokio::fs::File::open(path).await.map_err(|e| {
        AttachmentError::Rejected(format!("첨부 파일을 열지 못했습니다: {e}"))
    })?;
    let mut out = Vec::new();
    file.take(cap)
        .read_to_end(&mut out)
        .await
        .map_err(|e| AttachmentError::Rejected(format!("첨부 파일을 읽지 못했습니다: {e}")))?;
    Ok(out)
}

/// Only the file name, and only characters that cannot walk out of a directory — the name came
/// from a dropped file, which is to say from outside. Kept from the desktop original verbatim,
/// because it is the same untrusted string.
fn safe_name(raw: &str) -> String {
    // Both separators, explicitly (RLY-5-7, 결함 B-3). `Path::file_name` knows only the host OS's
    // separator, so a Windows-style name arriving at a Unix relay — and a remote upload can come
    // from any machine — was one component: `..\..\Windows\x.png` became `..__..__Windows__x.png`.
    // Never exploitable (the name is a label; the file path is built from encoded ids), but it is a
    // label people read, and the rule is "only the file name" on every host.
    let last = raw.rsplit(['/', '\\']).next().unwrap_or(raw);
    let base = Path::new(last)
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".into());
    let cleaned: String = base
        .chars()
        .take(200)
        .map(|c| if c.is_alphanumeric() || "._- ".contains(c) { c } else { '_' })
        .collect();
    if cleaned.trim().is_empty() {
        "file".to_string()
    } else {
        cleaned
    }
}

/// A media type the app is willing to repeat back. Anything odd becomes the generic one rather
/// than travelling to a browser that might act on it.
fn safe_mime(raw: &str) -> String {
    let trimmed = raw.trim();
    let ok = !trimmed.is_empty()
        && trimmed.len() <= 100
        && trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "/-+.".contains(c));
    if ok {
        trimmed.to_ascii_lowercase()
    } else {
        "application/octet-stream".to_string()
    }
}

/// The media type of a file this machine already had. By extension only — the same table the
/// desktop app used, plus the text kinds a preview can show.
fn guess_mime(path: &Path) -> String {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "svg" => "image/svg+xml",
        "pdf" => "application/pdf",
        "json" => "application/json",
        "md" | "markdown" => "text/markdown",
        "txt" | "log" | "csv" | "rs" | "ts" | "js" | "vue" | "py" | "go" | "java" | "sh"
        | "yml" | "yaml" | "toml" | "html" | "css" => "text/plain",
        _ => "application/octet-stream",
    }
    .to_string()
}

fn now_iso(ctx: &dyn RuntimeContext) -> String {
    chrono::DateTime::from_timestamp_millis(ctx.now_ms() as i64)
        .unwrap_or_else(chrono::Utc::now)
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn created_ms(created_at: &str) -> Option<u64> {
    chrono::DateTime::parse_from_rfc3339(created_at)
        .ok()
        .map(|t| t.timestamp_millis().max(0) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Security review M1: the control conversation's uploads are kept per account — the app's own
    /// account keeps `"-"`, a server account its own bucket — and no bucket is a conversation, so
    /// the sweep never takes one for an orphan.
    #[test]
    fn a_control_upload_is_kept_in_its_accounts_bucket() {
        use crate::runtime::origins::LOCAL_ACCOUNT;
        assert_eq!(bucket_of("-", None), "-");
        assert_eq!(bucket_of("-", Some(LOCAL_ACCOUNT)), "-");
        assert_eq!(bucket_of("-", Some("alice")), "-alice");
        assert_ne!(bucket_of("-", Some("alice")), bucket_of("-", Some("bob")));
        assert_eq!(bucket_of("conv_x", Some("alice")), "conv_x", "a conversation keeps its own id");
        assert!(is_control_bucket("-") && is_control_bucket("-alice") && !is_control_bucket("conv_x"));
    }
    use crate::runtime::test_ctx::InMemoryRuntimeContext;

    const A: &str = "https://issue.example-a.test";
    const CONV: &str = "conv_eBDSuDrJ2V6vMAmsykyHJg";

    fn ctx() -> InMemoryRuntimeContext {
        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment(A);
        ctx
    }

    fn sha(bytes: &[u8]) -> String {
        URL_SAFE_NO_PAD.encode(Sha256::digest(bytes))
    }

    async fn upload(
        ctx: &InMemoryRuntimeContext,
        conversation: &str,
        name: &str,
        mime: &str,
        body: &[u8],
        chunks: usize,
    ) -> Result<String, AttachmentError> {
        let id = new_id();
        let digest = sha(body);
        let per = body.len().div_ceil(chunks.max(1));
        for index in 0..chunks {
            let start = index * per;
            let end = ((index + 1) * per).min(body.len());
            let slice = if start < body.len() { &body[start..end] } else { &[][..] };
            put(
                ctx,
                A,
                conversation,
                PutChunk {
                    attachment_id: &id,
                    filename: name,
                    mime_type: mime,
                    byte_length: body.len() as u64,
                    sha256: &digest,
                    chunk_index: index as u32,
                    chunk_count: chunks as u32,
                    data: &URL_SAFE_NO_PAD.encode(slice),
                },
            )
            .await?;
        }
        Ok(id)
    }

    #[tokio::test]
    async fn three_chunks_make_one_file_and_the_last_one_verifies_it() {
        let ctx = ctx();
        let body: Vec<u8> = (0..3000u32).map(|i| (i % 251) as u8).collect();
        let id = upload(&ctx, CONV, "todo.txt", "text/plain", &body, 3)
            .await
            .expect("upload");

        let row = get(&ctx, A, &id).expect("row");
        assert!(row.complete());
        assert_eq!(row.size, body.len() as u64);
        assert_ne!(std::fs::read(row.path()).unwrap(), body, "sealed at rest");
        assert_eq!(read_whole(&ctx, A, &row).unwrap(), body);
    }

    #[tokio::test]
    async fn a_partial_upload_is_not_complete_and_not_promptable() {
        let ctx = ctx();
        let id = new_id();
        let body = b"hello world".to_vec();
        put(
            &ctx,
            A,
            CONV,
            PutChunk {
                attachment_id: &id,
                filename: "a.txt",
                mime_type: "text/plain",
                byte_length: body.len() as u64,
                sha256: &sha(&body),
                chunk_index: 0,
                chunk_count: 2,
                data: &URL_SAFE_NO_PAD.encode(&body[..5]),
            },
        )
        .await
        .expect("first chunk");

        assert!(!get(&ctx, A, &id).unwrap().complete());
        assert!(matches!(
            materialize(&ctx, A, CONV, &[id]),
            Err(AttachmentError::NotFound)
        ));
    }

    #[tokio::test]
    async fn a_wrong_digest_deletes_the_partial() {
        let ctx = ctx();
        let id = new_id();
        let body = b"the bytes that arrived".to_vec();
        let err = put(
            &ctx,
            A,
            CONV,
            PutChunk {
                attachment_id: &id,
                filename: "a.txt",
                mime_type: "text/plain",
                byte_length: body.len() as u64,
                // The digest of something else entirely.
                sha256: &sha(b"the bytes that were promised"),
                chunk_index: 0,
                chunk_count: 1,
                data: &URL_SAFE_NO_PAD.encode(&body),
            },
        )
        .await
        .expect_err("mismatch");

        assert_eq!(err.code(), reject::ATTACHMENT_CHECKSUM_MISMATCH);
        assert!(matches!(get(&ctx, A, &id), Err(AttachmentError::NotFound)));
        assert!(list(&ctx, A, CONV).unwrap().is_empty());
    }

    #[tokio::test]
    async fn the_file_count_ceiling_writes_nothing_past_it() {
        let ctx = ctx();
        for i in 0..MAX_FILES {
            upload(&ctx, CONV, &format!("{i}.txt"), "text/plain", b"x", 1)
                .await
                .expect("under the ceiling");
        }
        let err = upload(&ctx, CONV, "one-too-many.txt", "text/plain", b"x", 1)
            .await
            .expect_err("refused");
        assert_eq!(err.code(), reject::ATTACHMENT_LIMIT);
        assert_eq!(list(&ctx, A, CONV).unwrap().len(), MAX_FILES);

        // And the refusal left no file behind.
        let dir = conversation_dir(&ctx, A, CONV);
        let files = std::fs::read_dir(&dir).unwrap().count();
        assert_eq!(files, MAX_FILES);
    }

    /// Security review S-02 (§4.2): a protocol id that becomes a path component is checked to be
    /// one component, on top of the encoding — an id or conversation id with `/` or `..` is a
    /// malformed request, not a file name to escape.
    #[tokio::test]
    async fn an_attachment_id_that_is_not_one_path_component_is_refused() {
        let ctx = ctx();
        let good = new_id();
        let traversal = format!("{good}/../../x");
        for (conversation, id) in [(CONV, traversal.as_str()), ("../../x", good.as_str()), ("/tmp/x", good.as_str())] {
            let err = put(
                &ctx,
                A,
                conversation,
                PutChunk {
                    attachment_id: id,
                    filename: "a.txt",
                    mime_type: "text/plain",
                    byte_length: 1,
                    sha256: &sha(b"x"),
                    chunk_index: 0,
                    chunk_count: 1,
                    data: &URL_SAFE_NO_PAD.encode(b"x"),
                },
            )
            .await
            .expect_err("refused");
            assert!(matches!(err, AttachmentError::Rejected(_)), "{conversation} {id}: {err:?}");
        }
        assert!(!ctx.origin_file(A, OriginFile::Attachments).exists(), "nothing was written");
    }

    #[tokio::test]
    async fn a_file_over_the_single_file_ceiling_is_refused_before_anything_is_created() {
        let ctx = ctx();
        let id = new_id();
        let err = put(
            &ctx,
            A,
            CONV,
            PutChunk {
                attachment_id: &id,
                filename: "huge.bin",
                mime_type: "application/octet-stream",
                byte_length: MAX_FILE_BYTES + 1,
                sha256: &sha(b"x"),
                chunk_index: 0,
                chunk_count: 1,
                data: &URL_SAFE_NO_PAD.encode(b"x"),
            },
        )
        .await
        .expect_err("refused");

        assert_eq!(err.code(), reject::ATTACHMENT_LIMIT);
        assert!(!conversation_dir(&ctx, A, CONV).exists());
    }

    #[tokio::test]
    async fn previews_answer_text_image_and_neither() {
        let ctx = ctx();
        let text = upload(&ctx, CONV, "a.txt", "text/plain", b"hello", 1)
            .await
            .unwrap();
        let body = preview(&ctx, A, &text, None).await.unwrap();
        assert_eq!(body["text"], "hello");
        assert_eq!(body["truncated"], false);

        // A one-pixel PNG's header is enough: nothing decodes it, the mime decides.
        let png = b"\x89PNG\r\n\x1a\n-fake-but-small".to_vec();
        let image = upload(&ctx, CONV, "shot.png", "image/png", &png, 1)
            .await
            .unwrap();
        let body = preview(&ctx, A, &image, None).await.unwrap();
        assert!(body["thumbnailPng"].as_str().is_some_and(|s| !s.is_empty()));

        let other = upload(&ctx, CONV, "a.bin", "application/octet-stream", b"\x00\x01", 1)
            .await
            .unwrap();
        let body = preview(&ctx, A, &other, None).await.unwrap();
        assert_eq!(body["previewable"], false);
        assert!(body.get("text").is_none());
    }

    #[tokio::test]
    async fn a_long_text_preview_says_it_was_cut() {
        let ctx = ctx();
        let body = vec![b'a'; 4096];
        let id = upload(&ctx, CONV, "big.txt", "text/plain", &body, 1)
            .await
            .unwrap();
        let answer = preview(&ctx, A, &id, Some(64)).await.unwrap();
        assert_eq!(answer["text"].as_str().unwrap().len(), 64);
        assert_eq!(answer["truncated"], true);
    }

    #[tokio::test]
    async fn another_conversations_id_does_not_resolve_to_a_path() {
        let ctx = ctx();
        let id = upload(&ctx, CONV, "a.txt", "text/plain", b"x", 1)
            .await
            .unwrap();
        assert!(matches!(
            materialize(&ctx, A, "conv_bbbbbbbbbbbbbbbbbbbbbb", &[id.clone()]),
            Err(AttachmentError::NotFound)
        ));
        assert_eq!(materialize(&ctx, A, CONV, &[id]).unwrap().paths().len(), 1);
    }

    #[tokio::test]
    async fn removing_takes_the_row_and_the_bytes() {
        let ctx = ctx();
        let id = upload(&ctx, CONV, "a.txt", "text/plain", b"x", 1)
            .await
            .unwrap();
        let path = get(&ctx, A, &id).unwrap().path().to_path_buf();
        remove(&ctx, A, &id).await.expect("remove");
        assert!(!path.exists());
        assert!(matches!(get(&ctx, A, &id), Err(AttachmentError::NotFound)));
    }

    #[tokio::test]
    async fn the_sweep_takes_orphans_and_leaves_the_composer_bucket() {
        let ctx = ctx();
        let orphan = upload(&ctx, "conv_gonegonegonegonegone", "a.txt", "text/plain", b"x", 1)
            .await
            .unwrap();
        let composer = upload(&ctx, "-", "b.txt", "text/plain", b"x", 1)
            .await
            .unwrap();

        sweep(&ctx).await;

        assert!(matches!(get(&ctx, A, &orphan), Err(AttachmentError::NotFound)));
        assert!(get(&ctx, A, &composer).is_ok(), "the composer bucket is bounded by age, not by a conversation");
    }

    #[test]
    fn a_dropped_name_cannot_walk_out_of_the_directory() {
        assert_eq!(safe_name("../../etc/passwd"), "passwd");
        assert_eq!(safe_name("a/b/c.png"), "c.png");
        assert_eq!(safe_name(""), "file");
        // 결함 B-3 — a Windows-style name on a Unix host. `Path::file_name` alone leaves the whole
        // string, which used to come out as `..__..__Windows__System32__drivers__etc__hosts`.
        assert_eq!(
            safe_name("..\\..\\Windows\\System32\\drivers\\etc\\hosts"),
            "hosts"
        );
        assert_eq!(safe_name("C:\\Users\\me\\shot.png"), "shot.png");
        // A trailing separator leaves nothing to name, in either flavour.
        assert_eq!(safe_name("a\\b\\"), "file");
        assert_eq!(safe_mime("IMAGE/PNG"), "image/png");
        assert_eq!(safe_mime("image/png; charset=<script>"), "application/octet-stream");
    }

    /// Upload one small file under a given id, in one chunk.
    async fn upload_as(ctx: &InMemoryRuntimeContext, conversation: &str, id: &str, body: &[u8]) -> Result<(), AttachmentError> {
        put(
            ctx,
            A,
            conversation,
            PutChunk {
                attachment_id: id,
                filename: "a.txt",
                mime_type: "text/plain",
                byte_length: body.len() as u64,
                sha256: &sha(body),
                chunk_index: 0,
                chunk_count: 1,
                data: &URL_SAFE_NO_PAD.encode(body),
            },
        )
        .await
        .map(|_| ())
    }

    /// S-31. Files are named by the digest of their ids: two ids that differ only in case are two
    /// rows and two files even where the volume folds case, and no id is a path component.
    #[tokio::test]
    async fn ids_differing_only_in_case_are_two_files_named_by_digest() {
        let ctx = ctx();
        upload_as(&ctx, CONV, "att_SameNameAAAAAAAAAAAAA", b"upper").await.expect("first");
        upload_as(&ctx, CONV, "att_samenameaaaaaaaaaaaaa", b"lower").await.expect("second");

        let first = get(&ctx, A, "att_SameNameAAAAAAAAAAAAA").expect("first row");
        let second = get(&ctx, A, "att_samenameaaaaaaaaaaaaa").expect("second row");
        assert_ne!(first.path(), second.path());
        assert_eq!(read_whole(&ctx, A, &first).unwrap(), b"upper");
        assert_eq!(read_whole(&ctx, A, &second).unwrap(), b"lower");
        for row in [&first, &second] {
            let path = row.path().to_string_lossy().into_owned();
            assert!(!path.contains("att_") && !path.contains(CONV), "an id in the path: {path}");
            let name = row.path().file_name().unwrap().to_string_lossy().into_owned();
            assert_eq!(name.len(), 64, "hex SHA-256");
            assert!(name.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()), "{name}");
        }
    }

    /// S-31. A per-conversation limit is one a page can multiply by naming more conversations, so
    /// the origin has a ceiling of its own — refused before anything is written.
    #[tokio::test]
    async fn the_origin_ceiling_refuses_before_anything_is_written() {
        let ctx = ctx();
        // At the ceiling already: 200 rows spread over 20 conversations (10 each, the per-
        // conversation maximum), written directly so the test does not upload 200 files.
        {
            let storage = ctx.storage().unwrap();
            for i in 0..MAX_ORIGIN_FILES {
                let id = format!("att_fill{i:018}");
                let blob = storage
                    .encrypt_blob("attachments", "name_blob", &[A, id.as_str()], b"x")
                    .unwrap();
                storage
                    .conn()
                    .execute(
                        "INSERT INTO attachments (origin, attachment_id, conversation_id, name_blob, mime,
                             size, sha256, received_chunks, chunk_count, path, created_at)
                         VALUES (?1, ?2, ?3, ?4, 'text/plain', 1, 'x', 1, 1, '/nonexistent', '2026-11-18T00:00:00.000Z')",
                        rusqlite::params![A, id, format!("conv_fill{:02}", i / 10), blob],
                    )
                    .unwrap();
            }
        }
        let fresh = "conv_freshconversationAAA";
        let err = upload_as(&ctx, fresh, "att_overTheOriginCeilingA", b"one more").await.expect_err("over");
        assert!(matches!(err, AttachmentError::Limit(_)), "{err:?}");
        assert!(matches!(get(&ctx, A, "att_overTheOriginCeilingA"), Err(AttachmentError::NotFound)));
        assert!(!conversation_dir(&ctx, A, fresh).exists(), "not even the directory");
    }

    /// S-18. Removing a conversation takes its attachments — rows and files — at once.
    #[tokio::test]
    async fn removing_a_conversation_removes_its_files() {
        let ctx = ctx();
        crate::runtime::turns::create(
            &ctx,
            &crate::runtime::turns::ConversationRow {
                deployment_id: A.into(),
                conversation_id: CONV.into(),
                run_path: "resident".into(),
                revision: 1,
                generation: 1,
            },
        )
        .unwrap();
        let id = upload(&ctx, CONV, "todo.txt", "text/plain", b"keep me private", 1).await.expect("upload");
        let path = get(&ctx, A, &id).unwrap().path().to_path_buf();
        assert!(path.exists());

        assert!(crate::runtime::conversations::remove(&ctx, A, CONV).expect("remove"));
        assert!(!path.exists(), "the file went with the conversation");
        assert!(!conversation_dir(&ctx, A, CONV).exists());
        assert!(matches!(get(&ctx, A, &id), Err(AttachmentError::NotFound)));
    }

    /// The store's directories are owner-only (S-20), like the rest of the data directory.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_attachment_directories_are_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let ctx = ctx();
        let id = upload(&ctx, CONV, "todo.txt", "text/plain", b"x", 1).await.expect("upload");
        let dir = get(&ctx, A, &id).unwrap().path().parent().unwrap().to_path_buf();
        assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
    }

    /// Every file under the context's data folder holding `canary` in clear.
    fn holding(ctx: &InMemoryRuntimeContext, canary: &[u8]) -> Vec<PathBuf> {
        let mut found = Vec::new();
        let mut stack = vec![ctx.dir().to_path_buf()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else if std::fs::read(&path).unwrap_or_default().windows(canary.len()).any(|w| w == canary) {
                    found.push(path);
                }
            }
        }
        found
    }

    /// S-18. An upload — in chunks, or a file picked on this computer — is stored sealed: its bytes
    /// are nowhere in clear, they read back whole, and a frame moved to another attachment's file
    /// does not open there.
    #[tokio::test]
    async fn the_stored_bytes_are_sealed_and_bound_to_their_attachment() {
        const CANARY: &[u8] = b"ATTACHMENT-AT-REST-CANARY-6b0e";
        let ctx = ctx();
        let body: Vec<u8> = CANARY.iter().copied().cycle().take(MAX_CHUNK_BYTES + 100).collect();
        let id = upload(&ctx, CONV, "big.txt", "text/plain", &body, 2).await.expect("upload");
        let row = get(&ctx, A, &id).unwrap();
        assert_eq!(holding(&ctx, CANARY), Vec::<PathBuf>::new());
        assert_eq!(read_whole(&ctx, A, &row).unwrap(), body);
        assert_eq!(sealed_extent(row.path()).unwrap(), (body.len() as u64, 2));

        let other = upload(&ctx, CONV, "b.txt", "text/plain", b"other", 1).await.expect("upload");
        let other = get(&ctx, A, &other).unwrap();
        std::fs::copy(row.path(), other.path()).unwrap();
        assert!(read_plain(&ctx, A, &other, None).is_err(), "another attachment's frames");
        std::fs::write(row.path(), &std::fs::read(row.path()).unwrap()[..40]).unwrap();
        assert!(read_whole(&ctx, A, &row).is_err(), "a cut file");
    }

    /// S-18. A turn's copies are plaintext, owner-only, in a folder of their own under `scratch/`, in
    /// the order named — and gone with the value that holds them.
    #[tokio::test]
    async fn a_turns_copies_are_owner_only_and_go_when_dropped() {
        let ctx = ctx();
        let first = upload(&ctx, CONV, "a.txt", "text/plain", b"first", 1).await.unwrap();
        let second = upload(&ctx, CONV, "a.txt", "text/plain", b"second", 1).await.unwrap();
        let copies = materialize(&ctx, A, CONV, &[second, first]).expect("copies");
        let paths = copies.paths().to_vec();
        assert_eq!(paths.iter().map(|p| std::fs::read(p).unwrap()).collect::<Vec<_>>(), [b"second".to_vec(), b"first".to_vec()]);
        let dir = paths[0].parent().unwrap().to_path_buf();
        assert_eq!(dir.parent(), Some(ctx.origin_file(A, OriginFile::Scratch).as_path()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&dir), 0o700);
            assert!(paths.iter().all(|p| mode(p) == 0o600));
        }
        drop(copies);
        assert!(!dir.exists());

        // What a crash left — no drop ran — goes with the start-up sweep of `scratch/`.
        let id = upload(&ctx, CONV, "a.txt", "text/plain", b"left behind", 1).await.unwrap();
        let leaked = materialize(&ctx, A, CONV, &[id]).expect("copies");
        let dir = leaked.paths()[0].parent().unwrap().to_path_buf();
        std::mem::forget(leaked);
        assert!(dir.exists());
        assert!(crate::runtime::oneshot::sweep_scratch(&ctx) >= 1);
        assert!(!dir.exists(), "swept at start-up");
    }

    /// S-18. A resident session's copies stay through its handshake and its turn, and go when the
    /// turn ends, when the session goes, or when the conversation is removed; another session's stay.
    #[tokio::test]
    async fn held_copies_go_with_the_turn_the_session_or_the_conversation() {
        let ctx = ctx();
        let id = upload(&ctx, CONV, "a.txt", "text/plain", b"x", 1).await.unwrap();
        let made = || materialize(&ctx, A, CONV, std::slice::from_ref(&id)).unwrap();
        let dir_of = |copies: &TurnCopies| copies.paths()[0].parent().unwrap().to_path_buf();

        let copies = made();
        let dir = dir_of(&copies);
        hold(&ctx, A, CONV, "sess-1", copies);
        let other = made();
        let other_dir = dir_of(&other);
        hold(&ctx, A, CONV, "sess-2", other);
        session_turn(&ctx, A, "sess-1", SessionTurn::Idle);
        assert!(dir.exists(), "an idle report before the turn ran is the handshake");
        session_turn(&ctx, A, "sess-1", SessionTurn::Running);
        assert!(dir.exists());
        session_turn(&ctx, A, "sess-1", SessionTurn::Idle);
        assert!(!dir.exists(), "the turn is over");
        assert!(other_dir.exists(), "another session's turn");

        let copies = made();
        let dir = dir_of(&copies);
        hold(&ctx, A, CONV, "sess-1", copies);
        session_turn(&ctx, A, "sess-1", SessionTurn::Gone);
        assert!(!dir.exists(), "the session is gone");

        let copies = made();
        let dir = dir_of(&copies);
        let token = hold(&ctx, A, CONV, "sess-1", copies);
        unhold(&ctx, A, token);
        assert!(!dir.exists(), "a prompt that was not sent");

        remove_conversation(&ctx, A, CONV).unwrap();
        assert!(!other_dir.exists(), "the conversation is gone");
    }

    /// S-18. What an earlier build stored in the clear is sealed at start-up and reads back the same;
    /// a plaintext upload that never finished is removed; a second run changes nothing.
    #[tokio::test]
    async fn plaintext_files_of_an_earlier_build_are_sealed_at_start_up() {
        const CANARY: &[u8] = b"LEGACY-PLAINTEXT-CANARY-0a93";
        let ctx = ctx();
        let done = upload(&ctx, CONV, "a.txt", "text/plain", CANARY, 1).await.unwrap();
        let partial = new_id();
        put(
            &ctx,
            A,
            CONV,
            PutChunk {
                attachment_id: &partial,
                filename: "b.txt",
                mime_type: "text/plain",
                byte_length: 2 * CANARY.len() as u64,
                sha256: &sha(&[CANARY, CANARY].concat()),
                chunk_index: 0,
                chunk_count: 2,
                data: &URL_SAFE_NO_PAD.encode(CANARY),
            },
        )
        .await
        .unwrap();
        // As the earlier build left them: the bytes themselves at the row's path.
        for id in [&done, &partial] {
            std::fs::write(get(&ctx, A, id).unwrap().path(), CANARY).unwrap();
        }
        assert_eq!(holding(&ctx, CANARY).len(), 2);

        assert_eq!(seal_plaintext_files(&ctx).unwrap(), (1, 1));
        assert_eq!(holding(&ctx, CANARY), Vec::<PathBuf>::new());
        assert_eq!(read_whole(&ctx, A, &get(&ctx, A, &done).unwrap()).unwrap(), CANARY);
        assert!(matches!(get(&ctx, A, &partial), Err(AttachmentError::NotFound)));
        assert_eq!(seal_plaintext_files(&ctx).unwrap(), (0, 0), "idempotent");
    }
}
