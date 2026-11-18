// Ported from desktop/src-tauri/src/gitwrite.rs @ 1b877a8
//
// Argument swap only (inventory §1). `valid_branch_name` and the deliberate absence of everything
// past `git branch` — no commit, no push, no checkout — are unchanged; that boundary is the whole
// reason this is a separate module from the read-only `gitstatus`.
// AIW-5-7 — the one git operation the agent may perform.
//
// Deliberately a separate module from gitstatus.rs, which stays read-only. That file's header
// promises it never mutates the repository, and a single write function added there would make
// the promise false for every reader who trusts the header instead of re-reading the file.
//
// Creating a branch is the safe end of git: it adds a ref and touches no file, no history, and
// no remote. Everything past that point — commit, push, checkout over uncommitted work — can lose
// something and is not here.

use std::path::Path;

use serde::{Deserialize, Serialize};

use super::context::RuntimeContext;
use super::sandbox;

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct BranchResult {
    pub branch: String,
    pub base: String,
    pub cwd: String,
    pub already_existed: bool,
}

/// Refuse anything git would interpret or that would create a ref elsewhere in the tree.
///
/// git's own `check-ref-format` is stricter than this, but running it means spawning a process to
/// answer a question a few character classes settle. The failure being prevented is a name like
/// `--upload-pack=...`, which is an argument rather than a branch.
fn valid_branch_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("브랜치 이름이 비었습니다".to_string());
    }
    if name.starts_with('-') {
        return Err(format!("브랜치 이름은 '-' 로 시작할 수 없습니다: {name}"));
    }
    if name.starts_with('/') || name.ends_with('/') || name.contains("//") {
        return Err(format!("브랜치 이름의 '/' 위치가 잘못되었습니다: {name}"));
    }
    if name.ends_with(".lock") || name.ends_with('.') {
        return Err(format!("브랜치 이름이 '.lock' 또는 '.' 으로 끝날 수 없습니다: {name}"));
    }
    if name.contains("..") || name.contains("@{") {
        return Err(format!("브랜치 이름에 '..' 또는 '@{{' 를 쓸 수 없습니다: {name}"));
    }
    let bad = |c: char| {
        c.is_control()
            || c.is_whitespace()
            || matches!(c, '~' | '^' | ':' | '?' | '*' | '[' | '\\' | '\'' | '"' | ';' | '|' | '&' | '$' | '`')
    };
    if let Some(c) = name.chars().find(|c| bad(*c)) {
        return Err(format!("브랜치 이름에 쓸 수 없는 문자가 있습니다: '{c}'"));
    }
    Ok(())
}

/// [`valid_branch_name`] for a caller outside this module (RLY-3-4).
///
/// The protocol answers `branch_name_invalid` and has to decide that before `create_branch` runs
/// a `git` at all; `create_branch` still checks for itself, so this is an early read of the same
/// rule rather than a second one.
pub fn ensure_valid_branch_name(name: &str) -> Result<(), String> {
    valid_branch_name(name)
}

async fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = tokio::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .await
        .map_err(|e| format!("git {args:?}: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git {args:?} 실패: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

async fn branch_exists(dir: &Path, name: &str) -> bool {
    git(dir, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{name}")])
        .await
        .is_ok()
}

/// Create a branch. Does not check it out — the user's working tree is left exactly as it was,
/// so this cannot disturb uncommitted work no matter when it runs.
pub async fn create_branch(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    cwd: &str,
    name: &str,
    base: Option<&str>,
) -> Result<BranchResult, String> {
    let dir = sandbox::ensure_allowed_cwd(ctx, deployment_id, cwd).await?;
    valid_branch_name(name)?;
    if let Some(b) = base {
        valid_branch_name(b)?;
    }

    // Existing branch is reported rather than treated as an error: the agent retrying after a
    // dropped response should not turn a success into a failure.
    if branch_exists(&dir, name).await {
        return Ok(BranchResult {
            branch: name.to_string(),
            base: base.unwrap_or("HEAD").to_string(),
            cwd: dir.display().to_string(),
            already_existed: true,
        });
    }

    let base_ref = base.unwrap_or("HEAD");
    // `branch`, not `checkout -b`: creating a ref cannot lose work, switching to it can.
    git(&dir, &["branch", "--", name, base_ref]).await?;

    Ok(BranchResult {
        branch: name.to_string(),
        base: base_ref.to_string(),
        cwd: dir.display().to_string(),
        already_existed: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_option_shaped_name_is_refused() {
        // The one that matters: git would read this as a flag, not a branch.
        assert!(valid_branch_name("--upload-pack=/bin/sh").is_err());
        assert!(valid_branch_name("-f").is_err());
    }

    #[test]
    fn shell_and_ref_metacharacters_are_refused() {
        for bad in ["a b", "a;rm -rf /", "a|b", "a$(x)", "a`x`", "a~1", "a^", "a:b", "a?", "a*", "a[b"] {
            assert!(valid_branch_name(bad).is_err(), "{bad} should be refused");
        }
    }

    #[test]
    fn git_ref_rules_are_enforced() {
        assert!(valid_branch_name("").is_err());
        assert!(valid_branch_name("/x").is_err());
        assert!(valid_branch_name("x/").is_err());
        assert!(valid_branch_name("a//b").is_err());
        assert!(valid_branch_name("a..b").is_err());
        assert!(valid_branch_name("a@{0}").is_err());
        assert!(valid_branch_name("a.lock").is_err());
    }

    #[test]
    fn ordinary_branch_names_pass() {
        for ok in ["feat/FON-123-login", "fix-42", "release/1.2.3", "작업/한글-브랜치"] {
            assert!(valid_branch_name(ok).is_ok(), "{ok} should be allowed");
        }
    }
}
