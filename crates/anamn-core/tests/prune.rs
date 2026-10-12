//! Retention/compaction (P2e, #195): pruning is opt-in, dry-runnable, and
//! never touches live rows, the current version, or an open conflict.

use anamn_core::store::{NewMemory, PruneOptions, ResolvePreference, Store, WriteResult, now_secs};
use rusqlite::Connection;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn tmp_path(tag: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!(
        "anamn-prune-{}-{}-{}.db",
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
fn prune_is_dry_runnable_and_never_drops_the_current_version() {
    let path = tmp_path("keep");
    let key = "prune-key-1";
    let mut store = Store::open(&path, key).expect("open");
    let id = remember(&mut store, "versioned body 0");
    for i in 1..12 {
        store
            .supersede(&id, &format!("versioned body {i}"), None, None)
            .expect("supersede");
    }
    assert_eq!(store.history(&id).expect("history").len(), 12);

    // Dry run: exact counts, nothing deleted.
    let dry = store
        .prune(PruneOptions {
            keep_versions: 3,
            older_than_secs: 0,
            dry_run: true,
        })
        .expect("dry run");
    assert!(dry.dry_run);
    assert_eq!(dry.versions, 9, "12 versions, keep 3");
    // Superseding already drops the replaced version's FTS row, so a
    // prune normally finds none left to clean (the field is defensive).
    assert_eq!(dry.fts_rows, 0);
    assert_eq!(
        store.history(&id).expect("history").len(),
        12,
        "a dry run must not delete anything"
    );

    // Apply: only the newest three versions survive.
    let applied = store
        .prune(PruneOptions {
            keep_versions: 3,
            older_than_secs: 0,
            dry_run: false,
        })
        .expect("prune");
    assert_eq!(applied.versions, 9);
    assert!(!applied.dry_run);
    let left = store.history(&id).expect("history");
    assert_eq!(left.len(), 3);
    assert_eq!(
        left.last().expect("last").version,
        12,
        "the current version is never pruned"
    );
    // The surviving version is still searchable; the pruned bodies are not.
    assert!(
        store
            .search("versioned")
            .expect("search")
            .iter()
            .any(|m| m.id == id)
    );
    let conn = raw(&path, key);
    let fts_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM memories_fts", [], |r| r.get(0))
        .expect("fts count");
    assert_eq!(fts_count, 1, "only the current version is indexed");

    drop(store);
    cleanup(&path);
}

#[test]
fn prune_drops_only_resolved_conflicts_and_aged_applied_events() {
    let path = tmp_path("conflicts");
    let key = "prune-key-2";
    let mut store = Store::open(&path, key).expect("open");

    // A memory whose conflict was resolved, and one still open.
    let resolved_subject = remember(&mut store, "resolved conflict carrier");
    let resolved_conflict = match store
        .remember(NewMemory {
            id: Some(resolved_subject.clone()),
            body: "losing attempt".to_string(),
            ..Default::default()
        })
        .expect("conflict")
    {
        WriteResult::Conflict(c) => c.id,
        WriteResult::Created(_) => panic!("expected conflict"),
    };
    store
        .resolve(&resolved_conflict, ResolvePreference::KeepCurrent)
        .expect("resolve");
    let open_subject = remember(&mut store, "open conflict carrier");
    match store
        .remember(NewMemory {
            id: Some(open_subject.clone()),
            body: "open attempt".to_string(),
            ..Default::default()
        })
        .expect("conflict")
    {
        WriteResult::Conflict(_) => {}
        WriteResult::Created(_) => panic!("expected conflict"),
    }

    // One ancient applied event and one from the future.
    let now = now_secs();
    {
        let conn = raw(&path, key);
        conn.execute(
            "INSERT INTO sync_applied(event_id, applied_at) VALUES ('evt-old', 1)",
            [],
        )
        .expect("seed old");
        conn.execute(
            "INSERT INTO sync_applied(event_id, applied_at) VALUES ('evt-new', ?1)",
            [now + 3600],
        )
        .expect("seed new");
    }

    let report = store
        .prune(PruneOptions {
            keep_versions: 10,
            older_than_secs: 0,
            dry_run: false,
        })
        .expect("prune");
    assert_eq!(report.conflicts, 1, "only the resolved conflict goes");
    assert_eq!(report.sync_applied, 1, "only the aged applied event goes");
    assert_eq!(report.versions, 0, "one version per id: nothing to trim");

    // Live rows, the current version and the open conflict all survive.
    assert_eq!(
        store.get(&resolved_subject).expect("resolved").body,
        "resolved conflict carrier"
    );
    assert_eq!(store.open_conflicts(&open_subject).expect("open").len(), 1);
    let conn = raw(&path, key);
    let left: Vec<String> = conn
        .prepare("SELECT event_id FROM sync_applied ORDER BY event_id")
        .expect("prepare")
        .query_map([], |r| r.get(0))
        .expect("map")
        .collect::<Result<_, _>>()
        .expect("rows");
    assert_eq!(left, vec!["evt-new".to_string()]);

    drop(store);
    cleanup(&path);
}

#[test]
fn prune_refuses_a_zero_keep_window() {
    let path = tmp_path("zero");
    let mut store = Store::open(&path, "prune-key-3").expect("open");
    remember(&mut store, "zero keep window");
    let err = store
        .prune(PruneOptions {
            keep_versions: 0,
            older_than_secs: 0,
            dry_run: false,
        })
        .expect_err("a zero keep window is meaningless");
    assert!(err.to_string().contains("keep-versions"), "{err}");
    drop(store);
    cleanup(&path);
}
