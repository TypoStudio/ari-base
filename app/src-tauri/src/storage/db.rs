//! The SQLite file and the encryption of everything business-shaped inside it.
//!
//! D4 picks plain `rusqlite` (bundled SQLite) over SQLCipher: the file itself is not encrypted, the
//! columns that carry work data are. That keeps the dependency set small and, more importantly,
//! keeps the key in the OS credential store rather than in a passphrase the app would have to hold
//! anyway. The metadata columns stay in the clear on purpose — they are what the app queries on
//! (which deployment, which conversation, which sequence number) and encrypting them would buy
//! nothing that the credential store does not already gate.
//!
//! Every `*_blob` column goes through `encrypt_blob`/`decrypt_blob`.

use std::path::Path;

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use rusqlite::Connection;

use super::{random_bytes, StorageError};

/// Schema version this build expects. Bump it and append a migration; never edit an applied one.
///
/// Protocol v2 restarted the chain (plan P3 §2.1): one [`SCHEMA_V1`] in a new file, and the v1–v18
/// migrations of the earlier `relay.sqlite3` are gone with it. A database made by an earlier build is
/// a different file, left where it is and never read.
pub const SCHEMA_VERSION: i64 = 1;

/// The SQLite file's name inside the app data directory.
pub const DB_FILE_NAME: &str = "agent.sqlite3";

/// AAD label. Distinct from the transport labels (`SITKRELAY-AAD-v1`) so a stored row and a wire
/// envelope can never be swapped for one another. `v2` since the column joined the layout
/// ([`blob_aad`]); nothing sealed under `v1` survives the schema restart.
const BLOB_AAD_LABEL: &[u8] = b"SITKRELAY-DB-v2";

/// AES-256-GCM nonce length.
const NONCE_LEN: usize = 12;

/// Opens the database, sets the pragmas, and applies any missing migrations.
pub fn open(path: &Path) -> Result<Connection, StorageError> {
    // Security review S-20: created owner-only rather than by SQLite under the umask, which gives
    // its `-wal` and `-shm` the same mode. An existing file keeps its own; a failure here is left
    // for `Connection::open` to report.
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let _ = std::fs::OpenOptions::new().append(true).create(true).mode(0o600).open(path);
    }
    let conn = Connection::open(path).map_err(|e| StorageError::Sqlite {
        context: format!("open {}", path.display()),
        source: e,
    })?;

    // WAL: the transport loop writes events while the tray/settings read; WAL lets those overlap
    // instead of blocking each other, and it survives a power loss without a separate journal file
    // to clean up.
    let mode: String = conn
        .query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))
        .map_err(|e| StorageError::Sqlite {
            context: "PRAGMA journal_mode=WAL".into(),
            source: e,
        })?;
    if !mode.eq_ignore_ascii_case("wal") {
        return Err(StorageError::Schema(format!(
            "journal_mode stayed {mode} instead of WAL"
        )));
    }

    // Off by default in SQLite, and the schema below leans on it: everything hangs off `origins`,
    // so removing an origin has to take its rows with it.
    exec(&conn, "PRAGMA foreign_keys=ON")?;
    // A busy second writer waits rather than failing outright. The lock file keeps this to threads
    // of one process, but the WAL checkpointer counts as a writer too.
    exec(&conn, "PRAGMA busy_timeout=5000")?;

    migrate(&conn)?;
    Ok(conn)
}

fn exec(conn: &Connection, sql: &str) -> Result<(), StorageError> {
    conn.execute_batch(sql).map_err(|e| StorageError::Sqlite {
        context: sql.lines().next().unwrap_or(sql).to_string(),
        source: e,
    })
}

/// Applies every migration above the recorded version. Idempotent: running it on an up-to-date
/// database does nothing.
pub fn migrate(conn: &Connection) -> Result<(), StorageError> {
    exec(
        conn,
        "CREATE TABLE IF NOT EXISTS schema_migrations (
             version    INTEGER PRIMARY KEY NOT NULL,
             applied_at TEXT NOT NULL
         )",
    )?;

    let current: i64 = conn
        .query_row(
            "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
            [],
            |row| row.get(0),
        )
        .map_err(|e| StorageError::Sqlite {
            context: "read schema version".into(),
            source: e,
        })?;

    if current > SCHEMA_VERSION {
        // A newer build wrote this file. Migrating down is not a thing we do; refusing is honest.
        return Err(StorageError::Schema(format!(
            "database is at schema v{current}, this build knows v{SCHEMA_VERSION}"
        )));
    }

    if current < 1 {
        // One transaction: a crash halfway must not leave half a schema behind a recorded v1.
        exec(conn, "BEGIN IMMEDIATE")?;
        let applied = exec(conn, SCHEMA_V1).and_then(|()| record(conn, 1));
        match applied {
            Ok(()) => exec(conn, "COMMIT")?,
            Err(e) => {
                let _ = conn.execute_batch("ROLLBACK");
                return Err(e);
            }
        }
    }

    Ok(())
}

fn record(conn: &Connection, version: i64) -> Result<(), StorageError> {
    conn.execute(
        "INSERT INTO schema_migrations (version, applied_at) VALUES (?1, datetime('now'))",
        rusqlite::params![version],
    )
    .map_err(|e| StorageError::Sqlite {
        context: format!("record migration v{version}"),
        source: e,
    })?;
    Ok(())
}

/// v1 of the restarted chain (plan P3 §2.2).
///
/// Every table but `schema_migrations` leads with `origin`, the page origin the protocol calls
/// `deploymentId`: two origins can hand out the same conversation or command id without meeting,
/// and removing an origin takes its rows with it. Timestamps are ISO-8601 text. Every `*_blob` is
/// sealed by [`encrypt_blob`] with its table, column and primary key in the associated data.
///
/// Not created, and why: `outbox` (never written in production), `record_keys` and
/// `record_command_seq` (no reader), `trusted_origins` (T3 adds it with its code;
/// `origins.trust_kind` is the seam).
const SCHEMA_V1: &str = "
CREATE TABLE origins (
    origin     TEXT PRIMARY KEY NOT NULL,
    label      TEXT NOT NULL,
    trust_kind TEXT NOT NULL CHECK (trust_kind IN ('bundled', 'standalone', 'server')),
    added_at   TEXT NOT NULL
);

-- `run_path` is chosen once at conversation.start from the runner (plan P3 §1.7). `start_blob` is
-- what the start said; `context_blob` the page's `context` and `instructions`, NULL when both are
-- absent.
CREATE TABLE conversations (
    origin          TEXT NOT NULL REFERENCES origins(origin) ON DELETE CASCADE,
    conversation_id TEXT NOT NULL,
    run_path        TEXT NOT NULL CHECK (run_path IN ('resident', 'oneshot')),
    revision        INTEGER NOT NULL DEFAULT 0,
    generation      INTEGER NOT NULL DEFAULT 0,
    session_id      TEXT,
    start_blob      BLOB,
    context_blob    BLOB,
    created_at      TEXT NOT NULL,
    updated_at      TEXT NOT NULL,
    PRIMARY KEY (origin, conversation_id)
);
CREATE INDEX conversations_by_session ON conversations (origin, session_id);

-- The de-duplication store, keyed by the (origin, commandId) pair, so a resend finds the recorded
-- result instead of running twice.
CREATE TABLE commands (
    origin            TEXT NOT NULL REFERENCES origins(origin) ON DELETE CASCADE,
    command_id        TEXT NOT NULL,
    conversation_id   TEXT NOT NULL,
    client_request_id TEXT,
    received_at       TEXT NOT NULL,
    state             TEXT NOT NULL,
    result_blob       BLOB,
    PRIMARY KEY (origin, command_id)
);

-- Runtime events in the per-conversation, per-generation order the protocol calls `inner.seq`. The
-- primary key doubles as the `?after=` cursor index.
CREATE TABLE events (
    origin          TEXT NOT NULL REFERENCES origins(origin) ON DELETE CASCADE,
    conversation_id TEXT NOT NULL,
    generation      INTEGER NOT NULL,
    seq             INTEGER NOT NULL,
    kind            TEXT NOT NULL,
    payload_blob    BLOB NOT NULL,
    created_at      TEXT NOT NULL,
    PRIMARY KEY (origin, conversation_id, generation, seq)
);

-- Permission prompts. `permission_id` is the opaque id handed to the page; the CLI's own request id
-- is sealed in `internal_ref_blob`.
CREATE TABLE permissions (
    origin            TEXT NOT NULL REFERENCES origins(origin) ON DELETE CASCADE,
    permission_id     TEXT NOT NULL,
    conversation_id   TEXT NOT NULL,
    turn_id           TEXT NOT NULL DEFAULT '',
    request_hash      TEXT NOT NULL,
    options_json      TEXT NOT NULL,
    tool_name         TEXT NOT NULL DEFAULT '',
    summary_blob      BLOB,
    internal_ref_blob BLOB,
    questions_blob    BLOB,
    native            INTEGER NOT NULL DEFAULT 0,
    decision          TEXT,
    option_id         TEXT,
    expires_at_ms     INTEGER,
    decided_at        TEXT,
    PRIMARY KEY (origin, permission_id)
);
CREATE INDEX permissions_by_conversation ON permissions (origin, conversation_id, decision);

-- Working folders, keyed by the page's own `key` within its origin (plan P3 §3.2). The folder is
-- `root_blob`; the defaults (runner, model, effort, extra prompt) are `meta_blob`.
CREATE TABLE workspaces (
    origin        TEXT NOT NULL REFERENCES origins(origin) ON DELETE CASCADE,
    workspace_id  TEXT NOT NULL,
    key           TEXT NOT NULL,
    root_blob     BLOB,
    meta_blob     BLOB,
    registered_at TEXT NOT NULL,
    PRIMARY KEY (origin, workspace_id)
);
CREATE UNIQUE INDEX workspaces_by_key ON workspaces (origin, key);

-- Uploaded and picked files. The bytes are on disk at `path` (a runner opens them by path); the
-- file name the page gave is sealed.
CREATE TABLE attachments (
    origin          TEXT NOT NULL REFERENCES origins(origin) ON DELETE CASCADE,
    attachment_id   TEXT NOT NULL,
    conversation_id TEXT NOT NULL,
    name_blob       BLOB NOT NULL,
    mime            TEXT NOT NULL,
    size            INTEGER NOT NULL,
    sha256          TEXT NOT NULL,
    received_chunks INTEGER NOT NULL DEFAULT 0,
    chunk_count     INTEGER NOT NULL,
    path            TEXT NOT NULL,
    created_at      TEXT NOT NULL,
    PRIMARY KEY (origin, attachment_id)
);
CREATE INDEX attachments_by_conversation ON attachments (origin, conversation_id);
";

/// Associated data for one blob: the label, the table, the column and the row's primary key, each
/// length-prefixed so the pieces cannot run together.
///
/// This is what stops a blob from being moved. Copy `events.payload_blob` into another
/// conversation's row, a `commands.result_blob` into another table, or one column of a row into
/// another column of the same row (`permissions` has four sealed columns), and the AAD no longer
/// matches what was sealed, so the tag check fails and the value reads as corrupt rather than as
/// someone else's data.
fn blob_aad(table: &str, column: &str, primary_key: &[&str]) -> Vec<u8> {
    let mut out = Vec::from(BLOB_AAD_LABEL);
    put_part(&mut out, table.as_bytes());
    put_part(&mut out, column.as_bytes());
    for part in primary_key {
        put_part(&mut out, part.as_bytes());
    }
    out
}

fn put_part(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u64).to_be_bytes());
    out.extend_from_slice(bytes);
}

/// Seals a column value. The stored form is `nonce ‖ ciphertext ‖ tag`.
///
/// Same AEAD as the transport (`relay-crypto-decision.md`: AES-256-GCM, 96-bit nonce, 128-bit tag),
/// but the nonce is **random per row** rather than the `direction ‖ seq` counter used on the wire.
/// At rest there is no counter to reuse: rows are rewritten in place, deleted and re-inserted, and
/// restored from a backup, so any counter the app kept would eventually repeat under the same key.
/// A fresh 96-bit random nonce per sealing has a birthday bound near 2^32 sealings for one key —
/// far beyond what one install writes, and the storage key is rotatable if that ever changes.
pub fn encrypt_blob(
    key: &[u8; 32],
    table: &str,
    column: &str,
    primary_key: &[&str],
    plaintext: &[u8],
) -> Result<Vec<u8>, StorageError> {
    let cipher = Aes256Gcm::new_from_slice(key).map_err(|_| StorageError::Crypto)?;
    let nonce_bytes: [u8; NONCE_LEN] = random_bytes();
    let aad = blob_aad(table, column, primary_key);

    let ciphertext = cipher
        .encrypt(
            Nonce::from_slice(&nonce_bytes),
            Payload {
                msg: plaintext,
                aad: &aad,
            },
        )
        .map_err(|_| StorageError::Crypto)?;

    let mut out = Vec::with_capacity(NONCE_LEN + ciphertext.len());
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

/// Opens a column value sealed by `encrypt_blob`. Fails on a wrong key, a different table, column
/// or primary key, or any edit to the stored bytes.
pub fn decrypt_blob(
    key: &[u8; 32],
    table: &str,
    column: &str,
    primary_key: &[&str],
    blob: &[u8],
) -> Result<Vec<u8>, StorageError> {
    if blob.len() < NONCE_LEN {
        return Err(StorageError::Crypto);
    }
    let (nonce_bytes, ciphertext) = blob.split_at(NONCE_LEN);
    let cipher = Aes256Gcm::new_from_slice(key).map_err(|_| StorageError::Crypto)?;
    let aad = blob_aad(table, column, primary_key);

    cipher
        .decrypt(
            Nonce::from_slice(nonce_bytes),
            Payload {
                msg: ciphertext,
                aad: &aad,
            },
        )
        .map_err(|_| StorageError::Crypto)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(fill: u8) -> [u8; 32] {
        [fill; 32]
    }

    fn columns(conn: &Connection, table: &str) -> Vec<String> {
        let mut stmt = conn
            .prepare(&format!("PRAGMA table_info({table})"))
            .expect("prepare");
        stmt.query_map([], |row| row.get::<_, String>(1))
            .expect("query")
            .collect::<Result<Vec<_>, _>>()
            .expect("rows")
    }

    fn table_names(conn: &Connection) -> Vec<String> {
        let mut stmt = conn
            .prepare("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")
            .expect("prepare");
        let names = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .expect("query")
            .collect::<Result<Vec<_>, _>>()
            .expect("rows");
        names
    }

    #[test]
    fn migration_creates_the_schema_on_an_empty_directory_and_reruns_clean() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join(DB_FILE_NAME);

        let conn = open(&path).expect("first open");
        let mut expected = vec![
            "attachments",
            "commands",
            "conversations",
            "events",
            "origins",
            "permissions",
            "schema_migrations",
            "workspaces",
        ];
        expected.sort_unstable();
        assert_eq!(table_names(&conn), expected);
        // Plan P3 §2.2: every table leads with `origin`, and the plaintext columns the restart
        // dropped or sealed are gone.
        for table in ["attachments", "commands", "conversations", "events", "permissions", "workspaces"] {
            assert_eq!(columns(&conn, table)[0], "origin", "{table}");
        }
        assert!(!columns(&conn, "conversations").iter().any(|c| matches!(
            c.as_str(),
            "kind" | "project_id" | "issue_id" | "shared" | "account_user_id"
        )));
        assert!(columns(&conn, "conversations").contains(&"context_blob".to_string()));
        assert!(!columns(&conn, "permissions").iter().any(|c| c == "summary" || c == "expires_at"));
        assert!(!columns(&conn, "workspaces").iter().any(|c| c == "meta_json" || c == "org_id"));
        assert!(!columns(&conn, "attachments").iter().any(|c| c == "name"));

        let version: i64 = conn
            .query_row("SELECT MAX(version) FROM schema_migrations", [], |r| {
                r.get(0)
            })
            .expect("version");
        assert_eq!(version, SCHEMA_VERSION);

        // Idempotent in the same connection and across a reopen: neither adds a second v1 row.
        migrate(&conn).expect("rerun in place");
        drop(conn);
        let conn = open(&path).expect("reopen");
        migrate(&conn).expect("rerun after reopen");
        let applied: i64 = conn
            .query_row("SELECT COUNT(*) FROM schema_migrations", [], |r| r.get(0))
            .expect("count");
        assert_eq!(applied, SCHEMA_VERSION);
        assert_eq!(table_names(&conn), expected);
    }

    /// A file written by a later build is refused rather than opened as if it were this one's.
    #[test]
    fn a_database_from_a_newer_build_is_refused() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join(DB_FILE_NAME);
        let conn = open(&path).expect("open");
        conn.execute(
            "INSERT INTO schema_migrations (version, applied_at) VALUES (?1, datetime('now'))",
            rusqlite::params![SCHEMA_VERSION + 1],
        )
        .expect("a newer version");
        drop(conn);
        assert!(matches!(open(&path), Err(StorageError::Schema(_))));
    }

    #[test]
    fn pragmas_are_set() {
        let dir = tempfile::tempdir().expect("temp dir");
        let conn = open(&dir.path().join(DB_FILE_NAME)).expect("open");

        let mode: String = conn
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .expect("journal_mode");
        assert!(mode.eq_ignore_ascii_case("wal"), "journal_mode={mode}");

        let fk: i64 = conn
            .query_row("PRAGMA foreign_keys", [], |r| r.get(0))
            .expect("foreign_keys");
        assert_eq!(fk, 1);
    }

    #[test]
    fn a_blob_round_trips() {
        let pk = ["https://a.test", "c1", "0", "7"];
        let sealed = encrypt_blob(&key(1), "events", "payload_blob", &pk, b"hello").expect("encrypt");
        assert_ne!(&sealed[NONCE_LEN..], b"hello", "payload is not stored bare");

        let opened = decrypt_blob(&key(1), "events", "payload_blob", &pk, &sealed).expect("decrypt");
        assert_eq!(opened, b"hello");
    }

    #[test]
    fn two_sealings_of_the_same_value_differ() {
        // Random nonces, so the stored bytes must not repeat — otherwise equal ciphertexts would
        // tell an onlooker that two rows hold the same value.
        let pk = ["https://a.test", "cmd-1"];
        let a = encrypt_blob(&key(1), "commands", "result_blob", &pk, b"same").unwrap();
        let b = encrypt_blob(&key(1), "commands", "result_blob", &pk, b"same").unwrap();
        assert_ne!(a, b);
    }

    #[test]
    fn a_different_key_cannot_open_it() {
        let pk = ["https://a.test", "cmd-1"];
        let sealed = encrypt_blob(&key(1), "commands", "result_blob", &pk, b"secret").unwrap();
        let opened = decrypt_blob(&key(2), "commands", "result_blob", &pk, &sealed);
        assert!(matches!(opened, Err(StorageError::Crypto)));
    }

    #[test]
    fn a_blob_moved_to_another_row_column_or_table_cannot_be_opened() {
        let sealed = encrypt_blob(
            &key(1),
            "events",
            "payload_blob",
            &["https://a.test", "conv-1", "0", "7"],
            b"payload",
        )
        .unwrap();
        let open = |table: &str, column: &str, pk: &[&str], blob: &[u8]| {
            decrypt_blob(&key(1), table, column, pk, blob)
        };

        // Same key, same table, another conversation.
        assert!(matches!(
            open("events", "payload_blob", &["https://a.test", "conv-2", "0", "7"], &sealed),
            Err(StorageError::Crypto)
        ));
        // Same key, same row identity, another origin.
        assert!(matches!(
            open("events", "payload_blob", &["https://b.test", "conv-1", "0", "7"], &sealed),
            Err(StorageError::Crypto)
        ));
        // Same key, same primary key, another table.
        assert!(matches!(
            open("commands", "payload_blob", &["https://a.test", "conv-1", "0", "7"], &sealed),
            Err(StorageError::Crypto)
        ));
        // Plan P3 §2.3: same key, same table, same row — another column. `permissions` has four
        // sealed columns, and a summary must not be readable as the CLI's request id.
        let pk = ["https://a.test", "perm-1"];
        let summary = encrypt_blob(&key(1), "permissions", "summary_blob", &pk, b"yarn build").unwrap();
        assert!(matches!(
            open("permissions", "internal_ref_blob", &pk, &summary),
            Err(StorageError::Crypto)
        ));
        assert_eq!(open("permissions", "summary_blob", &pk, &summary).unwrap(), b"yarn build");
        // A truncated blob is refused rather than panicking on the split.
        assert!(matches!(
            open("events", "payload_blob", &["https://a.test"], &sealed[..8]),
            Err(StorageError::Crypto)
        ));
    }

    fn with_origins(conn: &Connection, origins: &[&str]) {
        for origin in origins {
            conn.execute(
                "INSERT INTO origins (origin, label, trust_kind, added_at)
                 VALUES (?1, ?1, 'server', '2026-09-11T00:00:00Z')",
                rusqlite::params![origin],
            )
            .expect("insert origin");
        }
    }

    #[test]
    fn a_command_id_is_unique_per_origin_not_globally() {
        let dir = tempfile::tempdir().expect("temp dir");
        let conn = open(&dir.path().join(DB_FILE_NAME)).expect("open");
        with_origins(&conn, &["https://a.test", "https://b.test"]);

        let insert_command = |origin: &str| {
            conn.execute(
                "INSERT INTO commands
                     (origin, command_id, conversation_id, client_request_id, received_at, state)
                 VALUES (?1, 'cmd-1', 'conv-1', 'req-1', '2026-09-11T00:00:00Z', 'received')",
                rusqlite::params![origin],
            )
        };

        insert_command("https://a.test").expect("first insert");
        // The same command id under another origin is a different command.
        insert_command("https://b.test").expect("same command id, other origin");
        // ...but a resend under the same origin hits the primary key, which is the de-duplication.
        let again = insert_command("https://a.test");
        assert!(again.is_err(), "duplicate (origin, command) accepted");
    }

    /// Plan P3 §2.2: a workspace key is unique within its origin, not across origins.
    #[test]
    fn a_workspace_key_is_unique_per_origin() {
        let dir = tempfile::tempdir().expect("temp dir");
        let conn = open(&dir.path().join(DB_FILE_NAME)).expect("open");
        with_origins(&conn, &["https://a.test", "https://b.test"]);
        let insert = |origin: &str, id: &str| {
            conn.execute(
                "INSERT INTO workspaces (origin, workspace_id, key, registered_at)
                 VALUES (?1, ?2, 'notes', '2026-09-11T00:00:00Z')",
                rusqlite::params![origin, id],
            )
        };
        insert("https://a.test", "wks_a").expect("first");
        insert("https://b.test", "wks_b").expect("the same key under another origin");
        assert!(insert("https://a.test", "wks_c").is_err(), "a second row for the same key");
    }

    #[test]
    fn deleting_an_origin_takes_its_rows_with_it() {
        let dir = tempfile::tempdir().expect("temp dir");
        let conn = open(&dir.path().join(DB_FILE_NAME)).expect("open");
        with_origins(&conn, &["https://a.test"]);
        conn.execute(
            "INSERT INTO commands (origin, command_id, conversation_id, received_at, state)
             VALUES ('https://a.test', 'cmd-1', 'conv-1', '2026-09-11T00:00:00Z', 'received')",
            [],
        )
        .expect("insert command row");

        conn.execute("DELETE FROM origins WHERE origin = 'https://a.test'", [])
            .expect("delete origin");

        let left: i64 = conn
            .query_row("SELECT COUNT(*) FROM commands", [], |r| r.get(0))
            .expect("count");
        assert_eq!(left, 0, "foreign_keys=ON should cascade");
    }
}
