// Ported from desktop/src-tauri/src/picked.rs @ 1b877a8
//
// Verbatim (inventory §1: "프로세스 내 전역 허용목록이라 그대로 복사"). The only change is what
// fills it: `commands::pick_folder`/`pick_files` called `remember`/`remember_file` after the
// `rfd` dialog, and in this app `projects::register_source_folder` does it after
// `ctx.ui().pick_folder`. The allow-list itself, `too_broad`, `accept_root` and every test are
// unchanged, because they are the trust root the trust model names ("접근할 경로").
//
// The one edit below the port line is in the tests: the fixtures built their directories at fixed
// names under `std::env::temp_dir()` (`sitk-picked-test-*`), which two test binaries running at
// once share. `a_symlink_to_a_picked_root_is_stored_as_the_real_path` then races on
// `remove_file` + `symlink` against the same path and one of the two gets `AlreadyExists` — and
// `desktop/`'s copy uses the same names, so running both suites together collides as well. They
// use `tempfile::tempdir()` now, like the rest of this crate's tests. What each test asserts is
// untouched.
// Which directories the user actually chose in a native dialog.
//
// `sandbox.rs` decides whether a working directory is allowed by checking it against the project
// sources in `projects.json` and the configured `default_cwd`. That check is sound, but both of
// its inputs used to be plain strings a remote page could write: a page could save a mapping
// rooted at `/`, and then every path on the machine passed the check. The trust root was
// settable by the thing being constrained.
//
// So a root has to come from somewhere the page cannot reach. The native folder picker is that
// place — the user physically selects the directory, in a dialog the page does not draw. This
// module remembers what the picker returned, and the commands that write a root require a match.
//
// Deliberately in memory only, and deliberately not keyed by a handle:
//   - In memory, because persisting it would make it another file a page could aim at, and
//     because a root already written to `projects.json` is grandfathered anyway (see
//     `matches_or_unchanged`). What needs proof is a *new* root, and a new root means the user
//     just used the picker.
//   - Not by handle, because the webview already sends back exactly the string the picker
//     returned. Comparing canonical paths needs no new wire type and no change to the settings UI.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

fn picked() -> &'static Mutex<HashSet<PathBuf>> {
    static PICKED: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    PICKED.get_or_init(Default::default)
}

/// Files the user chose, kept apart from the directories.
///
/// Same rule, different question: `read_attachment_preview` returns the bytes of any image path
/// it is handed, which for a remote page is an arbitrary-file read — `~/Desktop/*.png` is where
/// screenshots of credentials live. Every legitimate path into it comes from `pick_files` or
/// `stage_dropped_file`, so those are the only ones it accepts.
fn picked_files() -> &'static Mutex<HashSet<PathBuf>> {
    static FILES: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    FILES.get_or_init(Default::default)
}

/// Remember a file the native picker returned, or one this app wrote for a drop.
pub fn remember_file(path: &str) {
    if let Some(c) = canonical(path) {
        if let Ok(mut set) = picked_files().lock() {
            set.insert(c);
        }
    }
}

/// Whether this file is one the user chose this run.
pub fn was_picked_file(path: &str) -> bool {
    let Some(c) = canonical(path) else { return false };
    picked_files().lock().map(|s| s.contains(&c)).unwrap_or(false)
}

/// Canonical form, following symlinks. A root that cannot be resolved is not a root.
fn canonical(p: &str) -> Option<PathBuf> {
    Path::new(p.trim()).canonicalize().ok()
}

/// Remember a directory the native picker just returned.
pub fn remember(path: &str) {
    if let Some(c) = canonical(path) {
        if let Ok(mut set) = picked().lock() {
            set.insert(c);
        }
    }
}

/// Whether this path is one the user chose in the picker during this run.
pub fn was_picked(path: &str) -> bool {
    let Some(c) = canonical(path) else { return false };
    picked().lock().map(|s| s.contains(&c)).unwrap_or(false)
}

/// Roots so broad that allowing one is the same as allowing everything.
///
/// The picker can reach these, so a page that opens it with a persuasive title could still talk
/// a user into selecting one. Refusing them costs nothing real — a project source is a repository,
/// not a whole volume — and it removes the only outcome of that dialog worth attacking.
fn too_broad(path: &Path) -> bool {
    if path.parent().is_none() {
        return true; // filesystem root
    }
    // A mounted volume's root — `/Volumes/Data` has a parent, so the check above misses it.
    if path.parent() == Some(Path::new("/Volumes")) {
        return true;
    }
    #[allow(deprecated)]
    if let Some(home) = std::env::home_dir().and_then(|h| h.canonicalize().ok()) {
        if path == home {
            return true;
        }
        // `/Users`, `/home`, `C:\Users` — the parent of every account's home.
        if let Some(above_home) = home.parent() {
            if path == above_home {
                return true;
            }
        }
        // The standard user folders. A repository lives *under* one of these, never at one:
        // naming the folder itself grants every unrelated thing in it.
        for name in ["Desktop", "Documents", "Downloads", "Library", "Pictures", "Movies", "Music"] {
            if path == home.join(name) {
                return true;
            }
        }
    }
    false
}

/// Too broad to be a project source, whatever it resolves to.
///
/// Public because `sandbox` applies it at use time as well. Checking only on write leaves any
/// over-broad row an earlier build already stored — and an install that stored one is exactly
/// the install this check exists for.
pub fn root_is_too_broad(path: &Path) -> bool {
    too_broad(path)
}

/// Accept a root a caller wants to store, returning the canonical form to store.
///
/// `previous` is what that setting already held; an unchanged value passes without a fresh pick,
/// so editing a mapping's runner or model does not make the user re-select the folder. Any change
/// has to name a directory the picker returned this run.
pub fn accept_root(path: &str, previous: Option<&str>) -> Result<PathBuf, String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err("경로가 비어 있습니다".to_string());
    }
    let resolved = canonical(trimmed).ok_or_else(|| format!("경로를 찾을 수 없습니다: {trimmed}"))?;
    if !resolved.is_dir() {
        return Err(format!("디렉터리가 아닙니다: {trimmed}"));
    }
    if too_broad(&resolved) {
        return Err(format!(
            "너무 넓은 경로는 프로젝트 소스로 등록할 수 없습니다: {}\n프로젝트 저장소 디렉터리를 선택하세요.",
            resolved.display()
        ));
    }
    // Unchanged from what is already stored — the user approved this one before.
    if let Some(prev) = previous {
        if canonical(prev).as_deref() == Some(resolved.as_path()) {
            return Ok(resolved);
        }
    }
    if was_picked(trimmed) {
        return Ok(resolved);
    }
    Err(format!(
        "이 경로는 폴더 선택 창으로 고른 것이 아닙니다: {}\n설정에서 [찾아보기]로 폴더를 선택하세요.",
        resolved.display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A directory nobody else can be holding. Returned alongside its `TempDir` guard, which has
    /// to stay alive for the length of the test — dropping it deletes the directory.
    fn scratch() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("temp dir");
        let inner = dir.path().join("repo");
        std::fs::create_dir_all(&inner).expect("scratch dir");
        (dir, inner)
    }

    #[test]
    fn an_unpicked_path_is_refused() {
        let (_guard, dir) = scratch();
        let p = dir.to_string_lossy().into_owned();
        assert!(accept_root(&p, None).is_err());
    }

    #[test]
    fn a_picked_path_is_accepted() {
        let (_guard, dir) = scratch();
        let p = dir.to_string_lossy().into_owned();
        remember(&p);
        // The canonical form comes back, and that is what the caller must store: keeping the
        // string as typed lets a symlink under it be repointed later, which moves the root.
        let stored = accept_root(&p, None).unwrap();
        assert_eq!(stored, std::fs::canonicalize(&dir).unwrap());
    }

    /// An agent working inside an allowed root can create a symlink there. Storing the path as
    /// typed would let it name the link, then repoint the link at `/` afterwards and move the
    /// root with it.
    #[cfg(unix)]
    #[test]
    fn a_symlink_to_a_picked_root_is_stored_as_the_real_path() {
        let (guard, dir) = scratch();
        // Inside the same private directory, so nothing outside this test can see either end.
        let link = guard.path().join("link");
        std::os::unix::fs::symlink(&dir, &link).expect("symlink");
        remember(&dir.to_string_lossy());
        let stored = accept_root(&link.to_string_lossy(), None).unwrap();
        assert_eq!(stored, std::fs::canonicalize(&dir).unwrap());
    }

    #[test]
    fn the_stored_value_passes_unchanged() {
        let (guard, dir) = scratch();
        let p = dir.to_string_lossy().into_owned();
        // Never picked, but it is what the mapping already held.
        assert!(accept_root(&p, Some(&p)).is_ok());
        // A different path is not covered by that.
        let other = guard.path().join("other");
        std::fs::create_dir_all(&other).expect("other dir");
        assert!(accept_root(&other.to_string_lossy(), Some(&p)).is_err());
    }

    #[test]
    fn the_filesystem_root_is_refused_even_when_picked() {
        // The attack in the review: sourcePath "/" turns the cwd check into a no-op.
        remember("/");
        let err = accept_root("/", None).unwrap_err();
        assert!(err.contains("너무 넓은"), "{err}");
    }

    #[test]
    fn the_home_directory_is_refused_even_when_picked() {
        #[allow(deprecated)]
        let Some(home) = std::env::home_dir() else { return };
        let p = home.to_string_lossy().into_owned();
        remember(&p);
        let err = accept_root(&p, None).unwrap_err();
        assert!(err.contains("너무 넓은"), "{err}");
    }

    #[test]
    fn the_standard_user_folders_are_refused() {
        #[allow(deprecated)]
        let Some(home) = std::env::home_dir().and_then(|h| h.canonicalize().ok()) else { return };
        for name in ["Desktop", "Documents", "Downloads"] {
            let p = home.join(name);
            if !p.is_dir() {
                continue;
            }
            remember(&p.to_string_lossy());
            let err = accept_root(&p.to_string_lossy(), None).unwrap_err();
            assert!(err.contains("너무 넓은"), "{name}: {err}");
        }
        // A repository under one of them is fine — it is the folder itself that is too broad.
        assert!(!too_broad(&home.join("Documents").join("my-repo")));
    }

    #[test]
    fn a_picked_file_is_told_apart_from_a_picked_directory() {
        let (_guard, dir) = scratch();
        let file = dir.join("shot.png");
        std::fs::write(&file, b"x").unwrap();

        // Choosing the directory does not make its contents readable.
        remember(&dir.to_string_lossy());
        assert!(!was_picked_file(&file.to_string_lossy()));

        remember_file(&file.to_string_lossy());
        assert!(was_picked_file(&file.to_string_lossy()));
        // And a file nobody chose stays out.
        assert!(!was_picked_file(&dir.join("other.png").to_string_lossy()));
    }

    #[test]
    fn a_missing_path_is_refused() {
        let (guard, _dir) = scratch();
        let missing = guard.path().join("does-not-exist");
        assert!(accept_root(&missing.to_string_lossy(), None).is_err());
        assert!(accept_root("", None).is_err());
    }
}
