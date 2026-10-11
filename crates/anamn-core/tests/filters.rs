//! P6g (#205): facet/tag filters on search. They apply to the ranked set
//! before paging, so `total` counts only rows that can be returned and a
//! filtered page 2 is not empty.

use anamn_core::store::{NewMemory, RankingOptions, Store, WriteResult};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn tmp_path(tag: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!(
        "anamn-filter-{}-{}-{}.db",
        std::process::id(),
        n,
        tag
    ))
}

fn cleanup(path: &Path) {
    for suffix in ["", "-wal", "-shm"] {
        let mut os = path.as_os_str().to_owned();
        os.push(suffix);
        let _ = std::fs::remove_file(PathBuf::from(os));
    }
}

fn remember(store: &mut Store, body: &str, facets: &[&str], tags: &[&str]) -> String {
    match store
        .remember(NewMemory {
            body: body.to_string(),
            facets: facets.iter().map(|s| s.to_string()).collect(),
            tags: tags.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        })
        .expect("remember")
    {
        WriteResult::Created(m) => m.id,
        WriteResult::Conflict(_) => panic!("unexpected conflict"),
    }
}

#[test]
fn facet_and_tag_filters_narrow_the_page_and_the_total() {
    let path = tmp_path("filters");
    cleanup(&path);
    let mut store = Store::open(&path, "filter-key").expect("open");
    let alpha = remember(
        &mut store,
        "filter probe alpha",
        &["project", "tech"],
        &["todo"],
    );
    remember(&mut store, "filter probe beta", &["project"], &["done"]);
    remember(&mut store, "filter probe gamma", &["other"], &["todo"]);

    let page = |facets: &[&str], tags: &[&str], limit: usize, query: &str| {
        store
            .search_ranked_preferring_page_with(
                query,
                None,
                limit,
                0,
                RankingOptions {
                    require_facets: facets.iter().map(|s| s.to_string()).collect(),
                    require_tags: tags.iter().map(|s| s.to_string()).collect(),
                    ..Default::default()
                },
            )
            .expect("page")
    };

    // Unfiltered: everything, unchanged by the new options.
    assert_eq!(page(&[], &[], 50, "filter probe").total, 3);
    // One facet: alpha and beta.
    assert_eq!(page(&["project"], &[], 50, "filter probe").total, 2);
    // Facet and tag are ANDed: only alpha.
    let p = page(&["project"], &["todo"], 50, "filter probe");
    assert_eq!(p.total, 1);
    assert_eq!(p.hits[0].0.id, alpha);
    // A tag alone: alpha and gamma.
    assert_eq!(page(&[], &["todo"], 50, "filter probe").total, 2);
    // Matching is case-insensitive, like the entity boost.
    assert_eq!(page(&["PROJECT"], &[], 50, "filter probe").total, 2);
    // A filtered page reports the filtered total, so paging cannot lie.
    let p = page(&["project"], &[], 1, "filter probe");
    assert_eq!(p.hits.len(), 1);
    assert!(p.truncated(0), "one of two filtered rows is truncated");
    // An impossible combination is empty rather than everything.
    assert_eq!(page(&["project"], &["nope"], 50, "filter probe").total, 0);
    // The whole-live-set branch honours the filter too.
    assert_eq!(page(&["other"], &[], 50, "*").total, 1);

    drop(store);
    cleanup(&path);
}
