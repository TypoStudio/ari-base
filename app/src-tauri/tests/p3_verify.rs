//! The P3 security verification's demonstration tests, kept as regression tests (findings F4–F6).
//!
//! Each was written against the code the verification reviewed and failed there; each states the
//! property that has to hold. macOS spellings (`/System/Volumes/Data`, `/private/etc`) are the point
//! of F4, so this file is macOS-only.
#![cfg(target_os = "macos")]

use std::path::{Path, PathBuf};

use simple_issue_tracker_relay_lib::runtime::picked;
use simple_issue_tracker_relay_lib::runtime::sandbox;
use simple_issue_tracker_relay_lib::runtime::test_ctx::InMemoryRuntimeContext;
use simple_issue_tracker_relay_lib::runtime::workspaces;

const A: &str = "https://issue.example-a.test";

fn home() -> PathBuf {
    #[allow(deprecated)]
    std::env::home_dir().unwrap().canonicalize().unwrap()
}

// ---------------------------------------------------------------------------
// F4 — S-14 "too broad" refusals
// ---------------------------------------------------------------------------

/// `/System/Volumes/Data` is the data volume's root: it contains `/Users/<me>` through a firmlink
/// and so the home directory, `~/.ssh` and `~/Library/Keychains`. It is neither `/` nor an ancestor
/// of home by identity, which is why it used to pass.
#[test]
fn the_data_volume_root_is_refused() {
    let p = Path::new("/System/Volumes/Data");
    assert_eq!(p.canonicalize().unwrap(), p, "canonical form is itself");
    assert!(p.join(home().strip_prefix("/").unwrap()).is_dir(), "home is inside it");
    assert!(picked::refusal(p, None).is_some(), "the data volume's root is accepted as a working folder");
}

/// The same volume one level down *is* `/Users` by identity, and home's data-volume spelling is
/// home — both were already refused, and stay so.
#[test]
fn users_and_home_on_the_data_volume_are_refused() {
    assert!(picked::refusal(Path::new("/System/Volumes/Data/Users"), None).is_some());
    let alias = Path::new("/System/Volumes/Data").join(home().strip_prefix("/").unwrap());
    assert!(picked::refusal(&alias, None).is_some());
}

/// Every path that reaches `refusal` is canonical, and the canonical spellings of `/etc` and `/var`
/// are `/private/etc` and `/private/var` — so the plain entries alone never matched.
#[test]
fn the_canonical_etc_and_var_are_refused() {
    for raw in ["/etc", "/var"] {
        let canonical = Path::new(raw).canonicalize().unwrap();
        assert!(picked::refusal(&canonical, None).is_some(), "{raw} -> {canonical:?} is accepted");
    }
}

/// End to end: the user picks `/System/Volumes/Data` in the app's own dialog for a workspace; it is
/// not stored, and no spawn of that origin runs there.
#[tokio::test]
async fn the_data_volume_root_never_becomes_a_spawn_cwd() {
    let ctx = InMemoryRuntimeContext::new();
    ctx.register_deployment(A);
    let w = workspaces::ensure(&ctx, A, "repo").await.unwrap();
    ctx.ui_script().push_folder(Some(PathBuf::from("/System/Volumes/Data")));
    let registered = workspaces::register_root(&ctx, A, &w.workspace_id).await;
    let cwd = sandbox::cwd_for(&ctx, A, Some(&w.workspace_id)).await;
    assert!(
        registered.is_err() && cwd.is_err(),
        "registered={:?} cwd={:?}",
        registered.map(|w| w.has_root()),
        cwd
    );
}

/// A case variant of `~/Library` on the case-insensitive volume is `~/Library` (control).
#[test]
fn a_case_variant_of_library_is_refused() {
    for p in [home().join("LIBRARY").join("Keychains"), home().join("library")] {
        if let Ok(c) = p.canonicalize() {
            assert!(picked::refusal(&c, None).is_some(), "{c:?}");
        }
    }
}

// ---------------------------------------------------------------------------
// F5 — S-29 for the default folder
// ---------------------------------------------------------------------------

/// A registered root grants nothing once it no longer resolves to itself (S-29). The configured
/// default folder follows the same rule: swapped for a symlink, the next default-folder spawn of
/// the app's own screen is refused rather than run in the link's target.
#[tokio::test]
async fn a_default_folder_swapped_for_a_symlink_is_refused_at_spawn() {
    use simple_issue_tracker_relay_lib::runtime::origins::{self, TrustKind, BUNDLED_ORIGIN};
    let ctx = InMemoryRuntimeContext::new();
    origins::ensure_origin(&ctx, BUNDLED_ORIGIN, TrustKind::Bundled, "Ari").unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    let chosen = base.join("default-folder");
    let elsewhere = base.join("some-other-private-project");
    std::fs::create_dir_all(&chosen).unwrap();
    std::fs::create_dir_all(&elsewhere).unwrap();
    ctx.write_default_cwd(&chosen.display().to_string());
    let before = sandbox::cwd_for(&ctx, BUNDLED_ORIGIN, None).await.unwrap();
    assert_eq!(before, chosen);

    std::fs::remove_dir(&chosen).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &chosen).unwrap();
    let after = sandbox::cwd_for(&ctx, BUNDLED_ORIGIN, None).await;
    assert!(after.is_err(), "default folder swapped for a symlink still spawns in {after:?}");
}
