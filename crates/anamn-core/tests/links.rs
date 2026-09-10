//! C1 links/chains: edges, neighbors, maintain feed, context expansion.
//! Deterministic throughout; no network, no TTY.

use anamn_core::store::{LinkDirection, LinkRelation, NewMemory, Store, WriteResult};

use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn tmp_path(tag: &str) -> std::path::PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!(
        "anamn-links-{}-{}-{}.db",
        std::process::id(),
        n,
        tag
    ))
}

fn cleanup(path: &std::path::Path) {
    let _ = std::fs::remove_file(path);
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut os = path.as_os_str().to_owned();
        os.push(suffix);
        let _ = std::fs::remove_file(std::path::PathBuf::from(os));
    }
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
fn link_needs_both_ids_and_rejects_self() {
    let path = tmp_path("guards");
    let store = Store::open(&path, "links-key-1").expect("open");
    let a = remember(
        &mut Store::open(&path, "links-key-1").expect("reopen"),
        "alpha wisteria",
    );
    drop(store);
    let store = Store::open(&path, "links-key-1").expect("open2");
    assert!(store.link(&a, "no-such-id", LinkRelation::Relates).is_err());
    assert!(store.link("no-such-id", &a, LinkRelation::Relates).is_err());
    assert!(store.link(&a, &a, LinkRelation::Relates).is_err());
    drop(store);
    cleanup(&path);
}

#[test]
fn link_neighbors_both_directions_idempotent() {
    let path = tmp_path("neighbors");
    let mut store = Store::open(&path, "links-key-2").expect("open");
    let a = remember(&mut store, "alpha wisteria");
    let b = remember(&mut store, "beta wisteria");
    store.link(&a, &b, LinkRelation::Follows).expect("link");
    store.link(&a, &b, LinkRelation::Follows).expect("relink");
    let na = store.neighbors(&a).expect("neighbors a");
    assert_eq!(na.len(), 1);
    assert_eq!(na[0].id, b);
    assert_eq!(na[0].relation, LinkRelation::Follows);
    assert_eq!(na[0].direction, LinkDirection::Out);
    let nb = store.neighbors(&b).expect("neighbors b");
    assert_eq!(nb.len(), 1);
    assert_eq!(nb[0].id, a);
    assert_eq!(nb[0].direction, LinkDirection::In);
    // Relation-scoped unlink keeps others.
    store.link(&a, &b, LinkRelation::Relates).expect("second");
    assert_eq!(
        store
            .unlink(&a, &b, Some(LinkRelation::Follows))
            .expect("un"),
        1
    );
    assert_eq!(store.neighbors(&a).expect("na2").len(), 1);
    // Full unlink both directions; missing edges no-op.
    assert_eq!(store.unlink(&b, &a, None).expect("un2"), 1);
    assert!(store.neighbors(&a).expect("na3").is_empty());
    assert_eq!(store.unlink(&a, &b, None).expect("un3"), 0);
    drop(store);
    cleanup(&path);
}

#[test]
fn duplicates_link_feeds_maintain_below_threshold() {
    let path = tmp_path("dupfeed");
    let mut store = Store::open(&path, "links-key-3").expect("open");
    // Bodies share almost nothing: similarity alone never proposes.
    let a = remember(&mut store, "quarry wisteria ledger");
    let b = remember(&mut store, "harbor wisteria manifest");
    let before = anamn_core::maintain::maintain_proposals(&store, anamn_core::store::now_secs(), 0)
        .expect("props");
    assert!(!before
        .iter()
        .any(|p| p.kind == anamn_core::maintain::ProposalKind::Duplicate));
    store.link(&a, &b, LinkRelation::Duplicates).expect("link");
    let after = anamn_core::maintain::maintain_proposals(&store, anamn_core::store::now_secs(), 0)
        .expect("props2");
    let dup = after
        .iter()
        .find(|p| p.kind == anamn_core::maintain::ProposalKind::Duplicate)
        .expect("linked duplicates propose");
    assert_eq!(
        dup.drop_id.as_deref(),
        Some(if a < b { b.as_str() } else { a.as_str() })
    );
    drop(store);
    cleanup(&path);
}

#[test]
fn context_expands_one_hop_within_budget() {
    let path = tmp_path("expand");
    let mut store = Store::open(&path, "links-key-4").expect("open");
    let a = remember(&mut store, "xylophone query anchor");
    // Neighbor shares NO query term: only chain expansion can pack it.
    let b = remember(&mut store, "totally unrelated neighbor body here");
    store.link(&a, &b, LinkRelation::Follows).expect("link");
    let pack = anamn_core::recommend::context(&store, "xylophone anchor", 4000).expect("pack");
    let ids: Vec<&str> = pack.items.iter().map(|i| i.memory.id.as_str()).collect();
    assert!(ids.contains(&a.as_str()), "anchor packed");
    assert!(ids.contains(&b.as_str()), "neighbor expanded: {ids:?}");
    drop(store);
    cleanup(&path);
}

#[test]
fn linked_boost_adds_constant_to_endpoints_only() {
    // Same DB, two packs seconds apart: linking B<->C must raise B
    // and C by LINK_BOOST while A (unlinked) does not move.
    // Relevance/recency cancel out of the delta.
    let path = tmp_path("boost-delta");
    let mut store = Store::open(&path, "links-key-5").expect("open");
    remember(&mut store, "quarantine xylophone");
    let b = remember(&mut store, "quarantine");
    let c = remember(&mut store, "totally unrelated anchor body");
    let score = |store: &Store, body: &str| {
        anamn_core::recommend::context(store, "quarantine xylophone zebra", 4000)
            .expect("pack")
            .items
            .into_iter()
            .find(|i| i.memory.body == body)
            .expect("packed")
            .score
    };
    let (a0, b0) = (
        score(&store, "quarantine xylophone"),
        score(&store, "quarantine"),
    );
    store.link(&b, &c, LinkRelation::Relates).expect("link");
    let (a1, b1, c1) = (
        score(&store, "quarantine xylophone"),
        score(&store, "quarantine"),
        score(&store, "totally unrelated anchor body"),
    );
    assert!(
        (a1 - a0).abs() < 1e-4,
        "unlinked A must not move: {a0} -> {a1}"
    );
    assert!(
        (b1 - b0 - 0.05).abs() < 1e-4,
        "linked B must gain the boost: {b0} -> {b1}"
    );
    // Expansion packs without inventing relevance: anchor score is zero.
    assert_eq!(c1, 0.0, "anchor C packs via expansion with zero score");
    drop(store);
    cleanup(&path);
}
