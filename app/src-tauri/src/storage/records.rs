//! The `record_keys` table (RLY-4-4, schema v8).
//!
//! One row per `(deployment, conversation, keyGeneration)`, holding the 32 bytes
//! `crypto::records::RecordKey` generated for it, sealed under the storage key like every other
//! business value in this database.
//!
//! Why this is a table and not a field on `conversations`: a conversation has *several* live
//! generations. Rotation on revocation adds one and retires the previous, and the app still has to
//! open what it wrote before the rotation — a snapshot read, or a re-upload after the transport
//! switched (§7.3, "직접 연결과 중계 사이에 키가 바뀌어 새 암호문으로 재전송되어도"). So the
//! generation is part of the key rather than a column that gets overwritten, and nothing here
//! deletes: `retired_at` marks "no longer the one new records are sealed with".
//!
//! Nothing in this module decides *when* to rotate. That is `auth::browser_approval`, which is where
//! the revocation the design ties rotation to actually happens.

use rusqlite::{Connection, OptionalExtension};

use crate::crypto::records::{RecordError, RecordKey};

use super::{Storage, StorageError};

/// One generation of one conversation's record key, as the envelope producer needs it.
pub struct StoredRecordKey {
    pub conversation_id: String,
    pub key_generation: u32,
    pub key: RecordKey,
    /// `None` while this is the generation new records are sealed with.
    pub retired_at: Option<String>,
}

#[derive(Debug)]
pub enum RecordStoreError {
    Storage(StorageError),
    Record(RecordError),
}

impl std::fmt::Display for RecordStoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RecordStoreError::Storage(e) => write!(f, "{e}"),
            RecordStoreError::Record(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for RecordStoreError {}

impl From<StorageError> for RecordStoreError {
    fn from(e: StorageError) -> Self {
        RecordStoreError::Storage(e)
    }
}

impl From<RecordError> for RecordStoreError {
    fn from(e: RecordError) -> Self {
        RecordStoreError::Record(e)
    }
}

impl From<rusqlite::Error> for RecordStoreError {
    fn from(e: rusqlite::Error) -> Self {
        RecordStoreError::Storage(StorageError::Sqlite {
            context: "record_keys".into(),
            source: e,
        })
    }
}

/// The row's primary key in schema order, which is also the blob's associated data.
fn blob_key(deployment_id: &str, conversation_id: &str, generation: u32) -> [String; 3] {
    [
        deployment_id.to_string(),
        conversation_id.to_string(),
        generation.to_string(),
    ]
}

fn seal(
    storage: &Storage,
    deployment_id: &str,
    conversation_id: &str,
    generation: u32,
    key: &RecordKey,
) -> Result<Vec<u8>, StorageError> {
    let parts = blob_key(deployment_id, conversation_id, generation);
    let refs: Vec<&str> = parts.iter().map(String::as_str).collect();
    storage.encrypt_blob("record_keys", &refs, key.as_bytes())
}

fn open(
    storage: &Storage,
    deployment_id: &str,
    conversation_id: &str,
    generation: u32,
    blob: &[u8],
) -> Result<RecordKey, RecordStoreError> {
    let parts = blob_key(deployment_id, conversation_id, generation);
    let refs: Vec<&str> = parts.iter().map(String::as_str).collect();
    let raw = storage.decrypt_blob("record_keys", &refs, blob)?;
    Ok(RecordKey::from_bytes(&raw)?)
}

/// The generation new records are sealed with, making one if the conversation has none.
///
/// Idempotent per conversation: two callers that both find nothing race on the primary key, and the
/// loser reads the winner's row rather than overwriting it. That matters more than it looks — two
/// record keys for one generation would mean half the uploaded events could not be opened with the
/// key the envelopes carried.
pub fn current_key(
    storage: &Storage,
    deployment_id: &str,
    conversation_id: &str,
    now_iso: &str,
) -> Result<StoredRecordKey, RecordStoreError> {
    if let Some(found) = live_key(storage, deployment_id, conversation_id)? {
        return Ok(found);
    }
    create_generation(storage, deployment_id, conversation_id, 0, now_iso)
}

/// The live (not retired) generation, or `None`.
pub fn live_key(
    storage: &Storage,
    deployment_id: &str,
    conversation_id: &str,
) -> Result<Option<StoredRecordKey>, RecordStoreError> {
    let row: Option<(u32, Vec<u8>)> = storage
        .conn()
        .query_row(
            "SELECT key_generation, key_blob FROM record_keys
              WHERE deployment_id = ?1 AND conversation_id = ?2 AND retired_at IS NULL
              ORDER BY key_generation DESC LIMIT 1",
            rusqlite::params![deployment_id, conversation_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;

    match row {
        None => Ok(None),
        Some((generation, blob)) => Ok(Some(StoredRecordKey {
            conversation_id: conversation_id.to_string(),
            key_generation: generation,
            key: open(storage, deployment_id, conversation_id, generation, &blob)?,
            retired_at: None,
        })),
    }
}

/// Writes a new generation with a fresh random key. Retires every earlier generation of the same
/// conversation in the same transaction, so there is never more than one live generation to choose
/// between.
pub fn create_generation(
    storage: &Storage,
    deployment_id: &str,
    conversation_id: &str,
    generation: u32,
    now_iso: &str,
) -> Result<StoredRecordKey, RecordStoreError> {
    let key = RecordKey::generate();
    let blob = seal(storage, deployment_id, conversation_id, generation, &key)?;
    let conn = storage.conn();

    conn.execute("BEGIN IMMEDIATE", [])?;
    let applied = (|| -> Result<Option<(u32, Vec<u8>)>, rusqlite::Error> {
        // An existing row for this generation wins: see `current_key`'s note on why two keys for
        // one generation is the outcome to avoid.
        let inserted = conn.execute(
            "INSERT OR IGNORE INTO record_keys
                 (deployment_id, conversation_id, key_generation, key_blob, created_at, retired_at)
             VALUES (?1, ?2, ?3, ?4, ?5, NULL)",
            rusqlite::params![deployment_id, conversation_id, generation, blob, now_iso],
        )?;
        conn.execute(
            "UPDATE record_keys SET retired_at = ?4
              WHERE deployment_id = ?1 AND conversation_id = ?2
                AND key_generation < ?3 AND retired_at IS NULL",
            rusqlite::params![deployment_id, conversation_id, generation, now_iso],
        )?;
        if inserted == 1 {
            return Ok(None);
        }
        conn.query_row(
            "SELECT key_generation, key_blob FROM record_keys
              WHERE deployment_id = ?1 AND conversation_id = ?2 AND key_generation = ?3",
            rusqlite::params![deployment_id, conversation_id, generation],
            |r| Ok(Some((r.get(0)?, r.get(1)?))),
        )
    })();

    match applied {
        Ok(existing) => {
            conn.execute("COMMIT", [])?;
            match existing {
                None => Ok(StoredRecordKey {
                    conversation_id: conversation_id.to_string(),
                    key_generation: generation,
                    key,
                    retired_at: None,
                }),
                Some((generation, blob)) => Ok(StoredRecordKey {
                    conversation_id: conversation_id.to_string(),
                    key_generation: generation,
                    key: open(storage, deployment_id, conversation_id, generation, &blob)?,
                    retired_at: None,
                }),
            }
        }
        Err(e) => {
            // A row inserted without its predecessors retired would leave two live generations.
            let _ = conn.execute("ROLLBACK", []);
            Err(e.into())
        }
    }
}

/// Moves a conversation to the next generation. Returns the new live key.
///
/// This is what revocation does instead of re-wrapping (design §7.2: "남은 수신자를 대상으로 기록 키
/// 세대를 교체하여 이후 내용은 회수된 키로 읽을 수 없게 한다"). The old generation's key stays in the
/// table, retired: the app keeps reading its own history, and what the revoked browser loses is the
/// *next* generation's envelope, which is never produced for it.
pub fn rotate(
    storage: &Storage,
    deployment_id: &str,
    conversation_id: &str,
    now_iso: &str,
) -> Result<StoredRecordKey, RecordStoreError> {
    let highest: Option<u32> = storage
        .conn()
        .query_row(
            "SELECT MAX(key_generation) FROM record_keys
              WHERE deployment_id = ?1 AND conversation_id = ?2",
            rusqlite::params![deployment_id, conversation_id],
            |r| r.get(0),
        )
        .optional()?
        .flatten();

    // Counting from the highest ever rather than from the live one: a generation number must never
    // be reused, because the number is inside every record's associated data and inside every
    // envelope's wrap transcript.
    let next = highest.map(|g| g.saturating_add(1)).unwrap_or(0);
    create_generation(storage, deployment_id, conversation_id, next, now_iso)
}

/// Every generation of one conversation, newest first. Used when a newly approved browser is granted
/// the whole history ("과거 기록 포함").
pub fn all_generations(
    storage: &Storage,
    deployment_id: &str,
    conversation_id: &str,
) -> Result<Vec<StoredRecordKey>, RecordStoreError> {
    let conn = storage.conn();
    let mut stmt = conn.prepare(
        "SELECT key_generation, key_blob, retired_at FROM record_keys
          WHERE deployment_id = ?1 AND conversation_id = ?2
          ORDER BY key_generation DESC",
    )?;
    let rows = stmt.query_map(rusqlite::params![deployment_id, conversation_id], |r| {
        Ok((
            r.get::<_, u32>(0)?,
            r.get::<_, Vec<u8>>(1)?,
            r.get::<_, Option<String>>(2)?,
        ))
    })?;

    let mut out = Vec::new();
    for row in rows {
        let (generation, blob, retired_at) = row?;
        out.push(StoredRecordKey {
            conversation_id: conversation_id.to_string(),
            key_generation: generation,
            key: open(storage, deployment_id, conversation_id, generation, &blob)?,
            retired_at,
        });
    }
    Ok(out)
}

/// Hands out the next AEAD nonce counter for a relayed command under one record key generation
/// (RLY-4-4b).
///
/// **Persisted, not in memory, and that is the whole point.** A relayed command travels under keys
/// derived from the conversation's record key (`crypto::records::derive_command_keys`), and a record
/// key is a row that outlives the process. A counter kept in a field would restart at 0 against a key
/// that did not, so the first relayed answer after every restart would reuse
/// `(key, direction ‖ 0)` — plaintext XOR and tag forgery in GCM, the same class of defect as
/// RLY-4-1 결함 1. The loopback path is safe from this only because its key is renegotiated whenever
/// its counter restarts; here the key does not restart, so the counter must not either.
///
/// Read-and-increment in one statement, so two callers cannot be handed one value. `next_seq` is what
/// to hand out next rather than what was last used, which is why a row that does not exist yet needs
/// no special case beyond the insert.
///
/// Rotating the generation starts a fresh counter at 0 by construction — a different
/// `key_generation` is a different row — and that is correct precisely because it is also a different
/// key.
pub fn take_command_seq(
    storage: &Storage,
    deployment_id: &str,
    conversation_id: &str,
    key_generation: u32,
) -> Result<u64, RecordStoreError> {
    let conn = storage.conn();
    conn.execute(
        "INSERT OR IGNORE INTO record_command_seq
             (deployment_id, conversation_id, key_generation, next_seq)
         VALUES (?1, ?2, ?3, 0)",
        rusqlite::params![deployment_id, conversation_id, key_generation],
    )?;
    let taken: i64 = conn.query_row(
        "UPDATE record_command_seq SET next_seq = next_seq + 1
          WHERE deployment_id = ?1 AND conversation_id = ?2 AND key_generation = ?3
      RETURNING next_seq - 1",
        rusqlite::params![deployment_id, conversation_id, key_generation],
        |row| row.get(0),
    )?;
    Ok(taken as u64)
}

/// Every conversation of one server that has a record key, i.e. every conversation whose records are
/// shared. The list revocation rotates.
pub fn shared_conversations(
    conn: &Connection,
    deployment_id: &str,
) -> Result<Vec<String>, RecordStoreError> {
    let mut stmt = conn.prepare(
        "SELECT DISTINCT conversation_id FROM record_keys
          WHERE deployment_id = ?1 ORDER BY conversation_id",
    )?;
    let rows = stmt.query_map(rusqlite::params![deployment_id], |r| r.get::<_, String>(0))?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::enrollment::ensure_deployment;
    use crate::storage::secrets::InMemorySecretStore;

    const DEPLOYMENT_A: &str = "https://issue.example-a.test";
    const DEPLOYMENT_B: &str = "https://issue.example-b.test";
    const NOW: &str = "2026-09-12T00:00:00.000Z";

    fn open_storage(dir: &std::path::Path) -> Storage {
        let storage = Storage::open_in(dir, &InMemorySecretStore::new()).expect("open");
        for id in [DEPLOYMENT_A, DEPLOYMENT_B] {
            ensure_deployment(storage.conn(), id, NOW).expect("register");
        }
        storage
    }

    #[test]
    fn the_first_read_makes_a_key_and_the_second_reads_the_same_one() {
        let dir = tempfile::tempdir().expect("temp dir");
        let storage = open_storage(dir.path());

        let first = current_key(&storage, DEPLOYMENT_A, "conv_1", NOW).expect("first");
        assert_eq!(first.key_generation, 0);
        let second = current_key(&storage, DEPLOYMENT_A, "conv_1", NOW).expect("second");
        assert_eq!(second.key_generation, 0);
        assert_eq!(
            first.key.as_bytes(),
            second.key.as_bytes(),
            "a second read must not mint a second key for one generation"
        );
    }

    #[test]
    fn a_record_key_is_sealed_in_the_file_and_not_readable_from_it() {
        let dir = tempfile::tempdir().expect("temp dir");
        let storage = open_storage(dir.path());
        let stored = current_key(&storage, DEPLOYMENT_A, "conv_1", NOW).expect("key");

        let blob: Vec<u8> = storage
            .conn()
            .query_row("SELECT key_blob FROM record_keys", [], |r| r.get(0))
            .expect("blob");
        assert!(
            !blob.windows(32).any(|w| w == stored.key.as_bytes()),
            "the record key must not be in the column in the clear"
        );
    }

    #[test]
    fn a_key_survives_a_restart() {
        let dir = tempfile::tempdir().expect("temp dir");
        let secrets = InMemorySecretStore::new();
        let before = {
            let storage = Storage::open_in(dir.path(), &secrets).expect("open");
            ensure_deployment(storage.conn(), DEPLOYMENT_A, NOW).expect("register");
            current_key(&storage, DEPLOYMENT_A, "conv_1", NOW)
                .expect("key")
                .key
        };

        let storage = Storage::open_in(dir.path(), &secrets).expect("reopen");
        let after = live_key(&storage, DEPLOYMENT_A, "conv_1")
            .expect("read")
            .expect("still there");
        assert_eq!(after.key.as_bytes(), before.as_bytes());
    }

    #[test]
    fn rotation_adds_a_generation_retires_the_old_one_and_never_reuses_a_number() {
        let dir = tempfile::tempdir().expect("temp dir");
        let storage = open_storage(dir.path());
        let gen0 = current_key(&storage, DEPLOYMENT_A, "conv_1", NOW).expect("gen0");

        let gen1 = rotate(&storage, DEPLOYMENT_A, "conv_1", "2026-09-12T01:00:00.000Z").expect("rotate");
        assert_eq!(gen1.key_generation, 1);
        assert_ne!(gen0.key.as_bytes(), gen1.key.as_bytes(), "rotation is a new secret");

        // One live generation, and it is the new one.
        let live = live_key(&storage, DEPLOYMENT_A, "conv_1")
            .expect("read")
            .expect("live");
        assert_eq!(live.key_generation, 1);

        // The old one is still readable by the app — retired, not deleted.
        let all = all_generations(&storage, DEPLOYMENT_A, "conv_1").expect("all");
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].key_generation, 1);
        assert_eq!(all[1].key_generation, 0);
        assert!(all[1].retired_at.is_some());
        assert_eq!(all[1].key.as_bytes(), gen0.key.as_bytes());

        let gen2 = rotate(&storage, DEPLOYMENT_A, "conv_1", "2026-09-12T02:00:00.000Z").expect("again");
        assert_eq!(gen2.key_generation, 2);
    }

    #[test]
    fn two_servers_keep_their_own_keys_for_the_same_conversation_id() {
        // D8: a conversation id is only unique under one deployment.
        let dir = tempfile::tempdir().expect("temp dir");
        let storage = open_storage(dir.path());
        let a = current_key(&storage, DEPLOYMENT_A, "conv_1", NOW).expect("a");
        let b = current_key(&storage, DEPLOYMENT_B, "conv_1", NOW).expect("b");
        assert_ne!(a.key.as_bytes(), b.key.as_bytes());

        assert_eq!(
            shared_conversations(storage.conn(), DEPLOYMENT_A).expect("list"),
            vec!["conv_1".to_string()]
        );
        rotate(&storage, DEPLOYMENT_A, "conv_1", NOW).expect("rotate A");
        assert_eq!(
            live_key(&storage, DEPLOYMENT_B, "conv_1")
                .expect("read")
                .expect("live")
                .key_generation,
            0,
            "rotating one server's conversation must not touch another's"
        );
    }

    #[test]
    fn the_shared_conversation_list_is_what_a_revocation_rotates() {
        let dir = tempfile::tempdir().expect("temp dir");
        let storage = open_storage(dir.path());
        assert!(shared_conversations(storage.conn(), DEPLOYMENT_A)
            .expect("list")
            .is_empty());

        for conversation in ["conv_2", "conv_1"] {
            current_key(&storage, DEPLOYMENT_A, conversation, NOW).expect("key");
        }
        assert_eq!(
            shared_conversations(storage.conn(), DEPLOYMENT_A).expect("list"),
            vec!["conv_1".to_string(), "conv_2".to_string()]
        );
    }

    #[test]
    fn the_command_counter_never_repeats_and_survives_a_restart() {
        // The property the relayed path's AEAD rests on: a nonce counter lives with the key, not
        // with the process (RLY-4-4b).
        let dir = tempfile::tempdir().expect("temp dir");
        let secrets = InMemorySecretStore::new();
        let first = {
            let storage = Storage::open_in(dir.path(), &secrets).expect("open");
            ensure_deployment(storage.conn(), DEPLOYMENT_A, NOW).expect("register");
            let a = take_command_seq(&storage, DEPLOYMENT_A, "conv_1", 0).expect("take");
            let b = take_command_seq(&storage, DEPLOYMENT_A, "conv_1", 0).expect("take");
            assert_eq!((a, b), (0, 1));
            b
        };

        // The restart this table exists for. An in-memory counter would answer 0 here, against a key
        // that is still the same one.
        let storage = Storage::open_in(dir.path(), &secrets).expect("reopen");
        let after = take_command_seq(&storage, DEPLOYMENT_A, "conv_1", 0).expect("take");
        assert_eq!(after, first + 1, "a restart must not rewind the counter");
    }

    #[test]
    fn each_generation_conversation_and_server_counts_on_its_own() {
        let dir = tempfile::tempdir().expect("temp dir");
        let storage = open_storage(dir.path());
        take_command_seq(&storage, DEPLOYMENT_A, "conv_1", 0).expect("take");
        take_command_seq(&storage, DEPLOYMENT_A, "conv_1", 0).expect("take");

        // A rotation is a new key, so starting at 0 is right rather than merely harmless.
        assert_eq!(
            take_command_seq(&storage, DEPLOYMENT_A, "conv_1", 1).expect("take"),
            0
        );
        assert_eq!(
            take_command_seq(&storage, DEPLOYMENT_A, "conv_2", 0).expect("take"),
            0
        );
        // D8.
        assert_eq!(
            take_command_seq(&storage, DEPLOYMENT_B, "conv_1", 0).expect("take"),
            0
        );
        // And the original kept counting.
        assert_eq!(
            take_command_seq(&storage, DEPLOYMENT_A, "conv_1", 0).expect("take"),
            2
        );
    }

    #[test]
    fn removing_a_server_takes_its_record_keys_and_its_counters_with_it() {
        let dir = tempfile::tempdir().expect("temp dir");
        let storage = open_storage(dir.path());
        current_key(&storage, DEPLOYMENT_A, "conv_1", NOW).expect("key");
        take_command_seq(&storage, DEPLOYMENT_A, "conv_1", 0).expect("take");

        storage
            .conn()
            .execute(
                "DELETE FROM deployments WHERE deployment_id = ?1",
                rusqlite::params![DEPLOYMENT_A],
            )
            .expect("delete");
        assert!(shared_conversations(storage.conn(), DEPLOYMENT_A)
            .expect("list")
            .is_empty());
        let counters: i64 = storage
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM record_command_seq WHERE deployment_id = ?1",
                rusqlite::params![DEPLOYMENT_A],
                |r| r.get(0),
            )
            .expect("count");
        assert_eq!(counters, 0, "the counter cascades with its server (D8)");
    }

}
