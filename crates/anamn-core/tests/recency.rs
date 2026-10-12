//! P3d (#178): opt-in recency half-life in search ranking. Default stays
//! byte-identical BM25; the blend is deterministic and ties break by id.

use anamn_core::store::{NewMemory, RankingOptions, SearchPage, Store, WriteResult, now_secs};
use rusqlite::Connection;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn tmp_path(tag: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!(
        "anamn-recency-{}-{}-{}.db",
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

fn ids(page: &SearchPage) -> Vec<String> {
    page.hits.iter().map(|(m, _)| m.id.clone()).collect()
}

fn ranked(store: &Store, half_life: Option<f64>) -> Vec<String> {
    ids(&store
        .search_ranked_preferring_page_with(
            "recency probe",
            None,
            50,
            0,
            RankingOptions {
                recency_half_life_days: half_life,
                ..Default::default()
            },
        )
        .expect("page"))
}

#[test]
fn recency_blend_is_opt_in_and_lifts_fresh_rows() {
    let path = tmp_path("blend");
    let key = "p3d-key";
    let mut store = Store::open(&path, key).expect("open");
    let old = remember(&mut store, "recency probe kelp");
    let fresh = remember(&mut store, "recency probe kelp");
    {
        let conn = raw(&path, key);
        conn.execute(
            "UPDATE memories SET updated_at = ?1 WHERE id = ?2",
            rusqlite::params![now_secs() - 400 * 86_400, old],
        )
        .expect("backdate");
    }

    // Off: identical to the plain call (and to the default options).
    let plain = ids(&store
        .search_ranked_preferring_page("recency probe", None, 50, 0)
        .expect("plain"));
    assert_eq!(plain, ranked(&store, None), "default options are unchanged");
    assert_eq!(plain.len(), 2);

    // On: the fresh row leads, and the result is deterministic.
    let on = ranked(&store, Some(30.0));
    assert_eq!(on[0], fresh, "fresh row first: {on:?}");
    assert_eq!(on, ranked(&store, Some(30.0)), "deterministic");

    // A huge half-life flattens the term; a tiny one exaggerates it — both
    // stay deterministic and still keep every row.
    assert_eq!(ranked(&store, Some(10_000.0)).len(), 2);
    assert_eq!(ranked(&store, Some(0.5))[0], fresh);

    drop(store);
    cleanup(&path);
}

#[test]
fn recency_ties_break_by_id() {
    let path = tmp_path("ties");
    let key = "p3d-key-ties";
    let mut store = Store::open(&path, key).expect("open");
    let a = remember(&mut store, "recency probe kelp");
    let b = remember(&mut store, "recency probe kelp");
    // Pin both rows to the *same* instant, computed once: a timestamp read
    // inside the loop could straddle a second and leave the later row
    // genuinely fresher, so its score would decide the order and the
    // tie-break would never be reached (the flake CI kept catching).
    let pinned = now_secs() - 86_400;
    {
        let conn = raw(&path, key);
        for id in [&a, &b] {
            conn.execute(
                "UPDATE memories SET updated_at = ?1 WHERE id = ?2",
                rusqlite::params![pinned, id],
            )
            .expect("pin");
        }
    }
    let got = ranked(&store, Some(30.0));
    let mut want = vec![a, b];
    want.sort();
    assert_eq!(got, want, "ties break by id");

    drop(store);
    cleanup(&path);
}
