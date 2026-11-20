// Ported from desktop/src-tauri/src/vault.rs @ 1b877a8
//
// Kept, not dropped — but almost nothing of the original body survives, and what it is *for*
// changed. The desktop file was a `keyring::Entry` wrapper whose `put` reported `false` so the
// caller could write the secret into an owner-only file instead. RLY-1-2 moved the keyring
// wrapper into `storage::secrets` (new service name, D8-scoped accounts), and design §7.2 forbids
// the fallback, so this module is now two much smaller things:
//
//   1. A thin adapter over [`RuntimeContext::secrets`] that turns `SecretError` into
//      [`VaultError::SecretStoreUnavailable`] — the refusal that replaces the plaintext branch.
//      `logins.rs` and `mcp.rs` go through it so the six former fallback sites all read the same.
//   2. `restrict`, copied verbatim from `config::restrict`. Files stop holding secrets, but two
//      still do: the `--mcp-config` file and the generated `codex` config carry a bearer token
//      into a child process, and both are written by `mcp.rs`.
//
// `restrict` belongs to `config.rs` upstream, which RLY-1-4 owns; when `runtime::config` lands it
// should be moved there and this copy deleted.
// TODO(RLY-2-7): fold `restrict` into `runtime::config` once that module exists.

#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::Path;

use crate::storage::secrets::{SecretError, SecretScope};

use super::context::RuntimeContext;

/// The protected store could not answer. There is no second-best outcome: every caller reports
/// this rather than writing the secret somewhere a backup would pick it up.
#[derive(Debug)]
pub struct VaultError {
    pub account: String,
    pub reason: String,
}

impl VaultError {
    pub fn message(&self) -> String {
        format!(
            "보호 저장소를 사용할 수 없어 자격 증명을 처리하지 못했습니다 ({}): {}",
            self.account, self.reason
        )
    }
}

impl std::fmt::Display for VaultError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message())
    }
}

impl std::error::Error for VaultError {}

impl From<SecretError> for VaultError {
    fn from(e: SecretError) -> Self {
        VaultError {
            account: e.account,
            reason: e.reason,
        }
    }
}

impl From<VaultError> for String {
    fn from(e: VaultError) -> String {
        e.message()
    }
}

/// Put a secret away. Unlike the desktop original this returns an error rather than `false`:
/// there is no "the caller writes it to disk instead" branch left to signal.
pub fn put(
    ctx: &dyn RuntimeContext,
    scope: SecretScope<'_>,
    name: &str,
    secret: &str,
) -> Result<(), VaultError> {
    ctx.secrets().put(scope, name, secret).map_err(VaultError::from)
}

/// The secret, if the store has it. `Ok(None)` is "no such entry" — a normal first-run answer —
/// and `Err` is "the store itself could not be reached", which the caller must not treat as absence.
pub fn get(
    ctx: &dyn RuntimeContext,
    scope: SecretScope<'_>,
    name: &str,
) -> Result<Option<String>, VaultError> {
    ctx.secrets().get(scope, name).map_err(VaultError::from)
}

/// Forget it. A key that was never stored is not an error — the caller is making sure.
pub fn delete(
    ctx: &dyn RuntimeContext,
    scope: SecretScope<'_>,
    name: &str,
) -> Result<(), VaultError> {
    ctx.secrets().delete(scope, name).map_err(VaultError::from)
}

/// Owner-only. Copied from `config::restrict` unchanged.
#[cfg(unix)]
pub async fn restrict(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = tokio::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).await;
}

/// Windows has no mode bits; the equivalent is an explicit ACL.
///
/// This was a no-op, which meant every credential file on Windows carried whatever the profile
/// directory happened to grant — inherited entries included. `icacls` ships with the OS and does
/// exactly the two things needed: stop inheriting, then grant the current user alone.
///
/// A failure is reported rather than swallowed. Silently not protecting a file is how this went
/// unnoticed in the first place.
#[cfg(windows)]
pub async fn restrict(path: &Path) {
    let Ok(user) = std::env::var("USERNAME") else {
        eprintln!("USERNAME 을 읽을 수 없어 {path:?} 의 권한을 좁히지 못했습니다");
        return;
    };
    // Domain-qualified where there is a domain. A bare name on a domain-joined machine can match
    // a directory account instead of the local one, or fail to resolve at all.
    let account = match std::env::var("USERDOMAIN") {
        Ok(domain) if !domain.trim().is_empty() => format!("{domain}\\{user}"),
        _ => user,
    };
    let mut cmd = tokio::process::Command::new("icacls");
    cmd.arg(path)
        .arg("/inheritance:r")
        .arg("/grant:r")
        .arg(format!("{account}:F"))
        .creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    match cmd.output().await {
        Ok(out) if out.status.success() => {}
        Ok(out) => eprintln!(
            "{path:?} 권한 설정 실패: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ),
        Err(e) => eprintln!("{path:?} 권한 설정 실패: {e}"),
    }
}

#[cfg(not(any(unix, windows)))]
pub async fn restrict(_path: &Path) {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::test_ctx::InMemoryRuntimeContext;

    /// The desktop `vault` keyed every secret `{kind}:{key}` under one flat service. D8 splits
    /// that by deployment, and the split has to actually hold: server B asking for server A's
    /// entry must miss, not fall through to a shared one.
    #[test]
    fn a_deployment_scoped_secret_is_invisible_to_another_deployment() {
        let ctx = InMemoryRuntimeContext::new();
        put(&ctx, SecretScope::Deployment("https://a.test"), "t", "s3cret").expect("put");

        assert_eq!(
            get(&ctx, SecretScope::Deployment("https://a.test"), "t").expect("get"),
            Some("s3cret".to_string())
        );
        assert_eq!(
            get(&ctx, SecretScope::Deployment("https://b.test"), "t").expect("get"),
            None
        );
        assert_eq!(get(&ctx, SecretScope::App, "t").expect("get"), None);
    }

    #[test]
    fn deleting_an_entry_that_was_never_there_is_allowed() {
        let ctx = InMemoryRuntimeContext::new();
        delete(&ctx, SecretScope::Deployment("https://a.test"), "missing").expect("delete");
    }
}
