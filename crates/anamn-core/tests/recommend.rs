//! WP2 recommendation tests: relevance, budget, abstention.
//!
//! These fail if ranking is fake: the pack must prefer the body matching the
//! question, never exceed the character budget, and abstain on an empty
//! store or a tied field.
//!
//! Run: `ANAMN_TEST_KEY=test-key-wp1a cargo test`

mod common;

use anamn_core::recommend::{
    self, CtxError, PackDetail, context, context_entity, context_with_filter,
};
use anamn_core::store::{LinkRelation, Memory, NewMemory, Store, WriteResult};
use std::path::{Path, PathBuf};

fn tmp_path(tag: &str) -> common::TempPath {
    common::file(&format!("anamn-wp2-{tag}"))
}

fn cleanup(path: &Path) {
    let _ = std::fs::remove_file(path);
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut os = path.as_os_str().to_owned();
        os.push(suffix);
        let _ = std::fs::remove_file(PathBuf::from(os));
    }
}

/// A raw connection to a test store, for the fixture edits the API does not
/// expose (backdating `updated_at`).
fn raw(path: &Path, key: &str) -> rusqlite::Connection {
    let conn = rusqlite::Connection::open(path).expect("raw open");
    conn.pragma_update(None, "key", key).expect("key");
    conn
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
    // Recency is the one signal that can differ between two rows that are
    // otherwise identical, and it is read off `updated_at`: the two rows are
    // remembered microseconds apart, but a second boundary between the calls
    // would leave the later one genuinely fresher, its score would decide the
    // order, and the id tie-break below would never be reached. Pin both to
    // one instant, read once, so the tie is the fixture's and not the
    // runner's (`recency.rs` pins away the same trap).
    let pinned = anamn_core::store::now_secs();
    {
        let conn = raw(&path, "wp2-alias-only");
        for id in [&second, &first] {
            // One row per live id, and the pin is worthless if the WHERE
            // silently matched nothing: assert the update landed.
            let pinned_rows = conn
                .execute(
                    "UPDATE memories SET updated_at = ?1 WHERE id = ?2",
                    rusqlite::params![pinned, id],
                )
                .expect("pin");
            assert_eq!(pinned_rows, 1, "the pin must update exactly one row: {id}");
        }
    }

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

/// The exact text a default pack must produce for `SUMMARY_LONG`: the
/// window is its first 159 scalars and the last whitespace in it sits at
/// index 158, so the cut keeps the 158 scalars before that and the marker
/// follows. Written out rather than recomputed, so the test pins the cut
/// itself: a pack and a `summarize` that agree on a *wrong* cut still fail.
const SUMMARY_LONG_PACKED: &str = "kestrel merlin harrier kite sparrowhawk and the long survey line that crosses them both near the winter boundary marks every drumlin and hollow in the ledger,…";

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
        true,
        None,
        PackDetail::Summary,
    )
    .expect("summary pack");
    let summary = &default.pack.items[0].memory.body;
    assert_ne!(*summary, SUMMARY_LONG, "the default pack is the summary");
    assert_eq!(
        summary, SUMMARY_LONG_PACKED,
        "the default pack is the pinned cut, marker included"
    );
    assert_eq!(
        SUMMARY_LONG_PACKED.chars().count(),
        recommend::SUMMARY_MAX_CHARS - 1,
        "fixture: the cut lands on the window's last scalar, a space"
    );
    // ... and the packed text's own shape, independent of `summarize`, so a
    // wrong cut fails here even if the function drifts with it.
    assert!(
        summary.chars().count() <= recommend::SUMMARY_MAX_CHARS,
        "the summary never runs past the cap: {summary:?}"
    );
    assert!(
        summary.ends_with('…'),
        "a cut carries the marker: {summary:?}"
    );
    let kept = &summary[..summary.len() - '…'.len_utf8()];
    assert!(
        SUMMARY_LONG.starts_with(kept),
        "the summary is a prefix of the body, marker aside: {summary:?}"
    );
    assert_eq!(
        default.explain[0].summary_displaced,
        Some(SUMMARY_LONG.chars().count() - kept.chars().count()),
        "the displacement is the omitted body scalars, marker excluded: {:?}",
        default.explain[0]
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
        PackDetail::Full,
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

// --- #270 boundaries: the cap counts the marker, and the displacement
// --- counts omitted body scalars rather than subtracting lengths ---

/// A body of exactly `SUMMARY_MAX_CHARS + 1` scalars with no whitespace
/// anywhere. The old pack appended the marker *outside* the cap, so the
/// summary was 161 scalars — as long as the body — and the displacement
/// came out `0`: a scalar was dropped and the field said nothing was.
#[test]
fn summarize_fits_the_cap_with_the_marker_inside() {
    let cap = recommend::SUMMARY_MAX_CHARS;
    let spaceless = "z".repeat(cap + 1);
    let summary = recommend::summarize(&spaceless);
    assert_eq!(
        summary.chars().count(),
        cap,
        "the marker counts against the cap: {summary:?}"
    );
    assert!(summary.ends_with('…'), "a cut carries the marker");
    assert_eq!(
        &summary[..summary.len() - '…'.len_utf8()],
        &spaceless[..cap - 1],
        "the kept text is the body's first cap-1 scalars"
    );

    // A much longer spaceless body is capped the same way.
    let long = "z".repeat(4000);
    assert_eq!(recommend::summarize(&long).chars().count(), cap);

    // Multi-byte input is counted in scalars, not bytes: a CJK body is
    // three bytes per scalar, so a byte-based cap would cut one at 53.
    let cjk = "漢".repeat(cap + 40);
    let summary = recommend::summarize(&cjk);
    assert_eq!(summary.chars().count(), cap, "CJK body: {summary:?}");
    assert!(summary.starts_with(&"漢".repeat(10)));

    // U+00A0 is whitespace, so the cut lands on it.
    let nbsp = format!("{}\u{a0}{}", "x".repeat(100), "y".repeat(100));
    assert_eq!(
        recommend::summarize(&nbsp),
        format!("{}…", "x".repeat(100)),
        "the cut lands on the no-break space"
    );

    // A body of exactly the cap packs in full, marker-less.
    let exact = "k".repeat(cap);
    assert_eq!(
        recommend::summarize(&exact),
        exact,
        "a body at the cap packs unchanged"
    );
    // ... and so does a body at the cap ending in a space.
    let exact_space = format!("{} ", "k".repeat(cap - 1));
    assert_eq!(recommend::summarize(&exact_space), exact_space);
}

/// The cut is the *last* whitespace in the window, not the first, and the
/// kept text is a valid slice boundary even when a kept whitespace is
/// multi-byte. The expectation is written out, so the cut index is pinned:
/// a first-whitespace cut fails it.
#[test]
fn summarize_cuts_at_the_last_whitespace_in_the_window() {
    // Two whitespaces in the window, the multi-byte one first. The cut is
    // the second (index 121); a first-whitespace cut would keep 100 scalars
    // and drop the no-break space the correct cut keeps.
    let two = format!(
        "{}\u{a0}{} {}",
        "x".repeat(100),
        "y".repeat(20),
        "z".repeat(60)
    );
    assert_eq!(
        recommend::summarize(&two),
        format!("{}\u{a0}{}…", "x".repeat(100), "y".repeat(20)),
        "the cut is the last whitespace in the window, not the first"
    );
}

/// Uniform words: six whole repeats of the 23-scalar phrase plus
/// `kestrel merlin`, cut at index 152. Pinned, so a first-whitespace cut —
/// `kestrel…` — fails even though the cap, the marker and the prefix would
/// all still hold.
#[test]
fn summarize_cuts_the_repeated_fixture_at_index_152() {
    let words = "kestrel merlin harrier ".repeat(20);
    let summary = recommend::summarize(&words);
    assert_eq!(
        summary,
        "kestrel merlin harrier kestrel merlin harrier kestrel merlin harrier kestrel merlin harrier kestrel merlin harrier kestrel merlin harrier kestrel merlin…",
        "the cut is the last whitespace in the window (index 152)"
    );
    assert!(summary.chars().count() <= recommend::SUMMARY_MAX_CHARS);
    assert!(words.starts_with(&summary[..summary.len() - '…'.len_utf8()]));
    assert_eq!(
        recommend::summarize(&words),
        summary,
        "same body, same summary"
    );
}

/// The false zero, through the pack: `summary_displaced` must count the
/// body scalars the summary dropped, never report 0 for a cut. The fixture
/// is a searchable token followed by 154 spaceless scalars — 161 in all,
/// one over the cap, no whitespace to cut back to — so the pack is capped
/// and two body scalars go.
#[test]
fn pack_reports_the_scalars_the_summary_dropped() {
    let path = tmp_path("displaced");
    let mut store = Store::open(&path, "wp2-key-displaced").expect("open");
    let body = format!("kestrel-{}", "z".repeat(153));
    assert_eq!(body.chars().count(), 161, "fixture: cap + 1 scalars");
    remember(&mut store, &body, &[]);

    let packed = recommend::context_with_filter_fused_detail(
        &store,
        "kestrel",
        4000,
        None,
        None,
        &[],
        &[],
        true,
        None,
        PackDetail::Summary,
    )
    .expect("summary pack");
    let text = &packed.pack.items[0].memory.body;
    assert_eq!(text.chars().count(), recommend::SUMMARY_MAX_CHARS);
    assert!(
        text.ends_with('…'),
        "capped text carries the marker: {text:?}"
    );
    assert_eq!(
        packed.explain[0].summary_displaced,
        Some(2),
        "the two dropped body scalars: {:?}",
        packed.explain[0]
    );
    assert_eq!(
        packed.explain[0].summary_displaced,
        Some(body.chars().count() - (text.chars().count() - 1)),
        "the marker is not a kept body scalar: {:?}",
        packed.explain[0]
    );

    drop(store);
    cleanup(&path);
}

/// A body the summary packs unchanged displaces nothing: the entry is
/// exactly the pre-#270 shape, with no field to report.
#[test]
fn a_body_that_fits_carries_no_displacement() {
    let path = tmp_path("fits");
    let mut store = Store::open(&path, "wp2-key-fits").expect("open");
    let short = "kestrel merlin harrier kite";
    remember(&mut store, short, &[]);

    let packed = recommend::context_with_filter_fused_detail(
        &store,
        "kestrel",
        4000,
        None,
        None,
        &[],
        &[],
        true,
        None,
        PackDetail::Summary,
    )
    .expect("summary pack");
    assert_eq!(
        packed.pack.items[0].memory.body, short,
        "a short body packs unchanged"
    );
    assert!(
        packed.explain[0].summary_displaced.is_none(),
        "nothing was displaced, so nothing is reported: {:?}",
        packed.explain[0]
    );

    drop(store);
    cleanup(&path);
}

/// Neighbour rows carry their own stored body and their own displacement:
/// the expansion packs the neighbour's summary, not the winner's.
#[test]
fn neighbour_rows_report_their_own_displacement() {
    let path = tmp_path("neighbor-sum");
    let mut store = Store::open(&path, "wp2-key-neighbor-sum").expect("open");
    let winner = remember(&mut store, SUMMARY_LONG, &[]);
    let neighbor = remember(
        &mut store,
        "bramblewick lantern ledger sits under the cartographic atlas and every entry in it names a drumlin, a hollow, and the long survey line that crosses them both near the winter boundary, and the keeper walks it twice a season",
        &[],
    );
    store
        .link(&winner.id, &neighbor.id, LinkRelation::Relates)
        .expect("link");

    let packed = recommend::context_with_filter_fused_detail(
        &store,
        "kestrel merlin",
        4000,
        None,
        None,
        &[],
        &[],
        true,
        None,
        PackDetail::Summary,
    )
    .expect("summary pack");
    assert_eq!(
        packed.pack.items.len(),
        2,
        "the winner plus its one-hop neighbour: {:?}",
        packed.pack.items
    );
    let mut seen: Vec<usize> = Vec::new();
    for (i, item) in packed.pack.items.iter().enumerate() {
        assert_eq!(
            item.memory.body,
            recommend::summarize(&item.stored_body),
            "row {i} packs the summary of its own stored body"
        );
        assert!(
            item.memory.body.chars().count() <= recommend::SUMMARY_MAX_CHARS,
            "row {i} stays within the cap"
        );
        let omitted = packed.explain[i].summary_displaced.expect("displacement");
        assert_eq!(
            Some(omitted),
            Some(item.stored_body.chars().count() - (item.memory.body.chars().count() - 1)),
            "row {i} counts its own omitted scalars: {:?}",
            packed.explain[i]
        );
        assert!(omitted > 0, "row {i} was cut, so it displaced scalars");
        seen.push(omitted);
    }
    assert_ne!(
        seen[0], seen[1],
        "the two bodies differ, so the two counts must too"
    );

    drop(store);
    cleanup(&path);
}

/// A row that was scored but did not fit the budget was never packed, so
/// it reports no displacement — even on the summary path.
#[test]
fn over_budget_rows_report_no_displacement() {
    let path = tmp_path("overbudget");
    let mut store = Store::open(&path, "wp2-key-overbudget").expect("open");
    // Two long, matching rows; 200 chars fits one 160-scalar summary only.
    remember(
        &mut store,
        &format!("kestrel merlin harrier {}", "alpha ".repeat(40)),
        &[],
    );
    remember(&mut store, &format!("kestrel {}", "beta ".repeat(40)), &[]);

    let packed = recommend::context_with_filter_fused_detail(
        &store,
        "kestrel merlin harrier",
        200,
        None,
        None,
        &[],
        &[],
        true,
        None,
        PackDetail::Summary,
    )
    .expect("summary pack");
    assert_eq!(
        packed.pack.items.len(),
        1,
        "only one summary fits 200 chars"
    );
    assert!(
        packed.explain[0].summary_displaced.is_some(),
        "the packed row reports what its summary dropped: {:?}",
        packed.explain[0]
    );
    let over = packed
        .explain
        .iter()
        .find(|e| e.packed == Some(false))
        .unwrap_or_else(|| panic!("one row missed the budget: {:?}", packed.explain));
    assert_eq!(over.reason, Some("over-budget"));
    assert!(
        over.summary_displaced.is_none(),
        "an over-budget row was never packed: {over:?}"
    );

    drop(store);
    cleanup(&path);
}
