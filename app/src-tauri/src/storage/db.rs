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
pub const SCHEMA_VERSION: i64 = 17;

/// The SQLite file's name inside the app data directory.
pub const DB_FILE_NAME: &str = "relay.sqlite3";

/// AAD label. Distinct from the transport labels in `relay-crypto-decision.md`
/// (`SITKRELAY-AAD-v1`) so a stored row and a wire envelope can never be swapped for one another.
const BLOB_AAD_LABEL: &[u8] = b"SITKRELAY-DB-v1";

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

    // Off by default in SQLite, and the schema below leans on it: everything hangs off
    // `deployments`, so removing a server has to take its rows with it (D8 — "로그아웃은 해당
    // 서버의 작업·연결·파생 자격 증명만 정리한다").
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
        exec(conn, MIGRATION_V1)?;
        record(conn, 1)?;
    }

    if current < 2 {
        exec(conn, MIGRATION_V2)?;
        record(conn, 2)?;
    }

    if current < 3 {
        exec(conn, MIGRATION_V3)?;
        record(conn, 3)?;
    }

    if current < 4 {
        exec(conn, MIGRATION_V4)?;
        record(conn, 4)?;
    }

    if current < 5 {
        exec(conn, MIGRATION_V5)?;
        record(conn, 5)?;
    }

    if current < 6 {
        exec(conn, MIGRATION_V6)?;
        record(conn, 6)?;
    }

    if current < 7 {
        exec(conn, MIGRATION_V7)?;
        record(conn, 7)?;
    }

    if current < 8 {
        exec(conn, MIGRATION_V8)?;
        record(conn, 8)?;
    }

    if current < 9 {
        exec(conn, MIGRATION_V9)?;
        record(conn, 9)?;
    }

    if current < 10 {
        exec(conn, MIGRATION_V10)?;
        record(conn, 10)?;
    }

    if current < 11 {
        exec(conn, MIGRATION_V11)?;
        record(conn, 11)?;
    }

    if current < 12 {
        exec(conn, MIGRATION_V12)?;
        record(conn, 12)?;
    }

    if current < 13 {
        exec(conn, MIGRATION_V13)?;
        record(conn, 13)?;
    }

    if current < 14 {
        // A table rebuild rather than an additive change, so it and its version row go in one
        // transaction: a crash halfway would otherwise leave `enrollments` renamed away with v13
        // still recorded, and the rerun would fail on a table that no longer exists.
        exec(conn, "BEGIN IMMEDIATE")?;
        let applied = exec(conn, MIGRATION_V14).and_then(|()| record(conn, 14));
        match applied {
            Ok(()) => exec(conn, "COMMIT")?,
            Err(e) => {
                let _ = conn.execute_batch("ROLLBACK");
                return Err(e);
            }
        }
    }

    if current < 15 {
        exec(conn, MIGRATION_V15)?;
        record(conn, 15)?;
    }

    if current < 16 {
        // Moves a column out of a table and drops it, so the three statements and the version row
        // go together: a crash halfway must not lose who had opted out.
        exec(conn, "BEGIN IMMEDIATE")?;
        let applied = exec(conn, MIGRATION_V16).and_then(|()| record(conn, 16));
        match applied {
            Ok(()) => exec(conn, "COMMIT")?,
            Err(e) => {
                let _ = conn.execute_batch("ROLLBACK");
                return Err(e);
            }
        }
    }

    if current < 17 {
        exec(conn, MIGRATION_V17)?;
        record(conn, 17)?;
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

/// v1 — the Phase 1/2 working set.
///
/// D8 runs through the whole schema: `deployment_id` leads every primary key, so two servers can
/// hand out the same conversation or command id without meeting. Timestamps are ISO-8601 text,
/// which is what the protocol carries and what SQLite compares correctly as a string.
const MIGRATION_V1: &str = "
CREATE TABLE deployments (
    deployment_id  TEXT PRIMARY KEY NOT NULL,
    label          TEXT NOT NULL,
    added_at       TEXT NOT NULL,
    remote_enabled INTEGER NOT NULL DEFAULT 0
);

-- One row per server: the deviceId is issued by that server, so it is not app-wide (the app-wide
-- thing is the identity key in the keychain, registered separately with each one).
CREATE TABLE enrollments (
    deployment_id   TEXT PRIMARY KEY NOT NULL
                    REFERENCES deployments(deployment_id) ON DELETE CASCADE,
    device_id       TEXT NOT NULL,
    account_user_id TEXT NOT NULL,
    org_ids_json    TEXT NOT NULL,
    enrolled_at     TEXT NOT NULL,
    revoked_at      TEXT
);

CREATE TABLE conversations (
    deployment_id   TEXT NOT NULL REFERENCES deployments(deployment_id) ON DELETE CASCADE,
    conversation_id TEXT NOT NULL,
    kind            TEXT NOT NULL,
    project_id      TEXT,
    issue_id        TEXT,
    revision        INTEGER NOT NULL DEFAULT 0,
    generation      INTEGER NOT NULL DEFAULT 0,
    created_at      TEXT NOT NULL,
    updated_at      TEXT NOT NULL,
    PRIMARY KEY (deployment_id, conversation_id)
);

-- The de-duplication store. The primary key is the (deploymentId, commandId) pair D8 names, so a
-- resend of the same command finds the recorded result instead of running twice.
CREATE TABLE commands (
    deployment_id     TEXT NOT NULL REFERENCES deployments(deployment_id) ON DELETE CASCADE,
    command_id        TEXT NOT NULL,
    conversation_id   TEXT NOT NULL,
    client_request_id TEXT,
    received_at       TEXT NOT NULL,
    state             TEXT NOT NULL,
    result_blob       BLOB,
    PRIMARY KEY (deployment_id, command_id)
);

-- Runtime events, ordered by the per-conversation, per-generation sequence the protocol defines
-- as `inner.seq`. The primary key doubles as the `?after=` cursor index.
CREATE TABLE events (
    deployment_id   TEXT NOT NULL REFERENCES deployments(deployment_id) ON DELETE CASCADE,
    conversation_id TEXT NOT NULL,
    generation      INTEGER NOT NULL,
    seq             INTEGER NOT NULL,
    kind            TEXT NOT NULL,
    payload_blob    BLOB NOT NULL,
    created_at      TEXT NOT NULL,
    PRIMARY KEY (deployment_id, conversation_id, generation, seq)
);

-- Permission prompts. `permission_id` is the opaque id handed to the browser; the CLI's own id
-- stays inside the runtime. `request_hash` is what the browser echoes back.
CREATE TABLE permissions (
    deployment_id   TEXT NOT NULL REFERENCES deployments(deployment_id) ON DELETE CASCADE,
    conversation_id TEXT NOT NULL,
    permission_id   TEXT NOT NULL,
    request_hash    TEXT NOT NULL,
    options_json    TEXT NOT NULL,
    decision        TEXT,
    expires_at      TEXT,
    PRIMARY KEY (deployment_id, permission_id)
);

-- Sealed envelopes waiting for their server. `seq` is per deployment and monotonic, so a restart
-- resumes at the first unacked row.
CREATE TABLE outbox (
    deployment_id TEXT NOT NULL REFERENCES deployments(deployment_id) ON DELETE CASCADE,
    seq           INTEGER NOT NULL,
    envelope_blob BLOB NOT NULL,
    acked_at      TEXT,
    PRIMARY KEY (deployment_id, seq)
);
";

/// v2 (RLY-2-4) — the browsers pairing approved.
///
/// Additive: v1 already had `enrollments`, one row per server holding the `deviceId` that server
/// issued. What it had no room for is the other half of an approval — *which browser keys* this
/// app agreed to talk to — and that is what `transport::ApprovedBrowsers` was holding in memory
/// only. A restart lost every approval, so every paired browser had to pair again.
///
/// `pairing_id` is a column rather than a detail of the row, because it is bound into the
/// handshake transcript (`crypto::session::HandshakeContext`): a session key derived under one
/// pairing must not be derivable under another, so the value has to survive a restart with the key
/// it belongs to.
///
/// `revoked_at` rather than a delete, for the same reason `enrollments` has one: design §7.2 asks
/// that a revoked key's connections be *refused*, which is a fact to keep rather than a row to
/// forget.
const MIGRATION_V2: &str = "
CREATE TABLE approved_browsers (
    deployment_id      TEXT NOT NULL REFERENCES deployments(deployment_id) ON DELETE CASCADE,
    browser_key_id     TEXT NOT NULL,
    browser_public_jwk TEXT NOT NULL,
    pairing_id         TEXT NOT NULL,
    approved_at        TEXT NOT NULL,
    revoked_at         TEXT,
    PRIMARY KEY (deployment_id, browser_key_id)
);
";

/// v3 (RLY-2-7) — the conversation↔CLI-session join, the conversation's start arguments, and the
/// permission table's missing halves.
///
/// Additive, as `ALTER TABLE ... ADD COLUMN` only: v1's rows keep their values and a v2 database
/// upgrades in place.
///
/// - `conversations.session_id` — the id `sessions::start` minted for this conversation's CLI
///   child. **Plain, not a `*_blob`.** It is an opaque local uuid with no business content, it is
///   what both directions of the join are *queried on* (conversation → session when a command runs,
///   session → conversation when the CLI raises a permission prompt), and the module note above
///   already fixes that rule: the metadata columns the app queries on stay in the clear, and the
///   credential store is what gates the file. Encrypting it would buy nothing and would turn both
///   lookups into a full-table decrypt.
/// - `conversations.start_blob` — the `conversation.start` arguments (org, workspace, runner,
///   model, mode, title). These *are* business data, so they are sealed like every other payload.
///   Without them a `conversation.snapshot` read after a restart could not state the fields §4.2
///   requires of it, because no recorded event carries them.
/// - `permissions.internal_ref_blob` — the CLI's own request id. §4.2: "CLI 원본 요청 ID 는 앱
///   내부에만 둔다", so it is sealed and never leaves this table; the browser only ever holds the
///   opaque `perm_…`.
/// - `permissions.turn_id` / `option_id` / `expires_at_ms` / `decided_at` — the rest of what design
///   §8 asks the app to re-verify ("원본 요청·해시·턴·세대·만료·허용 선택지를 앱이 다시 검증한다")
///   and to record once a decision is taken. v1's `expires_at TEXT` is left in place and unused:
///   the protocol carries `expiresAtMs` as an integer, and comparing two timestamp *spellings* is
///   how an expiry check silently passes. Nothing ever wrote a row, so nothing is stranded.
const MIGRATION_V3: &str = "
ALTER TABLE conversations ADD COLUMN session_id TEXT;
ALTER TABLE conversations ADD COLUMN start_blob BLOB;

ALTER TABLE permissions ADD COLUMN turn_id TEXT NOT NULL DEFAULT '';
ALTER TABLE permissions ADD COLUMN internal_ref_blob BLOB;
ALTER TABLE permissions ADD COLUMN option_id TEXT;
ALTER TABLE permissions ADD COLUMN expires_at_ms INTEGER;
ALTER TABLE permissions ADD COLUMN decided_at TEXT;

-- The reverse half of the join: the permission bridge has a session id and needs the conversation.
CREATE INDEX conversations_by_session ON conversations (deployment_id, session_id);
-- `conversation.snapshot.pendingPermissionIds` is `decision IS NULL` under one conversation.
CREATE INDEX permissions_by_conversation ON permissions (deployment_id, conversation_id, decision);
";

/// v4 (RLY-3-2) — the workspace registry: the `wks_` id the browser addresses instead of a path.
///
/// Additive, one new table. Nothing else changes: `projects.json` keeps its rows and stays the
/// file the sandbox's union of roots is read from (`runtime::projects::load_all`).
///
/// - `root_blob` — the checkout directory, **sealed**. It is the one column of this table that is
///   never allowed out: design §5 says no absolute path crosses the protocol, and `workspace.list`
///   answers `hasRoot` instead. It is also not queried on, which is the other half of the rule the
///   module note above states.
/// - `meta_json` — `defaultRunnerId`, `defaultModel`, `extraPrompt`. **Plain**, because the same
///   three values are already in `deployments/<id>/projects.json` in the clear (the desktop port's
///   file, kept as the compatibility layer): sealing the copy would claim a protection the
///   original does not have. If that file is ever sealed, this column follows it.
/// - `org_id` defaults to `''` rather than `NULL` so the unique index below actually holds — SQLite
///   treats two `NULL`s as distinct, so a nullable column would let one server register the same
///   prefix twice under "no organization".
///
/// The unique index is the D8 key, one level up from the primary key: a project is identified by
/// `(deployment, org, prefix)` — `projects.rs`'s own key — and the `wks_` id is the opaque handle
/// minted for it. Two servers that both issue `org-1/DEV` get two rows and two ids.
const MIGRATION_V4: &str = "
CREATE TABLE workspaces (
    deployment_id  TEXT NOT NULL REFERENCES deployments(deployment_id) ON DELETE CASCADE,
    workspace_id   TEXT NOT NULL,
    org_id         TEXT NOT NULL DEFAULT '',
    project_prefix TEXT NOT NULL,
    root_blob      BLOB,
    meta_json      TEXT NOT NULL DEFAULT '{}',
    registered_at  TEXT NOT NULL,
    PRIMARY KEY (deployment_id, workspace_id)
);

CREATE UNIQUE INDEX workspaces_by_project ON workspaces (deployment_id, org_id, project_prefix);
";

/// v5 (RLY-3-7) — which personal triggers this computer has agreed to run, per server.
/// Dropped again in v13 (IST-23): jobs are claimed without a pre-approval now.
///
/// A trigger job is the one thing the app executes that **no browser here signed**: the server
/// built it, and design §7.3 answers that with a pre-approval held on this machine — "앱에서 사전
/// 승인한 트리거 ID·정의 버전·기기·조직·프로젝트·러너·권한 상한에만 실행 권한을 부여하고, 정의나
/// 권한 범위 변경 시 다시 승인받는다". This table is where that approval lives, which is why it
/// has to be storage rather than memory: an approval that is forgotten on restart would either
/// stop every trigger until somebody clicked again, or tempt the worker into running unapproved.
///
/// - The primary key is `(deployment_id, trigger_id)` and **not** the version, so approving a new
///   version *replaces* the old row. Keeping both would leave yesterday's definition approved, and
///   a server that could hand out either version would pick the one it liked.
/// - `definition_version` is the server's content hash of the definition fields
///   (`triggerService.definitionVersionOf`). Comparing versions, rather than trusting a flag, is
///   what makes "정의 변경 시 재승인" hold without the app having to diff anything itself.
/// - `revoked_at` rather than a delete, as `enrollments` and `approved_browsers` have: a
///   withdrawal is a fact worth keeping, and a revoked row must read as refused rather than as
///   never asked.
/// - Approvals are per server (D8) and cascade with it: removing a deployment takes its approvals,
///   because the trigger ids were only ever meaningful under that server.
const MIGRATION_V5: &str = "
CREATE TABLE trigger_approvals (
    deployment_id      TEXT NOT NULL REFERENCES deployments(deployment_id) ON DELETE CASCADE,
    trigger_id         TEXT NOT NULL,
    definition_version TEXT NOT NULL,
    approved_at        TEXT NOT NULL,
    revoked_at         TEXT,
    PRIMARY KEY (deployment_id, trigger_id)
);
";

/// v6 (RLY-3-5) — the per-conversation attachment store.
///
/// The bytes never live in SQLite. A dropped screenshot is megabytes of BLOB in a file every
/// command also writes to, and the runner needs a *path* anyway — a CLI opens files, not rows. So
/// the row is the bookkeeping (who owns it, how much of it has arrived, what it should hash to)
/// and `path` names the file beside it under
/// `<data>/deployments/<encoded deploymentId>/attachments/<conversation>/<attachmentId>`.
///
/// - The primary key is `(deployment_id, attachment_id)`, so one server's `att_` id can never name
///   another's file (D8), and the row cascades with its server exactly as every other table does.
///   The directory is under that server's own folder, which `deployments::remove_deployment`
///   already deletes wholesale — the file half of the cascade needs no second code path.
/// - `received_chunks` is what makes the upload resumable *and* verifiable: a file is only
///   complete when `received_chunks = chunk_count` and the digest of what was written matches
///   `sha256`. Anything short of that is a partial the app refuses to hand to a runner.
/// - The index is the quota's query — the per-conversation caps (count and total bytes) are
///   counted over `(deployment_id, conversation_id)` before a single byte is written.
/// - `path` is plaintext, unlike `workspaces.root_blob`: it is not a path the *user* chose, it is
///   one this app derived from the other three columns, entirely inside its own data directory.
///   Sealing a value the app can recompute buys nothing.
const MIGRATION_V6: &str = "
CREATE TABLE attachments (
    deployment_id   TEXT NOT NULL REFERENCES deployments(deployment_id) ON DELETE CASCADE,
    attachment_id   TEXT NOT NULL,
    conversation_id TEXT NOT NULL,
    name            TEXT NOT NULL,
    mime            TEXT NOT NULL,
    size            INTEGER NOT NULL,
    sha256          TEXT NOT NULL,
    received_chunks INTEGER NOT NULL DEFAULT 0,
    chunk_count     INTEGER NOT NULL,
    path            TEXT NOT NULL,
    created_at      TEXT NOT NULL,
    PRIMARY KEY (deployment_id, attachment_id)
);

CREATE INDEX attachments_by_conversation ON attachments (deployment_id, conversation_id);
";

/// v7 (RLY-3-11) — what a waiting permission prompt looks like, so a tab that opens later can draw
/// it.
///
/// The table already held everything needed to *verify* an answer (`request_hash`, `turn_id`,
/// `options_json`, `expires_at_ms`) and nothing needed to *ask the question*. That was defect D-8:
/// `conversation.snapshot` could only list ids, the detail arrived on `permission.requested`, and a
/// browser that connected after the prompt was raised had no way to get it — so the agent appeared
/// to be stopped for no reason. These two columns are the question's own text.
///
/// Plain, not sealed: both values already leave this machine on `permission.requested` (§4.2), so
/// sealing the stored copy would claim a protection the wire does not have. The CLI's own request id
/// stays in `internal_ref_blob`, which is sealed and is the one field that never travels.
///
/// `NOT NULL DEFAULT ''` so a row written before this migration reads as "no text recorded" rather
/// than as a null a caller has to branch on. Nothing backfills them: a prompt raised by the previous
/// build has been waiting long enough that its expiry has passed.
const MIGRATION_V7: &str = "
ALTER TABLE permissions ADD COLUMN tool_name TEXT NOT NULL DEFAULT '';
ALTER TABLE permissions ADD COLUMN summary TEXT NOT NULL DEFAULT '';
";

/// v8 (RLY-4-4) — record keys, and the browser agreement key an envelope is wrapped to.
///
/// Design §7.2: "통신용 세션 키와 보관 기록용 키는 분리한다. 서버에 보관하는 대화·첨부는 대화와 키
/// 세대별 키로 암호화하고, 기록 열람을 승인한 각 브라우저의 검증된 키에만 키를 암호화하여
/// 전달한다." Both halves of that sentence need a durable home, and neither had one.
///
/// `record_keys` — one row per `(deployment, conversation, keyGeneration)`.
///
/// - The key itself is a `*_blob`, so it goes through `encrypt_blob` under the storage key like
///   every other business value in this file. It is the one column here that must never be readable
///   from the file alone: a record key opens everything the server holds for that conversation and
///   generation, which is exactly the material design §7.1 lists as "서버에 보내지 않는 비밀".
/// - The generation is **part of the primary key**, not a column that gets updated. Rotation on
///   revocation inserts a new row and leaves the old one: the app still has to open the records it
///   wrote under the previous generation (a snapshot read, a re-upload after a transport switch),
///   and "the revoked browser cannot read the new generation" is a statement about what is *wrapped*
///   for it, not about what the app forgets.
/// - `retired_at` records that a generation is no longer the one new records are sealed with. Kept
///   rather than deleted for the reason every other table here keeps `revoked_at`: "이 세대는
///   끝났다" is a different fact from "이런 세대는 없었다", and the difference is what tells a
///   later read whether a missing envelope is a bug or a policy.
/// - Rows cascade with the deployment, like everything else (D8).
///
/// `approved_browsers` gains the recipient's **record** agreement key and the browser's own
/// signature over it.
///
/// - Two columns rather than one, because the signature is not decoration: the key reaches this app
///   through the deployment server, and design §7.2 says a key the server offered is not a key to
///   trust ("서버가 보내 준 공개 키만으로 새 상대를 자동 신뢰하거나 키 변경을 자동 수락하지
///   않는다"). The browser signs it with the identity key that was approved under a compared SAS, so
///   the stored signature is the app's evidence — re-checkable after a restart — that the browser
///   chose this key. `crypto::records::verify_agreement_claim` is the one checker.
/// - Nullable: an approval made before this migration, or by a browser that has not yet offered a
///   key, has no agreement key. That browser simply gets no envelopes until it offers one, which is
///   the right failure — it cannot read records, and it is not told it can.
/// - Plain text, not sealed. Both values are public: the key is a public key, and the signature over
///   it is what the server relays. Sealing them would claim a protection the wire does not have,
///   which is the rule the module note at the top of this file already states.
const MIGRATION_V8: &str = "
CREATE TABLE record_keys (
    deployment_id   TEXT NOT NULL REFERENCES deployments(deployment_id) ON DELETE CASCADE,
    conversation_id TEXT NOT NULL,
    key_generation  INTEGER NOT NULL,
    key_blob        BLOB NOT NULL,
    created_at      TEXT NOT NULL,
    retired_at      TEXT,
    PRIMARY KEY (deployment_id, conversation_id, key_generation)
);

ALTER TABLE approved_browsers ADD COLUMN record_agreement_jwk TEXT;
ALTER TABLE approved_browsers ADD COLUMN record_agreement_sig TEXT;
";

/// v9 (RLY-4-3b) — whether a conversation's records may be copied to its server.
///
/// Design §7: "원격 접근을 켰다고 기존 로컬 대화를 전부 업로드하지 않는다. 원격으로 열 대화를 명시적으로
/// 공유하고…". `conversation.share { enabled }` is that decision, and this column is where it lives.
///
/// A column on `conversations` rather than a derived answer, because the two obvious things to derive
/// it from both say something else. The presence of a `record_keys` row says "this conversation has
/// *ever* been shared" — a key is kept after sharing stops so the app can still read its own history
/// — and the absence of uploaded rows on the server says only what the server currently holds, which
/// is not a decision this machine can read. §7.4's record table lists 공유 여부 as a field of the
/// conversation, and this is that field.
///
/// Defaults to 0, so every conversation that existed before this migration is unshared. That is the
/// only safe default: the alternative would upload transcripts nobody chose to upload.
const MIGRATION_V9: &str = "
ALTER TABLE conversations ADD COLUMN shared INTEGER NOT NULL DEFAULT 0;
";

/// v10 (RLY-4-7) — a permission prompt that only this computer's own dialog can answer.
///
/// Design §8, last line: "대상 컴퓨터의 네이티브 확인이 필요한 동작은 원격 승인으로 우회하지 않는다."
/// That is a property of the question, so it is stored with the question. Two things read it and
/// neither could work without a column: `permissions::decide` refuses a `permission.respond` for such
/// a prompt, and `conversation.snapshot` carries the flag so a tab that opened *after* the prompt was
/// raised draws the same box — without it, a reload would restore an approve button the prompt never
/// offered.
///
/// Defaults to 0. A prompt raised by an earlier build predates any native marking, and answering it
/// was already allowed, so reading it as "not native" keeps the old behaviour rather than locking out
/// prompts that are still waiting.
const MIGRATION_V10: &str = "
ALTER TABLE permissions ADD COLUMN native INTEGER NOT NULL DEFAULT 0;
";

/// v11 (RLY-4-4b) — the AEAD nonce counter for relayed commands, stored beside the key it protects.
///
/// The relayed path has no loopback handshake, so its commands travel under keys derived from the
/// conversation's record key (`crypto::records::derive_command_keys`). That makes the nonce a
/// problem the loopback does not have, and the difference is worth stating because it is the whole
/// reason this table exists:
///
/// - A **session** key is renegotiated on every restart. `u32(direction) ‖ u64(seq)` starting at 0 is
///   safe under it because the *key* is new — which is the invariant `crypto/envelope.rs` already
///   records as the real basis for nonce uniqueness, rather than the counter itself.
/// - A **record** key is a row. It outlives the process. A counter kept in memory would restart at 0
///   against a key that did not, and the first relayed answer after every restart would reuse
///   `(key, direction‖0)` — plaintext XOR and tag forgery in GCM, the same class as RLY-4-1 결함 1.
///
/// So the counter lives with the key and is keyed exactly as the key is. Rotating the generation
/// starts a new key *and* a new counter at 0, which is correct precisely because the key is new.
///
/// The events path needs nothing like this: `RecordHeader::nonce()` uses the event's own §4.1 `seq`,
/// which comes from the `events` primary key and is monotonic across restarts. A command answer has
/// no such number — the outcome's event seq restarts per **execution** generation while the record
/// key rotates per **key** generation, so the two are not in step and borrowing one for the other
/// would repeat a nonce after a generation bump.
///
/// `next_seq` is the value to hand out next, not the last one used, so a fresh row needs no special
/// case. Read-and-increment happens in one statement under the storage mutex — see
/// `storage::records::take_command_seq`.
const MIGRATION_V11: &str = "
CREATE TABLE record_command_seq (
    deployment_id   TEXT NOT NULL REFERENCES deployments(deployment_id) ON DELETE CASCADE,
    conversation_id TEXT NOT NULL,
    key_generation  INTEGER NOT NULL,
    next_seq        INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (deployment_id, conversation_id, key_generation)
);
";

/// v12 — `AskUserQuestion`'s choices, kept with the prompt they belong to.
///
/// `permission.requested` carries them live; this column is what lets `conversation.snapshot` carry
/// them too, so a tab opened after the question was asked draws the choices rather than 허용/거부.
/// The questions are the agent's words about the user's work, so they are sealed like every other
/// business field. `NULL` for every other prompt and for prompts raised before this migration.
const MIGRATION_V12: &str = "
ALTER TABLE permissions ADD COLUMN questions_blob BLOB;
";

/// v13 (IST-23) — personal-trigger jobs no longer wait for an approval on this machine. The owner
/// wrote the trigger under their own account and paired this device themselves, so asking again
/// only left jobs queued with no reason shown. The table v5 made has no reader or writer left.
const MIGRATION_V13: &str = "
DROP TABLE IF EXISTS trigger_approvals;
";

/// v14 (IST-75) — several accounts on one server at once.
///
/// Until now `enrollments` was keyed by `deployment_id` alone, so a second account pairing the same
/// server overwrote the first one's row and that account's trigger jobs silently stopped being
/// claimed. A connection is now `(deployment_id, account_user_id)`:
///
/// - `enrollments` is rebuilt with that primary key. Same columns, same cascade; every existing row
///   is copied, so an upgraded install keeps its registration and needs no re-pairing. Rebuilt
///   rather than altered because SQLite cannot change a primary key in place. Nothing references
///   this table and it has no `*_blob` column, so the rebuild cannot strand a sealed value.
/// - `approved_browsers.account_user_id` — which account a browser profile acts as. The primary key
///   stays `(deployment_id, browser_key_id)`: one browser profile is one account at a time, the one
///   it last paired as, and re-pairing it as another account moves it. The other tables keep their
///   keys untouched on purpose — their blobs are sealed with their primary keys in the AAD.
/// - `conversations.account_user_id` — the account a conversation runs as. Plain metadata, like
///   `session_id`: it is what credential lookups and per-account endings query on.
///
/// Both new columns are backfilled from the deployment's enrolment (the live one first), which at
/// v13 is at most one row per server and therefore the account every existing row belonged to.
const MIGRATION_V14: &str = "
CREATE TABLE enrollments_v14 (
    deployment_id   TEXT NOT NULL REFERENCES deployments(deployment_id) ON DELETE CASCADE,
    device_id       TEXT NOT NULL,
    account_user_id TEXT NOT NULL,
    org_ids_json    TEXT NOT NULL,
    enrolled_at     TEXT NOT NULL,
    revoked_at      TEXT,
    PRIMARY KEY (deployment_id, account_user_id)
);
INSERT INTO enrollments_v14
    (deployment_id, device_id, account_user_id, org_ids_json, enrolled_at, revoked_at)
    SELECT deployment_id, device_id, account_user_id, org_ids_json, enrolled_at, revoked_at
      FROM enrollments;
DROP TABLE enrollments;
ALTER TABLE enrollments_v14 RENAME TO enrollments;

ALTER TABLE approved_browsers ADD COLUMN account_user_id TEXT NOT NULL DEFAULT '';
UPDATE approved_browsers SET account_user_id = COALESCE(
    (SELECT e.account_user_id FROM enrollments e
      WHERE e.deployment_id = approved_browsers.deployment_id
      ORDER BY e.revoked_at IS NOT NULL, e.enrolled_at DESC LIMIT 1), '');

ALTER TABLE conversations ADD COLUMN account_user_id TEXT NOT NULL DEFAULT '';
UPDATE conversations SET account_user_id = COALESCE(
    (SELECT e.account_user_id FROM enrollments e
      WHERE e.deployment_id = conversations.deployment_id
      ORDER BY e.revoked_at IS NOT NULL, e.enrolled_at DESC LIMIT 1), '');
";

/// v15 (IST-86-4) — whether this app's own windows may register this computer with a server on
/// their own. On by default; the settings window's 연결 해제 turns it off so a window that is still
/// open does not quietly register again a moment later, and a toggle there turns it back on.
const MIGRATION_V15: &str = "
ALTER TABLE deployments ADD COLUMN auto_connect INTEGER NOT NULL DEFAULT 1;
";

/// v16 (IST-86-4) — the same opt-out, in a table of its own that survives the server being removed.
///
/// As a column it went with the `deployments` row, so 삭제 forgot it and a window still open on that
/// server registered this computer again. So this table has no foreign key on purpose: a row means
/// "the user or the server ended this computer's connection to that origin", whether or not the
/// origin is still in the list. Absent means on, which is what an origin never heard of should be.
const MIGRATION_V16: &str = "
CREATE TABLE window_auto_connect_off (
    deployment_id TEXT PRIMARY KEY NOT NULL,
    set_at        TEXT NOT NULL
);
INSERT INTO window_auto_connect_off (deployment_id, set_at)
    SELECT deployment_id, datetime('now') FROM deployments WHERE auto_connect = 0;
ALTER TABLE deployments DROP COLUMN auto_connect;
";

/// v17 (P2) — how far an origin is trusted (design §5.1): `bundled` is the app's own page (T1, the
/// fixed pseudo-origin `app://bundled`), `standalone` the app's own child server (T2), `server` any
/// other. Every row before this one was added by hand or by a registration, so it is a `server`.
const MIGRATION_V17: &str = "
ALTER TABLE deployments ADD COLUMN trust_kind TEXT NOT NULL DEFAULT 'server'
    CHECK (trust_kind IN ('bundled', 'standalone', 'server'));
";

/// Associated data for one row's blob: the label, the table name, and the row's primary key, each
/// length-prefixed so the pieces cannot run together.
///
/// This is what stops a blob from being moved. Copy `events.payload_blob` into another
/// conversation's row, or a `commands.result_blob` into `outbox.envelope_blob`, and the AAD no
/// longer matches what was sealed, so the tag check fails and the row reads as corrupt rather than
/// as someone else's data.
fn blob_aad(table: &str, primary_key: &[&str]) -> Vec<u8> {
    let mut out = Vec::from(BLOB_AAD_LABEL);
    put_part(&mut out, table.as_bytes());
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
    primary_key: &[&str],
    plaintext: &[u8],
) -> Result<Vec<u8>, StorageError> {
    let cipher = Aes256Gcm::new_from_slice(key).map_err(|_| StorageError::Crypto)?;
    let nonce_bytes: [u8; NONCE_LEN] = random_bytes();
    let aad = blob_aad(table, primary_key);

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

/// Opens a column value sealed by `encrypt_blob`. Fails on a wrong key, a different table or
/// primary key, or any edit to the stored bytes.
pub fn decrypt_blob(
    key: &[u8; 32],
    table: &str,
    primary_key: &[&str],
    blob: &[u8],
) -> Result<Vec<u8>, StorageError> {
    if blob.len() < NONCE_LEN {
        return Err(StorageError::Crypto);
    }
    let (nonce_bytes, ciphertext) = blob.split_at(NONCE_LEN);
    let cipher = Aes256Gcm::new_from_slice(key).map_err(|_| StorageError::Crypto)?;
    let aad = blob_aad(table, primary_key);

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
            "approved_browsers",
            "attachments",
            "commands",
            "conversations",
            "deployments",
            "enrollments",
            "events",
            "outbox",
            "permissions",
            "record_command_seq",
            "record_keys",
            "schema_migrations",
            "window_auto_connect_off",
            "workspaces",
        ];
        expected.sort_unstable();
        assert_eq!(table_names(&conn), expected);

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

    #[test]
    fn v2_applies_to_a_database_that_was_left_at_v1() {
        // The upgrade path a user actually takes: a store written by a build that only knew v1,
        // opened by this one. The v1 rows have to still be there afterwards — a migration that
        // quietly starts from an empty file would look identical to a successful one here, and
        // would have thrown away every enrolment the app had.
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join(DB_FILE_NAME);

        {
            let conn = Connection::open(&path).expect("create v1");
            conn.execute_batch(
                "CREATE TABLE schema_migrations (version INTEGER PRIMARY KEY NOT NULL, applied_at TEXT NOT NULL);",
            )
            .expect("migrations table");
            conn.execute_batch(MIGRATION_V1).expect("apply v1");
            record(&conn, 1).expect("record v1");
            conn.execute(
                "INSERT INTO deployments (deployment_id, label, added_at, remote_enabled)
                 VALUES ('https://a.test', 'A', '2026-09-12T00:00:00Z', 0)",
                [],
            )
            .expect("a v1 row");
        }

        let conn = open(&path).expect("reopen at the current version");
        let version: i64 = conn
            .query_row("SELECT MAX(version) FROM schema_migrations", [], |r| r.get(0))
            .expect("version");
        assert_eq!(version, SCHEMA_VERSION);
        assert!(table_names(&conn).contains(&"approved_browsers".to_string()));
        assert!(table_names(&conn).contains(&"workspaces".to_string()));
        assert!(table_names(&conn).contains(&"record_keys".to_string()));
        // v3's columns are on the v1 tables, so they have to exist on an upgraded file too.
        assert!(columns(&conn, "conversations").contains(&"session_id".to_string()));
        assert!(columns(&conn, "permissions").contains(&"internal_ref_blob".to_string()));
        // v8's are on v2's table, which is the same upgrade-in-place case one version further on.
        assert!(columns(&conn, "approved_browsers").contains(&"record_agreement_jwk".to_string()));
        assert!(columns(&conn, "approved_browsers").contains(&"record_agreement_sig".to_string()));

        let kept: i64 = conn
            .query_row("SELECT COUNT(*) FROM deployments", [], |r| r.get(0))
            .expect("count");
        assert_eq!(kept, 1, "the v1 rows survived the upgrade");

        // And the new table hangs off the same server, so removing it takes the approval too.
        conn.execute(
            "INSERT INTO approved_browsers
                 (deployment_id, browser_key_id, browser_public_jwk, pairing_id, approved_at)
             VALUES ('https://a.test', 'brw_1', '{}', 'pair_1', '2026-09-12T00:00:00Z')",
            [],
        )
        .expect("approve a browser");
        conn.execute("DELETE FROM deployments WHERE deployment_id = 'https://a.test'", [])
            .expect("delete deployment");
        let left: i64 = conn
            .query_row("SELECT COUNT(*) FROM approved_browsers", [], |r| r.get(0))
            .expect("count");
        assert_eq!(left, 0);
    }

    #[test]
    fn v16_keeps_the_opt_outs_and_they_outlive_the_server() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join(DB_FILE_NAME);
        {
            // Back to what a v15 build left behind: the column, and no table.
            let conn = open(&path).expect("open");
            conn.execute_batch(
                "ALTER TABLE deployments DROP COLUMN trust_kind;
                 DELETE FROM schema_migrations WHERE version = 17;
                 DROP TABLE window_auto_connect_off;
                 ALTER TABLE deployments ADD COLUMN auto_connect INTEGER NOT NULL DEFAULT 1;
                 DELETE FROM schema_migrations WHERE version = 16;
                 INSERT INTO deployments (deployment_id, label, added_at, remote_enabled, auto_connect)
                 VALUES ('https://off.test', 'Off', '2026-11-09T00:00:00Z', 0, 0),
                        ('https://on.test', 'On', '2026-11-09T00:00:00Z', 0, 1);",
            )
            .expect("rewind to v15");
        }
        let conn = open(&path).expect("reopen at v16");
        assert!(!columns(&conn, "deployments").contains(&"auto_connect".to_string()));
        let off = |id: &str| -> i64 {
            conn.query_row(
                "SELECT COUNT(*) FROM window_auto_connect_off WHERE deployment_id = ?1",
                [id],
                |r| r.get(0),
            )
            .expect("count")
        };
        assert_eq!(off("https://off.test"), 1);
        assert_eq!(off("https://on.test"), 0);

        conn.execute("DELETE FROM deployments WHERE deployment_id = 'https://off.test'", [])
            .expect("remove the server");
        assert_eq!(off("https://off.test"), 1, "no cascade: the opt-out stays");
    }

    #[test]
    fn v17_adds_the_trust_kind_and_an_older_row_is_a_server() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join(DB_FILE_NAME);
        {
            // Back to what a v16 build left behind: no column, one server.
            let conn = open(&path).expect("open");
            conn.execute_batch(
                "ALTER TABLE deployments DROP COLUMN trust_kind;
                 DELETE FROM schema_migrations WHERE version = 17;
                 INSERT INTO deployments (deployment_id, label, added_at, remote_enabled)
                 VALUES ('https://a.test', 'A', '2026-11-18T00:00:00Z', 0);",
            )
            .expect("rewind to v16");
        }
        let conn = open(&path).expect("reopen at v17");
        let kind: String = conn
            .query_row("SELECT trust_kind FROM deployments WHERE deployment_id = 'https://a.test'", [], |r| {
                r.get(0)
            })
            .expect("kind");
        assert_eq!(kind, "server");
        for kind in ["bundled", "standalone", "server"] {
            conn.execute("UPDATE deployments SET trust_kind = ?1", [kind]).expect(kind);
        }
        assert!(
            conn.execute("UPDATE deployments SET trust_kind = 'trusted'", []).is_err(),
            "only the three kinds"
        );
    }

    #[test]
    fn v14_upgrades_a_v13_database_without_losing_a_registration() {
        // IST-75. The upgrade a user with one paired account takes: the rebuilt `enrollments` has to
        // carry the row over, and the two new account columns have to name that account — otherwise
        // the browser it approved would join no enrolment and have to pair again.
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join(DB_FILE_NAME);
        {
            let conn = Connection::open(&path).expect("create v13");
            conn.execute_batch(
                "CREATE TABLE schema_migrations (version INTEGER PRIMARY KEY NOT NULL, applied_at TEXT NOT NULL);",
            )
            .expect("migrations table");
            for (version, sql) in [
                MIGRATION_V1, MIGRATION_V2, MIGRATION_V3, MIGRATION_V4, MIGRATION_V5, MIGRATION_V6,
                MIGRATION_V7, MIGRATION_V8, MIGRATION_V9, MIGRATION_V10, MIGRATION_V11,
                MIGRATION_V12, MIGRATION_V13,
            ]
            .into_iter()
            .enumerate()
            {
                conn.execute_batch(sql).expect("apply");
                record(&conn, version as i64 + 1).expect("record");
            }
            conn.execute_batch(
                "INSERT INTO deployments (deployment_id, label, added_at, remote_enabled)
                     VALUES ('https://a.test', 'A', '2026-09-12T00:00:00Z', 0),
                            ('https://b.test', 'B', '2026-09-12T00:00:00Z', 0);
                 INSERT INTO enrollments
                     (deployment_id, device_id, account_user_id, org_ids_json, enrolled_at, revoked_at)
                     VALUES ('https://a.test', 'dev_a', 'u_alice', '[\"org_a\"]', '2026-09-12T00:00:00Z', NULL),
                            ('https://b.test', 'dev_b', 'u_bob', '[\"org_b\"]', '2026-09-12T00:00:00Z', '2026-09-13T00:00:00Z');
                 INSERT INTO approved_browsers
                     (deployment_id, browser_key_id, browser_public_jwk, pairing_id, approved_at)
                     VALUES ('https://a.test', 'brw_1', '{}', 'pair_1', '2026-09-12T00:00:00Z');
                 INSERT INTO conversations
                     (deployment_id, conversation_id, kind, created_at, updated_at)
                     VALUES ('https://a.test', 'conv_1', 'issue', '2026-09-12T00:00:00Z', '2026-09-12T00:00:00Z'),
                            ('https://b.test', 'conv_2', 'issue', '2026-09-12T00:00:00Z', '2026-09-12T00:00:00Z');",
            )
            .expect("v13 rows");
        }

        let conn = open(&path).expect("reopen at v14");
        let version: i64 = conn
            .query_row("SELECT MAX(version) FROM schema_migrations", [], |r| r.get(0))
            .expect("version");
        assert_eq!(version, SCHEMA_VERSION);

        let enrolled: Vec<(String, String, String, Option<String>)> = conn
            .prepare(
                "SELECT deployment_id, device_id, account_user_id, revoked_at
                   FROM enrollments ORDER BY deployment_id",
            )
            .expect("prepare")
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .expect("query")
            .collect::<Result<_, _>>()
            .expect("rows");
        assert_eq!(
            enrolled,
            vec![
                ("https://a.test".into(), "dev_a".into(), "u_alice".into(), None),
                (
                    "https://b.test".into(),
                    "dev_b".into(),
                    "u_bob".into(),
                    Some("2026-09-13T00:00:00Z".into())
                ),
            ]
        );
        let browser: String = conn
            .query_row("SELECT account_user_id FROM approved_browsers", [], |r| r.get(0))
            .expect("browser");
        assert_eq!(browser, "u_alice");
        let accounts: Vec<String> = conn
            .prepare("SELECT account_user_id FROM conversations ORDER BY conversation_id")
            .expect("prepare")
            .query_map([], |r| r.get(0))
            .expect("query")
            .collect::<Result<_, _>>()
            .expect("rows");
        assert_eq!(accounts, vec!["u_alice".to_string(), "u_bob".to_string()]);

        // The new key: a second account on the same server is a second row, not a replacement.
        conn.execute(
            "INSERT INTO enrollments
                 (deployment_id, device_id, account_user_id, org_ids_json, enrolled_at)
                 VALUES ('https://a.test', 'dev_a2', 'u_carol', '[]', '2026-09-14T00:00:00Z')",
            [],
        )
        .expect("a second account on one server");
        // And the cascade survived the rebuild.
        conn.execute("DELETE FROM deployments WHERE deployment_id = 'https://a.test'", [])
            .expect("delete");
        let left: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM enrollments WHERE deployment_id = 'https://a.test'",
                [],
                |r| r.get(0),
            )
            .expect("count");
        assert_eq!(left, 0);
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
        let sealed = encrypt_blob(&key(1), "events", &["https://a.test", "c1", "0", "7"], b"hello")
            .expect("encrypt");
        assert_ne!(&sealed[NONCE_LEN..], b"hello", "payload is not stored bare");

        let opened = decrypt_blob(&key(1), "events", &["https://a.test", "c1", "0", "7"], &sealed)
            .expect("decrypt");
        assert_eq!(opened, b"hello");
    }

    #[test]
    fn two_sealings_of_the_same_value_differ() {
        // Random nonces, so the stored bytes must not repeat — otherwise equal ciphertexts would
        // tell an onlooker that two rows hold the same value.
        let a = encrypt_blob(&key(1), "outbox", &["https://a.test", "1"], b"same").unwrap();
        let b = encrypt_blob(&key(1), "outbox", &["https://a.test", "1"], b"same").unwrap();
        assert_ne!(a, b);
    }

    #[test]
    fn a_different_key_cannot_open_it() {
        let sealed = encrypt_blob(&key(1), "outbox", &["https://a.test", "1"], b"secret").unwrap();
        let opened = decrypt_blob(&key(2), "outbox", &["https://a.test", "1"], &sealed);
        assert!(matches!(opened, Err(StorageError::Crypto)));
    }

    #[test]
    fn a_blob_moved_to_another_row_or_table_cannot_be_opened() {
        let sealed = encrypt_blob(
            &key(1),
            "events",
            &["https://a.test", "conv-1", "0", "7"],
            b"payload",
        )
        .unwrap();

        // Same key, same table, another conversation.
        assert!(matches!(
            decrypt_blob(
                &key(1),
                "events",
                &["https://a.test", "conv-2", "0", "7"],
                &sealed
            ),
            Err(StorageError::Crypto)
        ));
        // Same key, same row identity, another deployment (D8).
        assert!(matches!(
            decrypt_blob(
                &key(1),
                "events",
                &["https://b.test", "conv-1", "0", "7"],
                &sealed
            ),
            Err(StorageError::Crypto)
        ));
        // Same key, same primary key, another table.
        assert!(matches!(
            decrypt_blob(
                &key(1),
                "commands",
                &["https://a.test", "conv-1", "0", "7"],
                &sealed
            ),
            Err(StorageError::Crypto)
        ));
        // A truncated blob is refused rather than panicking on the split.
        assert!(matches!(
            decrypt_blob(&key(1), "events", &["https://a.test"], &sealed[..8]),
            Err(StorageError::Crypto)
        ));
    }

    #[test]
    fn a_command_id_is_unique_per_deployment_not_globally() {
        let dir = tempfile::tempdir().expect("temp dir");
        let conn = open(&dir.path().join(DB_FILE_NAME)).expect("open");

        for id in ["https://a.test", "https://b.test"] {
            conn.execute(
                "INSERT INTO deployments (deployment_id, label, added_at, remote_enabled)
                 VALUES (?1, ?1, '2026-09-11T00:00:00Z', 0)",
                rusqlite::params![id],
            )
            .expect("insert deployment");
        }

        let insert_command = |deployment: &str| {
            conn.execute(
                "INSERT INTO commands
                     (deployment_id, command_id, conversation_id, client_request_id, received_at, state)
                 VALUES (?1, 'cmd-1', 'conv-1', 'req-1', '2026-09-11T00:00:00Z', 'received')",
                rusqlite::params![deployment],
            )
        };

        insert_command("https://a.test").expect("first insert");
        // D8: the same command id on another server is a different command.
        insert_command("https://b.test").expect("same command id, other deployment");
        // ...but a resend on the same server hits the primary key, which is the de-duplication.
        let again = insert_command("https://a.test");
        assert!(again.is_err(), "duplicate (deployment, command) accepted");
    }

    #[test]
    fn deleting_a_deployment_takes_its_rows_with_it() {
        let dir = tempfile::tempdir().expect("temp dir");
        let conn = open(&dir.path().join(DB_FILE_NAME)).expect("open");

        conn.execute(
            "INSERT INTO deployments (deployment_id, label, added_at, remote_enabled)
             VALUES ('https://a.test', '고객사 서버', '2026-09-11T00:00:00Z', 0)",
            [],
        )
        .expect("insert deployment");
        conn.execute(
            "INSERT INTO outbox (deployment_id, seq, envelope_blob)
             VALUES ('https://a.test', 1, x'00')",
            [],
        )
        .expect("insert outbox row");

        conn.execute(
            "DELETE FROM deployments WHERE deployment_id = 'https://a.test'",
            [],
        )
        .expect("delete deployment");

        let left: i64 = conn
            .query_row("SELECT COUNT(*) FROM outbox", [], |r| r.get(0))
            .expect("count");
        assert_eq!(left, 0, "foreign_keys=ON should cascade");
    }
}
