//! The folders on this computer that the person sees, and the one rule for where each goes. The
//! same rule on every OS:
//!
//! - **Apps** — what the person runs as an app (a fork's made apps): the person's own applications
//!   folder, [`apps_dir`]. `~/Applications` on macOS and Linux; on Windows the per-user programs
//!   folder `%LOCALAPPDATA%\Programs` (`FOLDERID_UserProgramFiles`), where per-user installs go.
//! - **Everything else the person opens** — a feature's own folder and the files it keeps there,
//!   the conversations' scratch folder: the OS Documents folder, [`documents_dir`].
//! - **What only the app reads** — the store, keys, the window files, downloaded models, installed
//!   packages — stays in the app's data folder (`storage::data_dir`), never in either.
//!
//! Nothing goes directly in the home folder. A folder an earlier build made there is moved by
//! [`relocate`] the first time the app starts after the change.

use std::path::{Path, PathBuf};

/// Which of the two places a folder the person sees goes in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// The OS Documents folder: [`documents_dir`].
    Documents,
    /// The person's applications folder: [`apps_dir`].
    Apps,
}

/// The OS Documents folder: `~/Documents` on macOS and Linux (or the XDG documents folder),
/// `%USERPROFILE%\Documents` (wherever the known folder points) on Windows. The same folder
/// Tauri's `document_dir` answers, which reads it the same way.
pub fn documents_dir() -> Option<PathBuf> {
    dirs::document_dir()
}

/// The person's applications folder: `~/Applications` on macOS and Linux, `%LOCALAPPDATA%\Programs`
/// on Windows. Not the system-wide `/Applications` or `Program Files`: nothing here needs an
/// administrator, and what is made in it is the person's own.
pub fn apps_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        dirs::data_local_dir().map(|local| local.join("Programs"))
    }
    #[cfg(not(windows))]
    {
        #[allow(deprecated)]
        std::env::home_dir().map(|home| home.join("Applications"))
    }
}

/// The folder for `place`.
pub fn dir_of(place: Place) -> Option<PathBuf> {
    match place {
        Place::Documents => documents_dir(),
        Place::Apps => apps_dir(),
    }
}

/// The folder `name` that an earlier build made directly in the home folder.
pub fn in_home(name: &str) -> Option<PathBuf> {
    #[allow(deprecated)]
    std::env::home_dir().map(|home| home.join(name))
}

/// What [`relocate`] did.
#[derive(Debug, PartialEq, Eq)]
pub enum Relocated {
    /// There was nothing at the old place.
    Nothing,
    /// The old folder held nothing of the person's, and is gone.
    RemovedEmpty,
    /// The old folder is now the new one.
    Moved,
    /// The old folder is left where it is, for this reason.
    Kept(String),
}

/// Files an OS leaves in a folder by itself: a folder holding only these holds nothing of the
/// person's.
const OS_LITTER: [&str; 3] = [".DS_Store", "desktop.ini", "Thumbs.db"];

/// The names in `dir` other than the OS's own litter, or `None` when it cannot be read.
fn contents(dir: &Path) -> Option<Vec<std::ffi::OsString>> {
    let entries = std::fs::read_dir(dir).ok()?;
    Some(entries.filter_map(Result::ok).map(|e| e.file_name()).filter(|name| !OS_LITTER.iter().any(|l| name == l)).collect())
}

/// Removes `dir` if it holds nothing but the OS's litter. Whether it is gone.
fn remove_if_empty(dir: &Path) -> bool {
    if contents(dir).is_none_or(|names| !names.is_empty()) {
        return false;
    }
    for litter in OS_LITTER {
        let _ = std::fs::remove_file(dir.join(litter));
    }
    std::fs::remove_dir(dir).is_ok()
}

/// Moves the folder an earlier build made at `old` to `new`, once.
///
/// - Nothing at `old`: nothing to do.
/// - `old` a link or a file rather than a real folder: someone's, left alone.
/// - `old` empty (but for the OS's litter): removed, and `new` is made when it is next needed.
/// - Otherwise `old` is renamed to `new` — the same files, nothing copied — if `new` is not there
///   or is itself empty. A `new` that already holds something is never merged into: `old` is kept,
///   and the reason is returned for the log.
///
/// A rename across volumes fails, and then `old` is kept too: the person can move it themselves.
pub fn relocate(old: &Path, new: &Path) -> Relocated {
    let Ok(meta) = std::fs::symlink_metadata(old) else { return Relocated::Nothing };
    if !meta.is_dir() {
        return Relocated::Kept(format!("{} is not a folder", old.display()));
    }
    if remove_if_empty(old) {
        return Relocated::RemovedEmpty;
    }
    if std::fs::symlink_metadata(new).is_ok() && !remove_if_empty(new) {
        return Relocated::Kept(format!("{} is already there", new.display()));
    }
    if let Some(parent) = new.parent() {
        if let Err(e) = std::fs::create_dir_all(parent) {
            return Relocated::Kept(format!("{}: {e}", parent.display()));
        }
    }
    match std::fs::rename(old, new) {
        Ok(()) => Relocated::Moved,
        Err(e) => Relocated::Kept(format!("{} → {}: {e}", old.display(), new.display())),
    }
}

/// [`relocate`], with what happened written to the log — what a startup step wants.
pub fn relocate_logged(old: &Path, new: &Path) -> Relocated {
    let outcome = relocate(old, new);
    match &outcome {
        Relocated::Nothing => {}
        Relocated::RemovedEmpty => eprintln!("[folders] removed the empty folder {}", old.display()),
        Relocated::Moved => eprintln!("[folders] moved {} to {}", old.display(), new.display()),
        Relocated::Kept(why) => eprintln!("[folders] left {} where it is: {why}", old.display()),
    }
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apps_and_documents_are_never_the_home_folder_itself() {
        #[allow(deprecated)]
        let home = std::env::home_dir().unwrap();
        for place in [Place::Documents, Place::Apps] {
            let dir = dir_of(place).unwrap();
            assert_ne!(dir, home, "{place:?}");
            assert!(dir.starts_with(&home), "{place:?}: {}", dir.display());
        }
        #[cfg(not(windows))]
        assert_eq!(apps_dir().unwrap(), home.join("Applications"));
        #[cfg(windows)]
        assert!(apps_dir().unwrap().ends_with("Programs"));
    }

    #[test]
    fn a_folder_with_files_is_moved_whole() {
        let root = tempfile::tempdir().unwrap();
        let (old, new) = (root.path().join("Old"), root.path().join("docs/New"));
        std::fs::create_dir_all(old.join("inner")).unwrap();
        std::fs::write(old.join("inner/a.txt"), "a").unwrap();
        assert_eq!(relocate(&old, &new), Relocated::Moved);
        assert!(!old.exists());
        assert_eq!(std::fs::read_to_string(new.join("inner/a.txt")).unwrap(), "a");
        // Once: there is nothing left to move.
        assert_eq!(relocate(&old, &new), Relocated::Nothing);
    }

    #[test]
    fn an_empty_folder_is_removed_and_nothing_is_made() {
        let root = tempfile::tempdir().unwrap();
        let (old, new) = (root.path().join("Old"), root.path().join("New"));
        std::fs::create_dir(&old).unwrap();
        std::fs::write(old.join(".DS_Store"), "").unwrap();
        assert_eq!(relocate(&old, &new), Relocated::RemovedEmpty);
        assert!(!old.exists() && !new.exists());
    }

    #[test]
    fn a_new_folder_that_holds_something_is_never_merged_into() {
        let root = tempfile::tempdir().unwrap();
        let (old, new) = (root.path().join("Old"), root.path().join("New"));
        std::fs::create_dir(&old).unwrap();
        std::fs::write(old.join("a.txt"), "old").unwrap();
        std::fs::create_dir(&new).unwrap();
        std::fs::write(new.join("a.txt"), "new").unwrap();
        assert!(matches!(relocate(&old, &new), Relocated::Kept(_)));
        assert_eq!(std::fs::read_to_string(old.join("a.txt")).unwrap(), "old");
        assert_eq!(std::fs::read_to_string(new.join("a.txt")).unwrap(), "new");
        // An empty one is only in the way.
        std::fs::remove_file(new.join("a.txt")).unwrap();
        assert_eq!(relocate(&old, &new), Relocated::Moved);
        assert_eq!(std::fs::read_to_string(new.join("a.txt")).unwrap(), "old");
    }

    #[cfg(unix)]
    #[test]
    fn a_link_is_someones_and_left_alone() {
        let root = tempfile::tempdir().unwrap();
        let (target, old, new) = (root.path().join("target"), root.path().join("Old"), root.path().join("New"));
        std::fs::create_dir(&target).unwrap();
        std::os::unix::fs::symlink(&target, &old).unwrap();
        assert!(matches!(relocate(&old, &new), Relocated::Kept(_)));
        assert!(std::fs::symlink_metadata(&old).unwrap().file_type().is_symlink() && !new.exists());
    }
}
