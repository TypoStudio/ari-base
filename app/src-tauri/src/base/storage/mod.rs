//! Protected local storage: the app data directory, the SQLite database, the storage key, and the
//! single-process lock (RLY-1-2).
//!
//! Three rules shape this module, all from decision D4 and design §7.2:
//!
//! 1. **Its own directory.** Everything lives in [`DATA_SUBDIR`] under `app.path().app_data_dir()`.
//!    The bundle folder also holds the window files (`servers.json`, `session.json`, `zoom.json`),
//!    some beside names this module uses too (`settings.json`); the subfolder keeps the store apart
//!    from them.
//! 2. **Encrypted at rest, keyed from the OS.** Work data lives in `*_blob` columns sealed with a
//!    32-byte key held in the OS credential store.
//! 3. **No plaintext fallback.** If the credential store cannot hand over or create that key, the
//!    app does not invent one, does not write it to a file, and does not run without it. It reports
//!    `ProtectedStoreUnavailable`, the tray says 보호 저장소 사용 불가 — 명령 거부 중, and every
//!    command is refused until the store comes back.

pub mod db;
pub mod device;
pub mod lock;
pub mod sealed_secrets;
pub mod secrets;

use std::path::{Path, PathBuf};

use aes_gcm::aead::rand_core::RngCore;
use aes_gcm::aead::OsRng;
use rusqlite::{Connection, OptionalExtension};

use self::lock::{Lock, LOCK_FILE_NAME};
use self::secrets::{
    KeyringSecretStore, SecretError, SecretScope, SecretStore, NAME_STORAGE_KEY,
};

/// The folder under the bundle's data directory that holds everything this app writes.
pub const DATA_SUBDIR: &str = "agent";

/// This app's data directory: [`DATA_SUBDIR`] under the bundle's data directory.
pub fn data_dir(app: &tauri::AppHandle) -> Result<PathBuf, tauri::Error> {
    use tauri::Manager;
    Ok(app.path().app_data_dir()?.join(DATA_SUBDIR))
}

/// Length of the at-rest key, in bytes. AES-256.
pub const STORAGE_KEY_LEN: usize = 32;

/// The table name `append_event` seals its payloads under. Part of the blob AAD, so it has to be
/// the same string in the schema, the insert and any later read.
pub const EVENTS_TABLE: &str = "events";

#[derive(Debug)]
pub enum StorageError {
    /// The OS credential store could not provide or create the storage key. The one error the app
    /// keeps running after — refusing commands rather than exiting — so the user can see why.
    ProtectedStoreUnavailable(SecretError),
    /// Another process already holds the lock on this app data directory.
    AlreadyRunning { path: PathBuf },
    /// The stored key exists but is not a 32-byte hex string. Someone edited the credential store;
    /// overwriting it would throw away every encrypted row, so this is reported instead.
    MalformedStorageKey,
    /// The database is there and the credential store has no key for it (security review S-35).
    /// The key is stored before the file is first created, so this can only mean the key was lost;
    /// minting a new one would start an empty-looking store beside rows nobody can read. Nothing is
    /// created. Recovery until the settings screen has a reset is deleting the file by hand.
    StorageKeyLost { path: PathBuf },
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    Sqlite {
        context: String,
        source: rusqlite::Error,
    },
    Schema(String),
    /// Sealing or opening a blob failed: wrong key, wrong row, or edited bytes.
    Crypto,
}

impl std::fmt::Display for StorageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StorageError::ProtectedStoreUnavailable(e) => {
                write!(f, "보호 저장소 사용 불가: {e}")
            }
            StorageError::AlreadyRunning { path } => write!(
                f,
                "another relay process already holds {}",
                path.display()
            ),
            StorageError::MalformedStorageKey => {
                write!(f, "the stored storage key is not {STORAGE_KEY_LEN} hex bytes")
            }
            StorageError::StorageKeyLost { path } => write!(
                f,
                "{} exists but the protected store has no key for it; the rows cannot be read \
                 (delete the file to start over)",
                path.display()
            ),
            StorageError::Io { path, source } => write!(f, "{}: {source}", path.display()),
            StorageError::Sqlite { context, source } => write!(f, "{context}: {source}"),
            StorageError::Schema(msg) => write!(f, "{msg}"),
            StorageError::Crypto => write!(f, "AEAD operation failed"),
        }
    }
}

impl std::error::Error for StorageError {}

impl From<SecretError> for StorageError {
    fn from(e: SecretError) -> Self {
        StorageError::ProtectedStoreUnavailable(e)
    }
}

/// The open store: one directory, one lock, one database, one key.
pub struct Storage {
    dir: PathBuf,
    documents_dir: PathBuf,
    apps_dir: PathBuf,
    conn: Connection,
    key: [u8; STORAGE_KEY_LEN],
    install_id: String,
    /// Held for its `Drop`. Releasing it would let a second process open the same database.
    _lock: Lock,
}

/// Written by hand rather than derived so the storage key can never reach a log line or a test
/// failure message.
impl std::fmt::Debug for Storage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Storage")
            .field("dir", &self.dir)
            .field("key", &"<redacted>")
            .finish_non_exhaustive()
    }
}

impl Storage {
    /// Opens the store under this app's data directory, using the OS credential store.
    pub fn open(app: &tauri::AppHandle) -> Result<Storage, StorageError> {
        use tauri::Manager;
        // The subfolder, not the bundle folder itself — see rule 1 in the module comment.
        let dir = data_dir(app).map_err(|e| StorageError::Io {
            path: PathBuf::from("app_data_dir"),
            source: std::io::Error::other(e.to_string()),
        })?;
        let documents = app.path().document_dir().map_err(|e| StorageError::Io {
            path: PathBuf::from("document_dir"), source: std::io::Error::other(e.to_string()),
        })?;
        let apps = crate::user_folders::apps_dir().ok_or_else(|| StorageError::Io {
            path: PathBuf::from("apps_dir"), source: std::io::Error::other("no applications folder"),
        })?;
        let mut storage = Storage::open_in(&dir, &KeyringSecretStore::new())?;
        storage.documents_dir = documents;
        storage.apps_dir = apps;
        Ok(storage)
    }

    /// The testable half: an explicit directory and an injected credential store. Tests never touch
    /// a real keychain — it would prompt, and on CI there is none.
    pub fn open_in(dir: &Path, secrets: &dyn SecretStore) -> Result<Storage, StorageError> {
        create_private_dir(dir).map_err(|e| StorageError::Io {
            path: dir.to_path_buf(),
            source: e,
        })?;

        // The lock comes first: whatever else is wrong, two processes must not both get this far.
        let lock = Lock::acquire(&dir.join(LOCK_FILE_NAME))?;
        // Then the key, before the database file is touched. A store that cannot give up the key
        // means the rows could not be read anyway, and creating an empty database would only hide
        // that behind a "new install" look. A database whose key is gone is refused for the same
        // reason (S-35): the key is stored before the file is created, so never one without the
        // other except by loss.
        let db_path = dir.join(db::DB_FILE_NAME);
        let key = load_or_create_storage_key(secrets, &db_path)?;
        let install_id = device::device_install_id(secrets)?;
        let conn = db::open(&db_path, &key)?;

        Ok(Storage {
            dir: dir.to_path_buf(),
            // Explicit-directory stores keep user documents and apps isolated too (tests never
            // touch home).
            documents_dir: dir.join("documents"),
            apps_dir: dir.join("applications"),
            conn,
            key,
            install_id,
            _lock: lock,
        })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Injects the user document directory when embedding or testing the store.
    pub fn with_documents_dir(mut self, directory: PathBuf) -> Self {
        self.documents_dir = directory;
        self
    }

    /// The OS user document directory; explicit-directory stores use an isolated equivalent.
    pub fn documents_dir(&self) -> &Path {
        &self.documents_dir
    }

    /// Injects the person's applications folder when embedding or testing the store.
    pub fn with_apps_dir(mut self, directory: PathBuf) -> Self {
        self.apps_dir = directory;
        self
    }

    /// The person's applications folder (`user_folders::apps_dir`); explicit-directory stores use
    /// an isolated equivalent.
    pub fn apps_dir(&self) -> &Path {
        &self.apps_dir
    }

    /// The folder for `place` (`user_folders`): [`Self::documents_dir`] or [`Self::apps_dir`].
    pub fn user_dir(&self, place: crate::user_folders::Place) -> &Path {
        match place {
            crate::user_folders::Place::Documents => &self.documents_dir,
            crate::user_folders::Place::Apps => &self.apps_dir,
        }
    }

    pub fn conn(&self) -> &Connection {
        &self.conn
    }

    /// This installation's opaque id. Not a server-issued `deviceId` — see `device.rs`.
    pub fn install_id(&self) -> &str {
        &self.install_id
    }

    /// Seals a `*_blob` column value. `column` is the column it goes in and `primary_key` that
    /// row's key, in schema order — both part of the associated data (plan P3 §2.3).
    pub fn encrypt_blob(
        &self,
        table: &str,
        column: &str,
        primary_key: &[&str],
        plaintext: &[u8],
    ) -> Result<Vec<u8>, StorageError> {
        db::encrypt_blob(&self.key, table, column, primary_key, plaintext)
    }

    /// Opens a `*_blob` column value sealed by `encrypt_blob` for the same row and column.
    pub fn decrypt_blob(
        &self,
        table: &str,
        column: &str,
        primary_key: &[&str],
        blob: &[u8],
    ) -> Result<Vec<u8>, StorageError> {
        db::decrypt_blob(&self.key, table, column, primary_key, blob)
    }

    /// Records one conversation event and returns the sequence number it was given.
    ///
    /// `seq` counts from 1 within `(deployment_id, conversation_id, generation)` — the same triple
    /// the protocol's `inner.seq` is defined over, which is why the events table's primary key can
    /// double as the `?after=` cursor. `generation` comes from the conversation row, or 0 when the
    /// conversation has not been recorded yet.
    ///
    /// `payload` is sealed with `encrypt_blob`, so its AAD is this exact row: a blob moved to
    /// another conversation, generation or sequence number no longer opens.
    ///
    /// Reading the next `seq` and inserting it are two statements rather than one transaction
    /// because the callers are serialised anyway — `Storage` sits behind one `Mutex` in one
    /// process (the app data directory lock guarantees the second half). If that ever stops being
    /// true, the primary key turns the race into an error rather than a duplicate.
    pub fn append_event(
        &self,
        deployment_id: &str,
        conversation_id: &str,
        kind: &str,
        payload: &[u8],
    ) -> Result<i64, StorageError> {
        let generation: i64 = self
            .conn
            .query_row(
                "SELECT generation FROM conversations
                 WHERE origin = ?1 AND conversation_id = ?2",
                rusqlite::params![deployment_id, conversation_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| StorageError::Sqlite {
                context: "read conversation generation".into(),
                source: e,
            })?
            .unwrap_or(0);

        let seq: i64 = self
            .conn
            .query_row(
                "SELECT COALESCE(MAX(seq), 0) + 1 FROM events
                 WHERE origin = ?1 AND conversation_id = ?2 AND generation = ?3",
                rusqlite::params![deployment_id, conversation_id, generation],
                |row| row.get(0),
            )
            .map_err(|e| StorageError::Sqlite {
                context: "read next event seq".into(),
                source: e,
            })?;

        let generation_text = generation.to_string();
        let seq_text = seq.to_string();
        let blob = self.encrypt_blob(
            EVENTS_TABLE,
            "payload_blob",
            &[deployment_id, conversation_id, &generation_text, &seq_text],
            payload,
        )?;

        self.conn
            .execute(
                "INSERT INTO events
                     (origin, conversation_id, generation, seq, kind, payload_blob, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))",
                rusqlite::params![deployment_id, conversation_id, generation, seq, kind, blob],
            )
            .map_err(|e| StorageError::Sqlite {
                context: "insert event".into(),
                source: e,
            })?;

        Ok(seq)
    }
}

/// Reads the storage key, creating it with OS randomness on first run — and only on a first run:
/// beside an existing `db_path` a missing key is [`StorageError::StorageKeyLost`].
///
/// Hex rather than raw bytes because a credential store entry is a string on every platform this
/// app targets, and hex survives the round trip without an encoding question.
fn load_or_create_storage_key(
    secrets: &dyn SecretStore,
    db_path: &Path,
) -> Result<[u8; STORAGE_KEY_LEN], StorageError> {
    if let Some(existing) = secrets.get(SecretScope::App, NAME_STORAGE_KEY)? {
        let bytes = hex_decode(&existing).ok_or(StorageError::MalformedStorageKey)?;
        let key: [u8; STORAGE_KEY_LEN] = bytes
            .try_into()
            .map_err(|_| StorageError::MalformedStorageKey)?;
        return Ok(key);
    }
    if db_path.exists() {
        return Err(StorageError::StorageKeyLost {
            path: db_path.to_path_buf(),
        });
    }

    let key: [u8; STORAGE_KEY_LEN] = random_bytes();
    secrets.put(SecretScope::App, NAME_STORAGE_KEY, &hex_encode(&key))?;
    Ok(key)
}

/// `N` bytes from the OS CSPRNG. `OsRng` reads getrandom/BCryptGenRandom directly; it is never
/// seeded or cached by this app.
fn random_bytes<const N: usize>() -> [u8; N] {
    let mut out = [0u8; N];
    OsRng.fill_bytes(&mut out);
    out
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(char::from_digit((b >> 4) as u32, 16).expect("nibble"));
        out.push(char::from_digit((b & 0x0f) as u32, 16).expect("nibble"));
    }
    out
}

fn hex_decode(text: &str) -> Option<Vec<u8>> {
    if text.len() % 2 != 0 {
        return None;
    }
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks_exact(2) {
        let hi = (pair[0] as char).to_digit(16)?;
        let lo = (pair[1] as char).to_digit(16)?;
        out.push(((hi << 4) | lo) as u8);
    }
    Some(out)
}

/// Creates `dir` and any missing parents owner-only (`0700`) on Unix (security review S-20). Under
/// the default umask another account on the machine could read the database, the conversation
/// logs and the MCP capability URLs kept in here. Windows has no mode bits; there it is
/// `create_dir_all`, as before.
pub(crate) fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)
}

#[cfg(test)]
mod tests {
    use super::secrets::{InMemorySecretStore, RefusingSecretStore};
    use super::*;

    /// Security review S-20. The data directory and the database are owner-only from the moment
    /// they exist, rather than whatever the umask leaves (`0755`/`0644`, readable by every account
    /// on the machine). SQLite gives the `-wal` the database file's own mode.
    #[cfg(unix)]
    #[test]
    fn the_data_directory_and_the_database_are_created_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().expect("temp dir");
        let dir = root.path().join("bundle").join(DATA_SUBDIR);

        let _storage = Storage::open_in(&dir, &InMemorySecretStore::new()).expect("open");

        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir), 0o700, "the data directory");
        assert_eq!(mode(&dir.join(db::DB_FILE_NAME)), 0o600, "the database");
        let wal = dir.join(format!("{}-wal", db::DB_FILE_NAME));
        assert!(wal.exists(), "WAL mode keeps a -wal beside the database");
        assert_eq!(mode(&wal), 0o600, "the write-ahead log");
    }

    #[test]
    fn opening_an_empty_directory_creates_the_database_and_the_key() {
        let dir = tempfile::tempdir().expect("temp dir");
        let secrets = InMemorySecretStore::new();

        let storage = Storage::open_in(dir.path(), &secrets).expect("open");
        assert!(dir.path().join(db::DB_FILE_NAME).exists());
        assert!(dir.path().join(LOCK_FILE_NAME).exists());
        assert_eq!(
            secrets
                .get(SecretScope::App, NAME_STORAGE_KEY)
                .unwrap()
                .map(|k| k.len()),
            Some(STORAGE_KEY_LEN * 2)
        );

        let sealed = storage
            .encrypt_blob("commands", "result_blob", &["https://a.test", "1"], b"envelope")
            .expect("seal");
        assert_eq!(
            storage
                .decrypt_blob("commands", "result_blob", &["https://a.test", "1"], &sealed)
                .expect("open"),
            b"envelope"
        );
    }

    #[test]
    fn a_second_run_reuses_the_same_key_and_database() {
        let dir = tempfile::tempdir().expect("temp dir");
        let secrets = InMemorySecretStore::new();

        let sealed = {
            let storage = Storage::open_in(dir.path(), &secrets).expect("first open");
            storage
                .encrypt_blob("commands", "result_blob", &["https://a.test", "1"], b"envelope")
                .expect("seal")
        };

        let storage = Storage::open_in(dir.path(), &secrets).expect("second open");
        assert_eq!(
            storage
                .decrypt_blob("commands", "result_blob", &["https://a.test", "1"], &sealed)
                .expect("open"),
            b"envelope",
            "a restart must still read what the previous run wrote"
        );
    }

    /// Security review S-35. A database whose key the credential store no longer has is refused —
    /// not given a new key that would start an empty-looking store beside rows nobody can read —
    /// and nothing is created or changed: no key, no new rows.
    #[test]
    fn a_database_without_its_key_is_not_given_a_new_one() {
        let dir = tempfile::tempdir().expect("temp dir");
        let sealed = {
            let storage = Storage::open_in(dir.path(), &InMemorySecretStore::new()).expect("open");
            storage
                .encrypt_blob("commands", "result_blob", &["https://a.test", "1"], b"envelope")
                .expect("seal")
        };
        let before = std::fs::read(dir.path().join(db::DB_FILE_NAME)).expect("the file");

        // Same directory, a credential store that lost the key.
        let secrets = InMemorySecretStore::new();
        let err = Storage::open_in(dir.path(), &secrets).expect_err("refused");
        assert!(matches!(err, StorageError::StorageKeyLost { .. }), "{err}");
        assert_eq!(
            secrets.get(SecretScope::App, NAME_STORAGE_KEY).unwrap(),
            None,
            "no new key was minted"
        );
        assert_eq!(std::fs::read(dir.path().join(db::DB_FILE_NAME)).unwrap(), before);
        // A key of another install still cannot read what was sealed — the AEAD half of design §7.2.
        assert!(matches!(
            db::decrypt_blob(&[7u8; 32], "commands", "result_blob", &["https://a.test", "1"], &sealed),
            Err(StorageError::Crypto)
        ));
    }

    #[test]
    fn without_a_protected_store_the_app_gets_no_storage_at_all() {
        let dir = tempfile::tempdir().expect("temp dir");
        let err = Storage::open_in(dir.path(), &RefusingSecretStore).expect_err("must refuse");

        assert!(matches!(err, StorageError::ProtectedStoreUnavailable(_)));
        assert!(
            !dir.path().join(db::DB_FILE_NAME).exists(),
            "no database is created when the key cannot be had"
        );
    }

    #[test]
    fn a_second_process_on_the_same_directory_is_refused() {
        let dir = tempfile::tempdir().expect("temp dir");
        let secrets = InMemorySecretStore::new();

        let first = Storage::open_in(dir.path(), &secrets).expect("first open");
        let second = Storage::open_in(dir.path(), &secrets);
        assert!(matches!(second, Err(StorageError::AlreadyRunning { .. })));

        drop(first);
        Storage::open_in(dir.path(), &secrets).expect("free once the first is gone");
    }

    #[test]
    fn a_corrupted_key_entry_is_reported_rather_than_replaced() {
        let secrets = InMemorySecretStore::new();
        secrets
            .put(SecretScope::App, NAME_STORAGE_KEY, "not-hex")
            .unwrap();

        let dir = tempfile::tempdir().expect("temp dir");
        assert!(matches!(
            Storage::open_in(dir.path(), &secrets),
            Err(StorageError::MalformedStorageKey)
        ));
    }

    #[test]
    fn hex_round_trips() {
        let bytes: [u8; 4] = [0x00, 0x0f, 0xa5, 0xff];
        assert_eq!(hex_encode(&bytes), "000fa5ff");
        assert_eq!(hex_decode("000fa5ff").unwrap(), bytes);
        assert_eq!(hex_decode("0f0"), None, "odd length");
        assert_eq!(hex_decode("zz"), None, "not hex");
    }
}
