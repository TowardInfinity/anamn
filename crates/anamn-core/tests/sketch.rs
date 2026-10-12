//! #201 item 10: deterministic binary embedding sketches.

use anamn_core::sketch;
use anamn_core::store::{NewMemory, RankingOptions, Store, WriteResult};
use rusqlite::Connection;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn tmp_path(tag: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!(
        "anamn-sketch-{}-{}-{tag}.db",
        std::process::id(),
        n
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

fn raw(path: &Path, key: &str) -> Connection {
    let conn = Connection::open(path).expect("raw open");
    conn.pragma_update(None, "key", key).expect("key");
    conn
}

fn remember(store: &mut Store, body: &str) -> String {
    match store
        .remember(NewMemory {
            body: body.to_string(),
            ..Default::default()
        })
        .expect("remember")
    {
        WriteResult::Created(m) => m.id,
        WriteResult::Conflict(_) => panic!("unexpected conflict"),
    }
}

#[test]
fn remember_stores_a_sketch_and_search_orders_by_distance() {
    let path = tmp_path("search");
    let mut store = Store::open(&path, "sketch-key").expect("open");
    let base = remember(&mut store, "the quick brown fox jumps over the lazy dog");
    let near = remember(&mut store, "the quick brown fox jumps over a lazy dog");
    let far = remember(&mut store, "entirely different ledger of beets and carrots");

    // The stored sketch is exactly a fresh computation of the body.
    let all = store.all_sketches().expect("sketches");
    assert_eq!(all.len(), 3);
    assert_eq!(
        all[&base],
        sketch::sketch("the quick brown fox jumps over the lazy dog")
    );

    let page = store
        .search_sketch_page(
            "the quick brown fox jumps over the lazy dog",
            None,
            50,
            0,
            &RankingOptions::default(),
        )
        .expect("page");
    let ids: Vec<String> = page.hits.iter().map(|(m, _)| m.id.clone()).collect();
    assert_eq!(page.total, 3);
    assert_eq!(ids[0], base, "the exact match ranks first: {ids:?}");
    assert_eq!(ids[1], near, "the near body next: {ids:?}");
    assert_eq!(ids[2], far, "the unrelated body last: {ids:?}");

    drop(store);
    cleanup(&path);
}

#[test]
fn supersede_updates_the_stored_sketch() {
    let path = tmp_path("supersede");
    let mut store = Store::open(&path, "sketch-supersede-key").expect("open");
    let id = remember(&mut store, "alpha beta gamma delta epsilon");
    let before = store.all_sketches().expect("sketches")[&id];
    store
        .supersede(&id, "omicron pi rho sigma tau upsilon", None, None)
        .expect("supersede");
    let after = store.all_sketches().expect("sketches")[&id];
    assert_ne!(before, after, "the sketch follows the new body");
    assert_eq!(after, sketch::sketch("omicron pi rho sigma tau upsilon"));

    drop(store);
    cleanup(&path);
}

#[test]
fn rebuild_sketches_backfills_rows_written_before_v6() {
    let path = tmp_path("rebuild");
    let mut store = Store::open(&path, "sketch-rebuild-key").expect("open");
    let a = remember(&mut store, "alpha beta gamma delta epsilon");
    let b = remember(&mut store, "omicron pi rho sigma tau");
    {
        // Simulate a pre-v6 row: it has no sketch until the backfill runs.
        let conn = raw(&path, "sketch-rebuild-key");
        conn.execute("DELETE FROM memory_sketches", [])
            .expect("delete");
    }
    assert!(store.all_sketches().expect("sketches").is_empty());
    assert_eq!(store.rebuild_sketches().expect("rebuild"), 2);
    let all = store.all_sketches().expect("sketches");
    assert_eq!(all.len(), 2);
    assert!(all.contains_key(&a) && all.contains_key(&b));

    drop(store);
    cleanup(&path);
}
