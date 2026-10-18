//! C1 links/chains: edges, neighbors, maintain feed, context expansion.
//! Deterministic throughout; no network, no TTY.

mod common;

use anamn_core::store::{LinkDirection, LinkRelation, NewMemory, Store, WriteResult};

fn tmp_path(tag: &str) -> common::TempPath {
    common::file(&format!("anamn-links-{tag}"))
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
    let mut store = Store::open(&path, "links-key-1").expect("open2");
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
    assert!(
        !before
            .iter()
            .any(|p| p.kind == anamn_core::maintain::ProposalKind::Duplicate)
    );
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

fn edge_event(store: &Store, op: &str) -> anamn_core::store::SyncEvent {
    store
        .outbox_pending()
        .expect("outbox")
        .into_iter()
        .find(|e| e.op == op)
        .expect("edge event")
}

fn two_stores(tag: &str) -> (Store, Store, common::TempPath, common::TempPath) {
    let pa = tmp_path(&format!("{tag}-a"));
    let pb = tmp_path(&format!("{tag}-b"));
    let a = Store::open(&pa, "edge-key").expect("open A");
    let b = Store::open(&pb, "edge-key").expect("open B");
    assert_ne!(a.device_id().expect("id A"), b.device_id().expect("id B"));
    (a, b, pa, pb)
}

fn cleanup_pair(pa: &std::path::Path, pb: &std::path::Path) {
    cleanup(pa);
    cleanup(pb);
}

#[test]
fn link_queues_edge_event_with_empty_body() {
    let path = tmp_path("edge-outbox");
    let mut store = Store::open(&path, "edge-key-1").expect("open");
    let a = remember(&mut store, "alpha edge wisteria");
    let b = remember(&mut store, "beta edge wisteria");
    // Two creates queued; linking appends exactly one link event.
    store.link(&a, &b, LinkRelation::Follows).expect("link");
    let pending = store.outbox_pending().expect("outbox");
    assert_eq!(pending.len(), 3);
    let ev = pending.last().expect("link event");
    assert_eq!(ev.op, "link");
    assert_eq!(ev.memory_id, a);
    assert_eq!(ev.link_to.as_deref(), Some(b.as_str()));
    assert_eq!(ev.link_relation.as_deref(), Some("follows"));
    // Empty body by construction: old readers skip it as poison
    // instead of misapplying a memory conflict.
    assert_eq!(ev.body, "");
    // Relink is idempotent locally but still broadcasts (replicas may
    // have seen an unlink since).
    store.link(&a, &b, LinkRelation::Follows).expect("relink");
    assert_eq!(store.outbox_pending().expect("outbox2").len(), 4);
    drop(store);
    cleanup(&path);
}

#[test]
fn unlink_queues_only_when_it_removed_something() {
    let path = tmp_path("unlink-outbox");
    let mut store = Store::open(&path, "edge-key-2").expect("open");
    let a = remember(&mut store, "alpha unlink wisteria");
    let b = remember(&mut store, "beta unlink wisteria");
    // Unlink of nothing: no event (nothing to converge anywhere).
    assert_eq!(store.unlink(&a, &b, None).expect("noop"), 0);
    assert_eq!(store.outbox_pending().expect("outbox").len(), 2);
    store.link(&a, &b, LinkRelation::Relates).expect("link");
    assert_eq!(store.unlink(&a, &b, None).expect("un"), 1);
    let pending = store.outbox_pending().expect("outbox2");
    assert_eq!(pending.len(), 4);
    let ev = pending.last().expect("unlink event");
    assert_eq!(ev.op, "unlink");
    assert_eq!(ev.memory_id, a);
    assert_eq!(ev.link_to.as_deref(), Some(b.as_str()));
    // None relation broadcasts all-relations, mirroring local delete.
    assert_eq!(ev.link_relation, None);
    drop(store);
    cleanup(&path);
}

#[test]
fn edge_converges_and_reapplies_idempotently() {
    let (mut a, mut b, pa, pb) = two_stores("conv");
    let x = remember(&mut a, "xray converge wisteria");
    let y = remember(&mut a, "yankee converge wisteria");
    a.link(&x, &y, LinkRelation::Relates).expect("link");
    let link = edge_event(&a, "link");
    // Unknown endpoint on B: skip, unrecorded, no error.
    assert!(!b.apply_remote_event(&link).expect("skip"));
    // Feed the creates first (outbox is seq-ordered: creates precede).
    for ev in a.outbox_pending().expect("outbox") {
        if ev.op == "create" {
            assert!(b.apply_remote_event(&ev).expect("create"));
        }
    }
    // Same edge event now applies (file transports re-read it).
    assert!(b.apply_remote_event(&link).expect("apply"));
    assert_eq!(b.neighbors(&x).expect("nb").len(), 1);
    // Duplicate delivery and duplicate event id: no-op, no second row.
    assert!(!b.apply_remote_event(&link).expect("dup"));
    assert_eq!(b.neighbors(&x).expect("nb2").len(), 1);
    assert!(
        b.outbox_pending().expect("outbox B").is_empty(),
        "no re-upload"
    );
    drop(a);
    drop(b);
    cleanup_pair(&pa, &pb);
}

#[test]
fn unlink_event_converges_both_orders() {
    for link_first in [true, false] {
        let (mut a, mut b, pa, pb) = two_stores(if link_first { "order-lf" } else { "order-ul" });
        let x = remember(&mut a, "xray order wisteria");
        let y = remember(&mut a, "yankee order wisteria");
        a.link(&x, &y, LinkRelation::Follows).expect("link");
        a.unlink(&x, &y, None).expect("unlink");
        let pending = a.outbox_pending().expect("outbox");
        let link = pending
            .iter()
            .find(|e| e.op == "link")
            .expect("link")
            .clone();
        let unlink = pending
            .iter()
            .find(|e| e.op == "unlink")
            .expect("un")
            .clone();
        // Creates first so endpoints exist on B.
        for ev in &pending {
            if ev.op == "create" {
                b.apply_remote_event(ev).expect("create");
            }
        }
        if link_first {
            assert!(b.apply_remote_event(&link).expect("link"));
            assert!(b.apply_remote_event(&unlink).expect("unlink"));
            assert!(b.neighbors(&x).expect("nb").is_empty(), "deleted wins");
        } else {
            // Unlink of nothing converges (no-op true? no: zero rows).
            assert!(!b.apply_remote_event(&unlink).expect("unlink"));
            assert!(b.apply_remote_event(&link).expect("link"));
            assert_eq!(b.neighbors(&x).expect("nb").len(), 1, "later link wins");
        }
        drop(a);
        drop(b);
        cleanup_pair(&pa, &pb);
    }
}

#[test]
fn edge_apply_rejects_garbage_as_poison() {
    let (mut a, mut b, pa, pb) = two_stores("garbage");
    let x = remember(&mut a, "xray garbage wisteria");
    let y = remember(&mut a, "yankee garbage wisteria");
    a.link(&x, &y, LinkRelation::Relates).expect("link");
    let base = edge_event(&a, "link");
    let mut bad_op = base.clone();
    bad_op.op = "frob".to_string();
    assert!(b.apply_remote_event(&bad_op).is_err(), "unknown op");
    let mut self_link = base.clone();
    self_link.link_to = Some(self_link.memory_id.clone());
    assert!(b.apply_remote_event(&self_link).is_err(), "self link");
    let mut bad_rel = base.clone();
    bad_rel.link_relation = Some("bogus".to_string());
    assert!(b.apply_remote_event(&bad_rel).is_err(), "bad relation");
    let mut no_target = base.clone();
    no_target.link_to = None;
    assert!(b.apply_remote_event(&no_target).is_err(), "missing link_to");
    let mut no_rel = base.clone();
    no_rel.link_relation = None;
    assert!(
        b.apply_remote_event(&no_rel).is_err(),
        "link needs relation"
    );
    // Tombstoned endpoint: skip, never resurrect edges to dead ids.
    for ev in a.outbox_pending().expect("outbox") {
        if ev.op == "create" {
            b.apply_remote_event(&ev).expect("create");
        }
    }
    b.tombstone(&y).expect("drop y on B");
    assert!(!b.apply_remote_event(&base).expect("dead skip"));
    assert!(b.neighbors(&x).expect("nb").is_empty());
    drop(a);
    drop(b);
    cleanup_pair(&pa, &pb);
}

#[test]
fn conflicting_relations_coexist_across_devices() {
    let (mut a, mut b, pa, pb) = two_stores("relconf");
    let x = remember(&mut a, "xray relconf wisteria");
    let y = remember(&mut a, "yankee relconf wisteria");
    a.link(&x, &y, LinkRelation::Follows).expect("link");
    let link = edge_event(&a, "link");
    for ev in a.outbox_pending().expect("outbox") {
        if ev.op == "create" {
            b.apply_remote_event(&ev).expect("create");
        }
    }
    b.apply_remote_event(&link).expect("follows");
    // B adds a different relation on the same pair: both rows coexist.
    b.link(&x, &y, LinkRelation::Relates).expect("relates");
    assert_eq!(b.neighbors(&x).expect("nb").len(), 2);
    // Scoped remote unlink removes one, keeps the other.
    let mut scoped = link.clone();
    scoped.op = "unlink".to_string();
    scoped.event_id = format!("{}-un", link.event_id);
    scoped.origin = a.device_id().expect("id A");
    assert!(b.apply_remote_event(&scoped).expect("scoped unlink"));
    let nb = b.neighbors(&x).expect("nb2");
    assert_eq!(nb.len(), 1);
    assert_eq!(nb[0].relation, LinkRelation::Relates);
    drop(a);
    drop(b);
    cleanup_pair(&pa, &pb);
}
#[test]
fn typed_temporal_edges_roundtrip() {
    // #201 item 5: extends/derives are first-class relations.
    assert_eq!(LinkRelation::parse("extends"), Some(LinkRelation::Extends));
    assert_eq!(LinkRelation::parse("derives"), Some(LinkRelation::Derives));
    assert_eq!(LinkRelation::Extends.name(), "extends");
    assert_eq!(LinkRelation::Derives.name(), "derives");

    let (mut a, mut b, pa, pb) = two_stores("typededge");
    let older = remember(&mut a, "older belief cedar");
    let newer = remember(&mut a, "newer belief cedar");
    a.link(&newer, &older, LinkRelation::Extends)
        .expect("extends");
    a.link(&newer, &older, LinkRelation::Derives)
        .expect("derives");

    // The new relations converge onto the replica like any other edge.
    for ev in a.outbox_pending().expect("outbox") {
        b.apply_remote_event(&ev).expect("apply");
    }
    let replica = b.neighbors(&newer).expect("replica neighbors");
    assert!(
        replica.iter().any(|e| e.relation == LinkRelation::Extends),
        "{replica:?}"
    );
    assert!(
        replica.iter().any(|e| e.relation == LinkRelation::Derives),
        "{replica:?}"
    );

    let nb = a.neighbors(&newer).expect("neighbors");
    assert!(
        nb.iter().any(|e| e.relation == LinkRelation::Extends),
        "{nb:?}"
    );
    assert!(
        nb.iter().any(|e| e.relation == LinkRelation::Derives),
        "{nb:?}"
    );

    // A scoped unlink removes one relation and leaves the other.
    assert_eq!(
        a.unlink(&newer, &older, Some(LinkRelation::Extends))
            .expect("unlink"),
        1
    );
    let nb = a.neighbors(&newer).expect("neighbors");
    assert!(
        nb.iter().all(|e| e.relation != LinkRelation::Extends),
        "{nb:?}"
    );
    assert!(
        nb.iter().any(|e| e.relation == LinkRelation::Derives),
        "{nb:?}"
    );

    drop(a);
    drop(b);
    cleanup_pair(&pa, &pb);
}

/// #381: a synced id is markup-safe before it reaches any surface. Ids that
/// carry quotes, angle brackets, whitespace or control characters, or that
/// are absurdly long, are poison (`Invalid`, which the HTTP pull counts as
/// skipped) and leave no trace in the store.
#[test]
fn apply_rejects_ids_that_are_not_plain_tokens() {
    let (mut a, mut b, pa, pb) = two_stores("ids");
    let x = remember(&mut a, "xray ids wisteria");
    let y = remember(&mut a, "yankee ids wisteria");
    a.link(&x, &y, LinkRelation::Relates).expect("link");
    let create = a
        .outbox_pending()
        .expect("outbox")
        .into_iter()
        .find(|e| e.op == "create")
        .expect("create");
    let edge = edge_event(&a, "link");
    let bad = [
        "X');document.title='pwned-id';('",
        "<img src=x>",
        "a b",
        "a\"b",
        "a\nb",
        &"A".repeat(129),
    ];
    for id in bad {
        let mut ev = create.clone();
        ev.memory_id = id.to_string();
        let err = b.apply_remote_event(&ev).expect_err(id);
        assert!(
            matches!(err, anamn_core::store::Error::Invalid(_)),
            "{id}: {err:?}"
        );
        assert!(b.get(id).is_err(), "{id} left no memory");
        let mut ev = create.clone();
        ev.event_id = id.to_string();
        assert!(b.apply_remote_event(&ev).is_err(), "event_id {id}");
        let mut ev = edge.clone();
        ev.link_to = Some(id.to_string());
        assert!(b.apply_remote_event(&ev).is_err(), "link_to {id}");
    }
    // The sender side refuses the same ids, so none is stored only to be
    // dropped by every replica.
    for id in bad {
        let err = a
            .remember(NewMemory {
                id: Some(id.to_string()),
                body: "imported with a hostile id".to_string(),
                ..Default::default()
            })
            .expect_err(id);
        assert!(matches!(err, anamn_core::store::Error::Invalid(_)), "{id}");
    }
    // Plain ids still apply: a ULID, and an imported foreign-style id.
    assert!(b.apply_remote_event(&create).expect("ulid applies"));
    let mut foreign = create.clone();
    foreign.event_id = "import:01a03532-e04c-7574-a60d-13c51c06d824".to_string();
    foreign.memory_id = "01a03532-e04c-7574-a60d-13c51c06d824".to_string();
    assert!(b.apply_remote_event(&foreign).expect("foreign id applies"));
    drop(a);
    drop(b);
    cleanup_pair(&pa, &pb);
}
