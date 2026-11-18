//! Secrets as sealed rows of `agent.sqlite3` (plan P4 §5.5).
//!
//! Every secret this app keeps that is not needed to open the database — runner API keys, CLI
//! environment credentials, window-login tokens — is one row of the `secrets` table, sealed under
//! the storage key with `(scope, name)` in the associated data. A row copied to another name or
//! another scope no longer opens. The keychain item keeps only the three fixed-size entries the
//! app needs before it can open this file (`secrets::BootstrapName`).
//!
//! `scope` is the scope part of the account name `SecretScope::account` builds: `app`, or
//! `deployment/<origin>`.

use rusqlite::OptionalExtension;

use super::secrets::{SecretError, SecretScope};
use super::Storage;

const TABLE: &str = "secrets";
const COLUMN: &str = "value_blob";

/// The `scope` column for a [`SecretScope`].
pub fn scope_key(scope: SecretScope<'_>) -> String {
    match scope {
        SecretScope::App => "app".to_string(),
        SecretScope::Deployment(id) => format!("deployment/{id}"),
    }
}

/// Splits a keychain account name (`app/<name>`, `deployment/<origin>/<name>`) back into
/// `(scope column, name)`. An origin contains `://` but no path, so the name starts at the first
/// `/` after it.
pub fn split_account(account: &str) -> Option<(String, String)> {
    if let Some(name) = account.strip_prefix("app/") {
        return (!name.is_empty()).then(|| ("app".to_string(), name.to_string()));
    }
    let rest = account.strip_prefix("deployment/")?;
    let after_scheme = rest.find("://").map(|i| i + 3).unwrap_or(0);
    let cut = after_scheme + rest[after_scheme..].find('/')?;
    let (origin, name) = (&rest[..cut], &rest[cut + 1..]);
    (!origin.is_empty() && !name.is_empty())
        .then(|| (format!("deployment/{origin}"), name.to_string()))
}

fn failed(scope: &str, name: &str, reason: impl std::fmt::Display) -> SecretError {
    SecretError {
        account: format!("{scope}/{name}"),
        reason: reason.to_string(),
    }
}

pub fn get(storage: &Storage, scope: &str, name: &str) -> Result<Option<String>, SecretError> {
    let blob: Option<Vec<u8>> = storage
        .conn()
        .query_row(
            "SELECT value_blob FROM secrets WHERE scope = ?1 AND name = ?2",
            rusqlite::params![scope, name],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| failed(scope, name, e))?;
    let Some(blob) = blob else { return Ok(None) };
    let plain = storage
        .decrypt_blob(TABLE, COLUMN, &[scope, name], &blob)
        .map_err(|e| failed(scope, name, e))?;
    String::from_utf8(plain)
        .map(Some)
        .map_err(|_| failed(scope, name, "sealed secret is not text"))
}

pub fn put(storage: &Storage, scope: &str, name: &str, value: &str) -> Result<(), SecretError> {
    let blob = storage
        .encrypt_blob(TABLE, COLUMN, &[scope, name], value.as_bytes())
        .map_err(|e| failed(scope, name, e))?;
    storage
        .conn()
        .execute(
            "INSERT INTO secrets (scope, name, value_blob, updated_at)
             VALUES (?1, ?2, ?3, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
             ON CONFLICT (scope, name) DO UPDATE
                 SET value_blob = excluded.value_blob, updated_at = excluded.updated_at",
            rusqlite::params![scope, name, blob],
        )
        .map_err(|e| failed(scope, name, e))?;
    Ok(())
}

pub fn delete(storage: &Storage, scope: &str, name: &str) -> Result<(), SecretError> {
    storage
        .conn()
        .execute(
            "DELETE FROM secrets WHERE scope = ?1 AND name = ?2",
            rusqlite::params![scope, name],
        )
        .map_err(|e| failed(scope, name, e))?;
    Ok(())
}

pub fn exists(storage: &Storage, scope: &str, name: &str) -> Result<bool, SecretError> {
    storage
        .conn()
        .query_row(
            "SELECT 1 FROM secrets WHERE scope = ?1 AND name = ?2",
            rusqlite::params![scope, name],
            |_| Ok(()),
        )
        .optional()
        .map(|found| found.is_some())
        .map_err(|e| failed(scope, name, e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_names_split_back_into_scope_and_name() {
        assert_eq!(split_account("app/runner/r1/apiKey"), Some(("app".into(), "runner/r1/apiKey".into())));
        assert_eq!(
            split_account("deployment/https://a.test:8443/login-token/u1"),
            Some(("deployment/https://a.test:8443".into(), "login-token/u1".into()))
        );
        assert_eq!(
            split_account("deployment/app://bundled/window-login/x"),
            Some(("deployment/app://bundled".into(), "window-login/x".into()))
        );
        for bad in ["app/", "deployment/https://a.test", "deployment/", "other/x", "vault"] {
            assert_eq!(split_account(bad), None, "{bad}");
        }
        for scope in [SecretScope::App, SecretScope::Deployment("https://a.test")] {
            let (s, n) = split_account(&scope.account("x/y")).unwrap();
            assert_eq!((s.as_str(), n.as_str()), (scope_key(scope).as_str(), "x/y"));
        }
    }
}
