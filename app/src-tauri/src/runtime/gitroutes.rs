//! The `workspace.git-*` commands (RLY-3-3) — git reads addressed by workspace id.
//!
//! The desktop original took an absolute repository path from the webview and checked it against
//! the registered project sources. Design §3's "Git 상태·diff" row replaces that with
//! "기기·프로젝트 기준으로 조회하며 서버로 경로를 직접 전달해 실행하지 않는다", and design §5 is
//! the reason: **a path is never sent to the browser and never accepted from one.** So every
//! command here carries a `wks_` id, `sandbox::root_for` turns it into a directory, and this
//! module is where the answers are cut down to what may leave the machine.
//!
//! Three rules, and each one is a function below.
//!
//! 1. **The root comes from the registry, never from the wire.** The routes take `root: &Path`,
//!    which is `sandbox::root_for`'s answer — already through `ensure_allowed_cwd`. Nothing here
//!    resolves a workspace or re-checks a root; that is `commands.rs`' arm, once, for all seven.
//!
//! 2. **A path argument is validated before a process is spawned.** `repo` and `path` are the two
//!    strings the browser supplies, and both go through [`filediff::resolve_within`] — the ported
//!    traversal check, not a second one written here. An absolute path or a `..` is refused before
//!    `git` is invoked, so a refusal costs no file read.
//!
//! 3. **What comes back is masked.** [`mask_status`] and [`mask_changes`] rebuild the answers
//!    without their absolute paths: a repository becomes its *handle* (its directory name, or a
//!    submodule path relative to the root), a worktree becomes the same, and changed files were
//!    already relative because that is what `git diff --numstat` prints. `root` is dropped
//!    outright rather than blanked — a field that is always empty is a field someone will fill.
//!
//! The handle is what the browser sends back as `repo`, and [`repo_dir`] is the only thing that
//! turns one into a directory again. It is deliberately not a lookup table: a handle is a name
//! inside the root, so the check that it stays inside the root is the whole of its validation.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use super::{filediff, gitdiff, gitstatus};

/// Upper bound on a diff answer, in bytes of UTF-8.
///
/// Sized against the transport rather than against git: `transport::DEFAULT_MAX_BODY_BYTES` caps
/// what a browser may *send* at 64 KiB, and an answer is sealed into one envelope the same way, so
/// a diff of a generated file has to stop somewhere. 512 KiB is far past anything a person reads
/// and far short of what would make a reply a denial of service. The caller is told with
/// `truncated: true` instead of being handed a diff that silently ends mid-hunk.
pub const MAX_DIFF_BYTES: usize = 512 * 1024;

/// Which of the three pictures a `workspace.git-file-diff` asks for.
///
/// The desktop command took a worktree path and a base branch to say this; both are paths or
/// facts the relay works out for itself, so what is left on the wire is the choice itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffSide {
    /// The branch measured against the baseline it left.
    Committed,
    /// What is still sitting in the checkout, uncommitted.
    Worktree,
    /// One commit's own change — the only way to reach work already merged.
    Commit,
}

impl DiffSide {
    /// The wire spelling. Unknown values are refused rather than defaulted: "show me the
    /// uncommitted state" and "show me the committed state" are different answers, and guessing
    /// between them puts the wrong diff under a reviewer's eyes.
    pub fn parse(side: &str) -> Result<DiffSide, String> {
        match side {
            "committed" => Ok(DiffSide::Committed),
            "worktree" => Ok(DiffSide::Worktree),
            "commit" => Ok(DiffSide::Commit),
            other => Err(format!(
                "알 수 없는 diff 기준입니다: {other} (committed·worktree·commit)"
            )),
        }
    }
}

// ---------------------------------------------------------------------------
// Masking
// ---------------------------------------------------------------------------

/// A path as the browser may see it: relative to the workspace root, or just its final component
/// when it lies outside (a worktree kept beside the checkout, which is the usual layout).
///
/// Never the absolute path, and never a parent of the root — design §5 is about the directory
/// layout of the target computer being nobody else's business, and `~/clients/acme/…` says more
/// about its owner than the branch name it was fetched for.
fn mask_path(root: &Path, path: &str) -> String {
    let candidate = Path::new(path);
    if let Ok(relative) = candidate.strip_prefix(root) {
        let text = relative.to_string_lossy();
        if text.is_empty() {
            return root
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
        }
        return text.into_owned();
    }
    candidate
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// One worktree, without the directory it is.
fn mask_worktree(root: &Path, worktree: &gitstatus::WorktreeStatus) -> Value {
    json!({
        "path": mask_path(root, &worktree.path),
        "branch": worktree.branch,
        "dirty": worktree.dirty,
    })
}

/// `workspace.git-status`' answer: branches, their push state, their merge verdicts — and no path.
///
/// Built field by field from the scan rather than by serialising it and deleting keys. A field
/// added to `gitstatus::RepoStatus` later then has to be added here on purpose, which is the
/// direction the mistake should point: a new field is missing from the browser rather than
/// silently published to it.
pub fn mask_status(root: &Path, status: &gitstatus::IssueGitStatus) -> Value {
    let repos: Vec<Value> = status
        .repos
        .iter()
        .map(|repo| {
            let branches: Vec<Value> = repo
                .branches
                .iter()
                .map(|branch| {
                    json!({
                        "branch": branch.branch,
                        "local": branch.local,
                        "authorName": branch.author_name,
                        "remotes": branch.remotes.iter().map(|remote| json!({
                            "remote": remote.remote,
                            "authorName": remote.author_name,
                            "authorEmail": remote.author_email,
                            "committedAt": remote.committed_at,
                            "subject": remote.subject,
                        })).collect::<Vec<_>>(),
                        "pushState": branch.push_state,
                        "pushAhead": branch.push_ahead,
                        "pushBehind": branch.push_behind,
                        "lastCommitAt": branch.last_commit_at,
                        "lastCommitSubject": branch.last_commit_subject,
                        "ahead": branch.ahead,
                        "untouched": branch.untouched,
                        "worktree": branch.worktree.as_ref().map(|w| mask_worktree(root, w)),
                        "mergedDevelop": branch.merged_develop,
                        "mergedMain": branch.merged_main,
                        "mergedReleaseReady": branch.merged_release_ready,
                        "mergedRelease": branch.merged_release,
                    })
                })
                .collect();
            json!({
                "name": repo.name,
                "branches": branches,
                "extraWorktrees": repo
                    .extra_worktrees
                    .iter()
                    .map(|w| mask_worktree(root, w))
                    .collect::<Vec<_>>(),
            })
        })
        .collect();
    json!({ "repos": repos })
}

/// `workspace.git-changes`' answer.
///
/// `path` on a repository is its **handle**, not a location: the name the browser sends back as
/// `repo` on the next `workspace.git-file-diff`. It keeps the key the desktop answer used so the
/// store passes it through untouched, and [`repo_dir`] is the only thing that reads it.
/// `worktree` is the same handle when a checkout exists and `null` when it does not — which is the
/// one bit the caller actually uses it for ("read this file from the worktree, not from a range").
pub fn mask_changes(root: &Path, changes: &gitdiff::IssueChanges) -> Value {
    let repos: Vec<Value> = changes
        .repos
        .iter()
        .map(|repo| {
            let handle = mask_path(root, &repo.path);
            let branches: Vec<Value> = repo
                .branches
                .iter()
                .map(|branch| {
                    json!({
                        "branch": branch.branch,
                        "base": branch.base,
                        "worktree": branch.worktree.as_ref().map(|_| handle.clone()),
                        "files": branch.files.iter().map(|file| json!({
                            // Already relative: `git diff --numstat` prints repository-relative
                            // paths. Carried through rather than re-derived.
                            "path": file.path,
                            "status": file.status,
                            "additions": file.additions,
                            "deletions": file.deletions,
                            "uncommitted": file.uncommitted,
                        })).collect::<Vec<_>>(),
                        "commits": branch.commits.iter().map(|commit| json!({
                            "sha": commit.sha,
                            "short": commit.short,
                            "author": commit.author,
                            "date": commit.date,
                            "subject": commit.subject,
                            "merged": commit.merged,
                            "baselines": commit.baselines,
                        })).collect::<Vec<_>>(),
                        "emptyReason": branch.empty_reason,
                    })
                })
                .collect();
            json!({ "name": repo.name, "path": handle, "branches": branches })
        })
        .collect();
    json!({ "repos": repos })
}

/// Changed files as `workspace.git-commit-files` answers them. Paths are repository-relative.
fn changed_files(files: &[gitdiff::ChangedFile]) -> Value {
    json!(files
        .iter()
        .map(|file| json!({
            "path": file.path,
            "status": file.status,
            "additions": file.additions,
            "deletions": file.deletions,
            "uncommitted": file.uncommitted,
        }))
        .collect::<Vec<_>>())
}

/// A diff answer, cut to [`MAX_DIFF_BYTES`] on a character boundary.
fn diff_answer(diff: String) -> Value {
    if diff.len() <= MAX_DIFF_BYTES {
        return json!({ "diff": diff, "truncated": false });
    }
    let mut cut = MAX_DIFF_BYTES;
    while cut > 0 && !diff.is_char_boundary(cut) {
        cut -= 1;
    }
    json!({ "diff": &diff[..cut], "truncated": true })
}

// ---------------------------------------------------------------------------
// Handles
// ---------------------------------------------------------------------------

/// The directory a repository handle names, or a refusal.
///
/// The root itself is named by its own directory name, or by nothing at all; a submodule is named
/// by its path relative to the root, which is what `gitstatus` calls it. Anything else goes
/// through [`filediff::resolve_within`], which refuses an absolute path and a `..` before the
/// filesystem is touched — the same check the propose-a-change path has used since AIW-5-6.
pub fn repo_dir(root: &Path, repo: Option<&str>) -> Result<PathBuf, String> {
    let handle = repo.map(str::trim).unwrap_or("");
    if handle.is_empty() {
        return Ok(root.to_path_buf());
    }
    let root_name = root.file_name().map(|n| n.to_string_lossy().into_owned());
    if root_name.as_deref() == Some(handle) || handle == "." {
        return Ok(root.to_path_buf());
    }
    let dir = filediff::resolve_within(root, handle)?;
    if !dir.is_dir() {
        return Err(format!("저장소를 찾을 수 없습니다: {handle}"));
    }
    Ok(dir)
}

/// A file path argument, checked against the workspace root before anything reads it.
///
/// The returned path is thrown away — `git` is given the *relative* string, because it runs with
/// `-C <repo>` and a repository-relative path is what its `--` argument wants. What matters is
/// that the check ran: a `path` that resolves outside the root never reaches the argument list.
fn check_path(root: &Path, path: &str) -> Result<(), String> {
    filediff::resolve_within(root, path).map(|_| ())
}

// ---------------------------------------------------------------------------
// The seven routes
// ---------------------------------------------------------------------------

/// `workspace.git-status` — branches, push state and merge verdicts for one issue.
pub async fn status(root: &Path, issue_code: &str, fetch: bool) -> Result<Value, String> {
    let scan = gitstatus::scan_at(root, issue_code, fetch).await?;
    Ok(mask_status(root, &scan))
}

/// `workspace.git-stages` — the coarse stage of a batch of issue codes, for a list screen.
///
/// Codes belonging to another project are **dropped, not answered**. A list screen holds rows from
/// several projects and sends them in one batch, and this workspace is one project's checkout — so
/// `OPS-9` looked up in the `DEV` tree would come back `none`, which reads as "nobody has started
/// it" when the truth is "this is not where that work would be". The caller leaves a row with no
/// entry blank, which is the honest answer.
///
/// `release_branches` is the command's optional `releaseBranches` (IST-115-4); empty keeps the
/// app's own rule.
pub async fn stages(
    root: &Path,
    project_prefix: &str,
    issue_codes: Vec<String>,
    release_branches: &[String],
) -> Result<Value, String> {
    let mut out: Vec<gitstatus::IssueStage> = Vec::new();
    for (prefix, codes) in gitstatus::group_codes_by_prefix(issue_codes) {
        if !prefix.eq_ignore_ascii_case(project_prefix) {
            continue;
        }
        out.extend(gitstatus::stages_at(root, &prefix, &codes, release_branches).await);
    }
    Ok(json!({ "stages": out }))
}

/// `workspace.git-changes` — the file tree behind an issue's branches.
pub async fn changes(root: &Path, issue_code: &str) -> Result<Value, String> {
    let scan = gitdiff::scan_changes_at(root, issue_code).await?;
    Ok(mask_changes(root, &scan))
}

/// `workspace.git-file-diff` — one file's unified diff, from whichever side was asked for.
///
/// The baseline is resolved here rather than accepted from the browser. It is a fact about the
/// repository (`develop`, else `main`, else `master`), so taking the caller's copy of it would let
/// a stale page ask for a comparison against a branch this checkout does not have.
pub async fn file_diff(
    root: &Path,
    issue_code: &str,
    repo: Option<&str>,
    branch: Option<&str>,
    path: &str,
    side: DiffSide,
    commit: Option<&str>,
) -> Result<Value, String> {
    check_path(root, path)?;
    let dir = repo_dir(root, repo)?;
    // `issueCode` names which scan this file came out of. It is carried so a refusal can say what
    // was being looked at and so the shape matches the other five, but it is not turned into a git
    // argument here — `branch` and `commit` are what decide the comparison, and inventing a second
    // way to reach a revision would be a second thing to check.
    let _ = issue_code;

    let branch = branch.unwrap_or("").trim();
    let base = gitdiff::resolve_base(&dir).await;
    let diff = match side {
        DiffSide::Commit => {
            let sha = commit.unwrap_or("").trim();
            if sha.is_empty() {
                return Err("커밋을 지정하지 않았습니다".to_string());
            }
            gitdiff::file_diff_at(&dir, branch, base.as_deref(), false, Some(sha), path).await?
        }
        DiffSide::Worktree => {
            gitdiff::file_diff_at(&dir, branch, base.as_deref(), true, None, path).await?
        }
        DiffSide::Committed => {
            if branch.is_empty() {
                return Err("비교할 브랜치를 지정하지 않았습니다".to_string());
            }
            gitdiff::file_diff_at(&dir, branch, base.as_deref(), false, None, path).await?
        }
    };
    Ok(diff_answer(diff))
}

/// `workspace.git-commit-files` — the files one commit touched.
pub async fn commit_files(root: &Path, repo: Option<&str>, sha: &str) -> Result<Value, String> {
    let sha = sha.trim();
    if sha.is_empty() || !sha.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Err(format!("올바른 커밋이 아닙니다: {sha}"));
    }
    let dir = repo_dir(root, repo)?;
    let files = gitdiff::commit_files_at(&dir, sha).await?;
    Ok(json!({ "files": changed_files(&files) }))
}

/// Commits answered when `workspace.git-log` names no `limit`.
pub const DEFAULT_LOG_LIMIT: u32 = 300;
/// The most one `workspace.git-log` answer carries. A commit row is a couple of hundred bytes, so
/// this keeps a page well inside one sealed envelope; the caller pages with `skip` for more.
pub const MAX_LOG_LIMIT: u32 = 500;

/// The worktrees of the repository at `dir`, masked, and the commit each has checked out.
async fn list_worktrees(root: &Path, dir: &Path) -> Result<(Vec<Value>, Vec<String>), String> {
    let porcelain = gitstatus::run_git(dir, &["worktree", "list", "--porcelain"]).await?;
    let here = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    let mut worktrees: Vec<Value> = Vec::new();
    let mut heads: Vec<String> = Vec::new();
    // One blank-line-separated block per worktree: `worktree <path>`, `HEAD <sha>`, then
    // `branch refs/heads/<name>` or `detached`. A bare entry has no `HEAD` and is not a checkout.
    for block in porcelain.split("\n\n") {
        let (mut path, mut head, mut branch) = (None, None, None);
        for line in block.lines() {
            if let Some(p) = line.strip_prefix("worktree ") {
                path = Some(p);
            } else if let Some(h) = line.strip_prefix("HEAD ") {
                head = Some(h);
            } else if let Some(b) = line.strip_prefix("branch ") {
                branch = Some(b.strip_prefix("refs/heads/").unwrap_or(b));
            }
        }
        let (Some(path), Some(head)) = (path, head) else { continue };
        let current = Path::new(path).canonicalize().is_ok_and(|p| p == here);
        let dirty = gitstatus::run_git(Path::new(path), &["status", "--porcelain"])
            .await
            .is_ok_and(|out| !out.trim().is_empty());
        heads.push(head.to_string());
        worktrees.push(json!({
            "path": mask_path(root, path),
            "branch": branch,
            "head": head,
            "current": current,
            "dirty": dirty,
        }));
    }

    Ok((worktrees, heads))
}

/// `workspace.git-log` — the commit graph of one repository, and its worktrees (IST-33).
///
/// Commits come newest first with every child before its parents (`--date-order`), which is the
/// order a lane layout needs. They cover local branches, remote-tracking branches, tags and every
/// worktree's `HEAD` — not `--all`, which would drag `refs/stash` in. A ref rides on the commit it
/// points at, so a page only carries the refs it can draw. Worktree paths are masked like every
/// other path here.
pub async fn log(
    root: &Path,
    repo: Option<&str>,
    limit: Option<u32>,
    skip: Option<u32>,
) -> Result<Value, String> {
    let dir = repo_dir(root, repo)?;
    let limit = limit.unwrap_or(DEFAULT_LOG_LIMIT).clamp(1, MAX_LOG_LIMIT) as usize;
    let skip = skip.unwrap_or(0);
    let first_page = skip == 0;

    let (worktrees, heads) = list_worktrees(root, &dir).await?;

    // sha → the refs pointing at it. An annotated tag is listed under the commit it peels to.
    let mut refs: std::collections::HashMap<String, Vec<Value>> = std::collections::HashMap::new();
    let listed = gitstatus::run_git(
        &dir,
        &[
            "for-each-ref",
            "--format=%(objectname)%1f%(*objectname)%1f%(refname)",
            "refs/heads",
            "refs/remotes",
            "refs/tags",
        ],
    )
    .await
    .unwrap_or_default();
    for line in listed.lines() {
        let mut fields = line.split('\x1f');
        let (Some(sha), Some(peeled), Some(name)) = (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let (kind, name) = if let Some(n) = name.strip_prefix("refs/heads/") {
            ("branch", n)
        } else if let Some(n) = name.strip_prefix("refs/remotes/") {
            // `origin/HEAD` only repeats whichever branch the remote defaults to.
            if n.ends_with("/HEAD") {
                continue;
            }
            ("remote", n)
        } else if let Some(n) = name.strip_prefix("refs/tags/") {
            ("tag", n)
        } else {
            continue;
        };
        let target = if peeled.is_empty() { sha } else { peeled };
        refs.entry(target.to_string())
            .or_default()
            .push(json!({ "name": name, "kind": kind }));
    }

    // One more than asked for, so "is there another page" costs no second process.
    let count = format!("--max-count={}", limit + 1);
    let skip = format!("--skip={skip}");
    let mut args: Vec<&str> = vec![
        "log",
        "--date-order",
        "--format=%H%x1f%P%x1f%an%x1f%aI%x1f%s%x1e",
        &count,
        &skip,
        "--branches",
        "--remotes",
        "--tags",
    ];
    // Worktree heads by sha: a detached checkout is on no ref, and `HEAD` alone would only name
    // this directory's. A repository with no commit yet has none to name.
    args.extend(heads.iter().map(String::as_str).filter(|h| h.chars().any(|c| c != '0')));
    let raw = gitstatus::run_git(&dir, &args).await?;

    let mut commits: Vec<Value> = Vec::new();
    for record in raw.split('\x1e') {
        let fields: Vec<&str> = record.trim_start_matches('\n').split('\x1f').collect();
        let [sha, parents, author, date, subject] = fields[..] else { continue };
        commits.push(json!({
            "sha": sha,
            "parents": parents.split_whitespace().collect::<Vec<_>>(),
            "author": author,
            "date": date,
            "subject": subject,
            "refs": refs.remove(sha).unwrap_or_default(),
        }));
    }
    let has_more = commits.len() > limit;
    commits.truncate(limit);

    // Every repository this workspace answers to — the root, then each submodule — with its
    // worktrees, so the popup can draw them all as one tree. Always the root's list, whichever
    // repository was asked for. A submodule whose worktrees cannot be listed (not checked out
    // yet) is still named, with none. Only on the first page: a `git status` per worktree per
    // repository is the slow part of this answer, and a later page changes none of it.
    let mut repos: Vec<Value> = Vec::new();
    let candidates = if first_page { gitstatus::repo_candidates(root).await } else { Vec::new() };
    for (name, repo_path) in candidates {
        let worktrees = if repo_path == dir {
            worktrees.clone()
        } else {
            list_worktrees(root, &repo_path).await.map(|(w, _)| w).unwrap_or_default()
        };
        repos.push(json!({ "name": name, "worktrees": worktrees }));
    }

    Ok(json!({
        "name": mask_path(root, &dir.to_string_lossy()),
        "repos": repos,
        "commits": commits,
        "worktrees": worktrees,
        "hasMore": has_more,
    }))
}

/// `workspace.git-diff` — the checkout's own diff, for a browser that holds only a `wks_` id.
pub async fn workspace_diff(
    root: &Path,
    git_ref: Option<&str>,
    path: Option<&str>,
    staged: bool,
    max_bytes: Option<u64>,
) -> Result<Value, String> {
    if let Some(p) = path {
        check_path(root, p)?;
    }
    let diff = gitdiff::workspace_diff(root, git_ref, path, staged).await?;
    // A caller may ask for *less* than the cap; it may not ask for more. The cap is the app's
    // limit on what it will seal into one envelope, not a preference the request can raise.
    let answer = diff_answer(diff);
    match max_bytes {
        Some(limit) if (limit as usize) < MAX_DIFF_BYTES => {
            let text = answer["diff"].as_str().unwrap_or_default();
            let mut cut = (limit as usize).min(text.len());
            while cut > 0 && !text.is_char_boundary(cut) {
                cut -= 1;
            }
            let truncated = cut < text.len() || answer["truncated"] == json!(true);
            Ok(json!({ "diff": &text[..cut], "truncated": truncated }))
        }
        _ => Ok(answer),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_under_the_root_is_reported_relative_and_one_outside_by_name_only() {
        let root = Path::new("/home/me/work/repo");
        assert_eq!(mask_path(root, "/home/me/work/repo/web"), "web");
        assert_eq!(mask_path(root, "/home/me/work/repo"), "repo");
        // A worktree beside the checkout is the usual layout; its directory name is all the
        // browser needs and all it gets.
        assert_eq!(mask_path(root, "/home/me/work/repo-FON-1"), "repo-FON-1");
        assert_eq!(mask_path(root, "/etc/passwd"), "passwd");
    }

    #[test]
    fn a_handle_that_points_out_of_the_root_is_refused_before_the_disk() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path().canonicalize().expect("canonical");
        std::fs::create_dir_all(root.join("web")).expect("submodule");

        assert_eq!(repo_dir(&root, None).expect("root"), root);
        assert_eq!(repo_dir(&root, Some("")).expect("root"), root);
        assert_eq!(repo_dir(&root, Some("web")).expect("submodule"), root.join("web"));
        // The root's own directory name is how `gitstatus` names it.
        let own = root.file_name().expect("name").to_string_lossy().into_owned();
        assert_eq!(repo_dir(&root, Some(&own)).expect("by name"), root);

        for bad in ["..", "../elsewhere", "/etc", "web/../../etc"] {
            assert!(repo_dir(&root, Some(bad)).is_err(), "{bad} was accepted");
        }
        // A name that resolves inside but is not there at all is still a refusal.
        assert!(repo_dir(&root, Some("no-such-submodule")).is_err());
    }

    #[test]
    fn a_file_path_off_the_wire_goes_through_the_ported_traversal_check() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path().canonicalize().expect("canonical");
        std::fs::write(root.join("a.txt"), "hi").expect("file");

        assert!(check_path(&root, "a.txt").is_ok());
        for bad in ["../a.txt", "/etc/passwd", "sub/../../a.txt"] {
            assert!(check_path(&root, bad).is_err(), "{bad} was accepted");
        }
    }

    #[test]
    fn a_diff_over_the_cap_is_cut_and_says_so() {
        let short = diff_answer("diff --git a/x b/x\n".to_string());
        assert_eq!(short["truncated"], json!(false));

        let long = diff_answer("가".repeat(MAX_DIFF_BYTES));
        assert_eq!(long["truncated"], json!(true));
        let text = long["diff"].as_str().expect("text");
        assert!(text.len() <= MAX_DIFF_BYTES);
        // Cut on a character boundary: a half-written multibyte character is not a diff.
        assert!(text.chars().all(|c| c == '가'));
    }

    #[test]
    fn the_three_sides_are_named_and_anything_else_is_refused() {
        assert_eq!(DiffSide::parse("committed"), Ok(DiffSide::Committed));
        assert_eq!(DiffSide::parse("worktree"), Ok(DiffSide::Worktree));
        assert_eq!(DiffSide::parse("commit"), Ok(DiffSide::Commit));
        assert!(DiffSide::parse("staged").is_err());
        assert!(DiffSide::parse("").is_err());
    }
}
