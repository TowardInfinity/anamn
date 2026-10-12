//! Schema-version migration tests (P2a, #193).
//!
//! A store created before versioning existed reports `PRAGMA user_version
//! = 0` and is missing the columns added since. Opening it must migrate
//! it once, under a version, and an unknown *newer* version must be
//! refused instead of guessed at.

use anamn_core::store::{DB_SCHEMA_VERSION, Error, NewMemory, Store, WriteResult};
use rusqlite::Connection;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn tmp_path(tag: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!(
        "anamn-migration-{}-{}-{}.db",
        std::process::id(),
        n,
        tag
    ))
}

fn cleanup(path: &Path) {
    let _ = std::fs::remove_file(path);
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut os = path.as_os_str().to_owned();
        os.push(suffix);
        let _ = std::fs::remove_file(PathBuf::from(os));
    }
}

/// Raw (unmigrated) view of the file, opened with the same SQLCipher key.
fn raw(path: &Path, key: &str) -> Connection {
    let conn = Connection::open(path).expect("raw open");
    conn.pragma_update(None, "key", key).expect("key");
    conn
}

fn user_version(conn: &Connection) -> i64 {
    conn.query_row("PRAGMA user_version", [], |r| r.get(0))
        .expect("user_version")
}

fn columns(conn: &Connection, table: &str) -> Vec<String> {
    let mut stmt = conn
        .prepare(&format!("PRAGMA table_info({table})"))
        .expect("prepare");
    stmt.query_map([], |r| r.get(1))
        .expect("map")
        .collect::<Result<_, _>>()
        .expect("columns")
}

/// The pre-versioning shape: memories without `origin`, an outbox without
/// `op`/`link_to`/`link_relation`, and no `user_version` stamp.
fn write_v0_store(path: &Path, key: &str) {
    let conn = raw(path, key);
    conn.execute_batch(
        "CREATE TABLE memories(
             id TEXT NOT NULL, version INTEGER NOT NULL, body TEXT NOT NULL,
             facets TEXT NOT NULL DEFAULT '[]', tags TEXT NOT NULL DEFAULT '[]',
             provenance TEXT, tombstone INTEGER NOT NULL DEFAULT 0,
             valid_from INTEGER, valid_to INTEGER, fts_rowid INTEGER,
             created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL,
             PRIMARY KEY (id, version));
         CREATE TABLE sync_meta(k TEXT PRIMARY KEY, v TEXT NOT NULL);
         CREATE TABLE sync_outbox(
             seq INTEGER PRIMARY KEY AUTOINCREMENT,
             event_id TEXT UNIQUE NOT NULL,
             memory_id TEXT NOT NULL,
             body TEXT NOT NULL,
             facets TEXT NOT NULL DEFAULT '[]',
             tags TEXT NOT NULL DEFAULT '[]',
             provenance TEXT,
             valid_from INTEGER,
             valid_to INTEGER,
             origin TEXT NOT NULL,
             created_at INTEGER NOT NULL);
         INSERT INTO memories(id, version, body, created_at, updated_at)
             VALUES ('legacy-1', 1, 'legacy row survives', 10, 10);",
    )
    .expect("legacy schema");
    assert_eq!(user_version(&conn), 0, "fixture is pre-versioning");
}

#[test]
fn legacy_v0_store_is_migrated_once_and_keeps_its_rows() {
    let path = tmp_path("v0");
    let key = "migration-v0-key";
    write_v0_store(&path, key);

    let mut store = Store::open(&path, key).expect("migrating open");

    // Stamped at the current version, not left at 0.
    let conn = raw(&path, key);
    assert_eq!(
        user_version(&conn),
        DB_SCHEMA_VERSION as i64,
        "migrated to the current version"
    );
    // The columns the old probes added are present.
    assert!(columns(&conn, "memories").iter().any(|c| c == "origin"));
    for want in ["op", "link_to", "link_relation"] {
        assert!(
            columns(&conn, "sync_outbox").iter().any(|c| c == want),
            "missing outbox column {want}"
        );
    }
    // v5 adds the local-only serve log (#201 item 2).
    assert!(
        columns(&conn, "serve_log").iter().any(|c| c == "body_hash"),
        "serve_log missing after migration"
    );

    // The legacy row survived and the added column defaulted to empty.
    let mem = store.get("legacy-1").expect("legacy row readable");
    assert_eq!(mem.body, "legacy row survives");
    assert_eq!(mem.origin, "");

    // And the migrated store is fully writable.
    match store
        .remember(NewMemory {
            body: "after migration bramblewick lantern".to_string(),
            ..Default::default()
        })
        .expect("remember")
    {
        WriteResult::Created(_) => {}
        WriteResult::Conflict(_) => panic!("unexpected conflict"),
    }
    assert!(
        store
            .search("bramblewick")
            .expect("search")
            .iter()
            .any(|m| m.body.contains("after migration"))
    );

    drop(conn);
    drop(store);
    cleanup(&path);
}

#[test]
fn reopening_a_migrated_store_is_a_no_op() {
    let path = tmp_path("reopen");
    let key = "migration-reopen-key";
    write_v0_store(&path, key);
    let mut store = Store::open(&path, key).expect("first open");
    match store
        .remember(NewMemory {
            body: "kept across reopen".to_string(),
            ..Default::default()
        })
        .expect("remember")
    {
        WriteResult::Created(_) => {}
        WriteResult::Conflict(_) => panic!("unexpected conflict"),
    }
    drop(store);

    let store = Store::open(&path, key).expect("second open");
    assert_eq!(user_version(&raw(&path, key)), DB_SCHEMA_VERSION as i64);
    assert_eq!(
        store.get("legacy-1").expect("legacy row").body,
        "legacy row survives"
    );
    assert!(
        store
            .search("kept across reopen")
            .expect("search")
            .iter()
            .any(|m| m.body == "kept across reopen")
    );
    drop(store);
    cleanup(&path);
}

#[test]
fn a_newer_schema_version_is_refused() {
    let path = tmp_path("future");
    let key = "migration-future-key";
    {
        let store = Store::open(&path, key).expect("open");
        drop(store);
    }
    {
        let conn = raw(&path, key);
        conn.pragma_update(None, "user_version", 999i64)
            .expect("stamp future version");
    }
    match Store::open(&path, key) {
        Err(Error::Invalid(msg)) => {
            assert!(msg.contains("newer than this anamn"), "{msg}");
            assert!(msg.contains("999"), "names the version: {msg}");
        }
        Ok(_) => panic!("a future schema version must be refused, not opened"),
        Err(other) => panic!("expected an invalid-schema error, got {other:?}"),
    }
    cleanup(&path);
}
