//! The store as this app composes it — the base's schema steps and the sample's (`notes::MIGRATIONS`)
//! in the one version sequence — against the schema the app had before the two were split.
//!
//! `fixtures/schema-v4.tsv` is `sqlite_master` of a fresh database made by the build in which the
//! base's migration list still held the sample's steps (v1–v4): every table, index and the SQL they
//! were made with. A database left at any earlier version, or a fresh one, must come out exactly
//! like it, with its rows, and record the same four versions.

use std::path::Path;

use ari_base_lib::notes;
use ari_base_lib::storage::db::{self, Migration, BASE_MIGRATIONS, DB_FILE_NAME};
use rusqlite::Connection;

const BEFORE_THE_SPLIT: &str = include_str!("fixtures/schema-v4.tsv");

/// `sqlite_master` in the fixture's form: type, name, table and SQL, newlines escaped.
fn schema(conn: &Connection) -> String {
    let mut stmt = conn
        .prepare("SELECT type, name, tbl_name, COALESCE(sql, '') FROM sqlite_master ORDER BY type, name")
        .unwrap();
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?)))
        .unwrap();
    rows.map(|row| {
        let (kind, name, table, sql) = row.unwrap();
        format!("{kind}\t{name}\t{table}\t{}\n", sql.replace('\n', "\\n"))
    })
    .collect()
}

fn versions(conn: &Connection) -> Vec<i64> {
    conn.prepare("SELECT version FROM schema_migrations ORDER BY version")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

/// A file holding `steps` and nothing else, recorded as an earlier build recorded them.
fn left_at(path: &Path, steps: &[Migration]) {
    let conn = Connection::open(path).unwrap();
    // As `storage::db::migrate` has always made it: `sqlite_master` keeps the text.
    conn.execute_batch(
        "PRAGMA foreign_keys=ON;
         CREATE TABLE schema_migrations (
             version    INTEGER PRIMARY KEY NOT NULL,
             applied_at TEXT NOT NULL
         )",
    )
    .unwrap();
    for step in steps {
        conn.execute_batch(step.sql).unwrap();
        conn.execute("INSERT INTO schema_migrations (version, applied_at) VALUES (?1, datetime('now'))", [step.version])
            .unwrap();
    }
    conn.execute(
        "INSERT INTO origins (origin, label, trust_kind, added_at) VALUES ('app://bundled', 'App', 'bundled', '2026-11-01T00:00:00Z')",
        [],
    )
    .unwrap();
}

/// The steps keep the numbers a database on disk records them by: the base's 1 and 2, the sample's
/// 3 and 4, and the app is built with the sample's.
#[test]
fn the_steps_keep_their_numbers() {
    let numbers = |steps: &[Migration]| steps.iter().map(|s| s.version).collect::<Vec<_>>();
    assert_eq!(numbers(BASE_MIGRATIONS), [1, 2]);
    assert_eq!(numbers(notes::MIGRATIONS), [3, 4]);
    assert_eq!(numbers(ari_base_lib::APP_FEATURE.migrations), [3, 4]);
    assert_eq!(numbers(&db::steps(notes::MIGRATIONS).unwrap()), [1, 2, 3, 4]);
}

#[test]
fn a_fresh_database_is_the_schema_from_before_the_split() {
    let dir = tempfile::tempdir().unwrap();
    let conn = db::open(&dir.path().join(DB_FILE_NAME)).unwrap();
    assert_eq!(schema(&conn), BEFORE_THE_SPLIT);
    assert_eq!(versions(&conn), [1, 2, 3, 4]);
}

/// A database left at v1, v2 (before the sample's table), v3 (with it) or v4 (today's) opens into the
/// same schema, keeps its rows, and records each version once.
#[test]
fn a_database_left_at_each_earlier_version_opens_unchanged() {
    let all: Vec<Migration> = db::steps(notes::MIGRATIONS).unwrap();
    for at in 1..=all.len() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(DB_FILE_NAME);
        left_at(&path, &all[..at]);
        if at >= 3 {
            let conn = Connection::open(&path).unwrap();
            conn.execute(
                "INSERT INTO notes (origin, id, created_at_ms, updated_at_ms, note_blob) VALUES ('app://bundled', 'n1', 1, 2, x'00')",
                [],
            )
            .unwrap();
        }
        let conn = db::open(&path).unwrap_or_else(|e| panic!("v{at}: {e}"));
        assert_eq!(schema(&conn), BEFORE_THE_SPLIT, "left at v{at}");
        assert_eq!(versions(&conn), [1, 2, 3, 4], "left at v{at}");
        let origins: i64 = conn.query_row("SELECT COUNT(*) FROM origins", [], |r| r.get(0)).unwrap();
        assert_eq!(origins, 1, "left at v{at}: its rows survive");
        let kept: Vec<(String, i64, i64, i64)> = conn
            .prepare("SELECT id, created_at_ms, updated_at_ms, pinned FROM notes")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        let expected = if at >= 3 { vec![("n1".to_string(), 1, 2, 0)] } else { vec![] };
        assert_eq!(kept, expected, "left at v{at}: a note is kept, unpinned");
        // A note goes with its origin like every other row.
        conn.execute("DELETE FROM origins WHERE origin = 'app://bundled'", []).unwrap();
        let left: i64 = conn.query_row("SELECT COUNT(*) FROM notes", [], |r| r.get(0)).unwrap();
        assert_eq!(left, 0);
        drop(conn);
        // And a second open changes nothing.
        let conn = db::open(&path).unwrap();
        assert_eq!(schema(&conn), BEFORE_THE_SPLIT);
        assert_eq!(versions(&conn), [1, 2, 3, 4]);
    }
}

/// A database the app wrote cannot be opened by a build without the sample: it records steps that
/// build does not have (a fork has its own identifier, and so its own data folder).
#[test]
fn a_build_without_the_samples_steps_refuses_the_apps_database() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(DB_FILE_NAME);
    drop(db::open(&path).unwrap());
    assert!(db::open_with(&path, &[]).is_err());
}
