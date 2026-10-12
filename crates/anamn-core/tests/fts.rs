//! Full-text index behaviour (P2b, #166/#174).
//!
//! The index covers the body **and** the stored tags/facets, so
//! a tag value is findable without appearing in the body; a drifted or
//! wiped index can be rebuilt from the rows.

use anamn_core::store::{DB_SCHEMA_VERSION, NewMemory, Store, WriteResult};
use rusqlite::Connection;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn tmp_path(tag: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!("anamn-fts-{}-{}-{}.db", std::process::id(), n, tag))
}

fn cleanup(path: &Path) {
    let _ = std::fs::remove_file(path);
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut os = path.as_os_str().to_owned();
        os.push(suffix);
        let _ = std::fs::remove_file(PathBuf::from(os));
    }
}

fn raw(path: &Path, key: &str) -> Connection {
    let conn = Connection::open(path).expect("raw open");
    conn.pragma_update(None, "key", key).expect("key");
    conn
}

fn remember(store: &mut Store, body: &str, tag: &str, facet: &str) -> String {
    match store
        .remember(NewMemory {
            body: body.to_string(),
            tags: vec![tag.to_string()],
            facets: vec![facet.to_string()],
            ..Default::default()
        })
        .expect("remember")
    {
        WriteResult::Created(m) => m.id,
        WriteResult::Conflict(_) => panic!("unexpected conflict"),
    }
}

#[test]
fn tag_and_facet_values_are_searchable() {
    let path = tmp_path("tags");
    let mut store = Store::open(&path, "fts-key-1").expect("open");
    let id = remember(
        &mut store,
        "a plain body with no unusual words",
        "bramblewick",
        "zephyrfacet",
    );

    for probe in ["bramblewick", "zephyrfacet"] {
        assert!(
            store
                .search(probe)
                .expect("search")
                .iter()
                .any(|m| m.id == id),
            "searching the stored value {probe:?} must find the row"
        );
    }
    // The body itself still matches, unchanged.
    assert!(
        store
            .search("unusual")
            .expect("search")
            .iter()
            .any(|m| m.id == id)
    );

    drop(store);
    cleanup(&path);
}

#[test]
fn rebuild_fts_restores_a_wiped_index() {
    let path = tmp_path("rebuild");
    let key = "fts-key-2";
    let mut store = Store::open(&path, key).expect("open");
    let id = remember(
        &mut store,
        "wiped index probe with kelp",
        "driftwood",
        "anchor",
    );
    assert!(!store.search("wiped").expect("search").is_empty());

    {
        let conn = raw(&path, key);
        conn.execute_batch("DELETE FROM memories_fts;")
            .expect("wipe index");
    }
    assert!(
        store.search("wiped").expect("search").is_empty(),
        "the index really is empty"
    );

    let indexed = store.rebuild_fts().expect("rebuild");
    assert!(indexed >= 1, "rows were reindexed, got {indexed}");
    assert!(
        store
            .search("wiped")
            .expect("search")
            .iter()
            .any(|m| m.id == id)
    );
    assert!(
        store
            .search("driftwood")
            .expect("search")
            .iter()
            .any(|m| m.id == id)
    );

    drop(store);
    cleanup(&path);
}

#[test]
fn a_v1_body_only_index_is_reindexed_on_open() {
    let path = tmp_path("v1");
    let key = "fts-key-3";
    let mut store = Store::open(&path, key).expect("open");
    let id = remember(
        &mut store,
        "v1 migration body text",
        "bramblewick-tag",
        "zephyrfacet",
    );
    drop(store);

    // Downgrade the file to the v1 shape: index over the body only.
    {
        let conn = raw(&path, key);
        conn.execute_batch(
            "DROP TABLE memories_fts;
             CREATE VIRTUAL TABLE memories_fts USING fts5(body);
             INSERT INTO memories_fts(rowid, body)
                 SELECT fts_rowid, body FROM memories WHERE fts_rowid IS NOT NULL;
             PRAGMA user_version = 1;",
        )
        .expect("downgrade to v1");
    }

    let store = Store::open(&path, key).expect("migrating open");
    let version: i64 = raw(&path, key)
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .expect("version");
    assert_eq!(
        version, DB_SCHEMA_VERSION as i64,
        "migrated to the current schema version"
    );
    assert!(
        store
            .search("v1")
            .expect("search")
            .iter()
            .any(|m| m.id == id),
        "the body is still indexed after the rebuild"
    );
    assert!(
        store
            .search("bramblewick-tag")
            .expect("search")
            .iter()
            .any(|m| m.id == id),
        "the migration reindexed the stored tag values"
    );

    drop(store);
    cleanup(&path);
}

/// Review fix (P2b): a rebuild indexes **live current** rows only. A
/// superseded version's index row was deleted when it was replaced;
/// re-adding it would skew BM25 corpus statistics and make the index
/// disagree with the rows `search` joins on.
#[test]
fn rebuild_fts_indexes_only_live_current_rows() {
    let path = tmp_path("live-only");
    let key = "fts-key-4";
    let mut store = Store::open(&path, key).expect("open");
    let id = remember(&mut store, "first live body kelp", "tag-one", "facet-one");
    store
        .supersede(&id, "second live body kelp", None, None)
        .expect("supersede");
    assert_eq!(store.history(&id).expect("history").len(), 2);

    let indexed = store.rebuild_fts().expect("rebuild");
    assert_eq!(indexed, 1, "only the live current row is indexed");
    let count: i64 = raw(&path, key)
        .query_row("SELECT COUNT(*) FROM memories_fts", [], |r| r.get(0))
        .expect("fts count");
    assert_eq!(count, 1, "no dead version came back");

    // Search still finds the live version, never the replaced one.
    let hits = store.search("kelp").expect("search");
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert!(hits[0].body.contains("second live body"), "{hits:?}");

    drop(store);
    cleanup(&path);
}
