// Ported from desktop/src-tauri/src/config.rs @ 1b877a8
//
// Rewritten rather than copied, as `docs/relay-port-inventory.md` §3 calls for: the original is a
// wrapper around `tauri::Manager::path()` and takes an `AppHandle` eighteen times. Everything that
// was a path *function* there is a [`RuntimeContext`] method here (`app_file`, `deployment_file`),
// so what is left in this file is what the trait deliberately does not answer: the directories that
// hang off a file the trait does name (`session_dir`).
//
// The other thing the inventory lists for this file — `restrict` (chmod 0600 / `icacls`) — lives
// in `runtime/vault.rs` instead, next to the credential store it protects the files of. One copy,
// wherever it sits, is the point.
//
// D8: every path below that belongs to a server takes a `deployment_id`. The desktop app put
// `sessions/` straight under the config directory, so one server's logout would have
// deleted another's transcripts.

use std::path::{Path, PathBuf};

use super::context::{DeploymentFile, RuntimeContext};

/// Creates a directory if it is not already there.
pub fn ensure_dir(dir: &Path) -> Result<(), String> {
    if !dir.exists() {
        crate::storage::create_private_dir(dir).map_err(|e| format!("create_dir_all {dir:?}: {e}"))?;
    }
    Ok(())
}

/// The directory every file of one deployment server lives under.
///
/// Derived from a file the trait does name rather than added to the trait: `RuntimeContext` hands
/// out *files*, on purpose — the enum is what lets RLY-1-2's SQLite take these over without the
/// call sites moving (`deployment_file` becomes `WHERE deployment_id = ?`). A directory accessor
/// would be one more thing to keep in step. `DeploymentFile::Projects` sits directly in the
/// server's directory, so its parent is that directory.
fn deployment_dir(ctx: &dyn RuntimeContext, deployment_id: &str) -> PathBuf {
    ctx.deployment_file(deployment_id, DeploymentFile::Projects)
        .parent()
        .map(Path::to_path_buf)
        // Unreachable: `deployment_file_path` always joins a file name onto a directory.
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Directory holding the raw NDJSON transcript of one resident session.
///
/// `<data>/deployments/<server>/sessions/<sessionId>/`. Under the server, not beside it: the
/// transcript is a conversation record, which D8 lists as per-server, and mixing them would make
/// "log out of this server" either delete another server's history or leave this one's behind.
pub fn session_dir(
    ctx: &dyn RuntimeContext,
    deployment_id: &str,
    session_id: &str,
) -> Result<PathBuf, String> {
    let index = ctx.deployment_file(deployment_id, DeploymentFile::SessionsIndex);
    let sessions = index
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| deployment_dir(ctx, deployment_id).join("sessions"));
    // The id is generated here (a v4 UUID) and never taken from a caller, but it ends up in a
    // path, so it is checked rather than trusted — a `..` would climb out of the server's tree.
    if !is_safe_component(session_id) {
        return Err(format!("잘못된 세션 id 입니다: {session_id}"));
    }
    let dir = sessions.join(session_id);
    ensure_dir(&dir)?;
    Ok(dir)
}

/// Whether a string may be used as one path component.
///
/// Both ids this guards are UUIDs this process generated, so the check never fires in practice.
/// It is here because the alternative — trusting that it stays that way — is what turns one
/// future call site that forwards a caller's id into a path traversal out of the server's tree.
/// `attachments::put` also runs the page's attachment and conversation ids through it.
pub(crate) fn is_safe_component(raw: &str) -> bool {
    !raw.is_empty()
        && raw != "."
        && raw != ".."
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::test_ctx::InMemoryRuntimeContext;

    const A: &str = "https://issue.example-a.test";
    const B: &str = "http://localhost:5173";

    #[test]
    fn each_server_gets_its_own_session_tree() {
        let ctx = InMemoryRuntimeContext::new();

        let a = session_dir(&ctx, A, "11111111-1111-4111-8111-111111111111").unwrap();
        let b = session_dir(&ctx, B, "11111111-1111-4111-8111-111111111111").unwrap();
        assert_ne!(a, b, "the same session id on two servers is two directories");
        assert!(a.is_dir() && b.is_dir());
    }

    #[test]
    fn an_id_that_is_not_one_path_component_is_refused() {
        let ctx = InMemoryRuntimeContext::new();
        for bad in ["..", ".", "", "a/b", "a\\b", "../../etc", "x:y"] {
            assert!(session_dir(&ctx, A, bad).is_err(), "{bad:?} accepted");
        }
    }
}
