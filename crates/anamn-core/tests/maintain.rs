//! R1/M1 core: review candidates, proposals, tombstone semantics.
//! Time is injected (`now`), never backdated: tests write rows at real
//! now and query with a future `now`.

use anamn_core::maintain::{
    is_near_duplicate, maintain_proposals, review_candidates, ProposalKind, ReviewReason,
    DEFAULT_STALE_SECS,
};
use anamn_core::store::{NewMemory, Store, WriteResult};

use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn tmp_path(tag: &str) -> std::path::PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!(
        "anamn-maintain-{}-{}-{}.db",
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

fn now_plus(days: i64) -> i64 {
    anamn_core::store::now_secs() + days * 86_400
}

#[test]
fn fresh_store_reviews_clean() {
    let path = tmp_path("clean");
    let mut store = Store::open(&path, "maintain-key-0").expect("open");
    remember(&mut store, "fresh wisteria memory");
    let cands = review_candidates(&store, now_plus(1), DEFAULT_STALE_SECS).expect("review");
    assert!(cands.is_empty());
    let props = maintain_proposals(&store, now_plus(1), DEFAULT_STALE_SECS).expect("proposals");
    assert!(props.is_empty());
    drop(store);
    cleanup(&path);
}

#[test]
fn stale_and_conflict_candidates_surface_oldest_first() {
    let path = tmp_path("stale");
    let mut store = Store::open(&path, "maintain-key-1").expect("open");
    let first = remember(&mut store, "old wisteria one");
    // Second write to the same id records an open conflict.
    match store
        .remember(NewMemory {
            id: Some(first.clone()),
            body: "rival wisteria claim".to_string(),
            ..Default::default()
        })
        .expect("conflict write")
    {
        WriteResult::Conflict(_) => {}
        WriteResult::Created(_) => panic!("expected conflict"),
    }
    let cands = review_candidates(&store, now_plus(100), DEFAULT_STALE_SECS).expect("review");
    let reasons: Vec<ReviewReason> = cands.iter().map(|c| c.reason).collect();
    assert!(reasons.contains(&ReviewReason::Stale), "{reasons:?}");
    assert!(reasons.contains(&ReviewReason::OpenConflict), "{reasons:?}");
    // Oldest first.
    let times: Vec<i64> = cands.iter().map(|c| c.updated_at).collect();
    let mut sorted = times.clone();
    sorted.sort();
    assert_eq!(times, sorted);
    // Conflict candidate points at the memory, id is the conflict.
    let cc = cands
        .iter()
        .find(|c| c.reason == ReviewReason::OpenConflict)
        .expect("conflict candidate");
    assert_eq!(cc.memory_id, first);
    assert_ne!(cc.id, first);
    drop(store);
    cleanup(&path);
}

#[test]
fn expired_validity_surfaces_regardless_of_age() {
    let path = tmp_path("expired");
    let mut store = Store::open(&path, "maintain-key-2").expect("open");
    let past = anamn_core::store::now_secs() - 10;
    let id = match store
        .remember(NewMemory {
            body: "timeboxed wisteria offer".to_string(),
            valid_to: Some(past),
            ..Default::default()
        })
        .expect("remember")
    {
        WriteResult::Created(m) => m.id,
        WriteResult::Conflict(_) => panic!("unexpected conflict"),
    };
    let cands = review_candidates(&store, now_plus(0), DEFAULT_STALE_SECS).expect("review");
    assert_eq!(cands.len(), 1);
    assert_eq!(cands[0].reason, ReviewReason::Expired);
    assert_eq!(cands[0].id, id);
    drop(store);
    cleanup(&path);
}

#[test]
fn near_duplicate_rule() {
    assert!(is_near_duplicate(
        "The quick brown fox jumps",
        "the QUICK brown fox jumps!"
    ));
    assert!(!is_near_duplicate(
        "The quick brown fox jumps",
        "An entirely different ledger of beets"
    ));
    assert!(!is_near_duplicate("", "something"));
    assert!(!is_near_duplicate("a b", "c d"));
}

#[test]
fn proposals_cover_duplicates_expiries_nudges() {
    let path = tmp_path("props");
    let mut store = Store::open(&path, "maintain-key-3").expect("open");
    let a = remember(&mut store, "duplicate wisteria ledger entry");
    let b = remember(&mut store, "duplicate wisteria ledger entry");
    let past = anamn_core::store::now_secs() - 10;
    let e = match store
        .remember(NewMemory {
            body: "timeboxed wisteria offer".to_string(),
            valid_to: Some(past),
            ..Default::default()
        })
        .expect("remember")
    {
        WriteResult::Created(m) => m.id,
        WriteResult::Conflict(_) => panic!("unexpected conflict"),
    };
    // Open conflict for the nudge.
    match store
        .remember(NewMemory {
            id: Some(a.clone()),
            body: "rival wisteria claim".to_string(),
            ..Default::default()
        })
        .expect("conflict")
    {
        WriteResult::Conflict(_) => {}
        WriteResult::Created(_) => panic!("expected conflict"),
    }
    let props = maintain_proposals(&store, now_plus(100), DEFAULT_STALE_SECS).expect("props");
    let kinds: Vec<ProposalKind> = props.iter().map(|p| p.kind).collect();
    assert!(kinds.contains(&ProposalKind::Duplicate), "{kinds:?}");
    assert!(kinds.contains(&ProposalKind::Expired), "{kinds:?}");
    assert!(kinds.contains(&ProposalKind::ConflictNudge), "{kinds:?}");
    // Duplicate drops the higher id (documented, deterministic).
    let dup = props
        .iter()
        .find(|p| p.kind == ProposalKind::Duplicate)
        .expect("dup");
    assert_eq!(dup.ids.len(), 2);
    let expect_drop = if a < b { &b } else { &a };
    assert_eq!(dup.drop_id.as_deref(), Some(expect_drop.as_str()));
    // Expiry drops the expired id; nudges drop nothing.
    let exp = props
        .iter()
        .find(|p| p.kind == ProposalKind::Expired)
        .expect("exp");
    assert_eq!(exp.drop_id.as_deref(), Some(e.as_str()));
    let nudge = props
        .iter()
        .find(|p| p.kind == ProposalKind::ConflictNudge)
        .expect("nudge");
    assert_eq!(nudge.drop_id, None);
    drop(store);
    cleanup(&path);
}

#[test]
fn tombstone_hides_but_history_recovers() {
    let path = tmp_path("tomb");
    let mut store = Store::open(&path, "maintain-key-4").expect("open");
    let id = remember(&mut store, "doomed wisteria memory");
    assert_eq!(store.search("doomed").expect("search").len(), 1);
    store.tombstone(&id).expect("drop");
    // Gone from live surfaces...
    assert!(store.search("doomed").expect("search2").is_empty());
    assert!(store.list_live().expect("live").iter().all(|m| m.id != id));
    // ...but history retains every version, and supersede recovers.
    assert!(!store.history(&id).expect("history").is_empty());
    let mem = store
        .supersede(&id, "doomed wisteria memory restored", None, None)
        .expect("recover");
    assert!(!mem.tombstone);
    assert_eq!(store.search("doomed").expect("search3").len(), 1);
    // Idempotent second drop; unknown ids fail loudly.
    store.tombstone(&id).expect("redrop");
    assert!(store.tombstone("no-such-id").is_err());
    drop(store);
    cleanup(&path);
}

#[test]
fn all_open_conflicts_spans_memories() {
    let path = tmp_path("allconf");
    let mut store = Store::open(&path, "maintain-key-5").expect("open");
    let a = remember(&mut store, "alpha wisteria one");
    let b = remember(&mut store, "beta wisteria two");
    for (id, body) in [(a, "alpha rival"), (b, "beta rival")] {
        match store
            .remember(NewMemory {
                id: Some(id),
                body: body.to_string(),
                ..Default::default()
            })
            .expect("conflict")
        {
            WriteResult::Conflict(_) => {}
            WriteResult::Created(_) => panic!("expected conflict"),
        }
    }
    assert_eq!(store.all_open_conflicts().expect("all").len(), 2);
    drop(store);
    cleanup(&path);
}
