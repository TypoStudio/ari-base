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
//! The keychain item `app/vault` (a JSON object keyed by those account names, read once per
//! process) holds **only** the three fixed-size entries the app needs before it can open its
//! database — [`BootstrapName`]. macOS asks for permission per item, and an ad-hoc signed build
//! counts as a new program after every update, so one item per secret meant one password prompt per
//! secret on every launch after an update. Items written by builds before the vault are moved into
//! it the first time they are read.
//!
//! Every other secret — runner keys, CLI env credentials, window-login tokens — is a sealed row of
//! the database (`storage::sealed_secrets`, plan P4 §5.5), under the storage key the item holds. So
//! the item stays three short strings however many accounts there are (S-22: on Windows the whole
//! item would have to fit in about 1,280 characters). [`LayeredStore`] is the one store that knows
//! both halves; the first time the database is reachable it moves any other entry out of an item
//! written by an older build, once. **Never call a [`SecretStore`] for a non-bootstrap name while
//! holding the storage lock**: the sealed half takes that lock.
//!
//! There is no plaintext path here. Where `desktop/src-tauri/src/vault.rs` reports `false` and lets
//! the caller write the secret into an owner-only file, this store returns an error and the caller
//! refuses (design §7.2: "보호된 키 저장소를 사용할 수 없으면 평문 비밀 저장으로 대체하지 않고
//! 해당 기능을 중단한다").

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use super::{sealed_secrets, Storage};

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

/// The single keychain item (`SecretScope::App`). See the module doc.
pub const NAME_VAULT: &str = "vault";

/// Names an older build kept in the item that nothing reads any more. Dropped, not moved, when the
/// item is narrowed to [`BootstrapName`]. `record-agreement` was the record-key agreement key of
/// the other product's pairing.
const RETIRED: &[&str] = &["app/record-agreement"];

/// The only entries the keychain item may hold: what the app needs before it can open its
/// database (plan P4 §5.5). The item is written through this enum and nothing else, and each value
/// is short and plain ASCII, so the item's size has a fixed bound.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootstrapName {
    /// 64 hex characters.
    StorageKey,
    /// 32 hex characters (`device::device_install_id`).
    InstallId,
    /// 43 base64url characters (`crypto::device_identity`).
    DeviceIdentity,
}

impl BootstrapName {
    pub const ALL: [BootstrapName; 3] =
        [BootstrapName::StorageKey, BootstrapName::InstallId, BootstrapName::DeviceIdentity];

    /// The longest value the item takes for any of the three.
    pub const MAX_VALUE_LEN: usize = 64;

    pub fn name(self) -> &'static str {
        match self {
            BootstrapName::StorageKey => NAME_STORAGE_KEY,
            BootstrapName::InstallId => NAME_INSTALL_ID,
            BootstrapName::DeviceIdentity => NAME_DEVICE_IDENTITY,
        }
    }

    /// The bootstrap entry `(scope, name)` is, if it is one. Only app-scoped names are.
    pub fn of(scope: SecretScope<'_>, name: &str) -> Option<BootstrapName> {
        if scope != SecretScope::App {
            return None;
        }
        BootstrapName::ALL.into_iter().find(|b| b.name() == name)
    }

    fn account(self) -> String {
        SecretScope::App.account(self.name())
    }

    /// A value the item may hold: at most [`Self::MAX_VALUE_LEN`] characters of the hex and
    /// base64 alphabets, so that JSON escapes nothing and one character is one UTF-16 unit.
    fn fits(value: &str) -> bool {
        value.len() <= Self::MAX_VALUE_LEN
            && value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'+' | b'/' | b'='))
    }
}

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

/// The keychain item (module doc), written only for a [`BootstrapName`]. Generic so the migration
/// can be tested against an in-memory backing; the app uses it inside [`KeyringSecretStore`].
pub struct VaultStore<B: SecretStore> {
    backing: B,
    cache: VaultCache,
}

impl<B: SecretStore> VaultStore<B> {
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

    fn get(&self, which: BootstrapName) -> Result<Option<String>, SecretError> {
        let account = which.account();
        let mut guard = self.load()?;
        let map = guard.as_mut().expect("vault loaded");
        if let Some(secret) = map.get(&account) {
            return Ok(Some(secret.clone()));
        }
        // Not in the vault: a build from before it kept this secret in its own item.
        let Some(legacy) = self.backing.get(SecretScope::App, which.name())? else {
            return Ok(None);
        };
        self.set(map, account, Some(legacy.clone()))?;
        // Best effort: the copy in the vault is authoritative now, and a leftover item only costs
        // a prompt if something reads it — nothing does once the vault has the account.
        let _ = self.backing.delete(SecretScope::App, which.name());
        Ok(Some(legacy))
    }

    fn put(&self, which: BootstrapName, secret: &str) -> Result<(), SecretError> {
        if !BootstrapName::fits(secret) {
            return Err(SecretError {
                account: which.account(),
                reason: "value does not fit the keychain item".into(),
            });
        }
        let mut guard = self.load()?;
        let map = guard.as_mut().expect("vault loaded");
        self.set(map, which.account(), Some(secret.to_string()))
    }

    fn delete(&self, which: BootstrapName) -> Result<(), SecretError> {
        let account = which.account();
        let mut guard = self.load()?;
        let map = guard.as_mut().expect("vault loaded");
        if map.contains_key(&account) {
            self.set(map, account, None)?;
        }
        // An item never migrated would otherwise come back through `get`'s legacy read.
        self.backing.delete(SecretScope::App, which.name())
    }

    /// The entries an older build kept in the item besides the bootstrap three.
    fn others(&self) -> Result<Vec<(String, String)>, SecretError> {
        let guard = self.load()?;
        let map = guard.as_ref().expect("vault loaded");
        let keep: Vec<String> = BootstrapName::ALL.iter().map(|b| b.account()).collect();
        Ok(map
            .iter()
            .filter(|(account, _)| !keep.contains(account))
            .map(|(account, value)| (account.clone(), value.clone()))
            .collect())
    }

    /// Narrows the item to the bootstrap entries, writing it only when something goes.
    fn keep_only_bootstrap(&self) -> Result<(), SecretError> {
        let mut guard = self.load()?;
        let map = guard.as_mut().expect("vault loaded");
        let keep: Vec<String> = BootstrapName::ALL.iter().map(|b| b.account()).collect();
        let before = map.clone();
        map.retain(|account, _| keep.contains(account));
        if map.len() == before.len() {
            return Ok(());
        }
        self.save(map).inspect_err(|_| *map = before)
    }
}

/// An open database, as the app holds it (`state::SharedStorage`), for the sealed half.
pub type SealedSlot = Arc<Mutex<Option<Storage>>>;

/// The app's secret store (module doc): the bootstrap three in the keychain item, everything else
/// in sealed rows of the database in `sealed`.
pub struct LayeredStore<B: SecretStore> {
    vault: VaultStore<B>,
    sealed: Arc<OnceLock<SealedSlot>>,
    /// Set once the item has been narrowed (or found narrow) with the database open.
    narrowed: Arc<AtomicBool>,
}

/// The real one.
pub type KeyringSecretStore = LayeredStore<KeyringEntries>;

/// The process's database for [`KeyringSecretStore`]'s sealed half. Set by [`attach_sealed_storage`].
fn process_sealed() -> &'static Arc<OnceLock<SealedSlot>> {
    static SEALED: OnceLock<Arc<OnceLock<SealedSlot>>> = OnceLock::new();
    SEALED.get_or_init(Default::default)
}

/// Hands every [`KeyringSecretStore`] of this process the open database (`lib.rs`, once the store
/// is open). Until then, and when the store could not be opened, a non-bootstrap secret can be
/// neither read nor written — the same answer as a keychain that refuses.
pub fn attach_sealed_storage(slot: SealedSlot) {
    if process_sealed().set(slot).is_err() {
        eprintln!("[relay] 보호 저장소가 이미 연결되어 있습니다.");
    }
}

impl KeyringSecretStore {
    pub fn new() -> Self {
        // Process-wide: the app builds more than one store (`Storage::open`, `TauriContext`), and
        // a cache per instance would read the vault — and prompt — once per instance.
        static CACHE: OnceLock<VaultCache> = OnceLock::new();
        static NARROWED: OnceLock<Arc<AtomicBool>> = OnceLock::new();
        LayeredStore {
            vault: VaultStore {
                backing: KeyringEntries {
                    service: KEYCHAIN_SERVICE.to_string(),
                },
                cache: CACHE.get_or_init(Default::default).clone(),
            },
            sealed: process_sealed().clone(),
            narrowed: NARROWED.get_or_init(Default::default).clone(),
        }
    }
}

impl Default for KeyringSecretStore {
    fn default() -> Self {
        Self::new()
    }
}

impl<B: SecretStore> LayeredStore<B> {
    /// A store over `backing` whose sealed half is whatever is attached to the returned cell. For
    /// tests: the app uses [`KeyringSecretStore::new`].
    #[cfg(test)]
    fn with_backing(backing: B) -> (Self, Arc<OnceLock<SealedSlot>>) {
        let sealed: Arc<OnceLock<SealedSlot>> = Default::default();
        let store = LayeredStore {
            vault: VaultStore { backing, cache: Default::default() },
            sealed: Arc::clone(&sealed),
            narrowed: Default::default(),
        };
        (store, sealed)
    }

    /// Runs `f` on the open database, after moving an older item's other entries into it once.
    fn with_sealed<R>(
        &self,
        scope: SecretScope<'_>,
        name: &str,
        f: impl FnOnce(&Storage, &str) -> Result<R, SecretError>,
    ) -> Result<R, SecretError> {
        let unavailable = || SecretError {
            account: scope.account(name),
            reason: "the database is not open".into(),
        };
        let slot = self.sealed.get().ok_or_else(unavailable)?;
        let guard = slot.lock().expect("storage lock");
        let storage = guard.as_ref().ok_or_else(unavailable)?;
        if !self.narrowed.load(Ordering::Acquire) {
            self.narrow(storage)?;
            self.narrowed.store(true, Ordering::Release);
        }
        f(storage, &sealed_secrets::scope_key(scope))
    }

    /// Moves every entry of the item but the bootstrap three into sealed rows, then narrows the
    /// item. A row that already exists is newer than the item's copy and is kept. Idempotent: a
    /// failure leaves the item as it was and is retried at the next access.
    fn narrow(&self, storage: &Storage) -> Result<(), SecretError> {
        for (account, value) in self.vault.others()? {
            if RETIRED.contains(&account.as_str()) {
                continue;
            }
            let Some((scope, name)) = sealed_secrets::split_account(&account) else {
                eprintln!("[relay] 알 수 없는 보호 저장소 항목을 옮기지 않고 버립니다.");
                continue;
            };
            if !sealed_secrets::exists(storage, &scope, &name)? {
                sealed_secrets::put(storage, &scope, &name, &value)?;
            }
        }
        // The rows are what is read from now on. Shrinking the item is retried at the next
        // launch if the keychain refuses it now, rather than blocking every secret meanwhile.
        if let Err(e) = self.vault.keep_only_bootstrap() {
            eprintln!("[relay] 키체인 항목을 좁히지 못했습니다(다음 실행 때 다시): {e}");
        }
        Ok(())
    }
}

impl<B: SecretStore> SecretStore for LayeredStore<B> {
    fn get(&self, scope: SecretScope<'_>, name: &str) -> Result<Option<String>, SecretError> {
        match BootstrapName::of(scope, name) {
            Some(which) => self.vault.get(which),
            None => self.with_sealed(scope, name, |db, s| sealed_secrets::get(db, s, name)),
        }
    }

    fn put(&self, scope: SecretScope<'_>, name: &str, secret: &str) -> Result<(), SecretError> {
        match BootstrapName::of(scope, name) {
            Some(which) => self.vault.put(which, secret),
            None => self.with_sealed(scope, name, |db, s| sealed_secrets::put(db, s, name, secret)),
        }
    }

    fn delete(&self, scope: SecretScope<'_>, name: &str) -> Result<(), SecretError> {
        match BootstrapName::of(scope, name) {
            Some(which) => self.vault.delete(which),
            None => self.with_sealed(scope, name, |db, s| sealed_secrets::delete(db, s, name)),
        }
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

    /// Ported from `the_vault_keeps_every_secret_in_one_backing_item`: the item now takes only the
    /// bootstrap entries, so those are what it is shown holding.
    #[test]
    fn the_vault_keeps_the_bootstrap_entries_in_one_backing_item() {
        let (vault, _) = LayeredStore::with_backing(InMemorySecretStore::new());
        vault.put(SecretScope::App, NAME_STORAGE_KEY, "k").unwrap();
        vault.put(SecretScope::App, NAME_INSTALL_ID, "i").unwrap();

        let raw = &vault.vault.backing;
        assert_eq!(raw.get(SecretScope::App, NAME_STORAGE_KEY).unwrap(), None);
        let json = raw.get(SecretScope::App, NAME_VAULT).unwrap().unwrap();
        let map: HashMap<String, String> = serde_json::from_str(&json).unwrap();
        assert_eq!(map.len(), 2);

        // A second store over the same backing (a relaunch) reads the same values back.
        let (relaunched, _) = LayeredStore::with_backing(InMemorySecretStore::new());
        relaunched.vault.backing.put(SecretScope::App, NAME_VAULT, &json).unwrap();
        assert_eq!(relaunched.get(SecretScope::App, NAME_INSTALL_ID).unwrap().as_deref(), Some("i"));
    }

    #[test]
    fn a_legacy_item_moves_into_the_vault_on_first_read() {
        let backing = InMemorySecretStore::new();
        backing
            .put(SecretScope::App, NAME_INSTALL_ID, "old-id")
            .unwrap();
        let (vault, _) = LayeredStore::with_backing(backing);

        assert_eq!(
            vault.get(SecretScope::App, NAME_INSTALL_ID).unwrap().as_deref(),
            Some("old-id")
        );
        assert_eq!(vault.vault.backing.get(SecretScope::App, NAME_INSTALL_ID).unwrap(), None);
        assert!(vault
            .vault
            .backing
            .get(SecretScope::App, NAME_VAULT)
            .unwrap()
            .unwrap()
            .contains("old-id"));
    }

    /// Ported: the unmigrated item is a bootstrap name now (a login token is a sealed row).
    #[test]
    fn delete_clears_the_vault_and_any_unmigrated_item() {
        let backing = InMemorySecretStore::new();
        backing.put(SecretScope::App, NAME_INSTALL_ID, "legacy").unwrap();
        let (vault, _) = LayeredStore::with_backing(backing);
        vault.put(SecretScope::App, NAME_STORAGE_KEY, "k").unwrap();

        vault.delete(SecretScope::App, NAME_INSTALL_ID).unwrap();
        vault.delete(SecretScope::App, NAME_STORAGE_KEY).unwrap();
        assert_eq!(vault.get(SecretScope::App, NAME_INSTALL_ID).unwrap(), None);
        assert_eq!(vault.get(SecretScope::App, NAME_STORAGE_KEY).unwrap(), None);
    }

    #[test]
    fn a_refusing_keychain_still_refuses_through_the_vault() {
        let (vault, _) = LayeredStore::with_backing(RefusingSecretStore);
        assert!(vault.get(SecretScope::App, NAME_STORAGE_KEY).is_err());
        assert!(vault.put(SecretScope::App, NAME_STORAGE_KEY, "k").is_err());
    }

    /// A layered store over `backing` with a real database opened through it, as the app does.
    fn layered_with_db(
        backing: InMemorySecretStore,
        dir: &std::path::Path,
    ) -> (LayeredStore<InMemorySecretStore>, SealedSlot) {
        let (store, cell) = LayeredStore::with_backing(backing);
        let storage = Storage::open_in(dir, &store).expect("open storage");
        let slot: SealedSlot = Arc::new(Mutex::new(Some(storage)));
        cell.set(Arc::clone(&slot)).ok().expect("attach once");
        (store, slot)
    }

    fn item(store: &LayeredStore<InMemorySecretStore>) -> HashMap<String, String> {
        store
            .vault
            .backing
            .get(SecretScope::App, NAME_VAULT)
            .unwrap()
            .map(|json| serde_json::from_str(&json).unwrap())
            .unwrap_or_default()
    }

    /// S-22 (a caveat on macOS): the item holds the three fixed entries and nothing else, so even
    /// at its worst it stays far under the 1,280 UTF-16 units a Windows credential could hold.
    #[test]
    fn the_keychain_item_holds_three_fixed_entries_and_stays_small() {
        let longest = "A".repeat(BootstrapName::MAX_VALUE_LEN);
        let worst: HashMap<String, String> =
            BootstrapName::ALL.iter().map(|b| (b.account(), longest.clone())).collect();
        let units = serde_json::to_string(&worst).unwrap().encode_utf16().count();
        assert!(units < 1_000, "{units} UTF-16 units");

        // Anything longer, or outside the plain alphabets, is refused rather than stored.
        let (store, _) = LayeredStore::with_backing(InMemorySecretStore::new());
        for bad in ["A".repeat(BootstrapName::MAX_VALUE_LEN + 1), "\"x\"".into(), "é".into()] {
            assert!(store.put(SecretScope::App, NAME_DEVICE_IDENTITY, &bad).is_err(), "{bad}");
        }
        assert!(item(&store).is_empty());

        // With the database open, the item still ends up with exactly the bootstrap entries.
        let dir = tempfile::tempdir().unwrap();
        let (store, _slot) = layered_with_db(InMemorySecretStore::new(), dir.path());
        store.put(SecretScope::App, NAME_DEVICE_IDENTITY, &"d".repeat(43)).unwrap();
        store.put(SecretScope::App, "runner/r1/apiKey", &"k".repeat(4096)).unwrap();
        store.put(SecretScope::Deployment("https://a.test"), "window-login/x", &"t".repeat(8192)).unwrap();
        let mut accounts: Vec<String> = item(&store).into_keys().collect();
        accounts.sort();
        assert_eq!(accounts, ["app/device-identity", "app/install-id", "app/storage-key"]);
    }

    #[test]
    fn a_runner_key_is_a_sealed_row_not_a_keychain_entry() {
        let dir = tempfile::tempdir().unwrap();
        let (store, slot) = layered_with_db(InMemorySecretStore::new(), dir.path());
        let secret = "sk-ant-api03-a-runner-key";
        store.put(SecretScope::App, "runner/r1/apiKey", secret).unwrap();

        // Not in the item, not an item of its own.
        assert!(!serde_json::to_string(&item(&store)).unwrap().contains(secret));
        assert_eq!(store.vault.backing.get(SecretScope::App, "runner/r1/apiKey").unwrap(), None);
        // One sealed row, which does not hold the value in the clear.
        let blob: Vec<u8> = {
            let guard = slot.lock().unwrap();
            guard
                .as_ref()
                .unwrap()
                .conn()
                .query_row(
                    "SELECT value_blob FROM secrets WHERE scope = 'app' AND name = 'runner/r1/apiKey'",
                    [],
                    |row| row.get(0),
                )
                .unwrap()
        };
        assert!(!blob.windows(secret.len()).any(|w| w == secret.as_bytes()));
        assert_eq!(store.get(SecretScope::App, "runner/r1/apiKey").unwrap().as_deref(), Some(secret));
        // The sealed value is bound to its name: moved to another row, it no longer opens.
        {
            let guard = slot.lock().unwrap();
            guard
                .as_ref()
                .unwrap()
                .conn()
                .execute("UPDATE secrets SET name = 'runner/r2/apiKey' WHERE name = 'runner/r1/apiKey'", [])
                .unwrap();
        }
        assert!(store.get(SecretScope::App, "runner/r2/apiKey").is_err());
        store.delete(SecretScope::App, "runner/r2/apiKey").unwrap();
        assert_eq!(store.get(SecretScope::App, "runner/r2/apiKey").unwrap(), None);
    }

    /// The first open after the change moves an older item's other entries into sealed rows, once.
    #[test]
    fn entries_of_the_old_item_are_moved_once() {
        let old: HashMap<String, String> = [
            ("app/storage-key", "a".repeat(64)),
            ("app/install-id", "b".repeat(32)),
            ("app/runner/r1/apiKey", "sk-1".to_string()),
            ("app/runner/r2/ANTHROPIC_API_KEY", "sk-2".to_string()),
            ("deployment/https://a.test/window-login/x", "tok".to_string()),
            ("app/record-agreement", "retired".to_string()),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
        let backing = InMemorySecretStore::new();
        backing.put(SecretScope::App, NAME_VAULT, &serde_json::to_string(&old).unwrap()).unwrap();

        let dir = tempfile::tempdir().unwrap();
        let (store, slot) = layered_with_db(backing, dir.path());
        // Opening the database read only the bootstrap entries; the first other access moves.
        assert_eq!(store.get(SecretScope::App, "runner/r1/apiKey").unwrap().as_deref(), Some("sk-1"));
        assert_eq!(
            store.get(SecretScope::Deployment("https://a.test"), "window-login/x").unwrap().as_deref(),
            Some("tok")
        );
        let mut left: Vec<String> = item(&store).into_keys().collect();
        left.sort();
        assert_eq!(left, ["app/install-id", "app/storage-key"]);
        let rows: i64 = slot
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .conn()
            .query_row("SELECT COUNT(*) FROM secrets", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 3, "the retired entry is dropped, not moved");

        // Once: a value deleted after the move stays deleted, and a relaunch over the same item
        // and database moves nothing back.
        store.delete(SecretScope::App, "runner/r1/apiKey").unwrap();
        let json = store.vault.backing.get(SecretScope::App, NAME_VAULT).unwrap().unwrap();
        drop(store);
        let storage = slot.lock().unwrap().take().unwrap();
        drop(storage);
        let backing = InMemorySecretStore::new();
        backing.put(SecretScope::App, NAME_VAULT, &json).unwrap();
        let (relaunched, _slot) = layered_with_db(backing, dir.path());
        assert_eq!(relaunched.get(SecretScope::App, "runner/r1/apiKey").unwrap(), None);
        assert_eq!(
            relaunched.get(SecretScope::App, "runner/r2/ANTHROPIC_API_KEY").unwrap().as_deref(),
            Some("sk-2")
        );
    }

    /// No database, no second-best: a non-bootstrap secret is refused, never put in the item.
    #[test]
    fn without_the_database_a_runner_key_is_refused_not_kept_in_the_item() {
        let (store, _) = LayeredStore::with_backing(InMemorySecretStore::new());
        assert!(store.put(SecretScope::App, "runner/r1/apiKey", "sk").is_err());
        assert!(store.get(SecretScope::App, "runner/r1/apiKey").is_err());
        assert!(item(&store).is_empty());
    }

    #[test]
    fn a_missing_entry_is_absent_rather_than_an_error() {
        let store = InMemorySecretStore::new();
        assert_eq!(store.get(SecretScope::App, "nothing").unwrap(), None);
        store.delete(SecretScope::App, "nothing").unwrap();
    }
}
