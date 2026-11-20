//! The notes' screen commands (piece 2 of 4): what the memo window's page calls over IPC.
//!
//! Who may call them is decided before any of these runs: `capabilities/notes.json` grants them to
//! the memo windows alone (`command_names::COMMANDS` — `notes` and the tabs beside it), and
//! `window_login::passes_gate` answers them, as the app's feature's commands, only while the calling
//! window's committed document is the bundled `notes.html` and the caller is local. The bodies take no origin from the page: the
//! notes are always the app's own ([`super::ORIGIN`]). The window is Tauri's, never the page's
//! word: a write tells the other memo tabs to read again.

use tauri::{AppHandle, Manager, WebviewWindow};

use super::{NewNote, Note, NoteError, NotePatch, NoteSummary};
use crate::runtime::origins::{self, TrustKind};
use crate::runtime::SharedRuntime;

/// What a refused command answers: the code (`invalid_note`, `not_found`, `unavailable`) the page
/// branches on, then the reason after a colon.
fn refused(e: NoteError) -> String {
    format!("{}: {e}", e.code())
}

/// Runs `f` on the open store, after making sure the app's own origin has its row.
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

/// The list: every note, pinned first, then the last edited — those matching `query` when given.
#[tauri::command]
pub fn notes_list(app: AppHandle, query: Option<String>) -> Result<Vec<NoteSummary>, String> {
    with_store(&app, |s| super::list(s, query.as_deref(), None))
}

#[tauri::command]
pub fn notes_get(app: AppHandle, id: String) -> Result<Note, String> {
    with_store(&app, |s| super::get(s, &id)?.ok_or(NoteError::NotFound))
}

/// A write that went through, told to the other memo tabs: each reads the list again.
fn told<T>(window: &WebviewWindow, result: Result<T, String>) -> Result<T, String> {
    if result.is_ok() {
        crate::shell::app_windows::tell_app_windows(window.app_handle(), Some(window.label()), super::CHANGED_EVENT);
    }
    result
}

#[tauri::command]
pub fn notes_add(app: AppHandle, window: WebviewWindow, input: NewNote) -> Result<Note, String> {
    told(&window, with_store(&app, |s| super::add(s, input)))
}

#[tauri::command]
pub fn notes_update(app: AppHandle, window: WebviewWindow, id: String, patch: NotePatch) -> Result<Note, String> {
    told(&window, with_store(&app, |s| super::update(s, &id, patch)))
}

/// Keeps the conversation id of the memo window's small chat with the note — or, with `replace`,
/// puts a new one in place of the note's (the screen started its conversation over). The other memo
/// tabs are told, as of any write, so a note opened in two of them has the one chat.
#[tauri::command]
pub fn notes_set_chat(app: AppHandle, window: WebviewWindow, id: String, chat_id: String, replace: Option<bool>) -> Result<Note, String> {
    let keep = if replace == Some(true) { super::replace_chat } else { super::set_chat };
    told(&window, with_store(&app, |s| keep(s, &id, &chat_id)))
}

#[tauri::command]
pub fn notes_delete(app: AppHandle, window: WebviewWindow, id: String) -> Result<bool, String> {
    told(&window, with_store(&app, |s| super::delete(s, &id)))
}

/// Only this explicit action may recreate a Markdown file removed outside the app.
#[tauri::command]
pub fn notes_restore(app: AppHandle, window: WebviewWindow, id: String, body: String) -> Result<Note, String> {
    told(&window, with_store(&app, |s| super::restore(s, &id, body)))
}
