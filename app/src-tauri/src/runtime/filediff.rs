// Ported from desktop/src-tauri/src/filediff.rs @ 1b877a8
//
// Argument swap only (inventory §1). The propose-vs-apply distinction is the point of this module
// and is untouched: `propose_file_change` reads and diffs, and there is still no apply path here.
// `resolve_within`'s traversal check runs before the filesystem is touched, exactly as before.
// AIW-5-6 — propose a file change without making it.
//
// The "제안" row of docs/desktop-ipc-surface.md, which was empty until now. An agent that can only
// propose is reviewable in a way one that writes and reports afterwards is not: the user sees the
// exact bytes before anything on disk moves, and declining costs nothing.
//
// Applying a proposal is deliberately absent from this module. Writing files is a bigger decision
// than creating a branch, and the diff is useful on its own — the user can apply it themselves,
// or a later ticket can add an apply path with its own approval.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::context::RuntimeContext;
use super::sandbox;

/// Refuse to diff anything enormous. A proposal nobody can read is not a proposal, and the whole
/// contents cross the IPC boundary.
const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct FileProposal {
    pub path: String,
    /// Absolute, canonical. What an apply step would write to.
    pub resolved_path: String,
    pub exists: bool,
    /// Unified diff, or empty when the proposed content matches what is already there.
    pub diff: String,
    pub added_lines: usize,
    pub removed_lines: usize,
    /// True when the file is new — there is nothing to compare against.
    pub is_new: bool,
}

/// A relative path joined onto an allowed root, refusing traversal before any syscall.
///
/// `pub` since RLY-3-3: the `workspace.git-*` routes take a `path` off the wire and need exactly
/// this check — absolute refused, `..` refused, and the anchor canonicalized back inside the root
/// so a symlink cannot walk out. Writing a second one there would be two checks to keep in step,
/// and the weaker of the two would be the one that mattered.
pub fn resolve_within(app_root: &Path, relative: &str) -> Result<PathBuf, String> {
    // Reject absolute paths and traversal before touching the filesystem: `../../etc/passwd`
    // inside an allowed root is still outside it.
    let candidate = Path::new(relative);
    if candidate.is_absolute() {
        return Err(format!("상대 경로만 허용합니다: {relative}"));
    }
    if candidate.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
        return Err(format!("'..' 를 포함할 수 없습니다: {relative}"));
    }

    let joined = app_root.join(candidate);

    // The file may not exist yet, so its parent is what has to resolve inside the root.
    let anchor = if joined.exists() { joined.clone() } else {
        joined.parent().map(|p| p.to_path_buf()).unwrap_or_else(|| app_root.to_path_buf())
    };
    let canonical_anchor = anchor
        .canonicalize()
        .map_err(|_| format!("경로를 찾을 수 없습니다: {relative}"))?;
    if !canonical_anchor.starts_with(app_root) {
        return Err(format!("프로젝트 밖을 가리킵니다: {relative}"));
    }
    Ok(joined)
}

/// [`resolve_within`] as a yes/no, for a caller that answers with a rejection code (RLY-3-4).
///
/// Everything it refuses — an absolute path, a `..`, a symlink that leaves the root, a parent that
/// does not resolve — is one answer to the browser: the path is not inside this workspace, fix the
/// path. `propose_file_change` runs the same resolve again and is the one that touches the disk.
pub fn ensure_within(app_root: &Path, relative: &str) -> Result<(), String> {
    resolve_within(app_root, relative).map(|_| ())
}

/// Minimal unified diff. A line-level LCS would produce tighter output; this produces correct
/// output, which is what a reviewer needs, without adding a dependency for the difference.
fn unified_diff(old: &str, new: &str, path: &str) -> (String, usize, usize) {
    let old_lines: Vec<&str> = old.lines().collect();
    let new_lines: Vec<&str> = new.lines().collect();

    // Common prefix and suffix, so an edit in the middle of a large file does not render the
    // whole file as changed.
    let mut head = 0;
    while head < old_lines.len() && head < new_lines.len() && old_lines[head] == new_lines[head] {
        head += 1;
    }
    let mut tail = 0;
    while tail < old_lines.len() - head
        && tail < new_lines.len() - head
        && old_lines[old_lines.len() - 1 - tail] == new_lines[new_lines.len() - 1 - tail]
    {
        tail += 1;
    }

    let removed = &old_lines[head..old_lines.len() - tail];
    let added = &new_lines[head..new_lines.len() - tail];
    if removed.is_empty() && added.is_empty() {
        return (String::new(), 0, 0);
    }

    let mut out = String::new();
    out.push_str(&format!("--- a/{path}\n+++ b/{path}\n"));
    out.push_str(&format!(
        "@@ -{},{} +{},{} @@\n",
        head + 1,
        removed.len(),
        head + 1,
        added.len()
    ));
    for l in removed {
        out.push_str(&format!("-{l}\n"));
    }
    for l in added {
        out.push_str(&format!("+{l}\n"));
    }
    (out, added.len(), removed.len())
}

/// Compare proposed content against what is on disk. Writes nothing.
pub async fn propose_file_change(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    cwd: &str,
    relative_path: &str,
    content: &str,
) -> Result<FileProposal, String> {
    let root = sandbox::ensure_allowed_cwd(ctx, deployment_id, cwd).await?;
    let target = resolve_within(&root, relative_path)?;

    let exists = target.exists();
    if exists {
        let meta = tokio::fs::metadata(&target)
            .await
            .map_err(|e| format!("파일 정보를 읽을 수 없습니다: {e}"))?;
        if meta.len() > MAX_FILE_BYTES {
            return Err(format!(
                "파일이 너무 큽니다({} bytes). 이 화면에서 검토할 수 있는 크기를 넘습니다.",
                meta.len()
            ));
        }
    }

    let old = if exists {
        tokio::fs::read_to_string(&target)
            .await
            .map_err(|_| format!("텍스트 파일이 아니거나 읽을 수 없습니다: {relative_path}"))?
    } else {
        String::new()
    };

    let (diff, added, removed) = unified_diff(&old, content, relative_path);

    Ok(FileProposal {
        path: relative_path.to_string(),
        resolved_path: target.display().to_string(),
        exists,
        diff,
        added_lines: added,
        removed_lines: removed,
        is_new: !exists,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identical_content_produces_no_diff() {
        let (d, a, r) = unified_diff("a\nb\n", "a\nb\n", "x.txt");
        assert!(d.is_empty());
        assert_eq!((a, r), (0, 0));
    }

    #[test]
    fn an_edit_in_the_middle_does_not_rewrite_the_whole_file() {
        // The property that makes a diff reviewable: unchanged context stays out of it.
        let old = "1\n2\n3\n4\n5\n";
        let new = "1\n2\nX\n4\n5\n";
        let (d, a, r) = unified_diff(old, new, "x.txt");
        assert_eq!((a, r), (1, 1));
        assert!(d.contains("-3"));
        assert!(d.contains("+X"));
        assert!(!d.contains("-1"), "unchanged lines must not appear as removals");
        assert!(!d.contains("+5"), "unchanged lines must not appear as additions");
    }

    #[test]
    fn a_new_file_is_all_additions() {
        let (d, a, r) = unified_diff("", "hello\nworld\n", "new.txt");
        assert_eq!((a, r), (2, 0));
        assert!(d.contains("+hello"));
    }

    #[test]
    fn traversal_is_refused_before_touching_the_disk() {
        let root = PathBuf::from("/tmp");
        assert!(resolve_within(&root, "../etc/passwd").is_err());
        assert!(resolve_within(&root, "a/../../etc/passwd").is_err());
        assert!(resolve_within(&root, "/etc/passwd").is_err());
    }
}
