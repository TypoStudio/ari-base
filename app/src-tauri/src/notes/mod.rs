//! The sample feature: notes (the memo window). A new feature is these four pieces, and this is the
//! worked example (manual §6):
//!
//! 1. **Domain** — this file: the rules and the storage of one small kind of thing. Everything that
//!    reads or writes a note comes through here, so a rule written here holds for the screen and the
//!    agent alike.
//! 2. **Commands** — [`commands`]: what the screen calls (Tauri IPC), answered only to the memo
//!    window's own page.
//! 3. **Tools** — [`tools`]: what the agent calls, served by the app's in-app tool host
//!    (`runtime::toolhost::app`) and reached only through the one gate, which asks before a write.
//! 4. **Screen** — `app/src/screens/Notes.tsx` (`notes.html`).
//!
//! Storage: table `notes` (schema v3), filed under the app's own origin [`ORIGIN`] like every other
//! row of the bundled screens. What the user wrote is one sealed value (`note_blob`, AES-GCM under
//! the storage key, `(origin, id)` in the associated data); the clear columns are the id and two
//! times. There is no other copy on disk.

pub mod commands;
pub mod tools;

use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::runtime::origins::BUNDLED_ORIGIN;
use crate::storage::Storage;

/// The origin the notes belong to: the app's own pages (T1).
pub const ORIGIN: &str = BUNDLED_ORIGIN;

const TABLE: &str = "notes";
const COLUMN: &str = "note_blob";

/// The limits of `server/services/notes.js`, so the sample behaves the same in both places.
pub const TITLE_MAX: usize = 200;
pub const BODY_MAX: usize = 20_000;
pub const SUMMARY_MAX: usize = 2_000;
pub const TAGS_MAX: usize = 20;
pub const TAG_MAX: usize = 40;
/// `list` returns at most this many, newest first.
pub const LIST_DEFAULT: usize = 50;
pub const LIST_MAX: usize = 100;

/// A note as the screen and the agent see it.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Note {
    pub id: String,
    pub title: String,
    pub body: String,
    pub summary: Option<String>,
    pub tags: Vec<String>,
    pub created_at: u64,
    pub updated_at: u64,
}

/// What is sealed: the user's text, nothing that could be read off the row.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Sealed {
    title: String,
    body: String,
    summary: Option<String>,
    tags: Vec<String>,
}

/// A note to add.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewNote {
    pub title: String,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
}

/// Why a note operation did not happen. The code is what the screen branches on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoteError {
    /// A field outside its rule; the text says which.
    Invalid(String),
    NotFound,
    /// The store is closed or refused.
    Unavailable(String),
}

impl NoteError {
    pub fn code(&self) -> &'static str {
        match self {
            NoteError::Invalid(_) => "invalid_note",
            NoteError::NotFound => "not_found",
            NoteError::Unavailable(_) => "unavailable",
        }
    }
}

impl std::fmt::Display for NoteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NoteError::Invalid(why) => write!(f, "{why}"),
            NoteError::NotFound => write!(f, "no such note"),
            NoteError::Unavailable(why) => write!(f, "the store is unavailable: {why}"),
        }
    }
}

fn unavailable(e: impl std::fmt::Display) -> NoteError {
    NoteError::Unavailable(e.to_string())
}

fn check_len(field: &str, value: &str, min: usize, max: usize) -> Result<(), NoteError> {
    let n = value.chars().count();
    if n < min || n > max {
        return Err(NoteError::Invalid(format!("{field} must be {min} to {max} characters")));
    }
    Ok(())
}

fn check(sealed: &Sealed) -> Result<(), NoteError> {
    if sealed.title.trim().is_empty() {
        return Err(NoteError::Invalid("title must not be blank".into()));
    }
    check_len("title", &sealed.title, 1, TITLE_MAX)?;
    check_len("body", &sealed.body, 0, BODY_MAX)?;
    if let Some(summary) = &sealed.summary {
        check_len("summary", summary, 0, SUMMARY_MAX)?;
    }
    check_tags(&sealed.tags)
}

fn check_tags(tags: &[String]) -> Result<(), NoteError> {
    if tags.len() > TAGS_MAX {
        return Err(NoteError::Invalid(format!("at most {TAGS_MAX} tags")));
    }
    tags.iter().try_for_each(|tag| check_len("a tag", tag, 1, TAG_MAX))
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// A new note id: `note_` and 16 hex digits of a random UUID. Not reused after a delete, so a
/// conversation that names a deleted note never finds a different one under its id.
fn new_id() -> String {
    format!("note_{}", &uuid::Uuid::new_v4().simple().to_string()[..16])
}

fn seal(storage: &Storage, id: &str, sealed: &Sealed) -> Result<Vec<u8>, NoteError> {
    let plain = serde_json::to_vec(sealed).map_err(unavailable)?;
    storage.encrypt_blob(TABLE, COLUMN, &[ORIGIN, id], &plain).map_err(unavailable)
}

fn open(storage: &Storage, id: &str, blob: &[u8]) -> Result<Sealed, NoteError> {
    let plain = storage.decrypt_blob(TABLE, COLUMN, &[ORIGIN, id], blob).map_err(unavailable)?;
    serde_json::from_slice(&plain).map_err(unavailable)
}

fn note(id: String, sealed: Sealed, created_at: u64, updated_at: u64) -> Note {
    Note { id, title: sealed.title, body: sealed.body, summary: sealed.summary, tags: sealed.tags, created_at, updated_at }
}

/// The notes, newest first; `limit` defaults to [`LIST_DEFAULT`] and is capped at [`LIST_MAX`].
pub fn list(storage: &Storage, limit: Option<usize>) -> Result<Vec<Note>, NoteError> {
    let limit = limit.unwrap_or(LIST_DEFAULT).clamp(1, LIST_MAX);
    let mut stmt = storage
        .conn()
        .prepare(
            "SELECT id, created_at_ms, updated_at_ms, note_blob FROM notes
             WHERE origin = ?1 ORDER BY created_at_ms DESC, rowid DESC LIMIT ?2",
        )
        .map_err(unavailable)?;
    let rows = stmt
        .query_map(rusqlite::params![ORIGIN, limit as i64], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?, row.get::<_, i64>(2)?, row.get::<_, Vec<u8>>(3)?))
        })
        .map_err(unavailable)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(unavailable)?;
    rows.into_iter()
        .map(|(id, created, updated, blob)| {
            let sealed = open(storage, &id, &blob)?;
            Ok(note(id, sealed, created as u64, updated as u64))
        })
        .collect()
}

/// One note, or `None`.
pub fn get(storage: &Storage, id: &str) -> Result<Option<Note>, NoteError> {
    let row: Option<(i64, i64, Vec<u8>)> = storage
        .conn()
        .query_row(
            "SELECT created_at_ms, updated_at_ms, note_blob FROM notes WHERE origin = ?1 AND id = ?2",
            rusqlite::params![ORIGIN, id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()
        .map_err(unavailable)?;
    row.map(|(created, updated, blob)| Ok(note(id.to_string(), open(storage, id, &blob)?, created as u64, updated as u64)))
        .transpose()
}

/// Adds a note. The origin's row must exist (the commands make sure of it; a tool call comes from a
/// conversation of that origin, which has one).
pub fn add(storage: &Storage, new: NewNote) -> Result<Note, NoteError> {
    let sealed = Sealed { title: new.title, body: new.body, summary: new.summary, tags: new.tags };
    check(&sealed)?;
    let id = new_id();
    let now = now_ms();
    let blob = seal(storage, &id, &sealed)?;
    storage
        .conn()
        .execute(
            "INSERT INTO notes (origin, id, created_at_ms, updated_at_ms, note_blob) VALUES (?1, ?2, ?3, ?3, ?4)",
            rusqlite::params![ORIGIN, id, now as i64, blob],
        )
        .map_err(unavailable)?;
    Ok(note(id, sealed, now, now))
}

/// Deletes a note; `false` when there was none.
pub fn delete(storage: &Storage, id: &str) -> Result<bool, NoteError> {
    let n = storage
        .conn()
        .execute("DELETE FROM notes WHERE origin = ?1 AND id = ?2", rusqlite::params![ORIGIN, id])
        .map_err(unavailable)?;
    Ok(n > 0)
}

/// Stores the summary and tags an agent gave for a note (the "요약" button).
pub fn set_summary(storage: &Storage, id: &str, summary: String, tags: Vec<String>) -> Result<Note, NoteError> {
    let current = get(storage, id)?.ok_or(NoteError::NotFound)?;
    let sealed = Sealed { title: current.title, body: current.body, summary: Some(summary), tags };
    check(&sealed)?;
    let now = now_ms().max(current.created_at);
    let blob = seal(storage, id, &sealed)?;
    storage
        .conn()
        .execute(
            "UPDATE notes SET note_blob = ?3, updated_at_ms = ?4 WHERE origin = ?1 AND id = ?2",
            rusqlite::params![ORIGIN, id, blob, now as i64],
        )
        .map_err(unavailable)?;
    Ok(note(id.to_string(), sealed, current.created_at, now))
}

/// The argument schema of `add_note` (as `server/services/notes.js` `newNote`).
pub fn new_note_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "title": { "type": "string", "minLength": 1, "maxLength": TITLE_MAX },
            "body": { "type": "string", "maxLength": BODY_MAX },
            "summary": { "type": ["string", "null"], "maxLength": SUMMARY_MAX, "description": "A short summary, or null for none." },
            "tags": { "type": "array", "maxItems": TAGS_MAX, "items": { "type": "string", "minLength": 1, "maxLength": TAG_MAX } }
        },
        "required": ["title"],
        "additionalProperties": false
    })
}

/// The argument schema of `list_notes` (as `listOptions`).
pub fn list_options_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "limit": { "type": "integer", "minimum": 1, "maximum": LIST_MAX, "description": "How many, newest first. Default 50." }
        },
        "additionalProperties": false
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::test_ctx::InMemoryRuntimeContext as TestContext;
    use crate::runtime::RuntimeContext;

    fn with_store(test: impl FnOnce(&Storage)) {
        let ctx = TestContext::new();
        crate::runtime::origins::ensure_origin(&ctx, ORIGIN, crate::runtime::origins::TrustKind::Bundled, "App")
            .expect("origin");
        let storage = ctx.storage().expect("storage");
        test(&storage);
    }

    #[test]
    fn notes_are_added_listed_newest_first_summarised_and_deleted() {
        with_store(|s| {
            let a = add(s, NewNote { title: "first".into(), ..Default::default() }).expect("a");
            let b = add(s, NewNote { title: "second".into(), body: "text".into(), ..Default::default() }).expect("b");
            assert!(a.id.starts_with("note_") && a.id != b.id);
            let titles: Vec<String> = list(s, None).expect("list").into_iter().map(|n| n.title).collect();
            assert_eq!(titles, ["second", "first"]);
            let summed = set_summary(s, &a.id, "short".into(), vec!["x".into()]).expect("summary");
            assert_eq!((summed.summary.as_deref(), summed.tags.as_slice()), (Some("short"), &["x".to_string()][..]));
            assert_eq!(get(s, &a.id).expect("get").expect("there").summary.as_deref(), Some("short"));
            assert!(delete(s, &a.id).expect("delete"));
            assert!(!delete(s, &a.id).expect("again"));
            assert_eq!(set_summary(s, &a.id, "s".into(), vec![]), Err(NoteError::NotFound));
            assert_eq!(list(s, Some(1)).expect("limit").len(), 1);
        });
    }

    /// The same rules as `server/services/notes.js`, for the screen and the agent alike.
    #[test]
    fn the_field_rules_hold() {
        with_store(|s| {
            for bad in [
                NewNote { title: "".into(), ..Default::default() },
                NewNote { title: "  ".into(), ..Default::default() },
                NewNote { title: "x".repeat(TITLE_MAX + 1), ..Default::default() },
                NewNote { title: "t".into(), body: "b".repeat(BODY_MAX + 1), ..Default::default() },
                NewNote { title: "t".into(), summary: Some("s".repeat(SUMMARY_MAX + 1)), ..Default::default() },
                NewNote { title: "t".into(), tags: vec!["t".into(); TAGS_MAX + 1], ..Default::default() },
                NewNote { title: "t".into(), tags: vec!["".into()], ..Default::default() },
                NewNote { title: "t".into(), tags: vec!["x".repeat(TAG_MAX + 1)], ..Default::default() },
            ] {
                assert_eq!(add(s, bad.clone()).map(|_| ()).unwrap_err().code(), "invalid_note", "{bad:?}");
            }
            assert!(add(s, NewNote { title: "한".repeat(TITLE_MAX), ..Default::default() }).is_ok(), "characters, not bytes");
            assert!(list(s, None).expect("list").len() == 1);
        });
    }

    /// The user's text is sealed at rest and nowhere else in the clear: after notes are written,
    /// summarised and one deleted, no file under the data directory — the database, its WAL and
    /// shared-memory files included — holds any of the markers, as text or as JSON-escaped text.
    #[test]
    fn a_notes_text_is_never_in_the_clear_under_the_data_directory() {
        let ctx = TestContext::new();
        crate::runtime::origins::ensure_origin(&ctx, ORIGIN, crate::runtime::origins::TrustKind::Bundled, "App")
            .expect("origin");
        let markers = ["TITLE-7f3c1a9e", "BODY-2b8d4e6f", "SUMMARY-9a1c3e5b", "TAG-4d6f8a0c", "GONE-1e3a5c7d"];
        {
            let s = ctx.storage().expect("storage");
            let kept = add(&s, NewNote { title: format!("{} 메모", markers[0]), body: markers[1].into(), ..Default::default() }).expect("add");
            set_summary(&s, &kept.id, markers[2].into(), vec![markers[3].into()]).expect("summary");
            let gone = add(&s, NewNote { title: markers[4].into(), ..Default::default() }).expect("add");
            assert!(delete(&s, &gone.id).expect("delete"));
            assert_eq!(list(&s, None).expect("list")[0].body, markers[1], "it reads back");
        }
        let mut files = Vec::new();
        let mut dirs = vec![ctx.dir().to_path_buf()];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(&dir).expect("read dir") {
                let path = entry.expect("entry").path();
                if path.is_dir() { dirs.push(path) } else { files.push(path) }
            }
        }
        assert!(files.iter().any(|f| f.file_name().is_some_and(|n| n == crate::storage::db::DB_FILE_NAME)), "{files:?}");
        for file in &files {
            let bytes = std::fs::read(file).expect("read");
            for marker in markers {
                assert!(!bytes.windows(marker.len()).any(|w| w == marker.as_bytes()), "{marker} in {}", file.display());
            }
        }
    }

    /// A sealed note copied onto another row does not open: the id is in the associated data.
    #[test]
    fn a_note_blob_moved_to_another_id_does_not_open() {
        with_store(|s| {
            let a = add(s, NewNote { title: "a".into(), ..Default::default() }).expect("a");
            let b = add(s, NewNote { title: "b".into(), ..Default::default() }).expect("b");
            s.conn()
                .execute(
                    "UPDATE notes SET note_blob = (SELECT note_blob FROM notes WHERE id = ?1) WHERE id = ?2",
                    rusqlite::params![a.id, b.id],
                )
                .expect("swap");
            assert_eq!(get(s, &b.id).unwrap_err().code(), "unavailable");
        });
    }
}
