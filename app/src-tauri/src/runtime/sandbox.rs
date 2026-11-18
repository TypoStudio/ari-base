// Ported from desktop/src-tauri/src/sandbox.rs @ 1b877a8
//
// AIW-5-2 — where a local agent is allowed to run.
//
// The working directory for a job or a session arrives from a deployment server as a plain string.
// That server may be compromised, and the agent that suggests a path is a language model, so
// neither is a trustworthy source for "run here". Until this check existed that string went
// straight to the process spawn.
//
// The rule: a working directory must be inside a path the user themselves registered as a project
// source (`projects.json`). That list is the user's own statement of which trees this app may
// touch, which makes it the right allow-list — nothing here invents a policy the user did not set.
//
// Symlinks are resolved before the check. `~/work/repo/link-to-etc` is a path inside an allowed
// root only until you follow it, and the process would follow it.
//
// Two changes:
//
//  - **The roots are the union of every server's mappings** (inventory §4, design §2.1). A
//    registered folder is a folder on this disk; scoping the check per server would make the same
//    checkout allowed from one server's conversation and refused from another's, while granting
//    nothing extra — every root in the union was still put there by the user at this machine.
//    Serialising two servers that share a checkout is a *lock*, not an access rule:
//    `jobs::worktree_lock`.
//  - **`sessions::load_settings` is gone.** The desktop read the configured default cwd back out
//    of the session module, which made the path checker depend on the session machinery; RLY-1-3
//    hoisted it to `ctx.default_cwd(deployment_id)` precisely so RLY-1-4 and RLY-1-5 could be done
//    in parallel (inventory §3).

use std::path::{Path, PathBuf};

use super::context::RuntimeContext;
use super::workspaces::{self, WorkspaceError};
use super::{picked, projects};

/// Why a path was refused. Kept distinct so the caller can explain rather than just deny.
#[derive(Debug)]
pub enum SandboxError {
    /// No project sources are registered, so nothing is allowed yet.
    NoProjects,
    /// The path does not exist (canonicalization failed).
    NotFound(String),
    /// The path resolves outside every registered project source.
    Outside { path: String, roots: Vec<String> },
}

impl SandboxError {
    pub fn message(&self) -> String {
        match self {
            SandboxError::NoProjects => "등록된 프로젝트 경로가 없습니다. 설정에서 로컬 소스 경로를 먼저 등록하세요.".to_string(),
            SandboxError::NotFound(p) => format!("경로를 찾을 수 없습니다: {p}"),
            SandboxError::Outside { path, roots } => format!(
                "허용되지 않은 경로입니다: {path}\n등록된 프로젝트 경로 안에서만 실행할 수 있습니다: {}",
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

/// Whether a registered root is narrow enough to mean anything.
///
/// `picked::accept_root` refuses `/` and the home directory when a root is *written*, but rows
/// written before that check existed are still on disk — and an install that has one is exactly
/// the install the check was added for. Applying it here too means a poisoned `projects.json`
/// stops granting anything, without needing a migration to have run first.
fn usable_root(root: &Path) -> bool {
    !picked::root_is_too_broad(root)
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
fn is_within(candidate: &Path, root: &Path) -> bool {
    candidate == root || candidate.starts_with(root)
}

/// Working directory for agent conversations that are not tied to a project.
///
/// Was `config::agent_workspace_dir`, which resolved the home directory through
/// `app.path()`. Kept in the home directory rather than buried in the app data directory: the
/// user can open it, drop a file in it, or point a terminal at it. Still its own empty folder
/// rather than the home directory itself — an agent started in `~` can read whatever its own
/// tools reach, and a conversation whose tools all run on the server has no reason to be near
/// that. App-wide (inventory §2(b)), so it takes no deployment.
pub fn scratch_workspace_dir() -> Option<PathBuf> {
    #[allow(deprecated)]
    let base = std::env::home_dir()?;
    let dir = base.join(env!("BRAND_SCRATCH_DIR"));
    if !dir.exists() && std::fs::create_dir_all(&dir).is_err() {
        return None;
    }
    Some(dir)
}

/// Check a working directory against the user's registered project sources.
///
/// Returns the canonical path on success — callers should spawn against *that*, not the string
/// they were given, so the check and the spawn cannot disagree about which directory is meant.
///
/// `deployment_id` names who is asking. It picks the configured default cwd (app-wide today) and
/// is recorded in the refusal path, but it deliberately does **not** narrow the roots: see the
/// module comment.
pub async fn ensure_allowed_cwd(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    cwd: &str,
) -> Result<PathBuf, SandboxError> {
    let mappings = projects::load_all(ctx).await;
    // No longer fatal on its own: a conversation with no project still has the fallback below.

    let target = resolve(Path::new(cwd))?;

    let mut roots = Vec::new();

    // The app's own scratch directory, and whatever the user set as the default. Neither is a
    // registered project source, but both are directories this app hands out itself — a session
    // started with the fallback would otherwise be refused by the very check that let it start.
    for extra in default_roots(ctx, deployment_id) {
        if let Ok(root) = resolve(&extra) {
            if usable_root(&root) && is_within(&target, &root) {
                return Ok(target);
            }
            roots.push(root.display().to_string());
        }
    }

    for m in &mappings {
        // A registered path that no longer exists is skipped rather than fatal: one stale entry
        // should not disable every other project.
        if let Ok(root) = resolve(Path::new(&m.source_path)) {
            if usable_root(&root) && is_within(&target, &root) {
                return Ok(target);
            }
            roots.push(root.display().to_string());
        }
    }

    Err(SandboxError::Outside {
        path: target.display().to_string(),
        roots,
    })
}

/// Directories this app itself may hand to a runner: its scratch workspace, and the default the
/// user configured. Kept beside the registered project sources rather than inside them because
/// they are permitted for a different reason — not "the user pointed us here to work" but "we
/// chose this because nothing else was needed".
fn default_roots(ctx: &dyn RuntimeContext, deployment_id: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(dir) = scratch_workspace_dir() {
        out.push(dir);
    }
    if let Some(c) = ctx.default_cwd(deployment_id) {
        out.push(c);
    }
    out
}

/// The checkout a `workspaceId` names, checked against the same roots as everything else (RLY-3-2).
///
/// This is the **only** way a `workspace.*` or `job.*` command reaches a directory. Design §5 —
/// "브라우저에 절대 경로를 보내지 않는다" — cuts both ways: the browser is not told a path and is
/// not allowed to supply one, so the command carries a `wks_` id and the registry turns it into a
/// directory here. RLY-3-3 and RLY-3-4 call this and then hand the result to `gitstatus::scan`,
/// `gitdiff::*` or `tasks::*`; neither of them should ever see a path that came off the wire.
///
/// The registry is not a second allow-list: the root it answers with still goes through
/// [`ensure_allowed_cwd`], so a workspace whose mapping was removed, whose checkout moved, or whose
/// stored root is too broad to be a project is refused here exactly as a raw path would be.
pub async fn root_for(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    workspace_id: &str,
) -> Result<PathBuf, WorkspaceError> {
    let workspace = workspaces::resolve(ctx, deployment_id, workspace_id)?;
    // No folder chosen at this machine yet. Not a refusal — the browser is told to go and pick one
    // (design §8), which is the same answer an unavailable picker gives.
    let root = workspace.root().ok_or(WorkspaceError::NeedsTargetComputer)?;
    ensure_allowed_cwd(ctx, deployment_id, &root.display().to_string())
        .await
        .map_err(|e| WorkspaceError::Rejected(e.message()))
}

/// `ensure_allowed_cwd` for an optional cwd. `None` means "the app decides", which is always
/// safe, so it passes through untouched.
pub async fn check_optional_cwd(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    cwd: Option<&str>,
) -> Result<Option<String>, String> {
    match cwd {
        None => Ok(None),
        Some(c) if c.trim().is_empty() => Ok(None),
        Some(c) => {
            let resolved = ensure_allowed_cwd(ctx, deployment_id, c).await?;
            Ok(Some(resolved.display().to_string()))
        }
    }
}

// AIW-5-9 — cross-platform notes.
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
    use crate::runtime::projects::ProjectMapping;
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

    /// The union rule (inventory §4). A root server A registered is a directory on this machine,
    /// so a conversation of server B's may run in it; scoping per server would refuse the same
    /// checkout depending on which page asked, while granting nothing extra either way.
    #[tokio::test]
    async fn a_root_registered_by_one_server_is_allowed_from_another() {
        let dir = tempfile::tempdir().expect("temp dir");
        let repo = dir.path().join("shared-repo");
        std::fs::create_dir_all(repo.join("src")).expect("repo");

        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment(A);
        ctx.register_deployment(B);
        projects::upsert(
            &ctx,
            ProjectMapping {
                deployment_id: A.into(),
                prefix: "DEV".into(),
                org_id: None,
                org_name: None,
                source_path: repo.display().to_string(),
                default_runner_id: None,
                default_model: None,
                extra_prompt: None,
                default_effort: None,
            },
        )
        .await
        .expect("register under A");

        // B registered nothing at all, and still reaches the folder the user picked under A.
        let inside = repo.join("src").display().to_string();
        assert!(ensure_allowed_cwd(&ctx, A, &inside).await.is_ok());
        assert!(
            ensure_allowed_cwd(&ctx, B, &inside).await.is_ok(),
            "the union is what keeps one checkout from being half-allowed"
        );

        // The union widens nothing beyond the registered roots: a path outside every one of them
        // is still refused, whoever asks.
        let outside = dir.path().join("elsewhere");
        std::fs::create_dir_all(&outside).expect("outside dir");
        let err = ensure_allowed_cwd(&ctx, B, &outside.display().to_string())
            .await
            .expect_err("outside every root");
        assert!(matches!(err, SandboxError::Outside { .. }), "{err:?}");
        assert!(err.message().contains("허용되지 않은 경로"));

        // And a path that does not exist is refused rather than passed through to the spawn.
        let missing = repo.join("no-such-dir").display().to_string();
        assert!(matches!(
            ensure_allowed_cwd(&ctx, A, &missing).await,
            Err(SandboxError::NotFound(_))
        ));
    }

    /// The configured default working directory is allowed even though it is not a project
    /// source — otherwise a session started with the fallback would be refused by the check that
    /// let it start. It comes from `ctx.default_cwd` now, not from `sessions::load_settings`.
    #[tokio::test]
    async fn the_configured_default_cwd_is_allowed_without_being_a_project() {
        let dir = tempfile::tempdir().expect("temp dir");
        let work = dir.path().join("work-trees");
        std::fs::create_dir_all(work.join("scratch")).expect("work dir");

        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment(A);
        assert!(
            ensure_allowed_cwd(&ctx, A, &work.display().to_string())
                .await
                .is_err(),
            "nothing is allowed before it is configured"
        );

        ctx.write_default_cwd(&work.display().to_string());
        assert!(ensure_allowed_cwd(&ctx, A, &work.display().to_string())
            .await
            .is_ok());
        assert!(ensure_allowed_cwd(
            &ctx,
            A,
            &work.join("scratch").display().to_string()
        )
        .await
        .is_ok());
    }

    /// `None` means "the app decides", which is the one safe answer, so it passes through.
    #[tokio::test]
    async fn an_absent_cwd_is_not_checked() {
        let ctx = InMemoryRuntimeContext::new();
        assert_eq!(check_optional_cwd(&ctx, A, None).await.expect("none"), None);
        assert_eq!(
            check_optional_cwd(&ctx, A, Some("   ")).await.expect("blank"),
            None
        );
        assert!(check_optional_cwd(&ctx, A, Some("/etc")).await.is_err());
    }
}
