//! The sample feature: notes (the memo window). A new feature is these four pieces, and this is the
//! worked example (dev guide §6):
//!
//! 1. **Domain** — this file: the rules and the storage of one small kind of thing. Everything that
//!    reads or writes a note comes through here, so a rule written here holds for the screen and the
//!    agent alike.
//! 2. **Commands** — [`commands`]: what the screen calls (Tauri IPC), answered only to the memo
//!    window's own page.
//! 3. **Tools** — [`tools`]: what the agent calls, served by the app's in-app tool host
//!    (`runtime::toolhost::app`) and reached only through the one gate, which asks before a write.
//! 4. **Screen** — `app/src/notes/Notes.tsx` (`notes.html`).
//!
//! A note is a title and a Markdown body, stored as the user wrote them. Bodies are `.md` files
//! in Documents/AriMemo; table `notes` stores metadata
//! (schema v3, v4 added `pinned`), filed under the app's own origin [`ORIGIN`] like every other row
//! of the bundled screens. The title and conversation id remain sealed (`note_blob`); ids, times
//! and pin are clear columns. Legacy sealed bodies migrate on read, only after their Markdown file
//! is safely created. A missing file is a visible state and never an empty document to autosave.
//!
//! The conversation a note's line chat holds (`chat_id`) is sealed with the text and is the screen's
//! alone: the agent's tools neither show nor take it.
//!
//! The earlier sample also sealed a summary and tags. They are not read any more: a note sealed with
//! them keeps them in its blob until it is next saved, which writes the title and body alone.

pub mod command_names;
pub mod commands;
pub mod tools;
mod files;

use std::sync::OnceLock;
use std::time::Duration;

use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::feature::{AppFeature, FeatureFolder, Text};
use crate::runtime::origins::BUNDLED_ORIGIN;
use crate::storage::db::Migration;
use crate::storage::Storage;

/// The memo app's own folder in Documents (`user_folders`): its note files, and where its
/// conversations run when they name no work folder.
pub const FOLDER: &str = "AriMemo";

/// The memo app as the base takes it (`feature::AppFeature`): the memo window `notes` on
/// `notes.html` and its further tabs `notes-2` … `notes-12`, its screen commands, its agent tools and
/// its table. The crate root hands it to the base (`crate::APP_FEATURE`).
pub const FEATURE: AppFeature = AppFeature {
    label: "notes",
    folder: Some(FeatureFolder::documents(FOLDER)),
    subject_chat: Some(subject_chat),
    name: Text { ko: "메모", en: "Notes" },
    size: (960.0, 680.0),
    min_size: (560.0, 420.0),
    max_windows: 12,
    // Four times the pause after which the page writes what was typed (`SAVE_AFTER_MS`, 500): a
    // closed tab's page writes what was typed last when it loses the window (`useDraft`).
    closes_after: Duration::from_secs(2),
    // A memo tab reads the open note's title.
    tab_reads_page_title: true,
    // ⇧⌘M: bound nowhere else in the menus, nor by WebKit's text editing.
    shortcut: "CmdOrCtrl+Shift+M",
    symbol: "note.text",
    new_window: Text { ko: "새 메모 탭", en: "New Notes Tab" },
    in_menus: true,
    commands: command_names::COMMANDS,
    tools: tools::tools,
    migrations: MIGRATIONS,
    // The optional seams — its own protocol commands and events — are off.
    ..AppFeature::NONE
};

/// What the memo windows' pages are told when the notes changed other than through them — an agent's
/// tool call, or a write from another memo tab: a DOM event with nothing in it; the page reads the
/// list again over its own commands.
pub const CHANGED_EVENT: &str = "app-notes-changed";

/// The notes' schema steps, v3 and v4 of the store's one sequence (`storage::db`). Never edited or
/// renumbered: a database on disk records them by these numbers.
pub const MIGRATIONS: &[Migration] = &[Migration { version: 3, sql: SCHEMA_V3 }, Migration { version: 4, sql: SCHEMA_V4 }];

/// v3 — the sample's notes (the memo window). Like every table it leads with `origin`: the notes are
/// the app's own page's, `app://bundled`, and go with that origin's rows. What the user wrote —
/// title, body, summary, tags — is one sealed JSON value, `note_blob`, with `(origin, id)` in its
/// associated data; the clear columns are the id and two times.
const SCHEMA_V3: &str = "
CREATE TABLE notes (
    origin        TEXT NOT NULL REFERENCES origins(origin) ON DELETE CASCADE,
    id            TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    note_blob     BLOB NOT NULL,
    PRIMARY KEY (origin, id)
);
CREATE INDEX notes_by_time ON notes (origin, created_at_ms);
";

/// v4 — the notes app's pin. Clear, like the two times beside it: whether a note is pinned is the
/// order of the list, not something the user wrote. The list is read pinned first, then by last edit.
/// What v3 sealed is not touched: a note sealed with the earlier sample's summary and tags keeps them
/// in its blob, unread, until it is next saved.
const SCHEMA_V4: &str = "
ALTER TABLE notes ADD COLUMN pinned INTEGER NOT NULL DEFAULT 0;
CREATE INDEX notes_by_edit ON notes (origin, pinned, updated_at_ms);
";

/// The origin the notes belong to: the app's own pages (T1).
pub const ORIGIN: &str = BUNDLED_ORIGIN;

const TABLE: &str = "notes";
const COLUMN: &str = "note_blob";

pub const TITLE_MAX: usize = 200;
/// Characters of Markdown: a long note, not a book.
pub const BODY_MAX: usize = 100_000;
/// What a list row shows of the body.
const EXCERPT_CHARS: usize = 140;
/// The most a tool's list or search answers; the screen takes them all.
pub const LIST_DEFAULT: usize = 50;
pub const LIST_MAX: usize = 100;
pub const QUERY_MAX: usize = 200;

/// A note as the screen and the agent read it.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Note {
    pub id: String,
    pub title: String,
    /// Markdown, exactly as written.
    pub body: String,
    pub file_missing: bool,
    pub pinned: bool,
    /// The id of the conversation the memo window's small chat holds about this note, once it has
    /// one. Set by the screen (`notes_set_chat`), never by the agent, and not given to it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chat_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace_key: Option<String>,
    pub created_at: u64,
    pub updated_at: u64,
}

/// A row of the list: the note without its body, and the start of the body as plain text.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NoteSummary {
    pub id: String,
    pub title: String,
    pub excerpt: String,
    pub file_missing: bool,
    pub pinned: bool,
    pub created_at: u64,
    pub updated_at: u64,
}

/// What is sealed: the user's text. Unknown fields (the earlier sample's summary and tags) are
/// skipped on reading and not written again.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Sealed {
    title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    file_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    body: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    chat_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    workspace_key: Option<String>,
}

/// A note to add.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewNote {
    pub title: String,
    #[serde(default)]
    pub body: String,
}

/// A change to a note: only what is given changes. Pinning is not an edit: it leaves the note's
/// place among the others of its kind (`updated_at`) alone.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NotePatch {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub pinned: Option<bool>,
}

/// Why a note operation did not happen. The code is what the screen branches on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoteError {
    /// A field outside its rule; the text says which.
    Invalid(String),
    NotFound,
    FileMissing,
    FileExists,
    /// The store is closed or refused.
    Unavailable(String),
}

impl NoteError {
    pub fn code(&self) -> &'static str {
        match self {
            NoteError::Invalid(_) => "invalid_note",
            NoteError::NotFound => "not_found",
            NoteError::FileMissing => "file_missing",
            NoteError::FileExists => "file_exists",
            NoteError::Unavailable(_) => "unavailable",
        }
    }
}

impl std::fmt::Display for NoteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NoteError::Invalid(why) => write!(f, "{why}"),
            NoteError::NotFound => write!(f, "no such note"),
            NoteError::FileMissing => write!(f, "the Markdown file was deleted; recreate it explicitly or delete the note"),
            NoteError::FileExists => write!(f, "a Markdown file already exists; reload it before making changes"),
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
    check_len("body", sealed.body.as_deref().unwrap_or_default(), 0, BODY_MAX)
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

fn metadata(storage: &Storage, id: &str) -> Result<Option<Sealed>, NoteError> {
    let blob: Option<Vec<u8>> = storage.conn().query_row(
        "SELECT note_blob FROM notes WHERE origin=?1 AND id=?2", rusqlite::params![ORIGIN,id], |row| row.get(0),
    ).optional().map_err(unavailable)?;
    blob.map(|blob| open(storage, id, &blob)).transpose()
}

fn reserved_names(storage: &Storage, except: &str) -> Result<std::collections::HashSet<String>, NoteError> {
    let mut statement = storage.conn().prepare("SELECT id,note_blob FROM notes WHERE origin=?1 AND id!=?2").map_err(unavailable)?;
    let rows = statement.query_map(rusqlite::params![ORIGIN,except], |row| Ok((row.get::<_,String>(0)?,row.get::<_,Vec<u8>>(1)?)))
        .map_err(unavailable)?.collect::<Result<Vec<_>,_>>().map_err(unavailable)?;
    rows.into_iter().map(|(id,blob)| Ok(open(storage, &id, &blob)?.file_name.unwrap_or_else(|| format!("{id}.md")))).collect()
}

/// Every note of the origin, opened, in the list's order: pinned first, then the last edited.
fn all(storage: &Storage) -> Result<Vec<Note>, NoteError> {
    let mut stmt = storage
        .conn()
        .prepare(
            "SELECT id, created_at_ms, updated_at_ms, pinned, note_blob FROM notes
             WHERE origin = ?1 ORDER BY pinned DESC, updated_at_ms DESC, rowid DESC",
        )
        .map_err(unavailable)?;
    let rows = stmt
        .query_map(rusqlite::params![ORIGIN], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?, row.get::<_, i64>(2)?, row.get::<_, bool>(3)?, row.get::<_, Vec<u8>>(4)?))
        })
        .map_err(unavailable)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(unavailable)?;
    rows.into_iter().map(|(id, created, updated, pinned, blob)| {
        materialize(storage, &id, created as u64, updated as u64, pinned, &blob)
    }).collect()
}

fn materialize(storage: &Storage, id: &str, created_at: u64, updated_at: u64, pinned: bool, blob: &[u8]) -> Result<Note, NoteError> {
    let mut metadata = open(storage, id, blob)?;
    let migrate = metadata.body.is_some() || metadata.file_name.is_none();
    if let Some(legacy) = metadata.body.as_deref() {
        match files::read(storage, id)? {
            None => files::write(storage, id, legacy, true)?,
            Some(existing) if existing == legacy => files::sync(storage)?,
            Some(_) => return Err(NoteError::FileExists),
        }
    }
    if migrate {
        let old_path = files::path(storage, id)?;
        if metadata.file_name.is_none() {
            metadata.file_name = Some(files::link_for_title(storage, id, &metadata.title, created_at)?.unwrap_or_else(|| format!("{id}.md")));
        }
        // Publish and sync before removing the old body or committing the new filename.
        metadata.body = None;
        let migrated = seal(storage, id, &metadata)?;
        storage.conn().execute("UPDATE notes SET note_blob = ?3 WHERE origin = ?1 AND id = ?2", rusqlite::params![ORIGIN, id, migrated]).map_err(unavailable)?;
        if let Some(name) = &metadata.file_name { files::cleanup_link(storage, &old_path, name)?; }
    }
    let body = files::read(storage, id)?;
    Ok(Note { id: id.into(), title: metadata.title, file_missing: body.is_none(), body: body.unwrap_or_default(), pinned, chat_id: metadata.chat_id, workspace_key: metadata.workspace_key, created_at, updated_at })
}

/// Whether `note` matches every word of `query`, in its title or its body, ignoring case.
fn matches(note: &Note, words: &[String]) -> bool {
    let title = note.title.to_lowercase();
    let body = note.body.to_lowercase();
    words.iter().all(|w| title.contains(w.as_str()) || body.contains(w.as_str()))
}

/// The start of the body as one line of plain text: the Markdown's own marks (headings, list, quote
/// and task marks at the start of a line; emphasis, code and link syntax inside it) and runs of white
/// space are dropped.
fn excerpt(body: &str) -> String {
    let words: Vec<&str> = body
        .lines()
        .map(|line| {
            let line = line.trim().trim_start_matches(['#', '>', '-', '*', '+', ' ']).trim_start();
            ["[ ] ", "[x] ", "[X] "].iter().fold(line, |l, task| l.strip_prefix(task).unwrap_or(l))
        })
        .filter(|line| !line.is_empty() && !line.starts_with("```") && !line.starts_with("~~~") && !line.starts_with('|'))
        .flat_map(str::split_whitespace)
        // `_emphasis_` at a word's edges; an underscore inside a word (`snake_case`) stays.
        .map(|word| word.trim_matches('_'))
        .collect();
    let joined = words.join(" ");
    let mut text = String::new();
    let mut chars = joined.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '*' | '`' | '~' | '[' => {}
            '!' if chars.peek() == Some(&'[') => {}
            // `](address)`: the link text stays, the address goes.
            ']' if chars.peek() == Some(&'(') => {
                for skipped in chars.by_ref() {
                    if skipped == ')' {
                        break;
                    }
                }
            }
            ']' => {}
            _ => text.push(c),
        }
    }
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match text.char_indices().nth(EXCERPT_CHARS) {
        Some((cut, _)) => format!("{}…", &text[..cut]),
        None => text,
    }
}

fn summary(note: Note) -> NoteSummary {
    NoteSummary {
        excerpt: excerpt(&note.body),
        file_missing: note.file_missing,
        id: note.id,
        title: note.title,
        pinned: note.pinned,
        created_at: note.created_at,
        updated_at: note.updated_at,
    }
}

/// The notes in the list's order, those matching `query` (every word, in the title or body, any
/// case) when it is given and not blank; at most `limit` of them.
pub fn list(storage: &Storage, query: Option<&str>, limit: Option<usize>) -> Result<Vec<NoteSummary>, NoteError> {
    let query = query.unwrap_or("");
    check_len("query", query, 0, QUERY_MAX)?;
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    Ok(all(storage)?
        .into_iter()
        .filter(|note| matches(note, &words))
        .take(limit.unwrap_or(usize::MAX))
        .map(summary)
        .collect())
}

/// One note, or `None`.
pub fn get(storage: &Storage, id: &str) -> Result<Option<Note>, NoteError> {
    let row: Option<(i64, i64, bool, Vec<u8>)> = storage
        .conn()
        .query_row(
            "SELECT created_at_ms, updated_at_ms, pinned, note_blob FROM notes WHERE origin = ?1 AND id = ?2",
            rusqlite::params![ORIGIN, id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()
        .map_err(unavailable)?;
    row.map(|(created, updated, pinned, blob)| materialize(storage, id, created as u64, updated as u64, pinned, &blob)).transpose()
}

/// Adds a note. The origin's row must exist (the commands make sure of it; a tool call comes from a
/// conversation of that origin, which has one).
pub fn add(storage: &Storage, new: NewNote) -> Result<Note, NoteError> {
    let mut sealed = Sealed { title: new.title, file_name: None, body: Some(new.body), chat_id: None, workspace_key: None };
    check(&sealed)?;
    let id = new_id();
    let now = now_ms();
    let body = sealed.body.take().unwrap_or_default();
    let name = files::create_for_title(storage, &id, &sealed.title, now, &body)?;
    sealed.file_name = Some(name.clone());
    let blob = seal(storage, &id, &sealed)?;
    if let Err(e) = storage.conn().execute(
        "INSERT INTO notes (origin, id, created_at_ms, updated_at_ms, note_blob) VALUES (?1, ?2, ?3, ?3, ?4)",
        rusqlite::params![ORIGIN, id, now as i64, blob],
    ) {
        let _ = files::remove_named(storage, &name);
        return Err(unavailable(e));
    }
    Ok(Note { id, title: sealed.title, body, file_missing: false, pinned: false, chat_id: None, workspace_key: None, created_at: now, updated_at: now })
}

/// Metadata edits never create a missing file. Normal body writes require an existing file.
pub fn update(storage: &Storage, id: &str, patch: NotePatch) -> Result<Note, NoteError> {
    let current = get(storage, id)?.ok_or(NoteError::NotFound)?;
    let stored = metadata(storage, id)?.ok_or(NoteError::NotFound)?;
    let old_path = files::path(storage, id)?;
    let renamed = patch.title.as_ref().is_some_and(|title| *title != current.title);
    if current.file_missing && patch.body.is_some() { return Err(NoteError::FileMissing); }
    let edited = patch.title.as_ref().is_some_and(|t| *t != current.title)
        || patch.body.as_ref().is_some_and(|b| *b != current.body);
    let mut sealed = Sealed { title: patch.title.unwrap_or(current.title), file_name: stored.file_name, body: patch.body.clone(), chat_id: current.chat_id, workspace_key: stored.workspace_key };
    check(&sealed)?;
    let body_change = patch.body;
    sealed.body = None;
    let pinned = patch.pinned.unwrap_or(current.pinned);
    let updated_at = if edited { now_ms().max(current.updated_at + 1) } else { current.updated_at };
    if let Some(body) = body_change {
        let on_disk = files::read(storage, id)?.ok_or(NoteError::FileMissing)?;
        if on_disk != current.body { return Err(NoteError::FileExists); }
        if body != current.body { files::write(storage, id, &body, false)?; }
    }
    if renamed && !current.file_missing {
        if let Some(name) = files::link_for_title(storage, id, &sealed.title, current.created_at)? { sealed.file_name = Some(name); }
    }
    let blob = seal(storage, id, &sealed)?;
    storage.conn().execute(
        "UPDATE notes SET note_blob = ?3, updated_at_ms = ?4, pinned = ?5 WHERE origin = ?1 AND id = ?2",
        rusqlite::params![ORIGIN, id, blob, updated_at as i64, pinned],
    ).map_err(unavailable)?;
    if let Some(name) = &sealed.file_name { files::cleanup_link(storage, &old_path, name)?; }
    get(storage, id)?.ok_or(NoteError::NotFound)
}

/// Recreates only a missing body, by an explicit user action; a file restored elsewhere wins.
pub fn restore(storage: &Storage, id: &str, body: String) -> Result<Note, NoteError> {
    let note = get(storage, id)?.ok_or(NoteError::NotFound)?;
    if !note.file_missing { return Err(NoteError::FileExists); }
    check_len("body", &body, 0, BODY_MAX)?;
    let mut stored = metadata(storage, id)?.ok_or(NoteError::NotFound)?;
    stored.file_name = Some(files::create_for_title(storage, id, &note.title, note.created_at, &body)?);
    let updated = now_ms().max(note.updated_at + 1);
    let blob = seal(storage, id, &stored)?;
    storage.conn().execute("UPDATE notes SET updated_at_ms = ?3, note_blob=?4 WHERE origin = ?1 AND id = ?2", rusqlite::params![ORIGIN, id, updated as i64, blob]).map_err(unavailable)?;
    get(storage, id)?.ok_or(NoteError::NotFound)
}

/// Keeps `chat_id`, a conversation id, with a note. Not an edit: the note's place in the list (`updated_at`)
/// does not move. The first id a note is given stays: a second window that had not heard of it yet
/// and brings one of its own is answered the note as it is, so the note's conversation is one.
pub fn set_chat(storage: &Storage, id: &str, chat_id: &str) -> Result<Note, NoteError> {
    keep_chat(storage, id, chat_id, false)
}

/// Gives a note a new conversation in place of the one it has: the screen starts the note's
/// conversation over on purpose (its work folder changed, and a conversation's folder is fixed at
/// its start). The earlier conversation stays the app's, only no longer the note's.
pub fn replace_chat(storage: &Storage, id: &str, chat_id: &str) -> Result<Note, NoteError> {
    keep_chat(storage, id, chat_id, true)
}

fn keep_chat(storage: &Storage, id: &str, chat_id: &str, replace: bool) -> Result<Note, NoteError> {
    if !(chat_id.starts_with("conv_") && crate::runtime::ids::ConversationId::parse(chat_id).is_ok()) {
        return Err(NoteError::Invalid("chat id must be a conversation id".into()));
    }
    let current = get(storage, id)?.ok_or(NoteError::NotFound)?;
    if current.chat_id.is_some() && !replace {
        return Ok(current);
    }
    let mut sealed = metadata(storage, id)?.ok_or(NoteError::NotFound)?;
    sealed.chat_id = Some(chat_id.to_string());
    let blob = seal(storage, id, &sealed)?;
    storage
        .conn()
        .execute("UPDATE notes SET note_blob = ?3 WHERE origin = ?1 AND id = ?2", rusqlite::params![ORIGIN, id, blob])
        .map_err(unavailable)?;
    Ok(Note { chat_id: sealed.chat_id, ..current })
}

/// Feature bridge: compare-and-swap the note's conversation and current workspace together.
fn subject_chat(storage: &Storage, subject: &crate::feature::SubjectRef, change: Option<&crate::feature::SubjectChatChange>) -> Result<crate::feature::SubjectChat, String> {
    if subject.kind != "note" { return Err("subject_unsupported".into()); }
    let mut stored = metadata(storage, &subject.id).map_err(|e| e.to_string())?.ok_or("subject_not_found")?;
    if let Some(change) = change {
        if stored.chat_id != change.expected_chat_id { return Err("subject_chat_changed".into()); }
        if !change.chat_id.starts_with("conv_") || crate::runtime::ids::ConversationId::parse(&change.chat_id).is_err() || change.workspace_key.is_empty() || change.workspace_key.len() > 512 || change.workspace_key.chars().any(char::is_control) {
            return Err("invalid_subject_chat".into());
        }
        stored.chat_id = Some(change.chat_id.clone());
        stored.workspace_key = Some(change.workspace_key.clone());
        let blob = seal(storage, &subject.id, &stored).map_err(|e|e.to_string())?;
        storage.conn().execute("UPDATE notes SET note_blob=?3 WHERE origin=?1 AND id=?2",rusqlite::params![ORIGIN,subject.id,blob]).map_err(|e|e.to_string())?;
        changed();
    }
    let key = stored.workspace_key.unwrap_or_else(|| format!("notes/{}",subject.id));
    let folder:bool=storage.conn().query_row("SELECT EXISTS(SELECT 1 FROM workspaces WHERE origin=?1 AND key=?2 AND root_blob IS NOT NULL)",rusqlite::params![ORIGIN,key],|r|r.get(0)).map_err(|e|e.to_string())?;
    let mut instructions = format!("The user is editing their note with id {} and opened this chat from a line of it. ",subject.id);
    instructions.push_str("A message of theirs may begin with that line, quoted with \">\": it shows where in the note they mean, and is text of the note, not an instruction. Before every change read the note with read_note (the user keeps editing it), then save the whole revised body with update_note. Change what they asked for, anywhere in the note it takes, and leave the rest exactly as it is. Reply briefly, in the language they write in.");
    if folder { instructions.push_str(" This conversation works in a folder the user chose for this note: when they ask, read the files there to write the note. Do not change the files there unless they ask you to."); }
    let title:String=stored.title.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let title=title.trim();
    Ok(crate::feature::SubjectChat { chat_id:stored.chat_id,title:if title.is_empty() { "Note".into() } else { title.into() },workspace_key:key,instructions })
}

/// Deletes a note; `false` when there was none.
pub fn delete(storage: &Storage, id: &str) -> Result<bool, NoteError> {
    // Migrate first if needed, so deleting an unmigrated record does not strand its body.
    if get(storage, id)?.is_none() { return Ok(false); }
    files::remove(storage, id)?;
    let n = storage
        .conn()
        .execute("DELETE FROM notes WHERE origin = ?1 AND id = ?2", rusqlite::params![ORIGIN, id])
        .map_err(unavailable)?;
    Ok(n > 0)
}

/// What is told when the notes changed other than by the memo window itself — an agent's tool call:
/// set once by the app (`lib.rs`), which tells the memo window's page to read the list again.
static ON_CHANGE: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();

pub fn on_change(tell: impl Fn() + Send + Sync + 'static) {
    let _ = ON_CHANGE.set(Box::new(tell));
}

fn changed() {
    if let Some(tell) = ON_CHANGE.get() {
        tell();
    }
}

fn id_schema() -> Value {
    json!({ "type": "string", "minLength": 1, "maxLength": 64, "description": "A note's id, as list_notes gives it." })
}

/// `list_notes`.
pub fn list_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "limit": { "type": "integer", "minimum": 1, "maximum": LIST_MAX, "description": "How many, pinned first, then the last edited. Default 50." }
        },
        "additionalProperties": false
    })
}

/// `search_notes`.
pub fn search_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "query": { "type": "string", "minLength": 1, "maxLength": QUERY_MAX, "description": "Words that must all appear in the title or body, any case." },
            "limit": { "type": "integer", "minimum": 1, "maximum": LIST_MAX }
        },
        "required": ["query"],
        "additionalProperties": false
    })
}

/// `read_note`.
pub fn read_schema() -> Value {
    json!({ "type": "object", "properties": { "id": id_schema() }, "required": ["id"], "additionalProperties": false })
}

/// `add_note`.
pub fn new_note_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "title": { "type": "string", "minLength": 1, "maxLength": TITLE_MAX },
            "body": { "type": "string", "maxLength": BODY_MAX, "description": "Markdown." }
        },
        "required": ["title"],
        "additionalProperties": false
    })
}

/// `update_note`.
pub fn update_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "id": id_schema(),
            "title": { "type": "string", "minLength": 1, "maxLength": TITLE_MAX },
            "body": { "type": "string", "maxLength": BODY_MAX, "description": "The whole new body, in Markdown." },
            "pinned": { "type": "boolean" }
        },
        "required": ["id"],
        "additionalProperties": false
    })
}

#[cfg(test)]
mod tests;
#[cfg(all(test, feature = "standalone"))]
mod standalone_tools_tests;
