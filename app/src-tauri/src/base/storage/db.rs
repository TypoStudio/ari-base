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

/// One schema step: its number in the store's one version sequence, and its SQL. Append a step;
/// never edit or renumber one that has shipped.
///
/// The base's steps are [`BASE_MIGRATIONS`]; the app's feature brings its own
/// (`feature::AppFeature::migrations`), numbered in the same sequence — the next free number when it
/// is written. Every step is recorded in `schema_migrations` by its number, and an open applies, in
/// order, each step of this build that is not recorded there, so a step numbered below one already
/// applied still runs. Two steps with one number are refused, and so is a file that records a step
/// this build does not have (a later build, or another app's steps).
///
/// Protocol v2 restarted the chain (plan P3 §2.1): one [`SCHEMA_V1`] in a new file, and the v1–v18
/// migrations of the earlier `relay.sqlite3` are gone with it. A database made by an earlier build is
/// a different file, left where it is and never read.
///
/// v2 (plan P4 §6): the tool loop's sealed history, the usage ledger and sealed secrets — one
/// migration, written before the P4 lanes so that none of them edits this file.
///
/// v5 (security review S-47): the last two plaintext columns of `permissions`, sealed. A base step
/// may carry a Rust half ([`BASE_SEALS`]) for what its SQL cannot do without the storage key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Migration {
    pub version: i64,
    pub sql: &'static str,
}

/// The base's schema steps.
pub const BASE_MIGRATIONS: &[Migration] = &[
    Migration { version: 1, sql: SCHEMA_V1 },
    Migration { version: 2, sql: SCHEMA_V2 },
    Migration { version: 5, sql: SCHEMA_V5 },
];

/// The Rust half of a base step: what its SQL cannot do because it needs the storage key — sealing
/// values an earlier step kept in the clear. Runs right after the step's SQL, in its transaction.
type Seal = fn(&Connection, &[u8; 32]) -> Result<(), StorageError>;

/// The base steps that have a Rust half, by number.
const BASE_SEALS: &[(i64, Seal)] = &[(5, seal_v5)];

/// The SQLite file's name inside the app data directory.
pub const DB_FILE_NAME: &str = "agent.sqlite3";

/// AAD label. Distinct from the transport labels (`SITKRELAY-AAD-v1`) so a stored row and a wire
/// envelope can never be swapped for one another. `v2` since the column joined the layout
/// ([`blob_aad`]); nothing sealed under `v1` survives the schema restart.
const BLOB_AAD_LABEL: &[u8] = b"SITKRELAY-DB-v2";

/// AES-256-GCM nonce length.
const NONCE_LEN: usize = 12;

/// What [`encrypt_blob`] adds to a value: the nonce in front and the 128-bit tag behind.
pub const SEAL_OVERHEAD: usize = NONCE_LEN + 16;

/// Opens the database, sets the pragmas, and applies any missing step of the base and the app's
/// feature. `key` is the storage key, for a step that seals what an earlier one kept in the clear.
pub fn open(path: &Path, key: &[u8; 32]) -> Result<Connection, StorageError> {
    open_with(path, crate::feature::app().migrations, key)
}

/// [`open`] with the feature steps `feature`.
pub fn open_with(path: &Path, feature: &[Migration], key: &[u8; 32]) -> Result<Connection, StorageError> {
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
    // S-47: a value sealed in place, a dropped column and a deleted row are overwritten with zeros
    // rather than left readable in the file's free space.
    exec(&conn, "PRAGMA secure_delete=ON")?;

    migrate_with(&conn, feature, key)?;
    Ok(conn)
}

fn exec(conn: &Connection, sql: &str) -> Result<(), StorageError> {
    conn.execute_batch(sql).map_err(|e| StorageError::Sqlite {
        context: sql.lines().next().unwrap_or(sql).to_string(),
        source: e,
    })
}

/// Applies every step of the base and the app's feature that the file has not recorded. Idempotent:
/// running it on an up-to-date database does nothing.
pub fn migrate(conn: &Connection, key: &[u8; 32]) -> Result<(), StorageError> {
    migrate_with(conn, crate::feature::app().migrations, key)
}

/// The base's steps and `feature`'s, in order of their numbers. Two with one number are refused.
pub fn steps(feature: &[Migration]) -> Result<Vec<Migration>, StorageError> {
    let mut steps: Vec<Migration> = BASE_MIGRATIONS.iter().chain(feature).copied().collect();
    steps.sort_by_key(|step| step.version);
    if let Some(pair) = steps.windows(2).find(|pair| pair[0].version == pair[1].version) {
        return Err(StorageError::Schema(format!("two schema steps are numbered v{}", pair[0].version)));
    }
    if let Some(step) = steps.iter().find(|step| step.version < 1) {
        return Err(StorageError::Schema(format!("schema step v{} is not numbered from 1", step.version)));
    }
    Ok(steps)
}

/// [`migrate`] with the feature steps `feature`.
pub fn migrate_with(conn: &Connection, feature: &[Migration], key: &[u8; 32]) -> Result<(), StorageError> {
    let steps = steps(feature)?;
    exec(
        conn,
        "CREATE TABLE IF NOT EXISTS schema_migrations (
             version    INTEGER PRIMARY KEY NOT NULL,
             applied_at TEXT NOT NULL
         )",
    )?;

    let recorded: Vec<i64> = conn
        .prepare("SELECT version FROM schema_migrations ORDER BY version")
        .and_then(|mut stmt| stmt.query_map([], |row| row.get(0))?.collect::<Result<_, _>>())
        .map_err(|e| StorageError::Sqlite {
            context: "read schema version".into(),
            source: e,
        })?;

    if let Some(unknown) = recorded.iter().find(|v| !steps.iter().any(|step| step.version == **v)) {
        // A later build, or another app's steps, wrote this file. Migrating down is not a thing we
        // do; refusing is honest.
        let known = steps.last().map_or(0, |step| step.version);
        return Err(StorageError::Schema(format!(
            "database has schema v{unknown}, which this build does not have (it knows up to v{known})"
        )));
    }

    let mut sealed = false;
    for step in steps.iter().filter(|step| !recorded.contains(&step.version)) {
        // A base step's Rust half. Two steps with one number were refused above, so the number
        // alone says this is the base's step.
        let seal = BASE_SEALS.iter().find(|(version, _)| *version == step.version).map(|(_, seal)| *seal);
        // One transaction per step: a crash halfway must not leave half a schema behind a recorded
        // version.
        exec(conn, "BEGIN IMMEDIATE")?;
        let applied = exec(conn, step.sql)
            .and_then(|()| seal.map_or(Ok(()), |seal| seal(conn, key)))
            .and_then(|()| record(conn, step.version));
        match applied {
            Ok(()) => exec(conn, "COMMIT")?,
            Err(e) => {
                let _ = conn.execute_batch("ROLLBACK");
                return Err(e);
            }
        }
        sealed |= seal.is_some();
    }
    if sealed {
        // What a sealing step replaced is still in the main file until the WAL is copied back over
        // it, and in the WAL's older frames until the WAL is truncated.
        conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
            .map_err(|e| StorageError::Sqlite { context: "PRAGMA wal_checkpoint".into(), source: e })?;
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

/// v2 (plan P4 §6, §2.6, §5.5, §5.6).
///
/// - `model_messages` — an HTTP runner's conversation as the model saw it: each `Message` the tool
///   loop sent or received, whole, in order (`idx` from 0). `events` cannot serve, because the
///   tool-call and tool-result events are trimmed for display. Sealed; read at the start of a turn,
///   appended as it proceeds, deleted with the conversation (`conversations::remove`).
/// - `usage` — the ledger: numbers and ids only, so not sealed. `kind` is `turn` or `ask`; an ask
///   has no conversation or turn. `cost_reported_micros` is the runner's own figure in millionths of
///   a US dollar, NULL when it reported none. Kept 400 days; one writer, `usage::record`.
/// - `secrets` — runner keys, CLI env credentials and window-login tokens, sealed under the storage
///   key with `(scope, name)` as the primary key in the associated data. App-wide like the runners
///   they belong to, so the one table that does not lead with `origin`. The keychain item keeps only
///   what is needed to open this file.
const SCHEMA_V2: &str = "
CREATE TABLE model_messages (
    origin          TEXT NOT NULL REFERENCES origins(origin) ON DELETE CASCADE,
    conversation_id TEXT NOT NULL,
    idx             INTEGER NOT NULL,
    body_blob       BLOB NOT NULL,
    PRIMARY KEY (origin, conversation_id, idx)
);

CREATE TABLE usage (
    origin               TEXT NOT NULL REFERENCES origins(origin) ON DELETE CASCADE,
    conversation_id      TEXT,
    turn_id              TEXT,
    runner_id            TEXT NOT NULL,
    model                TEXT NOT NULL DEFAULT '',
    kind                 TEXT NOT NULL CHECK (kind IN ('turn', 'ask')),
    input                INTEGER NOT NULL DEFAULT 0,
    output               INTEGER NOT NULL DEFAULT 0,
    cache_read           INTEGER NOT NULL DEFAULT 0,
    cache_write          INTEGER NOT NULL DEFAULT 0,
    cost_reported_micros INTEGER,
    at_ms                INTEGER NOT NULL
);
CREATE INDEX usage_by_runner ON usage (runner_id, at_ms);
CREATE INDEX usage_by_time ON usage (at_ms);

CREATE TABLE secrets (
    scope      TEXT NOT NULL,
    name       TEXT NOT NULL,
    value_blob BLOB NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (scope, name)
);
";

/// v5 (security review S-47). The base's next free number when it was written; the app's feature
/// numbers its own steps in the same sequence.
///
/// `permissions.options_json` (the choices offered, with their labels) and `permissions.tool_name`
/// were the table's last plaintext columns. Both become sealed columns, `options_blob` and
/// `tool_name_blob`, with `(origin, permission_id)` in the associated data like the table's other
/// four. Neither is ever compared in SQL — a prompt is found by its ids and read whole — so no
/// lookup column takes their place. The SQL adds the sealed columns; [`seal_v5`] seals what rows
/// already hold and drops the plaintext pair.
const SCHEMA_V5: &str = "
ALTER TABLE permissions ADD COLUMN options_blob BLOB;
ALTER TABLE permissions ADD COLUMN tool_name_blob BLOB;
";

/// v5's Rust half: every row's `options_json` and `tool_name` sealed into the new columns, then the
/// two plaintext columns dropped. `secure_delete` (set in [`open_with`]) zeroes what they held.
fn seal_v5(conn: &Connection, key: &[u8; 32]) -> Result<(), StorageError> {
    let sqlite = |context: &str| {
        let context = context.to_string();
        move |source| StorageError::Sqlite { context, source }
    };
    let rows: Vec<(String, String, String, String)> = conn
        .prepare("SELECT origin, permission_id, options_json, tool_name FROM permissions")
        .and_then(|mut stmt| {
            stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))?
                .collect::<Result<_, _>>()
        })
        .map_err(sqlite("v5: read permissions"))?;
    for (origin, permission_id, options, tool_name) in rows {
        let pk = [origin.as_str(), permission_id.as_str()];
        let options_blob = encrypt_blob(key, "permissions", "options_blob", &pk, options.as_bytes())?;
        let tool_name_blob = encrypt_blob(key, "permissions", "tool_name_blob", &pk, tool_name.as_bytes())?;
        conn.execute(
            "UPDATE permissions SET options_blob = ?3, tool_name_blob = ?4
              WHERE origin = ?1 AND permission_id = ?2",
            rusqlite::params![origin, permission_id, options_blob, tool_name_blob],
        )
        .map_err(sqlite("v5: seal a permission"))?;
    }
    exec(
        conn,
        "ALTER TABLE permissions DROP COLUMN options_json;
         ALTER TABLE permissions DROP COLUMN tool_name;",
    )
}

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

    /// The storage key the schema tests open with.
    const KEY: [u8; 32] = [9; 32];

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

    /// The base's tables, which every build has.
    const BASE_TABLES: [&str; 11] = [
        "attachments",
        "commands",
        "conversations",
        "events",
        "model_messages",
        "origins",
        "permissions",
        "schema_migrations",
        "secrets",
        "usage",
        "workspaces",
    ];

    fn versions(conn: &Connection) -> Vec<i64> {
        conn.prepare("SELECT version FROM schema_migrations ORDER BY version")
            .expect("prepare")
            .query_map([], |r| r.get(0))
            .expect("query")
            .collect::<Result<_, _>>()
            .expect("rows")
    }

    /// A file holding `steps` and nothing else, as an earlier build left it.
    fn left_at(path: &Path, steps: &[Migration]) {
        let conn = Connection::open(path).expect("raw open");
        exec(&conn, "PRAGMA foreign_keys=ON").expect("fk");
        exec(
            &conn,
            "CREATE TABLE schema_migrations (version INTEGER PRIMARY KEY NOT NULL, applied_at TEXT NOT NULL)",
        )
        .expect("migrations table");
        for step in steps {
            exec(&conn, step.sql).expect("schema");
            record(&conn, step.version).expect("record");
        }
    }

    #[test]
    fn migration_creates_the_schema_on_an_empty_directory_and_reruns_clean() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join(DB_FILE_NAME);

        let conn = open_with(&path, &[], &KEY).expect("first open");
        assert_eq!(table_names(&conn), BASE_TABLES);
        // Plan P3 §2.2: every table leads with `origin`, and the plaintext columns the restart
        // dropped or sealed are gone. `secrets` is app-wide, like the runners it holds keys for.
        for table in ["attachments", "commands", "conversations", "events", "model_messages", "permissions", "usage", "workspaces"] {
            assert_eq!(columns(&conn, table)[0], "origin", "{table}");
        }
        assert_eq!(columns(&conn, "secrets"), ["scope", "name", "value_blob", "updated_at"]);
        assert_eq!(columns(&conn, "model_messages"), ["origin", "conversation_id", "idx", "body_blob"]);
        assert!(!columns(&conn, "conversations").iter().any(|c| matches!(
            c.as_str(),
            "kind" | "project_id" | "issue_id" | "shared" | "account_user_id"
        )));
        assert!(columns(&conn, "conversations").contains(&"context_blob".to_string()));
        assert!(!columns(&conn, "permissions").iter().any(|c| matches!(
            c.as_str(),
            "summary" | "expires_at" | "options_json" | "tool_name"
        )));
        assert!(!columns(&conn, "workspaces").iter().any(|c| c == "meta_json" || c == "org_id"));
        assert!(!columns(&conn, "attachments").iter().any(|c| c == "name"));
        assert_eq!(versions(&conn), [1, 2, 5]);

        // Idempotent in the same connection and across a reopen: neither adds a second row.
        migrate_with(&conn, &[], &KEY).expect("rerun in place");
        drop(conn);
        let conn = open_with(&path, &[], &KEY).expect("reopen");
        migrate_with(&conn, &[], &KEY).expect("rerun after reopen");
        assert_eq!(versions(&conn), [1, 2, 5]);
        assert_eq!(table_names(&conn), BASE_TABLES);
    }

    /// A feature's steps run after the base's, in the one sequence, and are recorded like them.
    #[test]
    fn a_features_steps_join_the_one_sequence() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join(DB_FILE_NAME);
        let feature = crate::feature::TEST_FEATURE.migrations;
        let conn = open_with(&path, feature, &KEY).expect("open");
        assert_eq!(versions(&conn), [1, 2, 3, 5]);
        let mut tables: Vec<&str> = BASE_TABLES.to_vec();
        tables.push("cards");
        tables.sort_unstable();
        assert_eq!(table_names(&conn), tables);
        drop(conn);
        // A base-only file gains the feature's step on its next open, and keeps its rows.
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join(DB_FILE_NAME);
        left_at(&path, &BASE_MIGRATIONS[..2]);
        with_origins(&Connection::open(&path).expect("raw"), &["https://a.test"]);
        let conn = open_with(&path, feature, &KEY).expect("open migrates");
        assert_eq!(versions(&conn), [1, 2, 3, 5]);
        let origins: i64 = conn.query_row("SELECT COUNT(*) FROM origins", [], |r| r.get(0)).expect("count");
        assert_eq!(origins, 1);
    }

    /// The steps are a set, not a high-water mark: a step numbered below one the file already has is
    /// still applied, once.
    #[test]
    fn a_step_below_the_highest_recorded_one_still_runs() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join(DB_FILE_NAME);
        let late = [Migration { version: 7, sql: "CREATE TABLE late (id TEXT PRIMARY KEY NOT NULL);" }];
        open_with(&path, &late, &KEY).expect("open at v7");
        let both = [late[0], Migration { version: 6, sql: "CREATE TABLE gap (id TEXT PRIMARY KEY NOT NULL);" }];
        let conn = open_with(&path, &both, &KEY).expect("reopen");
        assert_eq!(versions(&conn), [1, 2, 5, 6, 7]);
        assert!(table_names(&conn).contains(&"gap".to_string()));
        drop(conn);
        assert_eq!(versions(&open_with(&path, &both, &KEY).expect("again")), [1, 2, 5, 6, 7]);
    }

    /// Two steps with one number, or a feature step numbered like the base's, are refused before the
    /// file is touched.
    #[test]
    fn two_steps_with_one_number_are_refused() {
        let twice = [Migration { version: 3, sql: "SELECT 1;" }, Migration { version: 3, sql: "SELECT 2;" }];
        assert!(matches!(steps(&twice), Err(StorageError::Schema(_))));
        let shadow = [Migration { version: 2, sql: "SELECT 1;" }];
        assert!(matches!(steps(&shadow), Err(StorageError::Schema(_))));
        assert!(matches!(steps(&[Migration { version: 0, sql: "SELECT 1;" }]), Err(StorageError::Schema(_))));
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join(DB_FILE_NAME);
        assert!(matches!(open_with(&path, &twice, &KEY), Err(StorageError::Schema(_))));
        assert_eq!(steps(&[]).expect("base").iter().map(|s| s.version).collect::<Vec<_>>(), [1, 2, 5]);
    }

    /// A file made by the P3 build (schema v1) gains the three v2 tables on its next open, keeps its
    /// rows, and records v2 once.
    #[test]
    fn a_v1_database_gains_the_v2_tables_and_keeps_its_rows() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join(DB_FILE_NAME);
        left_at(&path, &BASE_MIGRATIONS[..1]);
        with_origins(&Connection::open(&path).expect("raw"), &["https://a.test"]);
        let conn = open_with(&path, &[], &KEY).expect("open migrates");
        assert_eq!(versions(&conn), [1, 2, 5]);
        let origins: i64 = conn
            .query_row("SELECT COUNT(*) FROM origins", [], |r| r.get(0))
            .expect("count");
        assert_eq!(origins, 1, "v1 rows survive");
        for table in ["model_messages", "usage", "secrets"] {
            assert!(table_names(&conn).contains(&table.to_string()), "{table}");
        }
    }

    /// S-47. A v2 file whose permission rows hold their options and tool name in the clear opens with
    /// both sealed under the row's own key and column, the plaintext columns gone, and neither value
    /// left anywhere in the folder — the database, its WAL or its free pages.
    #[test]
    fn v5_seals_the_permissions_left_in_the_clear_by_v2() {
        const OPTIONS: &str = r#"[{"optionId":"allow","label":"OPTIONS-CANARY-5e1a"}]"#;
        const TOOL: &str = "TOOL-CANARY-c07d";
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join(DB_FILE_NAME);
        left_at(&path, &BASE_MIGRATIONS[..2]);
        {
            let raw = Connection::open(&path).expect("raw");
            with_origins(&raw, &["https://a.test"]);
            raw.execute(
                "INSERT INTO permissions (origin, permission_id, conversation_id, request_hash, options_json, tool_name)
                 VALUES ('https://a.test', 'perm-1', 'conv-1', 'h', ?1, ?2)",
                rusqlite::params![OPTIONS, TOOL],
            )
            .expect("a v2 row");
        }
        let in_clear = |canary: &str| {
            std::fs::read_dir(dir.path())
                .expect("dir")
                .flatten()
                .filter(|e| std::fs::read(e.path()).unwrap_or_default().windows(canary.len()).any(|w| w == canary.as_bytes()))
                .map(|e| e.path())
                .collect::<Vec<_>>()
        };
        assert_eq!(in_clear(TOOL).len(), 1, "the v2 file holds it in clear before the step");

        let conn = open_with(&path, &[], &KEY).expect("open migrates");
        assert_eq!(versions(&conn), [1, 2, 5]);
        let cols = columns(&conn, "permissions");
        assert!(!cols.iter().any(|c| c == "options_json" || c == "tool_name"), "{cols:?}");
        let (options, tool): (Vec<u8>, Vec<u8>) = conn
            .query_row("SELECT options_blob, tool_name_blob FROM permissions", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .expect("the sealed pair");
        let pk = ["https://a.test", "perm-1"];
        assert_eq!(decrypt_blob(&KEY, "permissions", "options_blob", &pk, &options).unwrap(), OPTIONS.as_bytes());
        assert_eq!(decrypt_blob(&KEY, "permissions", "tool_name_blob", &pk, &tool).unwrap(), TOOL.as_bytes());
        assert!(matches!(decrypt_blob(&KEY, "permissions", "options_blob", &pk, &tool), Err(StorageError::Crypto)));
        for canary in [TOOL, "OPTIONS-CANARY-5e1a"] {
            assert_eq!(in_clear(canary), Vec::<std::path::PathBuf>::new(), "{canary} after the step");
        }
        drop(conn);
        for canary in [TOOL, "OPTIONS-CANARY-5e1a"] {
            assert_eq!(in_clear(canary), Vec::<std::path::PathBuf>::new(), "{canary} after close");
        }
    }

    /// The ledger's `kind` is one of two words, and removing an origin takes its history and its
    /// ledger rows with it, as it does every other row of that origin.
    #[test]
    fn the_v2_tables_hang_off_their_origin() {
        let dir = tempfile::tempdir().expect("temp dir");
        let conn = open_with(&dir.path().join(DB_FILE_NAME), &[], &KEY).expect("open");
        with_origins(&conn, &["https://a.test"]);
        conn.execute(
            "INSERT INTO model_messages (origin, conversation_id, idx, body_blob)
             VALUES ('https://a.test', 'conv-1', 0, x'00')",
            [],
        )
        .expect("insert message");
        conn.execute(
            "INSERT INTO usage (origin, runner_id, kind, input, output, at_ms)
             VALUES ('https://a.test', 'rnr-1', 'ask', 3, 4, 1)",
            [],
        )
        .expect("insert usage");
        assert!(conn
            .execute(
                "INSERT INTO usage (origin, runner_id, kind, at_ms) VALUES ('https://a.test', 'rnr-1', 'chat', 1)",
                [],
            )
            .is_err());
        conn.execute("DELETE FROM origins WHERE origin = 'https://a.test'", [])
            .expect("delete origin");
        for table in ["model_messages", "usage"] {
            let left: i64 = conn
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
                .expect("count");
            assert_eq!(left, 0, "{table}");
        }
    }

    /// A file that records a step this build does not have — written by a later build, or by a build
    /// with other feature steps — is refused rather than opened as if it were this one's.
    #[test]
    fn a_database_with_a_step_this_build_lacks_is_refused() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join(DB_FILE_NAME);
        let conn = open_with(&path, &[], &KEY).expect("open");
        conn.execute(
            "INSERT INTO schema_migrations (version, applied_at) VALUES (?1, datetime('now'))",
            rusqlite::params![99],
        )
        .expect("a newer version");
        drop(conn);
        assert!(matches!(open_with(&path, &[], &KEY), Err(StorageError::Schema(_))));

        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join(DB_FILE_NAME);
        drop(open_with(&path, crate::feature::TEST_FEATURE.migrations, &KEY).expect("with the feature"));
        assert!(matches!(open_with(&path, &[], &KEY), Err(StorageError::Schema(_))), "the feature's step is not this build's");
    }

    #[test]
    fn pragmas_are_set() {
        let dir = tempfile::tempdir().expect("temp dir");
        let conn = open_with(&dir.path().join(DB_FILE_NAME), &[], &KEY).expect("open");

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
        let conn = open_with(&dir.path().join(DB_FILE_NAME), &[], &KEY).expect("open");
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
        let conn = open_with(&dir.path().join(DB_FILE_NAME), &[], &KEY).expect("open");
        with_origins(&conn, &["https://a.test", "https://b.test"]);
        let insert = |origin: &str, id: &str| {
            conn.execute(
                "INSERT INTO workspaces (origin, workspace_id, key, registered_at)
                 VALUES (?1, ?2, 'cards', '2026-09-11T00:00:00Z')",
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
        let conn = open_with(&dir.path().join(DB_FILE_NAME), &[], &KEY).expect("open");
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
