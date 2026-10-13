//! WP2 recommendation tests: relevance, budget, abstention.
//!
//! These fail if ranking is fake: the pack must prefer the body matching the
//! question, never exceed the character budget, and abstain on an empty
//! store or a tied field.
//!
//! Run: `ANAMN_TEST_KEY=test-key-wp1a cargo test`

use anamn_core::recommend::{self, CtxError, context, context_entity, context_with_filter};
use anamn_core::store::{Memory, NewMemory, Store, WriteResult};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn tmp_path(tag: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!("anamn-wp2-{}-{}-{}.db", std::process::id(), n, tag))
}

fn cleanup(path: &Path) {
    let _ = std::fs::remove_file(path);
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut os = path.as_os_str().to_owned();
        os.push(suffix);
        let _ = std::fs::remove_file(PathBuf::from(os));
    }
}

fn remember(store: &mut Store, body: &str, facets: &[&str]) -> Memory {
    match store
        .remember(NewMemory {
            body: body.to_string(),
            facets: facets.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        })
        .expect("remember")
    {
        WriteResult::Created(mem) => mem,
        WriteResult::Conflict(_) => panic!("unexpected conflict"),
    }
}

#[test]
fn context_prefers_the_matching_body() {
    let path = tmp_path("prefer");
    let mut store = Store::open(&path, "wp2-key-1").expect("open");
    remember(&mut store, "halcyon drumlin cartography atlas", &["idea"]);
    remember(
        &mut store,
        "bramblewick lantern ledger juxtapose",
        &["idea"],
    );
    let pack = context(&store, "where is the bramblewick ledger", 4000).expect("context");
    assert!(!pack.items.is_empty());
    assert_eq!(
        pack.items[0].memory.body,
        "bramblewick lantern ledger juxtapose"
    );
    drop(store);
    cleanup(&path);
}

#[test]
fn budget_is_never_exceeded() {
    let path = tmp_path("budget");
    let mut store = Store::open(&path, "wp2-key-2").expect("open");
    remember(
        &mut store,
        "polysemy vertex quixotic ambergris",
        &["project"],
    );
    remember(
        &mut store,
        "polysemy and other unrelated filler words entirely",
        &["project"],
    );
    let pack = context(&store, "polysemy vertex quixotic", 50).expect("context");
    assert!(
        pack.used_chars <= 50,
        "used {} over budget 50",
        pack.used_chars
    );
    let total: usize = pack
        .items
        .iter()
        .map(|i| i.memory.body.chars().count())
        .sum();
    assert!(total <= 50);
    drop(store);
    cleanup(&path);
}

#[test]
fn empty_store_abstains() {
    let path = tmp_path("empty");
    let store = Store::open(&path, "wp2-key-3").expect("open");
    match context(&store, "anything at all here", 4000) {
        Err(CtxError::Abstain(_)) => {}
        other => panic!("expected abstain, got {:?}", other.map(|_| ())),
    }
    drop(store);
    cleanup(&path);
}

#[test]
fn tied_field_abstains_on_weak_gap() {
    let path = tmp_path("tie");
    let mut store = Store::open(&path, "wp2-key-4").expect("open");
    // Identical bodies: tied BM25, tied recency, tied boost -> weak gap.
    remember(&mut store, "identical cantaloupe field report", &["idea"]);
    remember(&mut store, "identical cantaloupe field report", &["idea"]);
    match context(&store, "cantaloupe field", 4000) {
        Err(CtxError::Abstain(_)) => {}
        other => panic!("expected abstain on tie, got {:?}", other.map(|_| ())),
    }
    drop(store);
    cleanup(&path);
}

#[test]
fn question_without_terms_abstains() {
    let path = tmp_path("noterms");
    let mut store = Store::open(&path, "wp2-key-5").expect("open");
    remember(&mut store, "some body with words inside", &[]);
    match context(&store, "is it a?", 4000) {
        Err(CtxError::Abstain(_)) => {}
        other => panic!("expected abstain, got {:?}", other.map(|_| ())),
    }
    drop(store);
    cleanup(&path);
}

fn remember_tagged(store: &mut Store, body: &str, tags: &[&str]) -> Memory {
    match store
        .remember(NewMemory {
            body: body.to_string(),
            tags: tags.iter().map(|t| t.to_string()).collect(),
            ..Default::default()
        })
        .expect("remember")
    {
        WriteResult::Created(mem) => mem,
        WriteResult::Conflict(_) => panic!("unexpected conflict"),
    }
}

/// P3b (#171): a query naming a known entity ranks rows carrying that
/// entity above a lexically stronger row — but only in the context pack;
/// plain search keeps its BM25 order.
#[test]
fn entity_tag_boost_flips_the_pack_but_not_search() {
    let path = tmp_path("entity-boost");
    let mut store = Store::open(&path, "wp2-entity-key").expect("open");
    let tagged = remember_tagged(&mut store, "filler note alpha", &["entity:acme"]);
    let strong = remember_tagged(&mut store, "acme acme acme acme acme acme acme acme", &[]);

    // Plain search is BM25 only: the stronger lexical row wins.
    let hits = store.search("acme").expect("search");
    assert_eq!(hits[0].id, strong.id, "search ignores entities: {hits:?}");

    // The pack names the entity, so the tagged row outranks it.
    let pack = context(&store, "acme", 4000).expect("pack");
    assert_eq!(
        pack.items[0].memory.id,
        tagged.id,
        "entity boost decides the pack: {:?}",
        pack.items
            .iter()
            .map(|i| (&i.memory.id, i.score))
            .collect::<Vec<_>>()
    );

    drop(store);
    cleanup(&path);
}

/// An alias with no tag gets the same boost (explicit aliases are a
/// first-class entity form).
#[test]
fn alias_only_rows_get_the_entity_boost() {
    let path = tmp_path("alias-boost");
    let mut store = Store::open(&path, "wp2-alias-key").expect("open");
    let aliased = remember_tagged(&mut store, "filler note beta", &[]);
    let strong = remember_tagged(&mut store, "zeta zeta zeta zeta zeta zeta zeta zeta", &[]);
    store
        .alias_add("zeta-corp", &aliased.id)
        .expect("alias_add");

    let hits = store.search("zeta").expect("search");
    assert_eq!(hits[0].id, strong.id, "search ignores aliases");

    let pack = context(&store, "zeta-corp", 4000).expect("pack");
    assert_eq!(
        pack.items[0].memory.id, aliased.id,
        "aliased row wins the pack"
    );

    drop(store);
    cleanup(&path);
}

/// P3c (#170): local feedback moves the pack deterministically, in the
/// right direction, and never queues a sync event.
#[test]
fn feedback_moves_the_pack_and_stays_local() {
    let path = tmp_path("feedback");
    let mut store = Store::open(&path, "wp2-fb-key").expect("open");
    // The first row matches the query more strongly, so the field has a
    // decided gap (no abstention) and feedback is what has to flip the
    // order.
    let a = remember(&mut store, "feedback probe kelp feedback probe", &[]).id;
    let b = remember(&mut store, "feedback probe kelp", &[]).id;

    let before = context(&store, "feedback probe", 4000).expect("pack");
    assert_eq!(before.items[0].memory.id, a, "stronger match leads");

    let outbox_before = store.outbox_pending().expect("outbox").len();
    store.feedback_set(&b, 1).expect("up");
    assert_eq!(store.feedback_of(&b).expect("of"), 1);
    assert_eq!(
        store.outbox_pending().expect("outbox").len(),
        outbox_before,
        "feedback must not queue a sync event"
    );
    let up = context(&store, "feedback probe", 4000).expect("pack");
    assert_eq!(up.items[0].memory.id, b, "up feedback lifts the row");

    store.feedback_set(&b, -1).expect("down");
    let down = context(&store, "feedback probe", 4000).expect("pack");
    assert_eq!(down.items[0].memory.id, a, "down feedback pushes it back");

    // Clamped, and clear resets to zero.
    assert_eq!(store.feedback_set(&b, 99).expect("clamp"), 3);
    assert_eq!(store.feedback_of(&b).expect("of"), 3);
    assert!(store.feedback_clear(&b).expect("clear"));
    assert_eq!(store.feedback_of(&b).expect("of"), 0);
    assert!(!store.feedback_clear(&b).expect("clear again"));

    drop(store);
    cleanup(&path);
}
/// P3d (#199): a row outside its validity window is down-ranked in the
/// pack — never hidden, and never trusted as current.
#[test]
fn expired_validity_rows_are_down_ranked_not_hidden() {
    let path = tmp_path("validity");
    let mut store = Store::open(&path, "wp2-validity-key").expect("open");
    let expired = match store
        .remember(NewMemory {
            body: "validity probe kelp validity probe".to_string(),
            valid_to: Some(1_000),
            ..Default::default()
        })
        .expect("remember")
    {
        WriteResult::Created(m) => m,
        WriteResult::Conflict(_) => panic!("unexpected conflict"),
    };
    let valid = remember(&mut store, "validity probe kelp", &[]);

    let pack = context(&store, "validity probe", 4000).expect("pack");
    assert_eq!(
        pack.items.len(),
        2,
        "an expired row is down-ranked, never hidden"
    );
    assert_eq!(
        pack.items[0].memory.id,
        valid.id,
        "the valid row leads: {:?}",
        pack.items
            .iter()
            .map(|i| (&i.memory.id, i.score))
            .collect::<Vec<_>>()
    );
    assert_eq!(pack.items[1].memory.id, expired.id);

    drop(store);
    cleanup(&path);
}
/// P3f (#124): a packed row says whether it is a durable fact or a
/// captured episode, so a reader can tell them apart without guessing.
#[test]
fn pack_labels_stable_facts_and_recent_episodes() {
    let path = tmp_path("sections");
    let mut store = Store::open(&path, "wp2-sections-key").expect("open");
    let fact = remember(&mut store, "section probe kelp decision", &[]);
    let episode = match store
        .remember(NewMemory {
            body: "section probe kelp turn".to_string(),
            facets: vec!["experience".to_string()],
            ..Default::default()
        })
        .expect("remember")
    {
        WriteResult::Created(m) => m,
        WriteResult::Conflict(_) => panic!("unexpected conflict"),
    };

    let pack = context(&store, "section probe", 4000).expect("pack");
    let section = |id: &str| {
        pack.items
            .iter()
            .find(|i| i.memory.id == id)
            .map(|i| i.section)
            .expect("packed")
    };
    assert_eq!(section(&fact.id), "stable");
    assert_eq!(section(&episode.id), "recent");
    assert_eq!(
        pack.items.iter().filter(|i| i.section == "recent").count(),
        1,
        "only the captured turn is an episode"
    );

    drop(store);
    cleanup(&path);
}
/// W3 review fix: an alias-only query has no FTS match at all, so the
/// candidates come from the alias. It must pack them (not abstain) and do
/// so deterministically, ties by id.
#[test]
fn alias_only_query_packs_without_lexical_matches() {
    let path = tmp_path("alias-only");
    let mut store = Store::open(&path, "wp2-alias-only").expect("open");
    // The alias name shares no tokens with the bodies, so there is no FTS
    // match at all: the candidates can only come from the alias.
    let second = remember(&mut store, "zephyr ledger one", &[]).id;
    let first = remember(&mut store, "zephyr ledger two", &[]).id;
    store
        .alias_add("quixotic-corp", &second)
        .expect("alias one");
    store.alias_add("quixotic-corp", &first).expect("alias two");

    let pack = context(&store, "quixotic-corp", 4000).expect("alias-only pack");
    let mut want = vec![first.as_str(), second.as_str()];
    want.sort();
    let got: Vec<&str> = pack.items.iter().map(|i| i.memory.id.as_str()).collect();
    assert_eq!(got, want, "both aliased rows pack, ties by id");

    // Repeated calls agree: no hash-order dependence.
    let again = context(&store, "quixotic-corp", 4000).expect("again");
    let got2: Vec<&str> = again.items.iter().map(|i| i.memory.id.as_str()).collect();
    assert_eq!(got, got2);

    drop(store);
    cleanup(&path);
}

/// P6g (#205): a filtered pack contains only matching rows, and an empty
/// filter is exactly `context`.
#[test]
fn context_filter_narrows_the_pack() {
    let path = tmp_path("ctxfilter");
    let mut store = Store::open(&path, "wp2-ctxfilter").expect("open");
    // The first row matches more strongly, so the field has a decided gap
    // and the pack does not abstain on a near-tie.
    let keep = remember(
        &mut store,
        "ctxfilter probe ctxfilter probe alpha",
        &["project"],
    );
    remember(&mut store, "ctxfilter probe beta", &["other"]);

    assert_eq!(
        context(&store, "ctxfilter probe", 4000)
            .expect("pack")
            .items
            .len(),
        2
    );

    let filtered = context_with_filter(
        &store,
        "ctxfilter probe",
        4000,
        None,
        None,
        &["project".to_string()],
        &[],
    )
    .expect("filtered pack");
    assert_eq!(filtered.items.len(), 1, "only the matching row packs");
    assert_eq!(filtered.items[0].memory.id, keep.id);

    // Nothing matches: abstain, never fall back to an unfiltered pack.
    match context_with_filter(
        &store,
        "ctxfilter probe",
        4000,
        None,
        None,
        &["nope".to_string()],
        &[],
    ) {
        Err(CtxError::Abstain(_)) => {}
        other => panic!("expected abstain, got {other:?}"),
    }

    drop(store);
    cleanup(&path);
}
#[test]
fn context_entity_matches_in_sql_not_by_scanning_the_bank() {
    // #101: the entity path must select only the rows carrying the alias or
    // `entity:<name>` tag. The SQL helper is that match, so its id set is the
    // direct proof that unrelated live rows are never read.
    let path = tmp_path("entity-sql");
    let mut store = Store::open(&path, "wp2-key-ent").expect("open");

    let tagged = match store
        .remember(NewMemory {
            body: "alice tagged wisteria".to_string(),
            tags: vec!["entity:alice".to_string()],
            ..Default::default()
        })
        .expect("remember")
    {
        WriteResult::Created(m) => m,
        WriteResult::Conflict(_) => panic!("unexpected conflict"),
    };
    let aliased = remember(&mut store, "alice aliased kestrel", &["project"]);
    store.alias_add("alice", &aliased.id).expect("alias");
    let unrelated = remember(&mut store, "bob cobalt unrelated", &["project"]);
    // A longer tag with the same prefix, and a tag that merely contains
    // the quoted text, must not match (the tag is compared as a whole
    // JSON value, not as a substring of the raw column).
    for decoy in ["entity:alicia", "pre\"entity:alice"] {
        store
            .remember(NewMemory {
                body: format!("decoy {decoy}"),
                tags: vec![decoy.to_string()],
                ..Default::default()
            })
            .expect("remember");
    }

    let mut expected = vec![tagged.id.clone(), aliased.id.clone()];
    expected.sort();
    let ids = store.entity_memory_ids("alice").expect("entity ids");
    assert_eq!(ids, expected, "only the tagged and aliased ids");
    assert!(!ids.contains(&unrelated.id), "unrelated rows never match");

    let pack = context_entity(&store, "alice", 4000).expect("entity pack");
    let got: Vec<String> = pack.items.iter().map(|i| i.memory.id.clone()).collect();
    assert_eq!(got, expected, "pack is the same id-ordered set");

    drop(store);
    cleanup(&path);
}

// --- #270: the summary is computed at pack time from the stored body ---

/// Over the summary cap, so the default pack must be cut and the
/// `--detail` pack must carry the body itself.
const SUMMARY_LONG: &str = "kestrel merlin harrier kite sparrowhawk and the long survey line that crosses them both near the winter boundary marks every drumlin and hollow in the ledger, and the ledger's keeper keeps the copy that the survey hands back at the end of every season";

#[test]
fn summarize_is_deterministic_and_cut_at_the_cap() {
    let once = recommend::summarize(SUMMARY_LONG);
    assert_eq!(
        once,
        recommend::summarize(SUMMARY_LONG),
        "same body, same summary"
    );
    assert!(
        once.chars().count() < SUMMARY_LONG.chars().count(),
        "a body over the cap is cut: {once:?}"
    );
    // A body at or under the cap packs in full: short memories are unchanged.
    let short = "kestrel merlin harrier";
    assert_eq!(recommend::summarize(short), short);
}

#[test]
fn context_detail_packs_the_body_and_default_packs_the_summary() {
    let path = tmp_path("detail");
    let mut store = Store::open(&path, "wp2-key-detail").expect("open");
    remember(&mut store, SUMMARY_LONG, &[]);

    // The unchanged wrapper packs the body: reflect, hook and eval rely
    // on it, so only `context`'s packing mode changed.
    let packed = recommend::context_with_filter_fused(
        &store,
        "kestrel merlin",
        4000,
        None,
        None,
        &[],
        &[],
        false,
        None,
    )
    .expect("fused pack");
    assert_eq!(
        packed.pack.items[0].memory.body, SUMMARY_LONG,
        "the wrapper delegates to the body path"
    );

    let default = recommend::context_with_filter_fused_detail(
        &store,
        "kestrel merlin",
        4000,
        None,
        None,
        &[],
        &[],
        false,
        None,
        false,
    )
    .expect("summary pack");
    let summary = &default.pack.items[0].memory.body;
    assert_ne!(*summary, SUMMARY_LONG, "the default pack is the summary");
    assert_eq!(
        summary,
        &recommend::summarize(SUMMARY_LONG),
        "the summary is the documented one"
    );
    assert_eq!(
        default.pack.used_chars,
        summary.chars().count(),
        "the summary counts against the budget"
    );

    let detail = recommend::context_with_filter_fused_detail(
        &store,
        "kestrel merlin",
        4000,
        None,
        None,
        &[],
        &[],
        true,
        None,
        true,
    )
    .expect("detail pack");
    assert_eq!(
        detail.pack.items[0].memory.body, SUMMARY_LONG,
        "detail packs the body byte for byte"
    );
    assert!(
        detail.explain[0].summary_displaced.is_none(),
        "the --detail explain entry has no displacement: {:?}",
        detail.explain[0]
    );

    drop(store);
    cleanup(&path);
}
