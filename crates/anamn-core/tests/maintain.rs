//! R1/M1 core: review candidates, proposals, tombstone semantics.
//! Time is injected (`now`), never backdated: tests write rows at real
//! now and query with a future `now`.

use anamn_core::maintain::{
    DEFAULT_STALE_SECS, DUP_JACCARD_THRESHOLD, ProposalKind, ReviewReason, is_near_duplicate,
    maintain_proposals, near_duplicate_of, near_duplicate_of_where, review_candidates,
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
fn near_duplicate_lookup_picks_the_lowest_id() {
    let path = tmp_path("nearof");
    let mut store = Store::open(&path, "maintain-key-nearof").expect("open");
    let a = remember(&mut store, "the quick brown fox jumps over");
    let b = remember(&mut store, "the quick brown fox jumps over the");
    // Both match; the lowest id wins, so a re-run reports the same pair.
    let want = if a < b { a.clone() } else { b.clone() };
    let got = near_duplicate_of(
        &store,
        "the quick brown fox jumps over",
        DUP_JACCARD_THRESHOLD,
    )
    .expect("lookup")
    .expect("a match");
    assert_eq!(got.0, want);
    assert!(got.1 >= DUP_JACCARD_THRESHOLD, "{}", got.1);
    let again = near_duplicate_of(
        &store,
        "the quick brown fox jumps over",
        DUP_JACCARD_THRESHOLD,
    )
    .expect("lookup")
    .expect("a match");
    assert_eq!(got, again, "deterministic");

    // Unrelated and token-less bodies find nothing.
    assert!(
        near_duplicate_of(
            &store,
            "entirely different beets ledger",
            DUP_JACCARD_THRESHOLD
        )
        .expect("lookup")
        .is_none()
    );
    assert!(
        near_duplicate_of(&store, "a b", DUP_JACCARD_THRESHOLD)
            .expect("lookup")
            .is_none()
    );

    drop(store);
    cleanup(&path);
}

#[test]
fn near_duplicate_lookup_can_be_filtered() {
    let path = tmp_path("nearfilter");
    let mut store = Store::open(&path, "maintain-key-nearfilter").expect("open");
    let body = "prefer wisteria for the release";
    let fact = match store
        .remember(NewMemory {
            body: body.to_string(),
            facets: vec!["project".to_string()],
            ..Default::default()
        })
        .expect("remember")
    {
        WriteResult::Created(m) => m.id,
        WriteResult::Conflict(_) => panic!("unexpected conflict"),
    };
    let obs = match store
        .remember(NewMemory {
            body: body.to_string(),
            facets: vec!["observation".to_string()],
            ..Default::default()
        })
        .expect("remember")
    {
        WriteResult::Created(m) => m.id,
        WriteResult::Conflict(_) => panic!("unexpected conflict"),
    };

    // The filter restricts the search to beliefs, so a similar fact cannot
    // absorb one (#201 item 1).
    let got = near_duplicate_of_where(&store, body, DUP_JACCARD_THRESHOLD, |m| {
        m.facets.iter().any(|f| f == "observation")
    })
    .expect("lookup")
    .expect("a match");
    assert_eq!(got.0, obs);

    // Unfiltered, the lowest id wins as before.
    let want = if fact < obs {
        fact.clone()
    } else {
        obs.clone()
    };
    assert_eq!(
        near_duplicate_of(&store, body, DUP_JACCARD_THRESHOLD)
            .expect("lookup")
            .expect("a match")
            .0,
        want
    );

    drop(store);
    cleanup(&path);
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

/// P3e (#167/#162): the near-duplicate scan is blocked by shared tokens,
/// so a pair hidden among unrelated rows is still found — and the result
/// is the same as the old pairwise sweep would give.
#[test]
fn blocked_scan_finds_pairs_among_unrelated_rows() {
    let path = tmp_path("blocked");
    let mut store = Store::open(&path, "wp-maintain-block").expect("open");
    // Unique tokens per filler row, so the only shared-token pair in the
    // store is the planted one (digits alone would be stripped and the
    // filler rows would all look identical).
    for i in 0..60 {
        remember(
            &mut store,
            &format!("kestrel{i:03} marmot{i:03} narwhal{i:03}"),
        );
    }
    let a = remember(&mut store, "shared token bramblewick lighthouse keeper");
    let b = remember(&mut store, "shared token bramblewick lighthouse keeper");
    assert!(is_near_duplicate(
        "shared token bramblewick lighthouse keeper",
        "shared token bramblewick lighthouse keeper"
    ));

    let props = maintain_proposals(&store, 0, DEFAULT_STALE_SECS).expect("proposals");
    let dups: Vec<_> = props
        .iter()
        .filter(|p| p.kind == ProposalKind::Duplicate)
        .collect();
    assert_eq!(
        dups.len(),
        1,
        "exactly the planted pair, got {} duplicate proposals",
        dups.len()
    );
    let ids = &dups[0].ids;
    assert!(ids.contains(&a) && ids.contains(&b), "{ids:?}");
    assert!(
        !props.iter().any(|p| p.kind == ProposalKind::Truncated),
        "a normal bank never truncates"
    );

    drop(store);
    cleanup(&path);
}

/// The pair budget stops a pathological bank and says so, instead of
/// pinning the CPU silently.
#[test]
fn pair_budget_truncates_and_reports() {
    let path = tmp_path("budget");
    let mut store = Store::open(&path, "wp-maintain-budget").expect("open");
    for _ in 0..6 {
        remember(&mut store, "identical body for the truncation probe");
    }
    // Six identical rows are 15 pairs; a budget of 4 has to stop early.
    let props = anamn_core::maintain::maintain_proposals_with(&store, 0, DEFAULT_STALE_SECS, 4)
        .expect("proposals");
    let truncated: Vec<_> = props
        .iter()
        .filter(|p| p.kind == ProposalKind::Truncated)
        .collect();
    assert_eq!(truncated.len(), 1, "{props:?}");
    assert!(truncated[0].detail.contains("stopped after 4"), "{props:?}");
    assert!(
        truncated[0].drop_id.is_none(),
        "a truncation notice applies nothing"
    );

    // With room for every pair, nothing is truncated.
    let full = anamn_core::maintain::maintain_proposals_with(&store, 0, DEFAULT_STALE_SECS, 100)
        .expect("proposals");
    assert!(!full.iter().any(|p| p.kind == ProposalKind::Truncated));

    drop(store);
    cleanup(&path);
}
/// W3 review fix: a pair sharing many tokens is counted once, so it cannot
/// eat the pair budget repeatedly and truncate unrelated pairs.
#[test]
fn repeated_token_pairs_count_once_against_the_budget() {
    let path = tmp_path("dedupe");
    let mut store = Store::open(&path, "wp-maintain-dedupe").expect("open");
    for _ in 0..2 {
        remember(&mut store, "shared token bramblewick lighthouse keeper");
    }
    // The two rows share four tokens; before the fix this single pair was
    // pushed (and counted) once per shared token.
    let props = anamn_core::maintain::maintain_proposals_with(&store, 0, DEFAULT_STALE_SECS, 2)
        .expect("proposals");
    assert_eq!(
        props
            .iter()
            .filter(|p| p.kind == ProposalKind::Duplicate)
            .count(),
        1,
        "one pair, not one per shared token"
    );
    assert!(
        !props.iter().any(|p| p.kind == ProposalKind::Truncated),
        "a single pair does not exhaust a budget of 2"
    );

    drop(store);
    cleanup(&path);
}
