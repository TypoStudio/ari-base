//! The notes' agent tools (piece 3 of 4): what the agent may do with notes, as [`AppTool`]s for the
//! in-app tool host. Same names, schemas and answers as `server/tools/notes.js`, so a prompt written
//! for one works with the other.
//!
//! `add_note` is a write: the gate asks the user before each call (`write: true`), as for any tool
//! that changes data. `list_notes` only reads.

use serde_json::{json, Value};

use super::{NewNote, NoteError};
use crate::runtime::toolhost::app::AppTool;
use crate::runtime::toolhost::ToolCaller;
use crate::storage::Storage;

/// The tools this feature adds to the conversations of the app's own pages.
pub fn tools() -> Vec<AppTool> {
    vec![
        AppTool {
            name: "list_notes",
            description: "List the user's notes, newest first. Each has id, title, body, summary (or null), tags, createdAt and updatedAt.",
            input_schema: super::list_options_schema,
            write: false,
            run: list_notes,
        },
        AppTool {
            name: "add_note",
            description: "Add a note for the user. Give a short title and, optionally, a body in Markdown and tags.",
            input_schema: super::new_note_schema,
            write: true,
            run: add_note,
        },
    ]
}

fn said(e: NoteError) -> String {
    e.to_string()
}

fn list_notes(storage: &Storage, _caller: &ToolCaller<'_>, args: Value) -> Result<Value, String> {
    let limit = args.get("limit").and_then(Value::as_u64).map(|n| n as usize);
    Ok(json!({ "notes": super::list(storage, limit).map_err(said)? }))
}

fn add_note(storage: &Storage, _caller: &ToolCaller<'_>, args: Value) -> Result<Value, String> {
    let new: NewNote = serde_json::from_value(args).map_err(|e| e.to_string())?;
    Ok(json!({ "note": super::add(storage, new).map_err(said)? }))
}
