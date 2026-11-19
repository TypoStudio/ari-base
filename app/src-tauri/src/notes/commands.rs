//! The notes' screen commands (piece 2 of 4): what the memo window's page calls over IPC.
//!
//! Who may call them is decided before any of these runs: `capabilities/notes.json` grants them to
//! the `notes` window alone (`command_names::NOTES`), and `window_login::passes_gate` answers them
//! only while that window's committed document is the bundled `notes.html` and the caller is local.
//! The bodies take no window or origin from the page: the notes are always the app's own
//! ([`super::ORIGIN`]).

use serde::Deserialize;
use tauri::{AppHandle, Manager};

use super::{NewNote, Note, NoteError};
use crate::runtime::origins::{self, TrustKind};
use crate::runtime::SharedRuntime;

/// What a refused command answers: the code (`invalid_note`, `not_found`, `unavailable`) the page
/// branches on, then the reason after a colon.
fn refused(e: NoteError) -> String {
    format!("{}: {e}", e.code())
}

/// Runs `f` on the open store, after making sure the app's own origin has its row (the first note
/// may come before the page's agent connection has made it).
fn with_store<T>(app: &AppHandle, f: impl FnOnce(&crate::storage::Storage) -> Result<T, NoteError>) -> Result<T, String> {
    let runtime = app
        .try_state::<SharedRuntime>()
        .map(|s| s.inner().clone())
        .ok_or_else(|| refused(NoteError::Unavailable("not started".into())))?;
    origins::ensure_origin(runtime.as_ref(), super::ORIGIN, TrustKind::Bundled, env!("BRAND_PRODUCT_NAME"))
        .map_err(|e| refused(NoteError::Unavailable(e.to_string())))?;
    let storage = runtime.storage().map_err(|e| refused(NoteError::Unavailable(e.to_string())))?;
    f(&storage).map_err(refused)
}

#[tauri::command]
pub fn notes_list(app: AppHandle) -> Result<Vec<Note>, String> {
    with_store(&app, |s| super::list(s, None))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AddInput {
    title: String,
    #[serde(default)]
    body: String,
}

#[tauri::command]
pub fn notes_add(app: AppHandle, input: AddInput) -> Result<Note, String> {
    with_store(&app, |s| super::add(s, NewNote { title: input.title, body: input.body, ..Default::default() }))
}

#[tauri::command]
pub fn notes_delete(app: AppHandle, id: String) -> Result<bool, String> {
    with_store(&app, |s| super::delete(s, &id))
}

#[tauri::command]
pub fn notes_set_summary(app: AppHandle, id: String, summary: String, tags: Vec<String>) -> Result<Note, String> {
    with_store(&app, |s| super::set_summary(s, &id, summary, tags))
}
