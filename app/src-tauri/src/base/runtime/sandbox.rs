// Ported from desktop/src-tauri/src/sandbox.rs @ 1b877a8
//
// AIW-5-2 — where a local agent is allowed to run.
//
// The working directory for a session is never a string off the wire: a page names a `wks_`
// workspace, or nothing (the default folder), and this module turns that into a directory — and
// refuses when it cannot.
//
// The rule (plan P3 §3.3, §3.4):
//
//  - **The allowed set is the asking origin's own** (S-28): the folders the user registered for
//    that origin (`workspaces`), plus — only for the app's own screens, `bundled` and `standalone` —
//    the scratch folder and the configured default. A folder registered for one origin is not
//    usable from another, and a `server` origin must name a workspace it registered.
//  - **The cwd is derived at every spawn** (S-29): [`cwd_for`] resolves the workspace, canonicalises
//    the root *now*, checks it against the allowed set *now*, and answers the canonical path the
//    child is then started in. Nothing stores a cwd for a later spawn to trust. A root that became
//    a symlink to somewhere else after it was registered resolves to that somewhere else, which is
//    outside the allowed set, and is refused.
//  - **Too broad is refused at use time too** (S-14): a stored root is put through
//    [`picked::refusal`] again, so a row written before a rule existed grants nothing.
//
// Residual (plan §3.4): a same-user process that swaps a component between this check and the
// child's `current_dir` still wins. The path handed over is canonical, so only a component replaced
// in that window is affected.

use std::path::{Path, PathBuf};

use super::context::RuntimeContext;
use super::origins::TrustKind;
use super::picked;
use super::workspaces::{self, WorkspaceError};

/// Why a path was refused. Kept distinct so the caller can explain rather than just deny.
#[derive(Debug)]
pub enum SandboxError {
    /// The path does not exist (canonicalization failed).
    NotFound(String),
    /// The path resolves outside every folder this origin may use.
    Outside { path: String, roots: Vec<String> },
}

impl SandboxError {
    pub fn message(&self) -> String {
        match self {
            SandboxError::NotFound(p) => format!("경로를 찾을 수 없습니다: {p}"),
            SandboxError::Outside { path, roots } => format!(
                "허용되지 않은 경로입니다: {path}\n이 화면에 등록된 작업 폴더 안에서만 실행할 수 있습니다: {}",
                roots.join(", ")
            ),
        }
    }
}

impl From<SandboxError> for String {
    fn from(e: SandboxError) -> String {
        e.message()
    }
}

/// Whether a registered root is narrow enough to mean anything — applied at use time as well as
/// when the root is written (S-14).
fn usable_root(ctx: &dyn RuntimeContext, root: &Path) -> bool {
    picked::refusal(root, picked::app_data_dir(ctx).as_deref()).is_none()
}

/// Canonicalize, following symlinks. A path that cannot be resolved is refused rather than
/// passed through — a spawn against a non-existent directory fails later and less clearly.
fn resolve(p: &Path) -> Result<PathBuf, SandboxError> {
    p.canonicalize()
        .map_err(|_| SandboxError::NotFound(p.display().to_string()))
}

/// True when `candidate` is `root` or sits underneath it. Both must already be canonical.
///
/// Component-wise rather than a string prefix: `/home/me/work-secrets` starts with
/// `/home/me/work` as text but is not inside it.
pub(crate) fn is_within(candidate: &Path, root: &Path) -> bool {
    candidate == root || candidate.starts_with(root)
}

/// The scratch folder's name: the product's name without spaces (`build.rs`).
pub const SCRATCH_DIR: &str = env!("BRAND_SCRATCH_DIR");

/// Working directory for agent conversations that are not tied to a workspace.
///
/// Kept in the Documents folder (`user_folders`) rather than buried in the app data directory: the
/// user can open it, drop a file in it, or point a terminal at it. Its own empty folder rather than
/// Documents itself — an agent started there can read whatever its own tools reach. App-wide. An
/// earlier build kept it in the home folder; [`move_scratch_out_of_home`] moves that one.
pub fn scratch_workspace_dir() -> Option<PathBuf> {
    let documents = crate::user_folders::documents_dir()?;
    let _ = std::fs::create_dir_all(&documents);
    // Canonical Documents, so the folder's own path is canonical unless it was replaced by a link (F5).
    let base = documents.canonicalize().ok()?;
    let dir = base.join(SCRATCH_DIR);
    if !dir.exists() && std::fs::create_dir_all(&dir).is_err() {
        return None;
    }
    Some(dir)
}

/// The scratch folder an earlier build made in the home folder, moved to where it is now kept
/// (`user_folders::relocate`). Once, at startup, before any conversation can start in it.
pub fn move_scratch_out_of_home() {
    let (Some(old), Some(documents)) = (crate::user_folders::in_home(SCRATCH_DIR), crate::user_folders::documents_dir()) else { return };
    crate::user_folders::relocate_logged(&old, &documents.join(SCRATCH_DIR));
}

/// Whether `origin` may use the app's default folder (Q2): its own screens only.
pub fn default_folder_allowed(ctx: &dyn RuntimeContext, origin: &str) -> bool {
    matches!(
        super::origins::trust_kind_of(ctx, origin),
        Some(TrustKind::Bundled | TrustKind::Standalone)
    )
}

/// The canonical folders `origin` may run in: its registered workspace roots, and — for the app's
/// own screens only — the scratch folder and the configured default (S-28, Q2).
pub async fn allowed_roots(ctx: &dyn RuntimeContext, origin: &str) -> Vec<PathBuf> {
    // A workspace root was stored canonical (`picked::accept_root`). One that no longer resolves to
    // itself had a component replaced by a symlink after it was registered (S-29); following that
    // link would grant wherever it now points, so the root grants nothing until it is re-picked. A
    // path that no longer exists is skipped the same way: one stale entry does not disable the rest.
    let mut roots: Vec<PathBuf> = workspaces::load_all(ctx, origin)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|w| w.root().map(Path::to_path_buf))
        .filter(|stored| resolve(stored).ok().as_deref() == Some(stored.as_path()))
        .collect();
    // The default folders by the same rule (P3 verification F5): the configured default was stored
    // canonical (`picked::accept_root`) and the scratch folder is built from the canonical Documents
    // folder, so either one swapped for a symlink grants nothing.
    if default_folder_allowed(ctx, origin) {
        roots.extend(
            default_roots(ctx, origin)
                .into_iter()
                .filter(|stored| resolve(stored).ok().as_deref() == Some(stored.as_path())),
        );
    }
    roots.retain(|root| usable_root(ctx, root));
    roots
}

/// Check a working directory against the folders `origin` may use.
///
/// Returns the canonical path on success — callers spawn against *that*, not the string they were
/// given, so the check and the spawn cannot disagree about which directory is meant.
pub async fn ensure_allowed_cwd(
    ctx: &dyn RuntimeContext,
    origin: &str,
    cwd: &str,
) -> Result<PathBuf, SandboxError> {
    let target = resolve(Path::new(cwd))?;
    let roots = allowed_roots(ctx, origin).await;
    if roots.iter().any(|root| is_within(&target, root)) {
        return Ok(target);
    }
    Err(SandboxError::Outside {
        path: target.display().to_string(),
        roots: roots.iter().map(|r| r.display().to_string()).collect(),
    })
}

/// Directories this app itself may hand to a runner: its scratch workspace, and the default the
/// user configured. Permitted for a different reason than a workspace — not "the user pointed us
/// here to work" but "we chose this because nothing else was needed" — and only to the app's own
/// screens.
fn default_roots(ctx: &dyn RuntimeContext, origin: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(dir) = scratch_workspace_dir() {
        out.push(dir);
    }
    if let Some(c) = ctx.default_cwd(origin) {
        out.push(c);
    }
    out
}

/// The checkout a `workspaceId` names, checked against `origin`'s allowed set now.
///
/// The registry is not a second allow-list: the root it answers with still goes through
/// [`ensure_allowed_cwd`], so a workspace whose checkout moved, became a symlink to somewhere else,
/// or whose stored root is too broad is refused here exactly as a raw path would be.
pub async fn root_for(
    ctx: &dyn RuntimeContext,
    origin: &str,
    workspace_id: &str,
) -> Result<PathBuf, WorkspaceError> {
    let workspace = workspaces::resolve(ctx, origin, workspace_id)?;
    // No folder chosen at this machine yet. Not a refusal — the page is told to go and pick one
    // (design §8), which is the same answer an unavailable picker gives.
    let root = workspace.root().ok_or(WorkspaceError::NeedsTargetComputer)?;
    ensure_allowed_cwd(ctx, origin, &root.display().to_string())
        .await
        .map_err(|e| WorkspaceError::Rejected(e.message()))
}

/// The directory a child of `origin` is started in, derived **now** (S-29): the workspace's root
/// when one is named, else the app's default folder — which only the app's own screens may use.
///
/// Called at every spawn — start, resume, relaunch, the replacement session, a one-shot turn — so
/// no stored path is trusted across time.
pub async fn cwd_for(
    ctx: &dyn RuntimeContext,
    origin: &str,
    workspace_id: Option<&str>,
) -> Result<PathBuf, WorkspaceError> {
    if let Some(id) = workspace_id.filter(|id| !id.trim().is_empty()) {
        return root_for(ctx, origin, id).await;
    }
    if !default_folder_allowed(ctx, origin) {
        return Err(WorkspaceError::Rejected(
            "이 화면은 기본 작업 폴더를 쓸 수 없습니다. 작업 폴더를 등록해 지정하세요.".to_string(),
        ));
    }
    let default = super::sessions::default_cwd(ctx, origin).map_err(WorkspaceError::Rejected)?;
    ensure_allowed_cwd(ctx, origin, &default)
        .await
        .map_err(|e| WorkspaceError::Rejected(e.message()))
}

// AIW-5-9 — across platforms.
//
// `canonicalize` behaves differently enough between platforms that the check above depends on it
// in ways worth stating:
//
// - **macOS**: the filesystem is case-insensitive by default, so `/Users/me/Work` and
//   `/Users/me/work` resolve to the same canonical path. The comparison is therefore correct
//   without any casing logic — and adding case folding would BREAK it on a case-sensitive volume,
//   which macOS also supports.
// - **Windows**: `canonicalize` returns a `\\?\`-prefixed extended-length path. Both sides of the
//   comparison go through it, so the prefixes match; comparing a canonical path against a raw one
//   would silently never match.
// - **Linux**: case-sensitive throughout, no prefix. The plain comparison is exact.
//
// The invariant that holds everywhere: both paths are canonicalized by the same function before
// being compared, and neither is ever string-normalized by hand.

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::test_ctx::InMemoryRuntimeContext;

    const A: &str = "https://a.test";
    const B: &str = "https://b.test";

    #[test]
    fn a_sibling_with_a_shared_prefix_is_not_inside() {
        // The bug a string `starts_with` would have: /home/me/work-secrets is not in /home/me/work.
        let root = PathBuf::from("/home/me/work");
        assert!(!is_within(Path::new("/home/me/work-secrets"), &root));
        assert!(is_within(Path::new("/home/me/work"), &root));
        assert!(is_within(Path::new("/home/me/work/repo/src"), &root));
    }

    #[test]
    fn a_parent_is_not_inside_its_child() {
        let root = PathBuf::from("/home/me/work/repo");
        assert!(!is_within(Path::new("/home/me/work"), &root));
        assert!(!is_within(Path::new("/"), &root));
    }

    /// A workspace registered for `origin` at `path`, through the picker as the app does it.
    async fn registered(ctx: &InMemoryRuntimeContext, origin: &str, key: &str, path: &Path) -> String {
        let workspace = workspaces::ensure(ctx, origin, key).await.expect("ensure");
        ctx.ui_script().push_folder(Some(path.to_path_buf()));
        workspaces::register_root(ctx, origin, &workspace.workspace_id)
            .await
            .expect("register");
        workspace.workspace_id
    }

    /// S-28, the inversion of v1's union rule. A folder the user registered for origin A is A's:
    /// a conversation of origin B may not run in it, by path or by A's workspace id, until the user
    /// picks it for B too.
    #[tokio::test]
    async fn a_root_registered_by_one_origin_is_refused_from_another() {
        let dir = tempfile::tempdir().expect("temp dir");
        let repo = dir.path().join("shared-repo");
        std::fs::create_dir_all(repo.join("src")).expect("repo");

        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment(A);
        ctx.register_deployment(B);
        let a_workspace = registered(&ctx, A, "DEV", &repo).await;

        let inside = repo.join("src").display().to_string();
        assert!(ensure_allowed_cwd(&ctx, A, &inside).await.is_ok());
        let err = ensure_allowed_cwd(&ctx, B, &inside).await.expect_err("not B's folder");
        assert!(matches!(err, SandboxError::Outside { .. }), "{err:?}");
        assert!(matches!(
            cwd_for(&ctx, B, Some(&a_workspace)).await,
            Err(WorkspaceError::NotFound)
        ));
        assert_eq!(
            cwd_for(&ctx, A, Some(&a_workspace)).await.expect("A's"),
            repo.canonicalize().unwrap()
        );

        // Picked for B as well, it is B's too — under B's own workspace.
        registered(&ctx, B, "DEV", &repo).await;
        assert!(ensure_allowed_cwd(&ctx, B, &inside).await.is_ok());

        // And a path that does not exist is refused rather than passed through to the spawn.
        let missing = repo.join("no-such-dir").display().to_string();
        assert!(matches!(
            ensure_allowed_cwd(&ctx, A, &missing).await,
            Err(SandboxError::NotFound(_))
        ));
    }

    /// Q2: the default folder — the scratch folder or the configured one — is for the app's own
    /// screens. A `server` origin must name a workspace it registered.
    #[tokio::test]
    async fn the_default_folder_is_for_bundled_and_standalone_origins_only() {
        let dir = tempfile::tempdir().expect("temp dir");
        // Canonical, as `picked::accept_root` stores it (P3 verification F5).
        let work = dir.path().canonicalize().expect("canonical").join("work-trees");
        std::fs::create_dir_all(work.join("scratch")).expect("work dir");

        let ctx = InMemoryRuntimeContext::new();
        ctx.write_default_cwd(&work.display().to_string());
        crate::runtime::origins::ensure_origin(&ctx, crate::runtime::origins::BUNDLED_ORIGIN, TrustKind::Bundled, "Ari")
            .expect("bundled");
        crate::runtime::origins::ensure_origin(&ctx, "http://127.0.0.1:23456", TrustKind::Standalone, "내 컴퓨터")
            .expect("standalone");
        crate::runtime::origins::ensure_origin(&ctx, A, TrustKind::Server, "A").expect("server");

        let expected = work.canonicalize().unwrap();
        for origin in [crate::runtime::origins::BUNDLED_ORIGIN, "http://127.0.0.1:23456"] {
            assert_eq!(cwd_for(&ctx, origin, None).await.expect(origin), expected);
            assert!(ensure_allowed_cwd(&ctx, origin, &work.join("scratch").display().to_string())
                .await
                .is_ok());
        }
        assert!(matches!(cwd_for(&ctx, A, None).await, Err(WorkspaceError::Rejected(_))));
        assert!(ensure_allowed_cwd(&ctx, A, &work.display().to_string()).await.is_err());
        // An origin with no row at all is the least trust.
        assert!(cwd_for(&ctx, "https://unknown.test", None).await.is_err());
    }

    /// S-29. A root that is replaced by a symlink to another folder after it was registered
    /// resolves, at the next spawn, to that other folder — which is outside the allowed set.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_root_swapped_for_a_symlink_after_registration_is_refused_at_spawn() {
        let dir = tempfile::tempdir().expect("temp dir");
        let repo = dir.path().join("repo");
        let elsewhere = dir.path().join("secrets");
        std::fs::create_dir_all(&repo).expect("repo");
        std::fs::create_dir_all(&elsewhere).expect("elsewhere");

        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment(A);
        let workspace = registered(&ctx, A, "DEV", &repo).await;
        assert!(cwd_for(&ctx, A, Some(&workspace)).await.is_ok());

        std::fs::remove_dir(&repo).expect("remove the registered folder");
        std::os::unix::fs::symlink(&elsewhere, &repo).expect("swap in a symlink");
        let err = cwd_for(&ctx, A, Some(&workspace)).await.expect_err("refused at spawn");
        assert!(matches!(err, WorkspaceError::Rejected(_)), "{err:?}");
        // Re-picked, the folder it now is grants again — under the user's eyes, not behind them.
        let _ = registered(&ctx, A, "DEV", &repo).await;
        assert_eq!(cwd_for(&ctx, A, Some(&workspace)).await.unwrap(), elsewhere.canonicalize().unwrap());
    }
}
