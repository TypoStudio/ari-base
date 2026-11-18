//! The OS credential store, and the only place a secret of this app is allowed to rest.
//!
//! The keychain service name is `issue-tracker-desktop` (IST-86 §2). It is deliberately neither the
//! old desktop shell's `Simple Issue Tracker Desktop` — this app shares that app's bundle identifier
//! but must not read its credentials — nor the relay app's `simple-issue-tracker-relay` (`relay/`).
//!
//! Decision D8 splits the account name, because one app talks to several deployment servers at
//! once. `app/<name>` is the machine's own business (the storage key, the device identity key, the
//! install id, later the runner secrets — "러너 비밀 값은 어느 서버에도 보내지 않는다"), while
//! `deployment/<deploymentId>/<name>` belongs to one server and goes away with it.
//!
//! Both halves live in **one** keychain item, `app/vault` — a JSON object keyed by those account
//! names, read once per process. macOS asks for permission per item, and an ad-hoc signed build
//! counts as a new program after every update, so one item per secret meant one password prompt per
//! secret on every launch after an update. Items written by builds before the vault are moved into
//! it the first time they are read.
//!
//! There is no plaintext path here. Where `desktop/src-tauri/src/vault.rs` reports `false` and lets
//! the caller write the secret into an owner-only file, this store returns an error and the caller
//! refuses (design §7.2: "보호된 키 저장소를 사용할 수 없으면 평문 비밀 저장으로 대체하지 않고
//! 해당 기능을 중단한다").

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

/// Keychain service name for this app (IST-86 §2).
pub const KEYCHAIN_SERVICE: &str = env!("BRAND_KEYCHAIN_SERVICE");

/// The 32-byte key every `*_blob` column is encrypted with. Created on first run.
pub const NAME_STORAGE_KEY: &str = "storage-key";

/// An opaque per-install id. See `device::device_install_id`.
pub const NAME_INSTALL_ID: &str = "install-id";

/// Prefix of an account's tracker credential on one deployment server: the entry is
/// `login-token/<accountUserId>`, always under `SecretScope::Deployment`, read back by
/// `RuntimeContext::account_token` (IST-75). The bare `login-token` name was a "newest login"
/// mirror before several accounts could be connected at once; nothing writes it any more, and a
/// sign-out still deletes a leftover one.
pub const NAME_LOGIN_TOKEN: &str = "login-token";

/// Reserved name for the long-term device identity key pair (one per app, registered separately
/// with each deployment server — design §2.1). **Not created here**: RLY-2-1 owns key generation
/// and the key format, and a key written by this ticket would have to be thrown away. The name is
/// spelled out now so the `app/` account layout is decided in one place.
pub const NAME_DEVICE_IDENTITY: &str = "device-identity";

/// The long-term P-256 **ECDH** key record keys are wrapped with (RLY-4-4, `crypto/records.rs`).
///
/// A second app-wide key rather than a reuse of `device-identity`: that one is ECDSA, and the same
/// scalar must not serve a signature scheme and a key-agreement scheme. `App` scope for the same
/// reason the identity key is app-wide — a record key wrapped for a browser is wrapped by this
/// machine, and each deployment sees the public half in the envelopes it relays.
pub const NAME_RECORD_AGREEMENT: &str = "record-agreement";

/// The single keychain item every other secret is kept in (`SecretScope::App`). See the module doc.
pub const NAME_VAULT: &str = "vault";

/// Which half of D8 a secret belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecretScope<'a> {
    /// Shared by the whole app; independent of any server.
    App,
    /// Belongs to one deployment server, identified by its canonical origin.
    Deployment(&'a str),
}

impl SecretScope<'_> {
    /// The keychain account name. The scope prefix is part of the name rather than a separate
    /// field because a keychain entry has only (service, account) to be found by.
    pub fn account(&self, name: &str) -> String {
        match self {
            SecretScope::App => format!("app/{name}"),
            SecretScope::Deployment(id) => format!("deployment/{id}/{name}"),
        }
    }
}

/// The credential store refused. There is no second-best outcome: every caller turns this into a
/// refusal, never into a plaintext write.
#[derive(Debug)]
pub struct SecretError {
    pub account: String,
    pub reason: String,
}

impl std::fmt::Display for SecretError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "protected store unavailable for {}: {}",
            self.account, self.reason
        )
    }
}

impl std::error::Error for SecretError {}

pub trait SecretStore: Send + Sync {
    /// `Ok(None)` means "no such entry", which is a normal first-run answer. `Err` means the store
    /// itself could not be reached — a locked keychain, a denied prompt, a platform without one.
    fn get(&self, scope: SecretScope<'_>, name: &str) -> Result<Option<String>, SecretError>;
    fn put(&self, scope: SecretScope<'_>, name: &str, secret: &str) -> Result<(), SecretError>;
    /// Deleting an entry that was never there is not an error: the caller is making sure.
    fn delete(&self, scope: SecretScope<'_>, name: &str) -> Result<(), SecretError>;
}

/// One keychain entry per account — the layout before the vault, and what the vault is written
/// through. Backed by Keychain Services / Windows Credential Manager / Secret Service.
pub struct KeyringEntries {
    service: String,
}

impl KeyringEntries {
    fn entry(&self, account: &str) -> Result<keyring::Entry, SecretError> {
        keyring::Entry::new(&self.service, account).map_err(|e| SecretError {
            account: account.to_string(),
            reason: e.to_string(),
        })
    }
}

impl SecretStore for KeyringEntries {
    fn get(&self, scope: SecretScope<'_>, name: &str) -> Result<Option<String>, SecretError> {
        let account = scope.account(name);
        match self.entry(&account)?.get_password() {
            Ok(secret) => Ok(Some(secret)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(SecretError {
                account,
                reason: e.to_string(),
            }),
        }
    }

    fn put(&self, scope: SecretScope<'_>, name: &str, secret: &str) -> Result<(), SecretError> {
        let account = scope.account(name);
        self.entry(&account)?
            .set_password(secret)
            .map_err(|e| SecretError {
                account,
                reason: e.to_string(),
            })
    }

    fn delete(&self, scope: SecretScope<'_>, name: &str) -> Result<(), SecretError> {
        let account = scope.account(name);
        match self.entry(&account)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(SecretError {
                account,
                reason: e.to_string(),
            }),
        }
    }
}

/// The vault's decoded contents; `None` until the first access loads it.
type VaultCache = Arc<Mutex<Option<HashMap<String, String>>>>;

/// Every secret in one item of `backing` (module doc). Generic so the migration can be tested
/// against an in-memory backing; the app uses [`KeyringSecretStore`].
pub struct VaultStore<B: SecretStore> {
    backing: B,
    cache: VaultCache,
}

/// The real one.
pub type KeyringSecretStore = VaultStore<KeyringEntries>;

impl KeyringSecretStore {
    pub fn new() -> Self {
        // Process-wide: the app builds more than one store (`Storage::open`, `TauriContext`), and
        // a cache per instance would read the vault — and prompt — once per instance.
        static CACHE: OnceLock<VaultCache> = OnceLock::new();
        VaultStore {
            backing: KeyringEntries {
                service: KEYCHAIN_SERVICE.to_string(),
            },
            cache: CACHE.get_or_init(Default::default).clone(),
        }
    }
}

impl Default for KeyringSecretStore {
    fn default() -> Self {
        Self::new()
    }
}

impl<B: SecretStore> VaultStore<B> {
    #[cfg(test)]
    fn with_backing(backing: B) -> Self {
        VaultStore {
            backing,
            cache: Default::default(),
        }
    }

    /// The loaded vault, reading the item on first use.
    fn load(&self) -> Result<MutexGuard<'_, Option<HashMap<String, String>>>, SecretError> {
        let mut guard = self.cache.lock().expect("vault lock");
        if guard.is_none() {
            let map = match self.backing.get(SecretScope::App, NAME_VAULT)? {
                Some(json) => serde_json::from_str(&json).map_err(|e| SecretError {
                    account: SecretScope::App.account(NAME_VAULT),
                    reason: format!("unreadable vault: {e}"),
                })?,
                None => HashMap::new(),
            };
            *guard = Some(map);
        }
        Ok(guard)
    }

    fn save(&self, map: &HashMap<String, String>) -> Result<(), SecretError> {
        let json = serde_json::to_string(map).expect("string map serializes");
        self.backing.put(SecretScope::App, NAME_VAULT, &json)
    }

    /// Writes `value` (or removes the account on `None`), restoring the cache if the write fails
    /// so memory never claims what the keychain does not hold.
    fn set(
        &self,
        map: &mut HashMap<String, String>,
        account: String,
        value: Option<String>,
    ) -> Result<(), SecretError> {
        let previous = match value {
            Some(v) => map.insert(account.clone(), v),
            None => map.remove(&account),
        };
        self.save(map).inspect_err(|_| match previous {
            Some(p) => {
                map.insert(account, p);
            }
            None => {
                map.remove(&account);
            }
        })
    }
}

impl<B: SecretStore> SecretStore for VaultStore<B> {
    fn get(&self, scope: SecretScope<'_>, name: &str) -> Result<Option<String>, SecretError> {
        let account = scope.account(name);
        let mut guard = self.load()?;
        let map = guard.as_mut().expect("vault loaded");
        if let Some(secret) = map.get(&account) {
            return Ok(Some(secret.clone()));
        }
        // Not in the vault: a build from before it kept this secret in its own item.
        let Some(legacy) = self.backing.get(scope, name)? else {
            return Ok(None);
        };
        self.set(map, account, Some(legacy.clone()))?;
        // Best effort: the copy in the vault is authoritative now, and a leftover item only costs
        // a prompt if something reads it — nothing does once the vault has the account.
        let _ = self.backing.delete(scope, name);
        Ok(Some(legacy))
    }

    fn put(&self, scope: SecretScope<'_>, name: &str, secret: &str) -> Result<(), SecretError> {
        let mut guard = self.load()?;
        let map = guard.as_mut().expect("vault loaded");
        self.set(map, scope.account(name), Some(secret.to_string()))
    }

    fn delete(&self, scope: SecretScope<'_>, name: &str) -> Result<(), SecretError> {
        let account = scope.account(name);
        let mut guard = self.load()?;
        let map = guard.as_mut().expect("vault loaded");
        if map.contains_key(&account) {
            self.set(map, account, None)?;
        }
        // An item never migrated would otherwise come back through `get`'s legacy read.
        self.backing.delete(scope, name)
    }
}

/// For tests. Real keychain access asks the OS for permission, which no test may depend on.
#[derive(Default)]
pub struct InMemorySecretStore {
    entries: Mutex<HashMap<String, String>>,
}

impl InMemorySecretStore {
    pub fn new() -> Self {
        Self::default()
    }
}

impl SecretStore for InMemorySecretStore {
    fn get(&self, scope: SecretScope<'_>, name: &str) -> Result<Option<String>, SecretError> {
        let entries = self.entries.lock().expect("secret store lock");
        Ok(entries.get(&scope.account(name)).cloned())
    }

    fn put(&self, scope: SecretScope<'_>, name: &str, secret: &str) -> Result<(), SecretError> {
        let mut entries = self.entries.lock().expect("secret store lock");
        entries.insert(scope.account(name), secret.to_string());
        Ok(())
    }

    fn delete(&self, scope: SecretScope<'_>, name: &str) -> Result<(), SecretError> {
        let mut entries = self.entries.lock().expect("secret store lock");
        entries.remove(&scope.account(name));
        Ok(())
    }
}

/// A store that always refuses, standing in for a locked or absent keychain. Used to prove the
/// startup path reports 보호 저장소 사용 불가 rather than falling back to plaintext.
///
/// `test-support` as well as `test`: the integration tests (`tests/runners_routes.rs`) need the
/// same stand-in to prove `secret_store_unavailable` travels as a rejection, and a second copy of
/// a store that refuses would be a second chance to refuse differently from the real one.
#[cfg(any(test, feature = "test-support"))]
#[derive(Default)]
pub struct RefusingSecretStore;

#[cfg(any(test, feature = "test-support"))]
impl SecretStore for RefusingSecretStore {
    fn get(&self, scope: SecretScope<'_>, name: &str) -> Result<Option<String>, SecretError> {
        Err(SecretError {
            account: scope.account(name),
            reason: "test store refuses".into(),
        })
    }

    fn put(&self, scope: SecretScope<'_>, name: &str, _secret: &str) -> Result<(), SecretError> {
        Err(SecretError {
            account: scope.account(name),
            reason: "test store refuses".into(),
        })
    }

    fn delete(&self, scope: SecretScope<'_>, name: &str) -> Result<(), SecretError> {
        Err(SecretError {
            account: scope.account(name),
            reason: "test store refuses".into(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_names_follow_the_d8_layout() {
        assert_eq!(SecretScope::App.account("storage-key"), "app/storage-key");
        assert_eq!(
            SecretScope::Deployment("https://a.test").account("login"),
            "deployment/https://a.test/login"
        );
    }

    #[test]
    fn scopes_do_not_collide() {
        let store = InMemorySecretStore::new();
        let a = SecretScope::Deployment("https://a.test");
        let b = SecretScope::Deployment("https://b.test");

        store.put(SecretScope::App, "token", "app-value").unwrap();
        store.put(a, "token", "a-value").unwrap();
        store.put(b, "token", "b-value").unwrap();

        assert_eq!(
            store.get(SecretScope::App, "token").unwrap().as_deref(),
            Some("app-value")
        );
        assert_eq!(store.get(a, "token").unwrap().as_deref(), Some("a-value"));
        assert_eq!(store.get(b, "token").unwrap().as_deref(), Some("b-value"));

        // Removing one deployment's secret leaves the other two alone.
        store.delete(a, "token").unwrap();
        assert_eq!(store.get(a, "token").unwrap(), None);
        assert_eq!(store.get(b, "token").unwrap().as_deref(), Some("b-value"));
        assert_eq!(
            store.get(SecretScope::App, "token").unwrap().as_deref(),
            Some("app-value")
        );
    }

    #[test]
    fn the_vault_keeps_every_secret_in_one_backing_item() {
        let vault = VaultStore::with_backing(InMemorySecretStore::new());
        vault.put(SecretScope::App, NAME_STORAGE_KEY, "k").unwrap();
        vault
            .put(SecretScope::Deployment("https://a.test"), NAME_LOGIN_TOKEN, "t")
            .unwrap();

        let raw = &vault.backing;
        assert_eq!(raw.get(SecretScope::App, NAME_STORAGE_KEY).unwrap(), None);
        let json = raw.get(SecretScope::App, NAME_VAULT).unwrap().unwrap();
        let map: HashMap<String, String> = serde_json::from_str(&json).unwrap();
        assert_eq!(map.len(), 2);

        // A second store over the same backing (a relaunch) reads the same values back.
        let relaunched = VaultStore::with_backing(InMemorySecretStore::new());
        relaunched
            .backing
            .put(SecretScope::App, NAME_VAULT, &json)
            .unwrap();
        assert_eq!(
            relaunched
                .get(SecretScope::Deployment("https://a.test"), NAME_LOGIN_TOKEN)
                .unwrap()
                .as_deref(),
            Some("t")
        );
    }

    #[test]
    fn a_legacy_item_moves_into_the_vault_on_first_read() {
        let backing = InMemorySecretStore::new();
        backing
            .put(SecretScope::App, NAME_INSTALL_ID, "old-id")
            .unwrap();
        let vault = VaultStore::with_backing(backing);

        assert_eq!(
            vault.get(SecretScope::App, NAME_INSTALL_ID).unwrap().as_deref(),
            Some("old-id")
        );
        assert_eq!(vault.backing.get(SecretScope::App, NAME_INSTALL_ID).unwrap(), None);
        assert!(vault
            .backing
            .get(SecretScope::App, NAME_VAULT)
            .unwrap()
            .unwrap()
            .contains("old-id"));
    }

    #[test]
    fn delete_clears_the_vault_and_any_unmigrated_item() {
        let backing = InMemorySecretStore::new();
        let a = SecretScope::Deployment("https://a.test");
        backing.put(a, NAME_LOGIN_TOKEN, "legacy").unwrap();
        let vault = VaultStore::with_backing(backing);
        vault.put(SecretScope::App, NAME_STORAGE_KEY, "k").unwrap();

        vault.delete(a, NAME_LOGIN_TOKEN).unwrap();
        vault.delete(SecretScope::App, NAME_STORAGE_KEY).unwrap();
        assert_eq!(vault.get(a, NAME_LOGIN_TOKEN).unwrap(), None);
        assert_eq!(vault.get(SecretScope::App, NAME_STORAGE_KEY).unwrap(), None);
    }

    #[test]
    fn a_refusing_keychain_still_refuses_through_the_vault() {
        let vault = VaultStore::with_backing(RefusingSecretStore);
        assert!(vault.get(SecretScope::App, NAME_STORAGE_KEY).is_err());
        assert!(vault.put(SecretScope::App, NAME_STORAGE_KEY, "k").is_err());
    }

    #[test]
    fn a_missing_entry_is_absent_rather_than_an_error() {
        let store = InMemorySecretStore::new();
        assert_eq!(store.get(SecretScope::App, "nothing").unwrap(), None);
        store.delete(SecretScope::App, "nothing").unwrap();
    }
}
