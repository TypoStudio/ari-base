// Ported from desktop/src-tauri/src/gitstatus.rs @ 1b877a8
//
// Inventory §1: "파일은 크지만 결합은 두 줄" — the only coupling was the `AppHandle` handed to
// `projects::load` at the two entry points. Both now take `&dyn RuntimeContext` and a
// `deployment_id`, because a project mapping is per server (D8, see `super::projects`): an issue
// code belongs to the server that issued it, so `FON-1` must resolve against *that* server's
// mapping and not against whichever server registered the prefix first. Everything below the two
// signatures — every git invocation, `extract_codes`, the stage resolution — is unchanged.
// Local git scan for an issue — walks the mapped project root + its submodules and
// reports feature branches (local and remote), worktrees, and merge progress
// (develop/main/release_ready/release).
//
// Every git invocation here only inspects refs/status, with one exception: `scan(fetch:
// true)` runs `git fetch` first to refresh remote-tracking refs. Nothing else mutates the
// repository, and no working tree is ever touched.

use serde::Serialize;
use std::path::{Path, PathBuf};

use super::context::RuntimeContext;
use super::projects;

/// Upper bound on a single repo's fetch. Keeps a refresh responsive when the remote is
/// unreachable — the scan then falls back to whatever refs are already local.
const FETCH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct IssueGitStatus {
    pub root: String,
    pub repos: Vec<RepoStatus>,
}

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct RepoStatus {
    /// Submodule path relative to root, or the root directory name itself.
    pub name: String,
    /// Absolute path of this repository. Carried so callers do not have to re-derive it from
    /// `name`, which is a submodule path for some repos and a directory name for others.
    pub path: String,
    pub branches: Vec<BranchStatus>,
    /// Worktrees not tied to a feature/<code> branch but whose directory name
    /// matches the issue number (e.g. detached leftovers like `fon698-develop-web`).
    pub extra_worktrees: Vec<WorktreeStatus>,
}

/// A `feature/<code>` branch as it exists on a remote. git records no "who pushed this"
/// anywhere, so the commit author is the closest available attribution.
#[derive(Serialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct RemoteBranch {
    /// Remote name, e.g. "origin".
    pub remote: String,
    pub author_name: String,
    pub author_email: String,
    pub committed_at: String,
    pub subject: String,
}

/// Local branch vs its remote counterpart. None when the branch exists only on a remote.
#[derive(Serialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum PushState {
    /// No matching ref on any remote.
    NotPushed,
    /// Local and remote point at the same commit.
    InSync,
    /// Local has commits the remote does not.
    LocalAhead,
    /// Remote has commits the local branch does not.
    RemoteAhead,
    /// Both sides have commits the other lacks.
    Diverged,
}

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct BranchStatus {
    pub branch: String,
    /// False when only a remote carries this branch (someone else pushed it).
    pub local: bool,
    /// Author of the tip commit — of the local ref when present, else of the remote ref.
    pub author_name: Option<String>,
    /// Remote copies of this branch, one entry per remote.
    pub remotes: Vec<RemoteBranch>,
    /// None for remote-only branches.
    pub push_state: Option<PushState>,
    /// Commits the local branch has that the compared remote lacks.
    pub push_ahead: u32,
    /// Commits the compared remote has that the local branch lacks.
    pub push_behind: u32,
    pub last_commit_at: Option<String>,
    pub last_commit_subject: Option<String>,
    /// Commits ahead of the merge baseline (develop, or main when develop is absent). None when
    /// there is no baseline, or when the branch was squashed into it — its original commits never
    /// become ancestors, so the count would read as unmerged work.
    pub ahead: Option<u32>,
    /// True when the branch still points at the commit it was created from — nothing was
    /// ever committed on it. Its tip is just a shared ancestor, so every long-lived branch
    /// "contains" it and merge verdicts would all read ✓. They are suppressed instead.
    pub untouched: bool,
    pub worktree: Option<WorktreeStatus>,
    /// None = the target branch does not exist in this repo.
    pub merged_develop: Option<bool>,
    pub merged_main: Option<bool>,
    /// release_ready/* branch names that already contain this branch.
    pub merged_release_ready: Vec<String>,
    /// release / release/* branch names that already contain this branch.
    pub merged_release: Vec<String>,
}

#[derive(Serialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeStatus {
    pub path: String,
    /// None = detached HEAD.
    pub branch: Option<String>,
    pub dirty: bool,
}

/// The issue code, trimmed, or an error naming what was wrong with it.
///
/// Both entry points validate before anything is spawned: the code reaches `git` as a ref pattern
/// and as a `--grep` argument, so the character set is what keeps it from being read as either.
fn validate_code(issue_code: &str) -> Result<String, String> {
    let code = issue_code.trim();
    if code.is_empty()
        || !code
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(format!("invalid issue code: {issue_code}"));
    }
    Ok(code.to_string())
}

pub async fn scan(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    issue_code: &str,
    fetch: bool,
) -> Result<IssueGitStatus, String> {
    let code = validate_code(issue_code)?;
    let prefix = code.split('-').next().unwrap_or_default();
    let mappings = projects::load(ctx, deployment_id).await?;
    let mapping = mappings
        .iter()
        .find(|m| m.prefix.eq_ignore_ascii_case(prefix))
        .ok_or_else(|| format!("no project mapping for prefix: {prefix}"))?;
    scan_at(Path::new(&mapping.source_path), &code, fetch).await
}

/// The same scan against a checkout the caller has already resolved (RLY-3-3).
///
/// [`scan`] finds the directory by looking the issue's prefix up in this server's project
/// mappings. A `workspace.git-status` command names a `wks_` id instead, and `sandbox::root_for`
/// turns that into a directory that has been through `ensure_allowed_cwd` — so the mapping lookup
/// would be a second, weaker answer to a question already settled. Everything below the root is
/// identical, which is why the two share this body rather than the file having two scans in it.
pub async fn scan_at(
    root: &Path,
    issue_code: &str,
    fetch: bool,
) -> Result<IssueGitStatus, String> {
    let code = validate_code(issue_code)?;
    let code = code.as_str();
    if !root.is_dir() {
        return Err(format!("source path not found: {}", root.display()));
    }
    let root = root.to_path_buf();
    let candidates = repo_candidates(&root).await;

    // Remote-tracking refs are only as fresh as the last fetch, so refreshing explicitly
    // asks for one. Run across repos concurrently — this is the slow part of a scan.
    if fetch {
        let mut set = tokio::task::JoinSet::new();
        for (_, path) in &candidates {
            let path = path.clone();
            set.spawn(async move { fetch_remote(&path).await });
        }
        while set.join_next().await.is_some() {}
    }

    let mut repos = Vec::new();
    for (name, path) in candidates {
        if let Some(repo) = scan_repo(&name, &path, code).await {
            repos.push(repo);
        }
    }
    Ok(IssueGitStatus {
        root: root.display().to_string(),
        repos,
    })
}

/// The repositories a scan looks at: the root checkout and each of its submodules, as
/// `(display name, directory)`.
pub(crate) async fn repo_candidates(root: &Path) -> Vec<(String, PathBuf)> {
    let mut candidates: Vec<(String, PathBuf)> = Vec::new();
    let root_name = root
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| root.display().to_string());
    candidates.push((root_name, root.to_path_buf()));
    for sub in list_submodules(root).await {
        let path = root.join(&sub);
        if path.is_dir() {
            candidates.push((sub, path));
        }
    }
    candidates
}

/// One `for-each-ref` row, before local/remote refs are folded into a logical branch.
struct RefRow {
    tip: String,
    author_name: String,
    author_email: String,
    committed_at: String,
    subject: String,
}

/// Local and remote copies of the same `feature/<code>` branch.
#[derive(Default)]
struct RefGroup {
    local: Option<RefRow>,
    /// (remote name, row), e.g. ("origin", …)
    remotes: Vec<(String, RefRow)>,
}

async fn scan_repo(name: &str, dir: &Path, code: &str) -> Option<RepoStatus> {
    // Remote refs are included so branches pushed from another machine still show up.
    let patterns = [
        format!("refs/heads/feature/{code}"),
        format!("refs/heads/feature/{code}-*"),
        format!("refs/remotes/*/feature/{code}"),
        format!("refs/remotes/*/feature/{code}-*"),
    ];
    let mut args: Vec<&str> = vec![
        "for-each-ref",
        // \x1f separator — commit subjects may contain almost anything else.
        "--format=%(refname)\x1f%(objectname)\x1f%(authorname)\x1f%(authoremail)\x1f%(committerdate:iso8601-strict)\x1f%(subject)",
    ];
    args.extend(patterns.iter().map(String::as_str));
    let raw = run_git(dir, &args).await.ok()?;

    // An empty result is not an early return: the worktree pass below may still find
    // off-convention directories carrying this issue number.
    let groups = group_refs(&raw);

    let wt_raw = run_git(dir, &["worktree", "list", "--porcelain"])
        .await
        .unwrap_or_default();
    let worktrees = parse_worktrees(&wt_raw);
    let targets = load_targets(dir).await;
    let baseline = targets.develop.as_deref().or(targets.main.as_deref());
    // Squash merges leave no ancestry behind, so `--contains` can never see them. What they do
    // leave is the issue code in the squash commit's subject ("… (IST-13)"), so each target's
    // history is read once here and consulted when `--contains` says no.
    let prefix = code.split('-').next().unwrap_or_default();
    let upper = code.to_ascii_uppercase();
    let (mut squashed_develop, mut squashed_main) = (false, false);
    if !groups.is_empty() {
        if let Some(t) = &targets.develop {
            squashed_develop = codes_in_history(dir, t, prefix).await.contains(&upper);
        }
        if let Some(t) = &targets.main {
            squashed_main = codes_in_history(dir, t, prefix).await.contains(&upper);
        }
    }

    let mut branches = Vec::new();
    for (branch, group) in groups {
        // Merge/ahead questions are answered against the local ref when there is one,
        // otherwise against the remote copy.
        let (probe_ref, tip_row) = match (&group.local, group.remotes.first()) {
            (Some(row), _) => (branch.clone(), row),
            (None, Some((remote, row))) => (format!("{remote}/{branch}"), row),
            (None, None) => continue,
        };
        let has_local = group.local.is_some();

        let worktree = match worktrees
            .iter()
            .find(|w| w.branch.as_deref() == Some(branch.as_str()))
        {
            Some(w) => Some(WorktreeStatus {
                path: w.path.clone(),
                branch: w.branch.clone(),
                dirty: is_dirty(&w.path).await,
            }),
            None => None,
        };

        // `ahead == 0` cannot carry this on its own: in a workflow where feature branches
        // are absorbed into develop, a fully merged branch is also 0 ahead. The reflog is
        // what separates the two — see branch_untouched. Remote refs have no reflog of
        // their own, so this only ever fires for local branches.
        let untouched = match &group.local {
            Some(row) => branch_untouched(dir, &branch, &row.tip).await,
            None => false,
        };

        let containing: Vec<String> = if untouched {
            Vec::new()
        } else {
            // One --contains call resolves every merge target at once. Same patterns as
            // load_targets, so the names printed here line up with the ones it collected.
            let mut args: Vec<&str> = vec![
                "for-each-ref",
                "--contains",
                &probe_ref,
                "--format=%(refname:short)",
            ];
            args.extend(TARGET_REF_PATTERNS);
            run_git(dir, &args)
            .await
            .unwrap_or_default()
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect()
        };
        let contains = |name: &str| containing.iter().any(|c| c == name);
        let merged_develop = targets
            .develop
            .as_deref()
            .map(|t| contains(t) || squashed_develop);
        let merged_main = targets
            .main
            .as_deref()
            .map(|t| contains(t) || squashed_main);

        // A branch squashed into the baseline still counts its original commits as ahead —
        // they never become ancestors. That count is not work left to merge, so it is hidden.
        let squashed_into_baseline = match baseline {
            Some(base) if !contains(base) => {
                (targets.develop.is_some() && squashed_develop)
                    || (targets.develop.is_none() && squashed_main)
            }
            _ => false,
        };
        let ahead = match baseline {
            Some(_) if squashed_into_baseline => None,
            Some(base) => run_git(
                dir,
                &["rev-list", "--count", &format!("{base}..{probe_ref}")],
            )
            .await
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok()),
            None => None,
        };

        let (push_state, push_ahead, push_behind) = push_status(dir, &branch, &group).await;

        branches.push(BranchStatus {
            merged_develop: if untouched { None } else { merged_develop },
            merged_main: if untouched { None } else { merged_main },
            merged_release_ready: targets
                .release_ready
                .iter()
                .filter(|b| contains(b))
                .cloned()
                .collect(),
            merged_release: targets
                .release
                .iter()
                .filter(|b| contains(b))
                .cloned()
                .collect(),
            local: has_local,
            author_name: Some(tip_row.author_name.clone()).filter(|s| !s.is_empty()),
            remotes: group
                .remotes
                .iter()
                .map(|(remote, row)| RemoteBranch {
                    remote: remote.clone(),
                    author_name: row.author_name.clone(),
                    author_email: row.author_email.clone(),
                    committed_at: row.committed_at.clone(),
                    subject: row.subject.clone(),
                })
                .collect(),
            push_state,
            push_ahead,
            push_behind,
            last_commit_at: Some(tip_row.committed_at.clone()).filter(|s| !s.is_empty()),
            last_commit_subject: Some(tip_row.subject.clone()).filter(|s| !s.is_empty()),
            branch,
            ahead,
            untouched,
            worktree,
        });
    }
    branches.sort_by(|a, b| a.branch.cmp(&b.branch));

    // Detached or off-convention worktrees whose directory name still carries the issue number.
    let mut extra_worktrees = Vec::new();
    for w in &worktrees {
        let claimed = branches
            .iter()
            .any(|b| b.worktree.as_ref().is_some_and(|bw| bw.path == w.path));
        if claimed {
            continue;
        }
        let dir_name = Path::new(&w.path)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if dir_matches_code(&dir_name, code) {
            extra_worktrees.push(WorktreeStatus {
                path: w.path.clone(),
                branch: w.branch.clone(),
                dirty: is_dirty(&w.path).await,
            });
        }
    }

    if branches.is_empty() && extra_worktrees.is_empty() {
        return None;
    }
    Some(RepoStatus {
        name: name.to_string(),
        path: dir.display().to_string(),
        branches,
        extra_worktrees,
    })
}

/// Folds `for-each-ref` output into one entry per logical branch name, merging the local
/// ref and every remote copy of it. Rows whose refname is neither `refs/heads/…` nor
/// `refs/remotes/<remote>/…` are skipped.
fn group_refs(raw: &str) -> std::collections::BTreeMap<String, RefGroup> {
    let mut groups: std::collections::BTreeMap<String, RefGroup> = Default::default();
    for line in raw.lines() {
        let mut cols = line.splitn(6, '\x1f');
        let refname = cols.next().unwrap_or_default();
        if refname.is_empty() {
            continue;
        }
        let row = RefRow {
            tip: cols.next().unwrap_or_default().to_string(),
            author_name: cols.next().unwrap_or_default().to_string(),
            // for-each-ref wraps the address in <>; strip it for display.
            author_email: cols
                .next()
                .unwrap_or_default()
                .trim_matches(|c| c == '<' || c == '>')
                .to_string(),
            committed_at: cols.next().unwrap_or_default().to_string(),
            subject: cols.next().unwrap_or_default().to_string(),
        };

        if let Some(rest) = refname.strip_prefix("refs/heads/") {
            groups.entry(rest.to_string()).or_default().local = Some(row);
        } else if let Some(rest) = refname.strip_prefix("refs/remotes/") {
            // <remote>/<branch…> — remote names cannot contain '/'.
            let Some((remote, branch)) = rest.split_once('/') else {
                continue;
            };
            groups
                .entry(branch.to_string())
                .or_default()
                .remotes
                .push((remote.to_string(), row));
        }
    }
    groups
}

/// Compares the local branch against its remote counterpart. Returns None for the state
/// when the branch is remote-only, since there is no local side to compare.
async fn push_status(
    dir: &Path,
    branch: &str,
    group: &RefGroup,
) -> (Option<PushState>, u32, u32) {
    let Some(local) = &group.local else {
        return (None, 0, 0);
    };
    // Prefer origin when several remotes carry the branch.
    let Some((remote, remote_row)) = group
        .remotes
        .iter()
        .find(|(r, _)| r == "origin")
        .or_else(|| group.remotes.first())
    else {
        return (Some(PushState::NotPushed), 0, 0);
    };
    if local.tip == remote_row.tip {
        return (Some(PushState::InSync), 0, 0);
    }
    // `--left-right --count A...B` yields "<ahead>\t<behind>".
    let range = format!("{branch}...{remote}/{branch}");
    let counts = run_git(dir, &["rev-list", "--left-right", "--count", &range])
        .await
        .unwrap_or_default();
    let mut it = counts.split_whitespace();
    let ahead: u32 = it.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let behind: u32 = it.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let state = match (ahead, behind) {
        (0, 0) => PushState::InSync,
        (_, 0) => PushState::LocalAhead,
        (0, _) => PushState::RemoteAhead,
        _ => PushState::Diverged,
    };
    (Some(state), ahead, behind)
}

/// True when the branch never moved from the commit it was created at — i.e. it exists
/// but nothing was ever committed on it.
///
/// `ahead == 0` cannot answer this: in a workflow where feature work is absorbed into
/// develop, a fully merged branch is also 0 ahead. The branch reflog distinguishes them —
/// its oldest entry is the creation point, so `oldest == tip` means no commit ever landed.
///
/// Returns false when the reflog is unavailable (branch fetched from a remote, or entries
/// expired by gc), which leaves the normal `--contains` verdict in place. That is the safe
/// direction: this only ever suppresses a verdict it can positively disprove.
async fn branch_untouched(dir: &Path, branch: &str, tip: &str) -> bool {
    if tip.is_empty() {
        return false;
    }
    let Ok(out) = run_git(
        dir,
        &["reflog", "show", "--no-abbrev", "--format=%H", branch],
    )
    .await
    else {
        return false;
    };
    out.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .next_back()
        .is_some_and(|oldest| oldest == tip)
}

// ---------- batch stage scan (issue lists) ----------
//
// scan() answers one issue in depth; a release list needs a coarse verdict for many issues at
// once. Two things rule out repeating scan() per issue here:
//
//  1. Cost — it runs git per issue *per branch*.
//  2. Branch lifetime — once a release ships, its `release_ready/*` branch and the merged
//     `feature/*` branches are deleted, and `release/*` often lives only on the remote. Asking
//     "is this branch contained in that branch" then answers "no branch at all" for exactly the
//     issues that are furthest along, reading as "not started".
//
// So the verdict comes from commit history instead, which outlives any branch: each target ref
// is read once per repo and the issue codes in its commit subjects are collected. A code that
// appears in a release branch's history shipped, regardless of what branches still exist.

/// Coarse per-issue progress, ordered — a repo takes the furthest stage it reached, an issue
/// takes the least advanced stage among the repos that carry it.
#[derive(Serialize, Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "camelCase")]
pub enum Stage {
    /// Nothing found: no branch, no commit mentioning the code.
    None,
    /// A branch exists, or commits landed on develop. develop is not a stage of its own here.
    Working,
    /// Present in a release_ready branch's history.
    ReleaseReady,
    /// Present in a release branch's history.
    Released,
}

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct IssueStage {
    pub code: String,
    pub stage: Stage,
    /// Only repos that carry this issue — drives the cell tooltip.
    pub repos: Vec<RepoStage>,
}

#[derive(Serialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct RepoStage {
    pub name: String,
    pub stage: Stage,
    /// Extra tooltip detail, not a stage of its own.
    pub merged_develop: bool,
    /// Feature branches still present locally or on a remote. Empty is normal for shipped work.
    pub branches: Vec<String>,
}

/// One repo, read once and reused for every requested issue code.
struct RepoRefs {
    name: String,
    /// Logical `feature/*` branch names, local and remote refs folded together.
    branches: Vec<String>,
    codes_develop: std::collections::HashSet<String>,
    codes_release_ready: std::collections::HashSet<String>,
    codes_release: std::collections::HashSet<String>,
}

/// How far back each target's history is read. Comfortably past the point where an issue
/// tracker still lists a release, while keeping a scan well under a second per repo.
const LOG_DEPTH: &str = "8000";

pub async fn scan_stages(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    issue_codes: Vec<String>,
) -> Result<Vec<IssueStage>, String> {
    let mappings = projects::load(ctx, deployment_id).await?;

    // Group by project prefix so each mapped source tree is walked once.
    let by_prefix = group_codes_by_prefix(issue_codes);

    let mut out = Vec::new();
    for (prefix, codes) in by_prefix {
        // Unmapped prefixes yield no entries at all — the caller leaves those cells blank
        // rather than claiming the work has not started.
        let Some(mapping) = mappings
            .iter()
            .find(|m| m.prefix.eq_ignore_ascii_case(&prefix))
        else {
            continue;
        };
        out.extend(stages_at(Path::new(&mapping.source_path), &prefix, &codes, &[]).await);
    }
    Ok(out)
}

/// The stages of one prefix's codes inside a checkout the caller already resolved (RLY-3-3).
///
/// Same relationship to [`scan_stages`] as [`scan_at`] has to [`scan`]: the `workspace.git-stages`
/// command names a `wks_` id, `sandbox::root_for` turns it into a directory, and the prefix lookup
/// that [`scan_stages`] does would only be able to disagree with it. A root that is not a
/// directory yields nothing rather than an error — one unreadable checkout must not blank the
/// whole batch.
///
/// `release_branches` is the user's own list of release branches (IST-115-4, see
/// [`ReleaseBranch`]). Empty, or nothing but blanks, keeps the default rule.
pub async fn stages_at(
    root: &Path,
    prefix: &str,
    codes: &[String],
    release_branches: &[String],
) -> Vec<IssueStage> {
    if !root.is_dir() {
        return Vec::new();
    }
    let release_branches = ReleaseBranch::parse_all(release_branches);

    let mut candidates: Vec<(String, PathBuf)> = Vec::new();
    let root_name = root
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| root.display().to_string());
    candidates.push((root_name, root.to_path_buf()));
    for sub in list_submodules(root).await {
        let path = root.join(&sub);
        if path.is_dir() {
            candidates.push((sub, path));
        }
    }

    let mut set = tokio::task::JoinSet::new();
    for (name, path) in candidates {
        let prefix = prefix.to_string();
        let release_branches = release_branches.clone();
        set.spawn(async move { gather_repo_refs(name, path, &prefix, &release_branches).await });
    }
    let mut repos = Vec::new();
    while let Some(joined) = set.join_next().await {
        if let Ok(Some(repo)) = joined {
            repos.push(repo);
        }
    }
    repos.sort_by(|a, b| a.name.cmp(&b.name));

    codes.iter().map(|code| resolve_stage(code, &repos)).collect()
}

/// Normalises and groups a batch of issue codes by their project prefix, dropping the ones that
/// are not codes at all. Shared by [`scan_stages`] and the `workspace.git-stages` route, which
/// otherwise disagree about what an acceptable code is.
pub fn group_codes_by_prefix(
    issue_codes: Vec<String>,
) -> std::collections::BTreeMap<String, Vec<String>> {
    let mut by_prefix: std::collections::BTreeMap<String, Vec<String>> = Default::default();
    for raw in issue_codes {
        let code = raw.trim().to_ascii_uppercase();
        if code.is_empty()
            || !code
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            continue;
        }
        let prefix = code.split('-').next().unwrap_or_default().to_string();
        by_prefix.entry(prefix).or_default().push(code);
    }
    by_prefix
}

fn resolve_stage(code: &str, repos: &[RepoRefs]) -> IssueStage {
    let exact = format!("feature/{code}");
    let child = format!("feature/{code}-");

    let mut repo_stages: Vec<RepoStage> = Vec::new();
    for repo in repos {
        let branches: Vec<String> = repo
            .branches
            .iter()
            .filter(|b| *b == &exact || b.starts_with(&child))
            .cloned()
            .collect();
        let on_develop = repo.codes_develop.contains(code);
        let stage = if repo.codes_release.contains(code) {
            Stage::Released
        } else if repo.codes_release_ready.contains(code) {
            Stage::ReleaseReady
        } else if on_develop || !branches.is_empty() {
            Stage::Working
        } else {
            Stage::None
        };
        if stage == Stage::None {
            continue;
        }
        repo_stages.push(RepoStage {
            name: repo.name.clone(),
            stage,
            merged_develop: on_develop,
            branches,
        });
    }

    // The least advanced repo governs: a release is only as deployed as its laggard module.
    let stage = repo_stages
        .iter()
        .map(|r| r.stage)
        .min()
        .unwrap_or(Stage::None);
    IssueStage {
        code: code.to_string(),
        stage,
        repos: repo_stages,
    }
}

async fn gather_repo_refs(
    name: String,
    dir: PathBuf,
    prefix: &str,
    release_branches: &[ReleaseBranch],
) -> Option<RepoRefs> {
    let targets = load_log_targets(&dir, release_branches).await;
    if targets.develop.is_none() && targets.release_ready.is_empty() && targets.release.is_empty() {
        return None;
    }

    let mut codes_develop = Default::default();
    if let Some(t) = &targets.develop {
        codes_develop = codes_in_history(&dir, t, prefix).await;
    }
    let mut codes_release_ready: std::collections::HashSet<String> = Default::default();
    for t in &targets.release_ready {
        codes_release_ready.extend(codes_in_history(&dir, t, prefix).await);
    }
    let mut codes_release: std::collections::HashSet<String> = Default::default();
    for t in &targets.release {
        codes_release.extend(codes_in_history(&dir, t, prefix).await);
    }

    Some(RepoRefs {
        name,
        branches: list_feature_branches(&dir).await,
        codes_develop,
        codes_release_ready,
        codes_release,
    })
}

/// Issue codes named in the commit subjects reachable from `target`.
///
/// Subjects carry the code both directly ("FON-698 …") and through merge commits
/// ("Merge branch 'feature/FON-698' …"), so this catches work whose branch is long gone.
async fn codes_in_history(
    dir: &Path,
    target: &str,
    prefix: &str,
) -> std::collections::HashSet<String> {
    let raw = run_git(dir, &["log", target, "-n", LOG_DEPTH, "--format=%s"])
        .await
        .unwrap_or_default();
    extract_codes(&raw, prefix)
}

/// Pulls `<PREFIX>-<n>[-<n>…]` tokens out of text. Matching is case-insensitive; the returned
/// codes are upper-cased to match how the tracker writes them.
fn extract_codes(text: &str, prefix: &str) -> std::collections::HashSet<String> {
    let hay = text.to_ascii_uppercase();
    let needle = format!("{}-", prefix.to_ascii_uppercase());
    let bytes = hay.as_bytes();
    let mut out = std::collections::HashSet::new();
    let mut from = 0;
    while let Some(i) = hay[from..].find(&needle) {
        let start = from + i;
        // Must not be preceded by an identifier character, so "XFON-1" does not match "FON-1".
        let preceded = start
            .checked_sub(1)
            .map(|p| bytes[p].is_ascii_alphanumeric() || bytes[p] == b'_')
            .unwrap_or(false);
        let mut end = start + needle.len();
        if !preceded {
            // <digits>, then any number of "-<digits>" groups for sub-issue codes.
            let digits_from = |mut p: usize| {
                while p < bytes.len() && bytes[p].is_ascii_digit() {
                    p += 1;
                }
                p
            };
            let mut p = digits_from(end);
            if p > end {
                end = p;
                loop {
                    if p < bytes.len() && bytes[p] == b'-' {
                        let q = digits_from(p + 1);
                        if q > p + 1 {
                            end = q;
                            p = q;
                            continue;
                        }
                    }
                    break;
                }
                out.insert(hay[start..end].to_string());
            }
        }
        from = (start + needle.len()).max(end);
    }
    out
}

/// Every `feature/*` branch in the repo, local and remote refs folded into one entry each.
async fn list_feature_branches(dir: &Path) -> Vec<String> {
    let raw = run_git(
        dir,
        &[
            "for-each-ref",
            "--format=%(refname)",
            "refs/heads/feature/*",
            "refs/remotes/*/feature/*",
        ],
    )
    .await
    .unwrap_or_default();

    let mut names: std::collections::BTreeSet<String> = Default::default();
    for refname in raw.lines() {
        if let Some(rest) = refname.strip_prefix("refs/heads/") {
            names.insert(rest.to_string());
        } else if let Some(rest) = refname.strip_prefix("refs/remotes/") {
            if let Some((_, branch)) = rest.split_once('/') {
                names.insert(branch.to_string());
            }
        }
    }
    names.into_iter().collect()
}

/// Merge targets as full refnames suitable for `git log`.
///
/// Unlike load_targets this keeps remote-only refs: `release/*` frequently exists solely as
/// `refs/remotes/origin/release/*` on a working machine, and dropping it would lose every
/// shipped verdict.
#[derive(Default)]
struct LogTargets {
    develop: Option<String>,
    release_ready: Vec<String>,
    release: Vec<String>,
}

/// IST-115-4. One entry of the user's release-branch list (`workspace.git-stages`'s
/// `releaseBranches`), matched against a ref's branch name — the part after `refs/heads/` or
/// `refs/remotes/<remote>/`, as [`branch_tail`] cuts it — so a local branch and its remote copies
/// match alike. Matching is case-sensitive, as git branch names are.
#[derive(Clone, Debug, PartialEq, Eq)]
enum ReleaseBranch {
    /// `main`, `production` — that branch and nothing under it.
    Exact(String),
    /// `release/*` — every branch under `release/`, **and the bare `release` too**: the default
    /// rule reads `release` and `release/*` as one family, and a list that names `release/*` means
    /// that family.
    Prefix(String),
}

impl ReleaseBranch {
    /// Entries are trimmed; a blank one, or a `/*` with nothing before it, is dropped.
    fn parse_all(entries: &[String]) -> Vec<ReleaseBranch> {
        entries
            .iter()
            .filter_map(|raw| {
                let entry = raw.trim();
                match entry.strip_suffix("/*") {
                    Some("") => None,
                    Some(prefix) => Some(Self::Prefix(prefix.to_string())),
                    None if entry.is_empty() => None,
                    None => Some(Self::Exact(entry.to_string())),
                }
            })
            .collect()
    }

    fn matches(&self, tail: &str) -> bool {
        match self {
            Self::Exact(name) => tail == name,
            Self::Prefix(prefix) => tail
                .strip_prefix(prefix.as_str())
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/')),
        }
    }
}

/// The branch name of a local or remote-tracking ref: the part after `refs/heads/` or
/// `refs/remotes/<remote>/`. `None` for anything else, including a bare `refs/remotes/<remote>`.
fn branch_tail(refname: &str) -> Option<&str> {
    if let Some(rest) = refname.strip_prefix("refs/heads/") {
        Some(rest)
    } else {
        refname
            .strip_prefix("refs/remotes/")
            .and_then(|rest| rest.split_once('/'))
            .map(|(_, branch)| branch)
    }
}

/// IST-115-4. Every local and remote-tracking ref whose branch name one of `release_branches`
/// matches.
///
/// Read from all of `refs/heads` and `refs/remotes` and matched here, rather than by turning the
/// entries into `for-each-ref` patterns: nothing the browser sent becomes a git argument, and the
/// match is [`ReleaseBranch::matches`] alone instead of that plus git's own pattern rules.
async fn custom_release_targets(dir: &Path, release_branches: &[ReleaseBranch]) -> Vec<String> {
    let raw = run_git(
        dir,
        &[
            "for-each-ref",
            "--format=%(refname)",
            "refs/heads",
            "refs/remotes",
        ],
    )
    .await
    .unwrap_or_default();
    raw.lines()
        .map(str::trim)
        .filter(|refname| {
            branch_tail(refname)
                .is_some_and(|tail| release_branches.iter().any(|b| b.matches(tail)))
        })
        .map(str::to_string)
        .collect()
}

/// `release_branches` empty is the default rule below; otherwise the release targets are exactly
/// [`custom_release_targets`] and develop/release_ready are found as they always are.
async fn load_log_targets(dir: &Path, release_branches: &[ReleaseBranch]) -> LogTargets {
    let mut args: Vec<&str> = vec!["for-each-ref", "--format=%(refname)"];
    // Same refs as the merge targets; main/master only count when no release/* exists.
    args.extend(TARGET_REF_PATTERNS);
    let raw = run_git(dir, &args).await.unwrap_or_default();

    let mut t = LogTargets::default();
    let mut trunk: Vec<String> = Vec::new();
    for refname in raw.lines() {
        let refname = refname.trim();
        // Classify on the part after refs/heads/ or refs/remotes/<remote>/.
        let Some(tail) = branch_tail(refname) else {
            continue;
        };
        if tail == "develop" {
            // A local develop wins; otherwise the first remote one seen.
            if t.develop.is_none() || refname.starts_with("refs/heads/") {
                t.develop = Some(refname.to_string());
            }
        } else if tail == "release_ready" || tail.starts_with("release_ready/") {
            t.release_ready.push(refname.to_string());
        } else if tail == "release" || tail.starts_with("release/") {
            t.release.push(refname.to_string());
        } else if tail == "main" || tail == "master" {
            trunk.push(refname.to_string());
        }
    }
    if !release_branches.is_empty() {
        // IST-115-4. The user said which branches ship; the default rule below does not apply.
        t.release = custom_release_targets(dir, release_branches).await;
    } else if t.release.is_empty() {
        // Trunk-based repos (squash per issue onto main, no release branches) ship from
        // main/master. git-flow repos keep judging by release/* alone: their main can lag or lead
        // a release.
        t.release = trunk;
    }
    t
}
// ---------- merge targets ----------

#[derive(Default)]
struct Targets {
    develop: Option<String>,
    main: Option<String>,
    release_ready: Vec<String>,
    release: Vec<String>,
}

/// Ref patterns for every merge target, local and remote.
///
/// Remote copies are not optional: a machine that deletes `release_ready/*` once a release
/// ships, and never checks out `release/*` locally, has these refs only under
/// `refs/remotes/<remote>/`. Looking at `refs/heads/` alone reports "not merged" for work
/// that in fact shipped. Both the bare and the `/*` form are listed because git only applies
/// the prefix-up-to-a-slash rule to patterns without a wildcard.
const TARGET_REF_PATTERNS: &[&str] = &[
    "refs/heads/develop",
    "refs/heads/main",
    "refs/heads/master",
    "refs/heads/release_ready",
    "refs/heads/release_ready/*",
    "refs/heads/release",
    "refs/heads/release/*",
    "refs/remotes/*/develop",
    "refs/remotes/*/main",
    "refs/remotes/*/master",
    "refs/remotes/*/release_ready",
    "refs/remotes/*/release_ready/*",
    "refs/remotes/*/release",
    "refs/remotes/*/release/*",
];

async fn load_targets(dir: &Path) -> Targets {
    let mut args: Vec<&str> = vec!["for-each-ref", "--format=%(refname)"];
    args.extend(TARGET_REF_PATTERNS);
    let out = run_git(dir, &args).await.unwrap_or_default();

    // Fold the local ref and its remote copies into one entry per branch name, keyed by the
    // name without the ref prefix. The stored value is the short name, which is what
    // `--contains` prints, so the two sides compare directly.
    let mut folded: std::collections::BTreeMap<String, String> = Default::default();
    for line in out.lines() {
        let refname = line.trim();
        let (tail, short, local) = if let Some(rest) = refname.strip_prefix("refs/heads/") {
            (rest, rest.to_string(), true)
        } else if let Some(rest) = refname.strip_prefix("refs/remotes/") {
            match rest.split_once('/') {
                // e.g. "origin/release/fongabi" — already the short form.
                Some((_, branch)) => (branch, rest.to_string(), false),
                None => continue,
            }
        } else {
            continue;
        };
        let slot = folded.entry(tail.to_string()).or_insert_with(|| short.clone());
        if local {
            *slot = short;
        }
    }

    let mut t = Targets::default();
    // Sorted by name, so "main" is seen before "master".
    for (tail, short) in folded {
        match tail.as_str() {
            "develop" => t.develop = Some(short),
            "main" => t.main = Some(short),
            "master" => {
                if t.main.is_none() {
                    t.main = Some(short);
                }
            }
            b if b == "release_ready" || b.starts_with("release_ready/") => {
                t.release_ready.push(short)
            }
            b if b == "release" || b.starts_with("release/") => t.release.push(short),
            _ => {}
        }
    }
    t
}

// ---------- worktrees ----------

struct RawWorktree {
    path: String,
    branch: Option<String>,
}

fn parse_worktrees(porcelain: &str) -> Vec<RawWorktree> {
    let mut out = Vec::new();
    let mut path: Option<String> = None;
    let mut branch: Option<String> = None;
    let flush = |path: &mut Option<String>, branch: &mut Option<String>, out: &mut Vec<RawWorktree>| {
        if let Some(p) = path.take() {
            out.push(RawWorktree {
                path: p,
                branch: branch.take(),
            });
        }
        *branch = None;
    };
    for line in porcelain.lines() {
        if let Some(p) = line.strip_prefix("worktree ") {
            flush(&mut path, &mut branch, &mut out);
            path = Some(p.to_string());
        } else if let Some(b) = line.strip_prefix("branch ") {
            branch = Some(b.strip_prefix("refs/heads/").unwrap_or(b).to_string());
        }
    }
    flush(&mut path, &mut branch, &mut out);
    out
}

/// True when the directory name contains the issue code (with or without the dash),
/// not immediately followed by another digit — so "fon698-develop-web" matches FON-698
/// while "fon6981" does not.
fn dir_matches_code(dir_name: &str, code: &str) -> bool {
    let d = dir_name.to_ascii_lowercase();
    let with_dash = code.to_ascii_lowercase();
    let without_dash = with_dash.replace('-', "");
    for needle in [with_dash.as_str(), without_dash.as_str()] {
        let mut from = 0;
        while let Some(i) = d[from..].find(needle) {
            let end = from + i + needle.len();
            let next_is_digit = d[end..]
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_digit());
            if !next_is_digit {
                return true;
            }
            from = end;
        }
    }
    false
}

async fn is_dirty(worktree_path: &str) -> bool {
    run_git(Path::new(worktree_path), &["status", "--porcelain"])
        .await
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false)
}

// ---------- plumbing ----------

async fn list_submodules(root: &Path) -> Vec<String> {
    if !root.join(".gitmodules").exists() {
        return vec![];
    }
    let out = run_git(
        root,
        &[
            "config",
            "--file",
            ".gitmodules",
            "--get-regexp",
            r"submodule\..*\.path",
        ],
    )
    .await
    .unwrap_or_default();
    out.lines()
        .filter_map(|l| l.split_once(' ').map(|(_, p)| p.trim().to_string()))
        .filter(|p| !p.is_empty())
        .collect()
}

/// Updates remote-tracking refs. Best-effort: failures (offline, missing credentials,
/// no remote) are swallowed so a scan still returns the local picture.
///
/// Prompts are disabled explicitly — without this, a repo whose credentials are missing
/// would block the child forever waiting on a terminal that a GUI app does not have.
async fn fetch_remote(dir: &Path) {
    let fut = tokio::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["fetch", "--prune", "--quiet", "--no-tags"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "")
        .env("SSH_ASKPASS", "")
        .env("GIT_SSH_COMMAND", "ssh -oBatchMode=yes")
        .output();
    let _ = tokio::time::timeout(FETCH_TIMEOUT, fut).await;
}

pub(crate) async fn run_git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = tokio::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .await
        .map_err(|e| format!("git {args:?}: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::extract_codes;

    fn codes(text: &str) -> Vec<String> {
        let mut v: Vec<String> = extract_codes(text, "FON").into_iter().collect();
        v.sort();
        v
    }

    #[test]
    fn picks_up_plain_and_merge_subjects() {
        assert_eq!(codes("FON-698 NICE 본인확인 연동"), vec!["FON-698"]);
        assert_eq!(
            codes("Merge branch 'feature/FON-683' into develop"),
            vec!["FON-683"]
        );
    }

    #[test]
    fn keeps_sub_issue_codes_whole() {
        assert_eq!(codes("FON-495-10 후속 작업"), vec!["FON-495-10"]);
    }

    #[test]
    fn does_not_confuse_longer_numbers_or_prefixes() {
        assert_eq!(codes("FON-6981 작업"), vec!["FON-6981"]);
        assert!(codes("XFON-1 refactor").is_empty());
        assert!(codes("FON- typo").is_empty());
    }

    #[test]
    fn is_case_insensitive_and_finds_every_mention() {
        assert_eq!(codes("fon-12 and FON-13"), vec!["FON-12", "FON-13"]);
    }

    fn git(dir: &std::path::Path, args: &[&str]) {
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

    /// A repo on `main` with `feature/IST-13-preview` carrying two commits.
    fn repo_with_feature() -> tempfile::TempDir {
        let guard = tempfile::tempdir().expect("temp dir");
        let root = guard.path();
        git(root, &["init", "-q", "-b", "main"]);
        std::fs::write(root.join("app.js"), "1\n").expect("write");
        git(root, &["add", "."]);
        git(root, &["commit", "-q", "-m", "chore: init"]);
        git(root, &["switch", "-q", "-c", "feature/IST-13-preview"]);
        for n in ["2", "3"] {
            std::fs::write(root.join("app.js"), format!("{n}\n")).expect("write");
            git(root, &["commit", "-qam", &format!("wip {n}")]);
        }
        git(root, &["switch", "-q", "main"]);
        guard
    }

    async fn only_branch(root: &std::path::Path) -> super::BranchStatus {
        let mut out = super::scan_at(root, "IST-13", false).await.expect("scan");
        assert_eq!(out.repos.len(), 1);
        out.repos.remove(0).branches.remove(0)
    }

    /// IST-18. A squash merge makes a new commit, so the branch is never an ancestor of main.
    #[tokio::test]
    async fn a_squash_merge_into_main_reads_as_merged() {
        let guard = repo_with_feature();
        let root = guard.path();
        git(root, &["merge", "-q", "--squash", "feature/IST-13-preview"]);
        git(root, &["commit", "-q", "-m", "feat: html attachment preview (IST-13)"]);

        let b = only_branch(root).await;
        assert_eq!(b.merged_main, Some(true));
        assert_eq!(b.merged_develop, None);
        // The two original commits are still "ahead" by ancestry; that is not unmerged work.
        assert_eq!(b.ahead, None);
    }

    #[tokio::test]
    async fn an_unmerged_branch_still_reads_as_unmerged() {
        let guard = repo_with_feature();
        let b = only_branch(guard.path()).await;
        assert_eq!(b.merged_main, Some(false));
        assert_eq!(b.ahead, Some(2));
    }

    /// A plain merge is still answered by ancestry, measured against develop.
    #[tokio::test]
    async fn a_merge_into_develop_reads_as_merged_develop() {
        let guard = repo_with_feature();
        let root = guard.path();
        git(root, &["switch", "-q", "-c", "develop"]);
        git(root, &["merge", "-q", "--no-ff", "-m", "Merge branch 'feature/IST-13-preview' into develop", "feature/IST-13-preview"]);
        git(root, &["switch", "-q", "main"]);

        let b = only_branch(root).await;
        assert_eq!(b.merged_develop, Some(true));
        assert_eq!(b.merged_main, Some(false));
        // Measured against develop, not main.
        assert_eq!(b.ahead, Some(0));
    }

    async fn stage_of(root: &std::path::Path, code: &str) -> super::Stage {
        stage_with(root, code, &[]).await
    }

    /// The stage under a `releaseBranches` list (IST-115-4).
    async fn stage_with(root: &std::path::Path, code: &str, release: &[&str]) -> super::Stage {
        let release: Vec<String> = release.iter().map(|s| s.to_string()).collect();
        super::stages_at(root, "IST", &[code.to_string()], &release)
            .await
            .remove(0)
            .stage
    }

    fn commit(root: &std::path::Path, msg: &str) {
        git(root, &["commit", "-q", "--allow-empty", "-m", msg]);
    }

    /// IST-84. Squash per issue onto main with no release/* branches: main is the release.
    #[tokio::test]
    async fn trunk_repo_reads_main_as_released() {
        let guard = tempfile::tempdir().expect("temp dir");
        let root = guard.path();
        git(root, &["init", "-q", "-b", "main"]);
        commit(root, "feat: shipped (IST-71)");
        git(root, &["switch", "-q", "-c", "develop"]);
        commit(root, "feat: in review (IST-90)");
        git(root, &["switch", "-q", "main"]);

        assert_eq!(stage_of(root, "IST-71").await, super::Stage::Released);
        assert_eq!(stage_of(root, "IST-90").await, super::Stage::Working);
    }

    /// git-flow repos keep judging by release/* — main is not a release there.
    #[tokio::test]
    async fn gitflow_repo_ignores_main_when_release_branches_exist() {
        let guard = tempfile::tempdir().expect("temp dir");
        let root = guard.path();
        git(root, &["init", "-q", "-b", "main"]);
        commit(root, "chore: init");
        git(root, &["switch", "-q", "-c", "release/1.0"]);
        commit(root, "feat: shipped (IST-5)");
        git(root, &["switch", "-q", "main"]);
        git(root, &["switch", "-q", "-c", "develop"]);
        commit(root, "feat: hotfix straight to main (IST-6)");
        git(root, &["switch", "-q", "main"]);
        git(root, &["merge", "-q", "--ff-only", "develop"]);

        assert_eq!(stage_of(root, "IST-5").await, super::Stage::Released);
        assert_eq!(stage_of(root, "IST-6").await, super::Stage::Working);
    }

    /// IST-115-4. Entries are trimmed, blanks dropped; `/*` is a prefix that takes the bare name too.
    #[test]
    fn release_branch_entries_parse_and_match() {
        use super::ReleaseBranch::{Exact, Prefix};
        let entries = [" main ", "", "release/*", "/*", "  "].map(String::from);
        assert_eq!(
            super::ReleaseBranch::parse_all(&entries),
            vec![Exact("main".into()), Prefix("release".into())]
        );

        let exact = Exact("main".into());
        assert!(exact.matches("main"));
        assert!(!exact.matches("main/hotfix"));
        assert!(!exact.matches("Main"));

        let prefix = Prefix("release".into());
        assert!(prefix.matches("release"));
        assert!(prefix.matches("release/1.2"));
        assert!(prefix.matches("release/eu/1.2"));
        assert!(!prefix.matches("releases"));
        assert!(!prefix.matches("release-1.2"));
    }

    /// A branch off `main`'s current tip, carrying one commit.
    fn branch_with(root: &std::path::Path, name: &str, msg: &str) {
        git(root, &["switch", "-q", "-c", name, "main"]);
        commit(root, msg);
        git(root, &["switch", "-q", "main"]);
    }

    /// main: IST-2 · production: IST-1 · production-eu: IST-4 · develop: IST-2, IST-3. No
    /// release/*, so by default main is the release.
    fn repo_with_production() -> tempfile::TempDir {
        let guard = tempfile::tempdir().expect("temp dir");
        let root = guard.path();
        git(root, &["init", "-q", "-b", "main"]);
        commit(root, "chore: init");
        branch_with(root, "production", "feat: deployed (IST-1)");
        branch_with(root, "production-eu", "feat: a sibling name (IST-4)");
        commit(root, "feat: on main (IST-2)");
        git(root, &["switch", "-q", "-c", "develop"]);
        commit(root, "feat: in review (IST-3)");
        git(root, &["switch", "-q", "main"]);
        guard
    }

    /// IST-115-4. Named branches are the release, exactly — main stops counting unless named.
    #[tokio::test]
    async fn named_release_branches_replace_the_default_rule() {
        let guard = repo_with_production();
        let root = guard.path();
        use super::Stage;

        // Today's rule: no release/*, so main.
        assert_eq!(stage_of(root, "IST-2").await, Stage::Released);
        assert_eq!(stage_of(root, "IST-1").await, Stage::None);

        let production = ["production"];
        assert_eq!(
            stage_with(root, "IST-1", &production).await,
            Stage::Released
        );
        assert_eq!(
            stage_with(root, "IST-2", &production).await,
            Stage::Working,
            "main no longer ships"
        );
        assert_eq!(stage_with(root, "IST-3", &production).await, Stage::Working);
        assert_eq!(
            stage_with(root, "IST-4", &production).await,
            Stage::None,
            "an exact name only"
        );

        let both = ["main", "production"];
        assert_eq!(stage_with(root, "IST-1", &both).await, Stage::Released);
        assert_eq!(stage_with(root, "IST-2", &both).await, Stage::Released);
    }

    /// IST-115-4. A `/*` entry takes its family on local and remote refs alike, and the default
    /// `release/*` family stops counting when it is not named.
    #[tokio::test]
    async fn a_prefix_entry_matches_its_family_on_local_and_remote_refs() {
        let guard = tempfile::tempdir().expect("temp dir");
        let root = guard.path();
        git(root, &["init", "-q", "-b", "main"]);
        commit(root, "chore: init");
        branch_with(root, "deploy/2026-11", "feat: local nested (IST-8)");
        branch_with(root, "deployment", "feat: a sibling name (IST-9)");
        branch_with(root, "release/1.0", "feat: default family (IST-10)");
        // Remote-only, as a release branch often is on a working machine: the bare name.
        branch_with(root, "tmp", "feat: remote bare (IST-7)");
        git(root, &["update-ref", "refs/remotes/origin/deploy", "tmp"]);
        git(root, &["branch", "-q", "-D", "tmp"]);
        use super::Stage;

        let deploy = ["deploy/*"];
        assert_eq!(stage_with(root, "IST-7", &deploy).await, Stage::Released);
        assert_eq!(stage_with(root, "IST-8", &deploy).await, Stage::Released);
        assert_eq!(stage_with(root, "IST-9", &deploy).await, Stage::None);
        assert_eq!(stage_with(root, "IST-10", &deploy).await, Stage::None);

        // Without the list, release/* is the release as before.
        assert_eq!(stage_of(root, "IST-10").await, Stage::Released);
        assert_eq!(stage_of(root, "IST-8").await, Stage::None);
    }

    /// IST-115-4. Blank entries are ignored; a list with nothing left in it is today's rule.
    #[tokio::test]
    async fn blank_entries_are_ignored_and_an_empty_list_is_the_default() {
        let guard = repo_with_production();
        let root = guard.path();
        use super::Stage;

        for empty in [&[][..], &["", "  "][..], &["/*"][..]] {
            assert_eq!(
                stage_with(root, "IST-2", empty).await,
                Stage::Released,
                "{empty:?}"
            );
            assert_eq!(
                stage_with(root, "IST-1", empty).await,
                Stage::None,
                "{empty:?}"
            );
        }
        let padded = ["", "  production  "];
        assert_eq!(stage_with(root, "IST-1", &padded).await, Stage::Released);
        assert_eq!(stage_with(root, "IST-2", &padded).await, Stage::Working);
    }
}
