// Ported from desktop/src-tauri/src/picked.rs @ 1b877a8, reworked in protocol v2 (plan P3 §3.5).
//
// Which directories the user actually chose in a native dialog, and which ones no dialog answer can
// make a working folder.
//
// `sandbox.rs` decides whether a working directory is allowed by checking it against the asking
// origin's registered workspace roots and, for the app's own screens, the configured `default_cwd`.
// A root therefore has to come from somewhere the page cannot reach: the native folder picker,
// whose answer this module remembers — per asking origin, since a folder chosen for one origin is
// not one chosen for another.
//
// Deliberately in memory only: persisting it would make it another file a page could aim at, and a
// root already stored is grandfathered by `accept_root`'s `previous`. What needs proof is a *new*
// root, and a new root means the user just used the picker.
//
// What the picker can still reach and must not grant — the home directory, its credential folders,
// the app's own data — is refused by [`refusal`], by file identity rather than by path text (S-14).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use super::context::{AppFile, RuntimeContext};

/// What the picker returned, per asking origin (plan P3 §3.2): a folder chosen for one origin is
/// not a choice made for another.
type Picks = Mutex<HashSet<(String, PathBuf)>>;

fn picked() -> &'static Picks {
    static PICKED: OnceLock<Picks> = OnceLock::new();
    PICKED.get_or_init(Default::default)
}

/// Files the user chose, kept apart from the directories.
///
/// Same rule, different question: a preview returns the bytes of any image path it is handed, which
/// for a remote page is an arbitrary-file read — `~/Desktop/*.png` is where screenshots of
/// credentials live. Every legitimate path into it comes from the file picker, so those are the
/// only ones it accepts.
fn picked_files() -> &'static Picks {
    static FILES: OnceLock<Picks> = OnceLock::new();
    FILES.get_or_init(Default::default)
}

/// Remember a file the native picker returned for `origin`.
pub fn remember_file(origin: &str, path: &str) {
    if let Some(c) = canonical(path) {
        if let Ok(mut set) = picked_files().lock() {
            set.insert((origin.to_string(), c));
        }
    }
}

/// Whether this file is one the user chose for `origin` this run.
pub fn was_picked_file(origin: &str, path: &str) -> bool {
    let Some(c) = canonical(path) else { return false };
    picked_files()
        .lock()
        .map(|s| s.contains(&(origin.to_string(), c)))
        .unwrap_or(false)
}

/// Canonical form, following symlinks. A root that cannot be resolved is not a root.
fn canonical(p: &str) -> Option<PathBuf> {
    Path::new(p.trim()).canonicalize().ok()
}

/// Remember a directory the native picker just returned for `origin`.
pub fn remember(origin: &str, path: &str) {
    if let Some(c) = canonical(path) {
        if let Ok(mut set) = picked().lock() {
            set.insert((origin.to_string(), c));
        }
    }
}

/// Whether this path is one the user chose in the picker for `origin` during this run.
pub fn was_picked(origin: &str, path: &str) -> bool {
    let Some(c) = canonical(path) else { return false };
    picked()
        .lock()
        .map(|s| s.contains(&(origin.to_string(), c)))
        .unwrap_or(false)
}

// ---------------------------------------------------------------------------
// One dialog at a time (S-14)
// ---------------------------------------------------------------------------

/// Which app instances have a dialog up, by data directory. One per process in the app; one per
/// test context in the test binaries, which run many apps side by side.
fn dialogs_open() -> &'static Mutex<HashSet<PathBuf>> {
    static OPEN: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    OPEN.get_or_init(Default::default)
}

/// Held while a folder or file dialog is on screen. A second request while one is open is refused
/// (`native_confirm_required`) rather than stacked: a page must not be able to put a second dialog
/// over the one the user is reading.
pub struct DialogSlot(PathBuf);

impl Drop for DialogSlot {
    fn drop(&mut self) {
        if let Ok(mut open) = dialogs_open().lock() {
            open.remove(&self.0);
        }
    }
}

/// The slot, or `None` when a dialog is already up.
pub fn open_dialog(ctx: &dyn RuntimeContext) -> Option<DialogSlot> {
    let key = ctx.app_file(AppFile::Settings);
    let mut open = dialogs_open().lock().ok()?;
    open.insert(key.clone()).then(|| DialogSlot(key))
}

// ---------------------------------------------------------------------------
// Too broad to be a working folder (S-14)
// ---------------------------------------------------------------------------

/// Why a folder cannot be a working folder however it was chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// The filesystem root, a volume's root, or anything under `/Volumes` at its top.
    VolumeRoot,
    /// The home directory, by file identity — another spelling of it is still it.
    Home,
    /// A directory the home directory sits under (`/Users`, `/`), by any spelling
    /// (`/System/Volumes/Data`).
    AboveHome,
    /// One of the standard user folders (`Desktop`, `Documents`, …), the folder itself.
    UserFolder,
    /// At or under a dot-directory directly in home (`.ssh`, `.aws`, `.config`, a CLI's own) or
    /// under `~/Library`: credentials and other programs' state.
    HomePrivate,
    /// At or under this app's own data directory.
    AppData,
    /// A system directory itself (`/System`, `/usr`, `/etc`, …).
    System,
}

/// Standard folders a repository lives *under*, never at.
const USER_FOLDERS: [&str; 8] = ["Desktop", "Documents", "Downloads", "Library", "Pictures", "Movies", "Music", "Applications"];

/// System directories refused as a whole. Exactly these: a temporary directory under `/private`
/// is a legitimate place to work.
const SYSTEM_DIRS: [&str; 10] = [
    "/System", "/Library", "/usr", "/etc", "/var", "/private", "/bin", "/sbin", "/opt", "/Applications",
];

/// The `(device, inode)` of a directory, which is what "the same directory" means whatever path
/// names it. `None` off Unix or when it cannot be read, and then the comparisons fall back to the
/// canonical path.
#[cfg(unix)]
fn identity(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).ok().map(|m| (m.dev(), m.ino()))
}

#[cfg(not(unix))]
fn identity(_path: &Path) -> Option<(u64, u64)> {
    None
}

fn same(a: &Path, b: &Path) -> bool {
    match (identity(a), identity(b)) {
        (Some(x), Some(y)) => x == y,
        _ => a == b,
    }
}

/// This app's own data directory, where the store, the keychain-backed metadata and the per-origin
/// folders live.
pub fn app_data_dir(ctx: &dyn RuntimeContext) -> Option<PathBuf> {
    ctx.app_file(AppFile::Settings).parent().and_then(|p| p.canonicalize().ok())
}

/// Why `path` (canonical) cannot be a working folder, or `None` when it can.
pub fn refusal(path: &Path, app_data: Option<&Path>) -> Option<Refusal> {
    #[allow(deprecated)]
    let home = std::env::home_dir().and_then(|h| h.canonicalize().ok());
    refusal_with(path, home.as_deref(), app_data)
}

/// [`refusal`] with the home directory given, so it can be tested without the real one.
fn refusal_with(path: &Path, home: Option<&Path>, app_data: Option<&Path>) -> Option<Refusal> {
    if path.parent().is_none() || same(path, Path::new("/")) {
        return Some(Refusal::VolumeRoot);
    }
    if path.parent() == Some(Path::new("/Volumes")) {
        return Some(Refusal::VolumeRoot);
    }
    // By identity, like home below: the path is canonical, and `/etc` canonicalises to
    // `/private/etc` (P3 verification F4).
    if SYSTEM_DIRS.iter().any(|d| same(path, Path::new(d))) {
        return Some(Refusal::System);
    }
    if let Some(home) = home {
        if same(path, home) {
            return Some(Refusal::Home);
        }
        if home.ancestors().skip(1).any(|above| same(path, above)) {
            return Some(Refusal::AboveHome);
        }
        // A folder that contains home under another spelling: `/System/Volumes/Data` holds
        // `Users/<me>` through a firmlink without being `/` (P3 verification F4).
        let contains_home = home.ancestors().skip(1).any(|above| {
            home.strip_prefix(above).is_ok_and(|below| same(&path.join(below), home))
        });
        if contains_home {
            return Some(Refusal::AboveHome);
        }
        if USER_FOLDERS.iter().any(|name| same(path, &home.join(name))) {
            return Some(Refusal::UserFolder);
        }
        // Under home, whichever spelling: find the ancestor that *is* home and look at the first
        // component below it.
        let mut below: Option<&std::ffi::OsStr> = None;
        for ancestor in path.ancestors() {
            if same(ancestor, home) {
                if let Some(first) = below {
                    let first = first.to_string_lossy();
                    if first.starts_with('.') || first == "Library" {
                        return Some(Refusal::HomePrivate);
                    }
                }
                break;
            }
            below = ancestor.file_name();
        }
    }
    if let Some(data) = app_data {
        if path.ancestors().any(|ancestor| same(ancestor, data)) {
            return Some(Refusal::AppData);
        }
    }
    None
}

/// The refusal as the user reads it. Every one says the same thing: pick the repository itself.
fn refusal_message(path: &Path) -> String {
    format!(
        "너무 넓거나 보호된 경로는 작업 폴더로 등록할 수 없습니다: {}\n프로젝트 저장소 디렉터리를 선택하세요.",
        path.display()
    )
}

/// Accept a root a caller wants to store for `origin`, returning the canonical form to store.
///
/// `previous` is what that setting already held; an unchanged value passes without a fresh pick.
/// Any change has to name a directory the picker returned for this origin this run.
pub fn accept_root(
    origin: &str,
    path: &str,
    previous: Option<&str>,
    app_data: Option<&Path>,
) -> Result<PathBuf, String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err("경로가 비어 있습니다".to_string());
    }
    let resolved = canonical(trimmed).ok_or_else(|| format!("경로를 찾을 수 없습니다: {trimmed}"))?;
    if !resolved.is_dir() {
        return Err(format!("디렉터리가 아닙니다: {trimmed}"));
    }
    if refusal(&resolved, app_data).is_some() {
        return Err(refusal_message(&resolved));
    }
    // Unchanged from what is already stored — the user approved this one before.
    if let Some(prev) = previous {
        if canonical(prev).as_deref() == Some(resolved.as_path()) {
            return Ok(resolved);
        }
    }
    if was_picked(origin, trimmed) {
        return Ok(resolved);
    }
    Err(format!(
        "이 경로는 폴더 선택 창으로 선택한 것이 아닙니다: {}\n폴더 선택 창으로 다시 선택하세요.",
        resolved.display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "https://a.test";
    const B: &str = "https://b.test";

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
        assert!(accept_root(A, &p, None, None).is_err());
    }

    #[test]
    fn a_picked_path_is_accepted_for_its_origin_only() {
        let (_guard, dir) = scratch();
        let p = dir.to_string_lossy().into_owned();
        remember(A, &p);
        // The canonical form comes back, and that is what the caller must store: keeping the
        // string as typed lets a symlink under it be repointed later, which moves the root.
        let stored = accept_root(A, &p, None, None).unwrap();
        assert_eq!(stored, std::fs::canonicalize(&dir).unwrap());
        // Plan P3 §3.2: a pick made for one origin is not one made for another.
        assert!(accept_root(B, &p, None, None).is_err(), "picked for A, not for B");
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
        remember(A, &dir.to_string_lossy());
        let stored = accept_root(A, &link.to_string_lossy(), None, None).unwrap();
        assert_eq!(stored, std::fs::canonicalize(&dir).unwrap());
    }

    #[test]
    fn the_stored_value_passes_unchanged() {
        let (guard, dir) = scratch();
        let p = dir.to_string_lossy().into_owned();
        // Never picked, but it is what the setting already held.
        assert!(accept_root(A, &p, Some(&p), None).is_ok());
        // A different path is not covered by that.
        let other = guard.path().join("other");
        std::fs::create_dir_all(&other).expect("other dir");
        assert!(accept_root(A, &other.to_string_lossy(), Some(&p), None).is_err());
    }

    #[test]
    fn the_filesystem_root_is_refused_even_when_picked() {
        // The attack in the review: a root of "/" turns the cwd check into a no-op.
        remember(A, "/");
        let err = accept_root(A, "/", None, None).unwrap_err();
        assert!(err.contains("너무 넓"), "{err}");
    }

    #[test]
    fn the_home_directory_is_refused_even_when_picked() {
        #[allow(deprecated)]
        let Some(home) = std::env::home_dir() else { return };
        let p = home.to_string_lossy().into_owned();
        remember(A, &p);
        let err = accept_root(A, &p, None, None).unwrap_err();
        assert!(err.contains("너무 넓"), "{err}");
    }

    #[test]
    fn the_standard_user_folders_are_refused() {
        #[allow(deprecated)]
        let Some(home) = std::env::home_dir().and_then(|h| h.canonicalize().ok()) else { return };
        for name in ["Desktop", "Documents", "Downloads", "Applications"] {
            let p = home.join(name);
            if !p.is_dir() {
                continue;
            }
            remember(A, &p.to_string_lossy());
            let err = accept_root(A, &p.to_string_lossy(), None, None).unwrap_err();
            assert!(err.contains("너무 넓"), "{name}: {err}");
        }
        // A repository under one of them is fine — it is the folder itself that is too broad.
        assert_eq!(refusal_with(&home.join("Documents").join("my-repo"), Some(&home), None), None);
        // The applications folder too (`user_folders::apps_dir`): the folder of an app made there is
        // fine, the folder of every app is not.
        assert_eq!(refusal_with(&home.join("Applications"), Some(&home), None), Some(Refusal::UserFolder));
        assert_eq!(refusal_with(&home.join("Applications").join("Some Apps").join("one"), Some(&home), None), None);
    }

    /// Security review S-14, with a home directory of the test's own so nothing real is touched.
    /// Refused: home's credential folders and what is under them, `~/Library`, the app's data
    /// directory, and an ancestor two levels above home. A repository under home is fine.
    #[test]
    fn credentials_app_data_and_ancestors_of_home_are_refused() {
        let root = tempfile::tempdir().expect("temp dir");
        let home = root.path().canonicalize().unwrap().join("u").join("me");
        let data = home.join("Library/Application Support/app/agent");
        for dir in [".ssh", ".aws/sso/cache", ".config/gh", "work/repo", "Library/Caches"] {
            std::fs::create_dir_all(home.join(dir)).unwrap();
        }
        std::fs::create_dir_all(&data).unwrap();
        let refused = |p: &Path| refusal_with(p, Some(&home), Some(&data));

        assert_eq!(refused(&home), Some(Refusal::Home));
        assert_eq!(refused(&home.join(".ssh")), Some(Refusal::HomePrivate));
        assert_eq!(refused(&home.join(".aws/sso/cache")), Some(Refusal::HomePrivate));
        assert_eq!(refused(&home.join(".config/gh")), Some(Refusal::HomePrivate));
        assert_eq!(refused(&home.join("Library/Caches")), Some(Refusal::HomePrivate));
        assert!(refused(&data).is_some(), "the app's own data directory");
        assert_eq!(refused(home.parent().unwrap().parent().unwrap()), Some(Refusal::AboveHome));
        assert_eq!(refused(&home.join("work/repo")), None, "a repository under home is a working folder");
        assert_eq!(refused(Path::new("/usr")), Some(Refusal::System));
    }

    /// S-14: the home directory is refused by **identity**, not by string. On macOS the data volume
    /// is also reachable as `/System/Volumes/Data/…` — another spelling `canonicalize` keeps — and
    /// the old string comparison let it through.
    #[cfg(target_os = "macos")]
    #[test]
    fn another_spelling_of_home_is_still_home() {
        let root = tempfile::tempdir().expect("temp dir");
        let home = root.path().canonicalize().unwrap();
        std::fs::create_dir_all(home.join(".ssh")).unwrap();
        let alias = Path::new("/System/Volumes/Data").join(home.strip_prefix("/").unwrap());
        if !alias.is_dir() || alias.canonicalize().ok().as_deref() == Some(home.as_path()) {
            // Not a system with a separate data-volume spelling; nothing to show here.
            return;
        }
        assert_ne!(alias, home, "two spellings");
        assert_eq!(refusal_with(&alias, Some(&home), None), Some(Refusal::Home));
        assert_eq!(refusal_with(&alias.join(".ssh"), Some(&home), None), Some(Refusal::HomePrivate));
    }

    /// P3 verification F4, with a home of the test's own: a folder that is not an ancestor of home
    /// but holds it under another spelling (here a link standing in for the data volume's firmlink)
    /// is refused, and so is a system directory named by its canonical spelling.
    #[cfg(unix)]
    #[test]
    fn a_folder_holding_home_under_another_spelling_and_canonical_system_dirs_are_refused() {
        let root = tempfile::tempdir().expect("temp dir");
        let base = root.path().canonicalize().unwrap();
        let home = base.join("vol/u/me");
        std::fs::create_dir_all(home.join("work")).unwrap();
        let volume = base.join("data");
        std::fs::create_dir_all(&volume).unwrap();
        std::os::unix::fs::symlink(base.join("vol"), volume.join("vol")).unwrap();
        let tail = home.strip_prefix(&base).unwrap();
        assert!(same(&volume.join(tail), &home), "the stand-in volume holds home");

        assert_eq!(refusal_with(&volume, Some(&home), None), Some(Refusal::AboveHome));
        assert_eq!(refusal_with(&home.join("work"), Some(&home), None), None, "a folder under home");
        assert_eq!(refusal_with(&base.join("vol").join("u").join("me").join("work"), Some(&home), None), None);
        for raw in ["/etc", "/var"] {
            let canonical = Path::new(raw).canonicalize().unwrap();
            assert_eq!(refusal_with(&canonical, Some(&home), None), Some(Refusal::System), "{canonical:?}");
        }
    }

    #[test]
    fn a_picked_file_is_told_apart_from_a_picked_directory() {
        let (_guard, dir) = scratch();
        let file = dir.join("shot.png");
        std::fs::write(&file, b"x").unwrap();

        // Choosing the directory does not make its contents readable.
        remember(A, &dir.to_string_lossy());
        assert!(!was_picked_file(A, &file.to_string_lossy()));

        remember_file(A, &file.to_string_lossy());
        assert!(was_picked_file(A, &file.to_string_lossy()));
        assert!(!was_picked_file(B, &file.to_string_lossy()), "picked for A, not for B");
        // And a file nobody chose stays out.
        assert!(!was_picked_file(A, &dir.join("other.png").to_string_lossy()));
    }

    #[test]
    fn a_missing_path_is_refused() {
        let (guard, _dir) = scratch();
        let missing = guard.path().join("does-not-exist");
        assert!(accept_root(A, &missing.to_string_lossy(), None, None).is_err());
        assert!(accept_root(A, "", None, None).is_err());
    }

    #[test]
    fn only_one_dialog_is_open_at_a_time() {
        let ctx = crate::runtime::test_ctx::InMemoryRuntimeContext::new();
        let other = crate::runtime::test_ctx::InMemoryRuntimeContext::new();
        let first = open_dialog(&ctx).expect("the slot is free");
        assert!(open_dialog(&ctx).is_none(), "a second dialog while one is up");
        assert!(open_dialog(&other).is_some(), "another app instance has its own");
        drop(first);
        assert!(open_dialog(&ctx).is_some(), "free again once the first closed");
    }
}
