// Ported from desktop/src-tauri/src/gitdiff.rs @ 1b877a8
//
// Argument swap only (inventory §1). The three entry points took an `AppHandle` purely to pass it
// on to `gitstatus::scan` and `sandbox::ensure_allowed_cwd`; they now take `&dyn RuntimeContext`
// plus the `deployment_id` those two need. `sandbox`'s own rule is unchanged — the repository path
// named by the caller is still checked against the user's registered project sources before git is
// pointed at it, and that check unions every server's roots.
// What an agent actually changed, per repository and branch.
//
// `gitstatus` answers "which branches exist for this issue and where do they stand"; this answers
// "which files did they touch, and what does the change look like". Two sources feed it and they
// are kept apart because they mean different things to the reader:
//
//   - committed: the branch measured against the point it left the baseline
//     (`git diff <merge-base>..<branch>`). This is the work as it would arrive in a review.
//   - uncommitted: whatever is still sitting in the worktree. An agent that edited files and has
//     not committed yet shows up only here, which is the common case while it is still working.
//
// Repository discovery is not repeated here — `gitstatus::scan` already resolves the project
// mapping, its submodules and the issue's branches, so this walks that result.

use serde::Serialize;
use std::path::{Path, PathBuf};

use super::context::RuntimeContext;
use super::gitstatus::{self, run_git};
use super::sandbox;

/// Branches whose baseline could not be resolved are skipped rather than guessed at: a diff
/// against the wrong base reports the whole history as "changed".
const BASELINES: [&str; 3] = ["develop", "main", "master"];

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct IssueChanges {
    pub root: String,
    pub repos: Vec<RepoChanges>,
}

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct RepoChanges {
    pub name: String,
    pub path: String,
    pub branches: Vec<BranchChanges>,
}

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct BranchChanges {
    pub branch: String,
    /// Baseline the committed files are measured against. None when none of `BASELINES` exists.
    pub base: Option<String>,
    /// Checkout the uncommitted files were read from, when the branch has one.
    pub worktree: Option<String>,
    pub files: Vec<ChangedFile>,
    /// Commits behind this branch, newest first. The baseline diff goes empty the moment work is
    /// merged, and that is exactly when someone wants to look it up — so the history is carried
    /// alongside it rather than being the same question asked twice.
    pub commits: Vec<CommitInfo>,
    /// Why `files` is empty, when it is. A branch with nothing to show is still listed — dropping
    /// it made the tree read as "this issue touched no code", which is a different claim.
    pub empty_reason: Option<EmptyReason>,
}

#[derive(Serialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct CommitInfo {
    pub sha: String,
    pub short: String,
    pub author: String,
    /// ISO 8601, formatted by the client.
    pub date: String,
    pub subject: String,
    /// True when it was found in the baseline by issue code rather than ahead of it — the work
    /// has already landed, so its files are no longer part of any branch-versus-baseline diff.
    pub merged: bool,
    /// IST-41. Which of [`BASELINES`] already contain a merged commit — `develop` alone still
    /// waits for a release, `main` has shipped. Empty for a commit still ahead of the baseline.
    pub baselines: Vec<String>,
}

#[derive(Serialize, Debug, Clone, Copy)]
#[serde(rename_all = "camelCase")]
pub enum EmptyReason {
    /// The branch exists but nothing was ever committed on it.
    NoCommits,
    /// Its commits are already in the baseline, so the comparison against that baseline is empty.
    Merged,
    /// No develop/main/master in this repository, so there is nothing to measure against.
    NoBaseline,
}

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ChangedFile {
    pub path: String,
    /// git's own letter: A added, M modified, D deleted, R renamed…
    pub status: String,
    pub additions: u32,
    pub deletions: u32,
    /// True for a working-tree change that is not in any commit yet.
    pub uncommitted: bool,
}

/// Every changed file behind an issue's branches, ready to be shown as a tree.
pub async fn scan_changes(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    issue_code: &str,
) -> Result<IssueChanges, String> {
    let status = gitstatus::scan(ctx, deployment_id, issue_code, false).await?;
    walk_changes(status, issue_code).await
}

/// The same walk over a checkout the caller already resolved (RLY-3-3).
///
/// `workspace.git-changes` names a `wks_` id and `sandbox::root_for` answers with the directory,
/// so the project-mapping lookup [`scan_changes`] does is already settled by the time this is
/// reached. Only the way the repositories are found differs; the walk itself is shared.
pub async fn scan_changes_at(root: &Path, issue_code: &str) -> Result<IssueChanges, String> {
    let status = gitstatus::scan_at(root, issue_code, false).await?;
    walk_changes(status, issue_code).await
}

async fn walk_changes(
    status: gitstatus::IssueGitStatus,
    issue_code: &str,
) -> Result<IssueChanges, String> {
    let mut repos = Vec::new();
    for repo in status.repos {
        let dir = PathBuf::from(&repo.path);
        let base = resolve_base(&dir).await;
        let mut branches = Vec::new();
        // Where uncommitted work would be: the branch's own worktree, or the repository itself
        // when that is what has the branch checked out. Without the second case, an agent that
        // edited files in the main checkout showed nothing at all.
        let head = run_git(&dir, &["rev-parse", "--abbrev-ref", "HEAD"])
            .await
            .unwrap_or_default()
            .trim()
            .to_string();
        for b in repo.branches {
            // A remote-only branch has nothing on this machine to diff against.
            if !b.local {
                continue;
            }
            let worktree = b
                .worktree
                .as_ref()
                .map(|w| w.path.clone())
                .or_else(|| (head == b.branch).then(|| repo.path.clone()));
            let mut files = match &base {
                Some(base) => committed_files(&dir, base, &b.branch).await,
                None => Vec::new(),
            };
            if let Some(w) = worktree.as_deref() {
                files.extend(uncommitted_files(Path::new(w)).await);
            }
            let empty_reason = if !files.is_empty() {
                None
            } else if base.is_none() {
                Some(EmptyReason::NoBaseline)
            } else if b.untouched {
                Some(EmptyReason::NoCommits)
            } else {
                // It has commits, yet nothing separates it from the baseline — the baseline
                // already contains them.
                Some(EmptyReason::Merged)
            };
            let commits = branch_commits(&dir, base.as_deref(), &b.branch, issue_code).await;
            branches.push(BranchChanges {
                branch: b.branch,
                base: base.clone(),
                worktree,
                files,
                commits,
                empty_reason,
            });
        }
        if !branches.is_empty() {
            repos.push(RepoChanges {
                name: repo.name,
                path: repo.path,
                branches,
            });
        }
    }

    // IST-20. A released issue's branch is deleted in the cleanup step, and with it went every
    // trace of the work on this screen. The baseline still has the commits under the issue code,
    // so a repository with no local branch of this issue is searched there instead — listed under
    // the baseline's name, since that is where the commits now live.
    for (name, dir) in gitstatus::repo_candidates(Path::new(&status.root)).await {
        let path = dir.display().to_string();
        if repos.iter().any(|r| r.path == path) {
            continue;
        }
        let Some(base) = resolve_base(&dir).await else { continue };
        let commits = merged_commits(&dir, issue_code).await;
        if commits.is_empty() {
            continue;
        }
        repos.push(RepoChanges {
            name,
            path,
            branches: vec![BranchChanges {
                branch: base.clone(),
                base: Some(base),
                worktree: None,
                files: Vec::new(),
                commits,
                empty_reason: Some(EmptyReason::Merged),
            }],
        });
    }
    Ok(IssueChanges {
        root: status.root,
        repos,
    })
}

/// The unified diff of one file.
///
/// `worktree` decides which of the two pictures is asked for: with it, the still-uncommitted
/// state of that checkout; without it, the branch measured against its baseline.
pub async fn file_diff(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    repo_path: &str,
    branch: &str,
    base: Option<&str>,
    worktree: Option<&str>,
    commit: Option<&str>,
    path: &str,
) -> Result<String, String> {
    // The webview names the repository, and it is driven by a language model — so the path is
    // checked against the user's registered project sources before git is pointed at it.
    // A commit is read from the repository even when the branch has a worktree — the object is
    // in the shared store either way, and the worktree may be on something else now.
    let target = if commit.is_some() { repo_path } else { worktree.unwrap_or(repo_path) };
    let dir = sandbox::ensure_allowed_cwd(ctx, deployment_id, target)
        .await
        .map_err(|e| e.message())?;
    file_diff_at(&dir, branch, base, worktree.is_some(), commit, path).await
}

/// The same read against a directory the caller already resolved (RLY-3-3).
///
/// `dir` is the checkout to run in — the worktree for an uncommitted file, the repository itself
/// otherwise — and the caller is `sandbox::root_for`'s answer, not a string off the wire.
/// `uncommitted` replaces the worktree *path*: which of the two pictures is wanted is the only
/// thing that argument ever decided, and a relay command may not carry a path at all (design §5).
pub async fn file_diff_at(
    dir: &Path,
    branch: &str,
    base: Option<&str>,
    uncommitted: bool,
    commit: Option<&str>,
    path: &str,
) -> Result<String, String> {
    // `--` keeps a path that looks like a revision from being read as one.
    let args: Vec<String> = match (commit, uncommitted.then_some(())) {
        // One commit's own change — the only way to reach work that has already been merged.
        (Some(sha), _) => vec![
            "show".into(),
            "--format=".into(),
            sha.into(),
            "--".into(),
            path.into(),
        ],
        (None, Some(_)) => vec!["diff".into(), "HEAD".into(), "--".into(), path.into()],
        (None, None) => {
            let base = base.ok_or_else(|| "비교할 기준 브랜치가 없습니다".to_string())?;
            vec![
                "diff".into(),
                format!("{base}...{branch}"),
                "--".into(),
                path.into(),
            ]
        }
    };
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    run_git(dir, &refs).await
}

/// The whole working tree's diff, for `workspace.git-diff` (RLY-3-3).
///
/// The branch-shaped reads above answer "what did this issue change"; this one answers "what does
/// this checkout look like right now", which is the question a browser asks when it holds nothing
/// but a `wks_` id. `git_ref` compares against a revision instead of the index, `path` narrows it
/// to one file, and `staged` picks the index rather than the worktree.
///
/// `path` is **not** checked here: the caller validates it against the workspace root with
/// `filediff::resolve_within` before this is reached, because refusing a traversal has to happen
/// before a process is spawned, not inside the argument list it was spawned with.
pub async fn workspace_diff(
    dir: &Path,
    git_ref: Option<&str>,
    path: Option<&str>,
    staged: bool,
) -> Result<String, String> {
    let mut args: Vec<String> = vec!["diff".into()];
    if staged {
        args.push("--staged".into());
    }
    if let Some(reference) = git_ref {
        args.push(reference.to_string());
    }
    // Always present, so a path that looks like a revision cannot be read as one — and so a
    // `git_ref` that does not exist fails as a revision rather than being taken for a file.
    args.push("--".into());
    if let Some(p) = path {
        args.push(p.to_string());
    }
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    run_git(dir, &refs).await
}

/// Field separator inside a log record, and the record separator between them. Control characters
/// rather than anything printable: a commit subject may contain any punctuation.
const F: &str = "\x1f";
const R: char = '\x1e';
const LOG_FORMAT: &str = "--format=%H\x1f%h\x1f%an\x1f%aI\x1f%s\x1e";
/// Cap on the by-code search. A long-lived baseline has thousands of commits and the reader wants
/// the recent ones; without a bound this walks the whole history on every open.
const MERGED_LIMIT: &str = "50";

/// Commits behind a branch, newest first.
///
/// Two sources, and which one applies says something in itself. Ahead of the baseline means the
/// work is still the branch's own. Nothing ahead means it has already landed, and then the only
/// way back to it is what the commits say about themselves — the issue code in their subject.
async fn branch_commits(
    dir: &Path,
    base: Option<&str>,
    branch: &str,
    issue_code: &str,
) -> Vec<CommitInfo> {
    let Some(base) = base else { return Vec::new() };
    let range = format!("{base}..{branch}");
    let ahead = run_git(dir, &["log", &range, "--no-merges", LOG_FORMAT])
        .await
        .unwrap_or_default();
    let parsed = parse_commits(&ahead, false);
    if !parsed.is_empty() {
        return parsed;
    }
    merged_commits(dir, issue_code).await
}

/// Commits already in a baseline that name this issue in their subject, newest first.
///
/// Every existing baseline is searched, not just the first: a squash on `main` and the feature
/// commits merged into `develop` are different commits, and reading `develop` alone made released
/// work look unreleased (IST-41).
async fn merged_commits(dir: &Path, issue_code: &str) -> Vec<CommitInfo> {
    let mut bases = Vec::new();
    for name in BASELINES {
        if run_git(dir, &["rev-parse", "--verify", "--quiet", name]).await.is_ok() {
            bases.push(name);
        }
    }
    if bases.is_empty() {
        return Vec::new();
    }
    // `-` is excluded from the boundary so FON-735 does not also match FON-735-2, which is a
    // different issue.
    let pattern = format!("--grep={issue_code}([^0-9-]|$)");
    let mut args = vec!["log"];
    args.extend(&bases);
    args.extend(["--no-merges", "-E", &pattern, "-n", MERGED_LIMIT, LOG_FORMAT]);
    let merged = run_git(dir, &args).await.unwrap_or_default();
    // Which baselines reach each commit: the same search per baseline, hashes only.
    let mut reach: Vec<(&str, String)> = Vec::new();
    for base in &bases {
        let shas = run_git(
            dir,
            &["log", base, "--no-merges", "-E", &pattern, "-n", MERGED_LIMIT, "--format=%H"],
        )
        .await
        .unwrap_or_default();
        reach.push((base, shas));
    }
    // git matches the whole message, so a commit that merely mentions this issue in its body
    // comes back too. Only the subject decides whose work a commit is.
    let needle = issue_code.to_ascii_uppercase();
    parse_commits(&merged, true)
        .into_iter()
        .filter(|c| subject_names(&c.subject, &needle))
        .map(|mut c| {
            c.baselines = reach
                .iter()
                .filter(|(_, shas)| shas.lines().any(|l| l == c.sha))
                .map(|(base, _)| base.to_string())
                .collect();
            c
        })
        .collect()
}

/// Whether a subject names this issue, rather than one whose code merely starts the same way.
fn subject_names(subject: &str, code: &str) -> bool {
    let upper = subject.to_ascii_uppercase();
    let mut from = 0;
    while let Some(i) = upper[from..].find(code) {
        let at = from + i;
        let after = upper[at + code.len()..].chars().next();
        if !matches!(after, Some(c) if c.is_ascii_digit() || c == '-') {
            return true;
        }
        from = at + code.len();
    }
    false
}

fn parse_commits(raw: &str, merged: bool) -> Vec<CommitInfo> {
    raw.split(R)
        .filter_map(|rec| {
            let rec = rec.trim_start_matches(['\n', '\r']);
            if rec.trim().is_empty() {
                return None;
            }
            let mut parts = rec.split(F);
            Some(CommitInfo {
                sha: parts.next()?.to_string(),
                short: parts.next()?.to_string(),
                author: parts.next()?.to_string(),
                date: parts.next()?.to_string(),
                subject: parts.next().unwrap_or_default().to_string(),
                merged,
                baselines: Vec::new(),
            })
        })
        .collect()
}

/// Files one commit changed.
pub async fn commit_files(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    repo_path: &str,
    sha: &str,
) -> Result<Vec<ChangedFile>, String> {
    let dir = sandbox::ensure_allowed_cwd(ctx, deployment_id, repo_path)
        .await
        .map_err(|e| e.message())?;
    commit_files_at(&dir, sha).await
}

/// The same read against a directory the caller already resolved (RLY-3-3).
pub async fn commit_files_at(dir: &Path, sha: &str) -> Result<Vec<ChangedFile>, String> {
    let numstat = run_git(dir, &["show", "--format=", "--numstat", sha])
        .await
        .unwrap_or_default();
    let names = run_git(dir, &["show", "--format=", "--name-status", sha])
        .await
        .unwrap_or_default();
    Ok(merge_numstat(&numstat, &names, false))
}

/// First of the conventional baselines that this repository actually has.
pub(crate) async fn resolve_base(dir: &Path) -> Option<String> {
    for name in BASELINES {
        if run_git(dir, &["rev-parse", "--verify", "--quiet", name])
            .await
            .is_ok()
        {
            return Some(name.to_string());
        }
    }
    None
}

/// Files the branch changed since it left the baseline. Three dots, not two: the comparison is
/// against the point they diverged, so commits that landed on the baseline afterwards are not
/// reported as this branch's work.
async fn committed_files(dir: &Path, base: &str, branch: &str) -> Vec<ChangedFile> {
    let range = format!("{base}...{branch}");
    let numstat = run_git(dir, &["diff", "--numstat", &range])
        .await
        .unwrap_or_default();
    let names = run_git(dir, &["diff", "--name-status", &range])
        .await
        .unwrap_or_default();
    merge_numstat(&numstat, &names, false)
}

/// Working-tree changes, staged and unstaged alike — an agent mid-task has both, and the reader
/// does not care which index they are in.
async fn uncommitted_files(worktree: &Path) -> Vec<ChangedFile> {
    let numstat = run_git(worktree, &["diff", "--numstat", "HEAD"])
        .await
        .unwrap_or_default();
    let names = run_git(worktree, &["diff", "--name-status", "HEAD"])
        .await
        .unwrap_or_default();
    merge_numstat(&numstat, &names, true)
}

/// Folds git's two views of the same change list into one. `--numstat` carries the line counts
/// and `--name-status` the letter; neither gives both, and every caller wants both.
fn merge_numstat(numstat: &str, names: &str, uncommitted: bool) -> Vec<ChangedFile> {
    let mut status_by_path = std::collections::HashMap::new();
    for line in names.lines() {
        let mut cols = line.split('\t');
        // A rename is `R100<TAB>old<TAB>new` — the last column is the path that exists now.
        if let (Some(st), Some(p)) = (cols.next(), cols.next_back()) {
            status_by_path.insert(p.to_string(), st.chars().next().unwrap_or('M').to_string());
        }
    }
    numstat
        .lines()
        .filter_map(|line| {
            let mut cols = line.split('\t');
            let add = cols.next()?;
            let del = cols.next()?;
            let path = cols.next()?.trim().to_string();
            Some(ChangedFile {
                status: status_by_path
                    .get(&path)
                    .cloned()
                    .unwrap_or_else(|| "M".into()),
                // Binary files report "-" for both counts.
                additions: add.parse().unwrap_or(0),
                deletions: del.parse().unwrap_or(0),
                path,
                uncommitted,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        let ok = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .status()
            .expect("git")
            .success();
        assert!(ok, "git {args:?}");
    }

    /// IST-20. The released shape: squashed into main, feature branch deleted.
    #[tokio::test]
    async fn a_deleted_branch_is_found_in_the_baseline_log() {
        let guard = tempfile::tempdir().expect("temp dir");
        let root = guard.path();
        git(root, &["init", "-q", "-b", "main"]);
        std::fs::write(root.join("app.js"), "1\n").expect("write");
        git(root, &["add", "."]);
        git(root, &["commit", "-q", "-m", "chore: init"]);
        std::fs::write(root.join("app.js"), "2\n").expect("write");
        git(root, &["commit", "-qam", "feat: bulk start (DEV-7)"]);
        // A sub-issue's code starts the same way and must not be taken for this one.
        std::fs::write(root.join("app.js"), "3\n").expect("write");
        git(root, &["commit", "-qam", "fix: follow-up (DEV-7-1)"]);

        let out = scan_changes_at(root, "DEV-7").await.expect("scan");
        assert_eq!(out.repos.len(), 1);
        let b = &out.repos[0].branches[0];
        assert_eq!(b.branch, "main");
        assert!(matches!(b.empty_reason, Some(EmptyReason::Merged)));
        assert_eq!(
            b.commits.iter().map(|c| c.subject.as_str()).collect::<Vec<_>>(),
            ["feat: bulk start (DEV-7)"]
        );
        assert!(b.commits[0].merged);
        assert_eq!(b.commits[0].baselines, ["main"]);

        // Nothing under the code at all is still an empty answer, not a made-up entry.
        let none = scan_changes_at(root, "DEV-9").await.expect("scan");
        assert!(none.repos.is_empty());
    }

    /// IST-41. develop is searched first, but a squash that reached main must say so — and a
    /// feature commit that only develop has must not claim main.
    #[tokio::test]
    async fn merged_commits_name_every_baseline_that_has_them() {
        let guard = tempfile::tempdir().expect("temp dir");
        let root = guard.path();
        git(root, &["init", "-q", "-b", "main"]);
        std::fs::write(root.join("app.js"), "1\n").expect("write");
        git(root, &["add", "."]);
        git(root, &["commit", "-q", "-m", "chore: init"]);
        git(root, &["switch", "-q", "-c", "develop"]);
        std::fs::write(root.join("app.js"), "2\n").expect("write");
        git(root, &["commit", "-qam", "fix: work (DEV-7)"]);
        git(root, &["switch", "-q", "main"]);
        std::fs::write(root.join("app.js"), "2\n").expect("write");
        git(root, &["commit", "-qam", "fix: work, squashed (DEV-7)"]);
        git(root, &["switch", "-q", "develop"]);
        git(root, &["merge", "-q", "--no-edit", "main"]);

        let out = scan_changes_at(root, "DEV-7").await.expect("scan");
        let b = &out.repos[0].branches[0];
        let by_subject = |s: &str| {
            b.commits.iter().find(|c| c.subject == s).expect(s).baselines.clone()
        };
        assert_eq!(by_subject("fix: work, squashed (DEV-7)"), ["develop", "main"]);
        assert_eq!(by_subject("fix: work (DEV-7)"), ["develop"]);
        assert_eq!(b.commits.len(), 2);
    }
}
