//! Folders chosen for a quick chat (IST-6) — the `fld_` handle `workspace.pick-folder` answers.
//!
//! A quick chat normally runs in a registered project's checkout (`wks_`) or in the app's default
//! folder. The palette also offers "폴더 선택": any other directory, chosen **in the folder dialog on
//! this computer**. Design §5 still holds — the path never crosses the protocol. The browser gets
//! an opaque `fld_` id and names it in `conversation.start.workspaceId`; only this module can turn
//! the id back into a directory.
//!
//! In memory only, like [`super::picked`]: the dialog is the proof the user chose the folder, and
//! that proof is good for the run of the app that showed it. After a restart the id resolves to
//! nothing and the turn asks for the folder to be chosen again, instead of keeping a grant on disk
//! that a page could later reuse.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use rand_core::{OsRng, RngCore};

use super::context::RuntimeContext;
use super::picked;
use super::workspaces::WorkspaceError;

/// The id prefix, so a `workspaceId` can say which registry it belongs to.
pub const FOLDER_ID_PREFIX: &str = "fld_";

/// `(deployment, folderId) -> directory`. Keyed by deployment too (D8): one server's id is
/// "not found" to every other server.
fn folders() -> &'static Mutex<HashMap<(String, String), PathBuf>> {
    static FOLDERS: OnceLock<Mutex<HashMap<(String, String), PathBuf>>> = OnceLock::new();
    FOLDERS.get_or_init(Default::default)
}

/// A folder the user just chose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickedFolder {
    pub folder_id: String,
    /// The last path component, for the picker label. Not the path.
    pub name: String,
}

pub fn is_folder_id(id: &str) -> bool {
    id.starts_with(FOLDER_ID_PREFIX)
}

/// Puts the folder dialog up on this computer and remembers what came back.
///
/// A cancelled dialog and one that could not be shown are both `native_confirm_required`, as in
/// `workspace.register-root`: either way somebody has to choose at this machine. A root too broad
/// to be a working folder (`/`, the home directory) is refused even though the user chose it.
pub fn pick(ctx: &dyn RuntimeContext, deployment_id: &str) -> Result<PickedFolder, WorkspaceError> {
    let Some(chosen) = ctx.ui().pick_folder("빠른대화 작업 폴더 선택") else {
        return Err(WorkspaceError::NeedsTargetComputer);
    };
    let chosen = chosen.to_string_lossy().into_owned();
    picked::remember(&chosen);
    let root = picked::accept_root(&chosen, None).map_err(WorkspaceError::Rejected)?;

    let mut bytes = [0u8; 16];
    OsRng.fill_bytes(&mut bytes);
    let folder_id = format!("{FOLDER_ID_PREFIX}{}", URL_SAFE_NO_PAD.encode(bytes));
    let name = root
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    folders()
        .lock()
        .expect("quick folder lock")
        .insert((deployment_id.to_string(), folder_id.clone()), root);
    Ok(PickedFolder { folder_id, name })
}

/// The directory a `fld_` id names on this server, if this run of the app handed it out.
pub fn root(deployment_id: &str, folder_id: &str) -> Option<PathBuf> {
    folders()
        .lock()
        .expect("quick folder lock")
        .get(&(deployment_id.to_string(), folder_id.to_string()))
        .cloned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::test_ctx::InMemoryRuntimeContext;

    #[test]
    fn a_picked_folder_resolves_only_on_the_server_it_was_picked_for() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ctx = InMemoryRuntimeContext::new();
        ctx.ui_script().push_folder(Some(dir.path().to_path_buf()));

        let picked = pick(&ctx, "https://a.test").expect("picked");
        assert!(is_folder_id(&picked.folder_id));
        assert_eq!(
            root("https://a.test", &picked.folder_id),
            Some(dir.path().canonicalize().expect("canonical"))
        );
        assert_eq!(root("https://b.test", &picked.folder_id), None, "D8: another server's id");
    }

    #[test]
    fn a_cancelled_dialog_needs_the_target_computer() {
        let ctx = InMemoryRuntimeContext::new();
        let err = pick(&ctx, "https://a.test").expect_err("nothing chosen");
        assert_eq!(err.code(), "native_confirm_required");
    }
}
