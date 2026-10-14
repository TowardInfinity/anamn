//! Lifecycle tiers (packet 4, #280): the recorded tier, the deterministic
//! rules, the as-of timeline, and the never-delete property — as tests.
//!
//! The vocabulary (`working` / `episodic` / `long-term`) and the acceptance
//! criterion come from anamn#257 §1.2/§3; the periods
//! ([`lifecycle::QUIET_AFTER_SECS`], [`lifecycle::REUSE_TTL_SECS`]) are this
//! packet's argued choices, pinned here so a change to them has to move a
//! test.

mod common;

use anamn_core::maintain;
use anamn_core::recommend::{self, PackDetail};
use anamn_core::store::lifecycle::{self, LifecycleRule};
use anamn_core::store::{Lifecycle, LinkRelation, Memory, NewMemory, Store, WriteResult, now_secs};
use std::path::Path;

const KEY: &str = "lifecycle-key";
const DAY: i64 = 86_400;

fn open(tag: &str) -> (common::TempPath, Store) {
    let path = common::file(&format!("anamn-lifecycle-{tag}"));
    let store = Store::open(path.as_path(), KEY).expect("open store");
    (path, store)
}

fn remember(store: &mut Store, id: &str, body: &str) -> Memory {
    match store
        .remember(NewMemory {
            id: Some(id.to_string()),
            body: body.to_string(),
            ..Default::default()
        })
        .expect("remember")
    {
        WriteResult::Created(m) => m,
        WriteResult::Conflict(c) => panic!("unexpected conflict for {id}: {}", c.id),
    }
}

/// A body longer than the 160-scalar summary cap, so a summary really
/// displaces text.
fn long_body(tag: &str) -> String {
    format!("{tag} {}", "detail ".repeat(40))
}

// --- L1: the tier is recorded per version -------------------------------

#[test]
fn a_written_version_is_working_and_each_version_keeps_its_recorded_tier() {
    let (_path, mut store) = open("recorded");
    let v1 = remember(&mut store, "m1", "the atlas deploy checklist");
    assert_eq!(v1.lifecycle, Lifecycle::Working);
    assert_eq!(v1.lifecycle.name(), "working");
    assert_eq!(Lifecycle::parse("long-term"), Some(Lifecycle::LongTerm));

    // A tier move touches only the version in force.
    store
        .set_lifecycle(
            "m1",
            Lifecycle::Episodic,
            LifecycleRule::QuietSession,
            1_000,
        )
        .expect("move to episodic");
    assert_eq!(store.get("m1").unwrap().lifecycle, Lifecycle::Episodic);

    // A supersede writes a *new* version, and a written version starts in
    // the session that wrote it.
    let v2 = store
        .supersede("m1", "the atlas deploy checklist, revised", None, None)
        .expect("supersede");
    assert_eq!(v2.lifecycle, Lifecycle::Working);
    assert_eq!(v2.version, 2);
    let history = store.history("m1").unwrap();
    assert_eq!(history.len(), 2, "both versions stay in history");
    assert_eq!(
        history[0].lifecycle,
        Lifecycle::Episodic,
        "v1 keeps its move"
    );
    assert_eq!(history[1].lifecycle, Lifecycle::Working);

    // The timeline records the move, with the rule that made it.
    let timeline = store.lifecycle_history("m1").unwrap();
    assert_eq!(timeline.len(), 1);
    assert_eq!(timeline[0].from, Lifecycle::Working);
    assert_eq!(timeline[0].to, Lifecycle::Episodic);
    assert_eq!(timeline[0].rule, "quiet-session");
    assert_eq!(timeline[0].version, 1);
    assert_eq!(timeline[0].at, 1_000);
}

#[test]
fn a_move_is_recorded_once_and_a_no_op_is_refused() {
    let (_path, mut store) = open("noop");
    remember(&mut store, "m1", "a fact");
    store
        .set_lifecycle("m1", Lifecycle::Episodic, LifecycleRule::QuietSession, 10)
        .expect("first move");
    // The same move twice is a caller bug, not a silent accept: the column
    // already says what the caller is asking for.
    let err = store
        .set_lifecycle("m1", Lifecycle::Episodic, LifecycleRule::QuietSession, 11)
        .expect_err("no-op refused");
    assert!(format!("{err}").contains("already episodic"), "{err}");
    assert_eq!(store.lifecycle_history("m1").unwrap().len(), 1);
    // An unknown id is a NotFound, not a silent write.
    assert!(
        store
            .set_lifecycle("nope", Lifecycle::Episodic, LifecycleRule::QuietSession, 12)
            .is_err()
    );
}

#[test]
fn a_move_does_not_touch_the_write_clock_or_the_version_chain() {
    let (_path, mut store) = open("clock");
    let before = remember(&mut store, "m1", "the lamp oil ledger");
    let counts_before = store.row_counts().unwrap();
    let local_before = store.local_only_change_count().unwrap();
    store
        .set_lifecycle(
            "m1",
            Lifecycle::LongTerm,
            LifecycleRule::ReuseEvidence,
            before.created_at + 60,
        )
        .expect("move");
    let after = store.get("m1").unwrap();
    // The age rule and the recency ranking both read the write clock: a tier
    // move must not make an old memory look fresh.
    assert_eq!(after.created_at, before.created_at);
    assert_eq!(after.updated_at, before.updated_at);
    assert_eq!(after.version, before.version);
    assert_eq!(after.body, before.body);
    assert!(!after.tombstone);
    let counts_after = store.row_counts().unwrap();
    assert_eq!(counts_after.versions, counts_before.versions);
    assert_eq!(counts_after.live, counts_before.live);
    assert_eq!(counts_after.fts_rows, counts_before.fts_rows);
    // A move is local policy, like feedback: it is not a divergence a
    // replica has to learn about.
    assert_eq!(
        store.local_only_change_count().unwrap(),
        local_before,
        "a tier move is not a local-only data change"
    );
    // The recorded tier is what the rules now read, and the pass is a pure
    // function of the facts: a `long-term` row with no recorded reuse and an
    // open session has nothing holding it up, so the next pass reports the
    // move back — visibly, as a proposal, never silently.
    let early = store.lifecycle_gauge(before.created_at + 60).unwrap();
    assert_eq!(
        early
            .moves
            .iter()
            .map(|m| (m.id.as_str(), m.from, m.to, m.rule))
            .collect::<Vec<_>>(),
        vec![(
            "m1",
            Lifecycle::LongTerm,
            Lifecycle::Working,
            "session-open"
        )]
    );
    // A *legitimately* long-term row cannot be undone this way: it either
    // carries reuse evidence (which only accumulates) or is already past the
    // quiet threshold, where the target is `episodic`, not `working`. That
    // is the rule set's guard against a tick alone moving a tier.
    store
        .apply_lifecycle_moves(&early.moves, before.created_at + 60)
        .expect("apply the reversal");
    store
        .apply_lifecycle_moves(
            &store
                .lifecycle_gauge(before.created_at + lifecycle::QUIET_AFTER_SECS)
                .unwrap()
                .moves,
            before.created_at + lifecycle::QUIET_AFTER_SECS,
        )
        .expect("apply the quiet move");
    assert_eq!(store.get("m1").unwrap().lifecycle, Lifecycle::Episodic);
    assert_eq!(
        store
            .lifecycle_history("m1")
            .unwrap()
            .iter()
            .map(|t| (t.from, t.to, t.rule.as_str()))
            .collect::<Vec<_>>(),
        vec![
            (Lifecycle::Working, Lifecycle::LongTerm, "reuse-evidence"),
            (Lifecycle::LongTerm, Lifecycle::Working, "session-open"),
            (Lifecycle::Working, Lifecycle::Episodic, "quiet-session"),
        ]
    );
}

// --- L2: the deterministic rules ----------------------------------------

#[test]
fn target_tier_reads_recorded_facts_only() {
    let now = 100 * DAY;
    // Fresh write, nothing reused: the session that wrote it is open.
    assert_eq!(
        lifecycle::target_tier(None, now - 60, now),
        (Lifecycle::Working, LifecycleRule::SessionOpen)
    );
    // Quiet for a week, nothing ever reused it: the session is over.
    assert_eq!(
        lifecycle::target_tier(None, now - lifecycle::QUIET_AFTER_SECS, now),
        (Lifecycle::Episodic, LifecycleRule::QuietSession)
    );
    // Reused inside the window, and past its session: consolidated.
    assert_eq!(
        lifecycle::target_tier(Some(now - DAY), now - 40 * DAY, now),
        (Lifecycle::LongTerm, LifecycleRule::ReuseEvidence)
    );
    // Reuse does not skip the session that wrote the row: a memory reused
    // while it is still fresh is `working`, and consolidates on the later
    // pass (reuse promotes *out of* `episodic`).
    assert_eq!(
        lifecycle::target_tier(Some(now - 60), now - 600, now),
        (Lifecycle::Working, LifecycleRule::SessionOpen)
    );
    // Reuse that has aged out with nothing new: decay — and never a clock
    // tick alone, since `reuse-stale` needs reuse to have happened at all.
    assert_eq!(
        lifecycle::target_tier(
            Some(now - lifecycle::REUSE_TTL_SECS - 1),
            now - 40 * DAY,
            now
        ),
        (Lifecycle::Episodic, LifecycleRule::ReuseStale)
    );
}

/// A seeded store: one fresh row nothing ever touched, and five rows whose
/// reuse is recorded through every path the rules read — a later pack served
/// it, the user rated it useful, it is linked, it was curated as an alias.
fn seeded() -> (common::TempPath, Store, i64) {
    let (path, mut store) = open("seeded");
    remember(&mut store, "a1", "atlas deploy checklist");
    remember(&mut store, "b1", "beacon mailbox latency");
    remember(&mut store, "c1", "harbor import queue");
    remember(&mut store, "d1", "kestrel zither clock");
    remember(&mut store, "e1", "juniper umlaut style");
    remember(&mut store, "z9", "surly anchorage ledger");
    let t0 = now_secs();
    store
        .record_served(
            &[("b1".to_string(), "beacon mailbox latency".to_string())],
            t0,
        )
        .expect("serve log");
    store.feedback_set("d1", 1).expect("feedback");
    store.link("c1", "z9", LinkRelation::Relates).expect("link");
    store.alias_add("kestrel", "e1").expect("alias");
    (path, store, t0)
}

#[test]
fn the_gauge_proposes_exactly_the_expected_moves() {
    let (_path, mut store, t0) = seeded();
    // Nothing has aged: every row is in the session that wrote it.
    let fresh = store.lifecycle_gauge(t0).unwrap();
    assert_eq!((fresh.working, fresh.episodic, fresh.long_term), (6, 0, 0));
    assert!(fresh.moves.is_empty(), "{:?}", fresh.moves);

    // A week later: the untouched row left its session; every reused row is
    // consolidated. Nothing else moves.
    let week = store.lifecycle_gauge(t0 + 8 * DAY).unwrap();
    assert_eq!(
        (week.working, week.episodic, week.long_term),
        (6, 0, 0),
        "the census counts the tiers in force now, not the proposals"
    );
    let moves: Vec<(&str, Lifecycle, Lifecycle, &str)> = week
        .moves
        .iter()
        .map(|m| (m.id.as_str(), m.from, m.to, m.rule))
        .collect();
    assert_eq!(
        moves,
        vec![
            (
                "a1",
                Lifecycle::Working,
                Lifecycle::Episodic,
                "quiet-session"
            ),
            (
                "b1",
                Lifecycle::Working,
                Lifecycle::LongTerm,
                "reuse-evidence"
            ),
            (
                "c1",
                Lifecycle::Working,
                Lifecycle::LongTerm,
                "reuse-evidence"
            ),
            (
                "d1",
                Lifecycle::Working,
                Lifecycle::LongTerm,
                "reuse-evidence"
            ),
            (
                "e1",
                Lifecycle::Working,
                Lifecycle::LongTerm,
                "reuse-evidence"
            ),
            (
                "z9",
                Lifecycle::Working,
                Lifecycle::LongTerm,
                "reuse-evidence"
            ),
        ]
    );

    // Applying is idempotent: the recorded tier is what the rules asked for,
    // so the next pass proposes nothing at the same clock.
    let applied = store
        .apply_lifecycle_moves(&week.moves, t0 + 8 * DAY)
        .expect("apply");
    assert_eq!(applied.len(), 6);
    assert!(
        store
            .lifecycle_gauge(t0 + 8 * DAY)
            .unwrap()
            .moves
            .is_empty()
    );
    assert_eq!(store.all_lifecycle_transitions().unwrap().len(), 6);

    // And the census now agrees with what was applied.
    let after = store.lifecycle_gauge(t0 + 8 * DAY).unwrap();
    assert_eq!((after.working, after.episodic, after.long_term), (0, 1, 5));
}

#[test]
fn stale_reuse_decays_without_deleting_anything() {
    let (_path, mut store, t0) = seeded();
    let week = store.lifecycle_gauge(t0 + 8 * DAY).unwrap();
    store
        .apply_lifecycle_moves(&week.moves, t0 + 8 * DAY)
        .expect("apply");
    assert_eq!(store.get("b1").unwrap().lifecycle, Lifecycle::LongTerm);

    // A month and a day past the last reuse of b1, with nothing new: decay.
    // The reused rows lose their evidence; a1 already quieted down.
    let stale = store.lifecycle_gauge(t0 + 31 * DAY).unwrap();
    let moves: Vec<(&str, Lifecycle, Lifecycle, &str)> = stale
        .moves
        .iter()
        .map(|m| (m.id.as_str(), m.from, m.to, m.rule))
        .collect();
    assert_eq!(
        moves,
        vec![
            (
                "b1",
                Lifecycle::LongTerm,
                Lifecycle::Episodic,
                "reuse-stale"
            ),
            (
                "c1",
                Lifecycle::LongTerm,
                Lifecycle::Episodic,
                "reuse-stale"
            ),
            (
                "d1",
                Lifecycle::LongTerm,
                Lifecycle::Episodic,
                "reuse-stale"
            ),
            (
                "e1",
                Lifecycle::LongTerm,
                Lifecycle::Episodic,
                "reuse-stale"
            ),
            (
                "z9",
                Lifecycle::LongTerm,
                Lifecycle::Episodic,
                "reuse-stale"
            ),
        ]
    );
    store
        .apply_lifecycle_moves(&stale.moves, t0 + 31 * DAY)
        .expect("apply decay");

    // A decayed memory is still a memory.
    let b1 = store.get("b1").unwrap();
    assert_eq!(b1.lifecycle, Lifecycle::Episodic);
    assert_eq!(b1.body, "beacon mailbox latency");
    assert!(!b1.tombstone);
    assert!(
        store
            .search_ranked("beacon")
            .unwrap()
            .iter()
            .any(|(m, _)| m.id == "b1")
    );
    assert_eq!(store.history("b1").unwrap().len(), 1);
    assert_eq!(store.list_live().unwrap().len(), 6);
}

#[test]
fn the_rules_are_deterministic_across_repetition_and_phase_offsets() {
    let (_path, mut store, t0) = seeded();
    let first_pass = store.lifecycle_gauge(t0 + 8 * DAY).unwrap();
    store
        .apply_lifecycle_moves(&first_pass.moves, t0 + 8 * DAY)
        .expect("apply once");

    // Eight clock offsets spread across a day, five runs each: none of them
    // crosses a rule boundary (the quiet boundary is a week behind, the
    // reuse-window boundary is 22 days ahead), so every run must report the
    // identical census and transition set.
    let offsets: Vec<i64> = (0..8).map(|h| t0 + 8 * DAY + h * 3_600).collect();
    let mut runs = 0usize;
    let mut first: Option<lifecycle::LifecycleGauge> = None;
    for offset in &offsets {
        for _ in 0..5 {
            runs += 1;
            let gauge = store.lifecycle_gauge(*offset).unwrap();
            match &first {
                None => first = Some(gauge),
                Some(want) => assert_eq!(
                    &gauge, want,
                    "the pass is not deterministic at offset {offset}"
                ),
            }
        }
    }
    assert_eq!(runs, 40, "40 runs (8 phase offsets x 5 repetitions)");
    // The store was already moved, so every one of those runs reported the
    // same, empty transition set: the pass is a no-op once applied.
    let gauge = first.expect("at least one run");
    assert!(gauge.moves.is_empty(), "{:?}", gauge.moves);
    assert_eq!((gauge.working, gauge.episodic, gauge.long_term), (0, 1, 5));

    // And a *fresh* store's pass reports the same moves at every offset, so
    // the determinism is not an artefact of the store already being moved.
    let (_path2, store2, t0b) = seeded();
    let mut seen: Option<Vec<lifecycle::LifecycleMove>> = None;
    for offset in &offsets {
        let moves = store2.lifecycle_gauge(t0b + (offset - t0)).unwrap().moves;
        match &seen {
            None => seen = Some(moves),
            Some(want) => assert_eq!(&moves, want, "offset {offset} differs"),
        }
    }
    assert_eq!(seen.unwrap().len(), 6);
}

#[test]
fn the_gauge_and_the_maintain_dry_run_agree() {
    let (_path, mut store, t0) = seeded();
    let now = t0 + 8 * DAY;
    let gauge = store.lifecycle_gauge(now).unwrap();
    let props =
        maintain::maintain_proposals(&store, now, maintain::DEFAULT_STALE_SECS).expect("proposals");
    let lifecycle_props: Vec<&maintain::Proposal> = props
        .iter()
        .filter(|p| p.kind == maintain::ProposalKind::Lifecycle)
        .collect();
    let proposed: Vec<lifecycle::LifecycleMove> = lifecycle_props
        .iter()
        .filter_map(|p| p.lifecycle.clone())
        .collect();
    assert_eq!(proposed, gauge.moves, "dry run and gauge must not disagree");
    // A lifecycle proposal is never a drop: the ids name the memory and
    // `drop_id` stays empty, so --apply records the move instead of
    // tombstoning anything.
    for p in &lifecycle_props {
        assert!(p.drop_id.is_none());
        assert_eq!(p.ids.len(), 1);
    }

    // Applying the proposed moves leaves the store with nothing left to
    // propose at that clock.
    store
        .apply_lifecycle_moves(&proposed, now)
        .expect("apply proposals");
    assert!(store.lifecycle_gauge(now).unwrap().moves.is_empty());
}

// --- as-of: the tier recorded then --------------------------------------

#[test]
fn as_of_answers_the_tier_recorded_then() {
    let (_path, mut store) = open("asof");
    let t0 = remember(&mut store, "m1", "the obsidian lodestar notes").created_at;
    store
        .set_lifecycle(
            "m1",
            Lifecycle::Episodic,
            LifecycleRule::QuietSession,
            t0 + 5 * DAY,
        )
        .expect("first move");
    store
        .set_lifecycle(
            "m1",
            Lifecycle::LongTerm,
            LifecycleRule::ReuseEvidence,
            t0 + 10 * DAY,
        )
        .expect("second move");

    // At its birth: the tier it was written with.
    assert_eq!(
        store.get_as_of("m1", t0).unwrap().lifecycle,
        Lifecycle::Working
    );
    // Between the moves: what was in force then, not today's tier.
    assert_eq!(
        store.get_as_of("m1", t0 + 7 * DAY).unwrap().lifecycle,
        Lifecycle::Episodic
    );
    assert_eq!(
        store.history_as_of("m1", t0 + 7 * DAY).unwrap()[0].lifecycle,
        Lifecycle::Episodic
    );
    // After both: the latest recorded tier.
    assert_eq!(
        store.get_as_of("m1", t0 + 12 * DAY).unwrap().lifecycle,
        Lifecycle::LongTerm
    );
    assert_eq!(store.get("m1").unwrap().lifecycle, Lifecycle::LongTerm);
    // The row in play as of an instant carries the tier of then, and a
    // search over that instant reports it.
    let live_then = store.list_live_as_of(t0 + 7 * DAY).unwrap();
    assert_eq!(live_then.len(), 1);
    assert_eq!(live_then[0].lifecycle, Lifecycle::Episodic);
    let ranked = store
        .search_ranked_as_of("obsidian", t0 + 7 * DAY, None)
        .unwrap();
    assert_eq!(ranked.len(), 1);
    assert_eq!(ranked[0].0.lifecycle, Lifecycle::Episodic);
}

#[test]
fn a_version_written_later_carries_its_own_recorded_tier_as_of() {
    let (_path, mut store) = open("asof2");
    let t0 = remember(&mut store, "m1", "v1 atlas ledger").created_at;
    store
        .set_lifecycle(
            "m1",
            Lifecycle::LongTerm,
            LifecycleRule::ReuseEvidence,
            t0 + 5 * DAY,
        )
        .expect("move v1");
    store
        .supersede("m1", "v2 atlas ledger", None, None)
        .expect("supersede");
    let t2 = store.get("m1").unwrap().created_at;
    assert!(t2 >= t0, "the new version is written after the first");

    // Each version answers with its own recorded tier: v1 replays its move,
    // v2 was written fresh and has no move to replay. The first version is
    // `history_as_of`'s first element either way, so this is race-free.
    assert_eq!(
        store.history_as_of("m1", t0).unwrap()[0].lifecycle,
        Lifecycle::Working
    );
    let later = store.history_as_of("m1", t0 + 7 * DAY).unwrap();
    assert_eq!(later.len(), 2);
    assert_eq!(later[0].version, 1);
    assert_eq!(later[0].lifecycle, Lifecycle::LongTerm, "v1's move replays");
    assert_eq!(later[1].version, 2);
    assert_eq!(later[1].lifecycle, Lifecycle::Working);
    // The version in play is the newest one that existed then, and it
    // carries the tier it was written with.
    let latest = store.get_as_of("m1", t0 + 7 * DAY).unwrap();
    assert_eq!(latest.version, 2);
    assert_eq!(latest.lifecycle, Lifecycle::Working);
}

#[test]
fn an_as_of_query_inside_a_validity_window_answers_the_tier_recorded_then() {
    let (_path, mut store) = open("asof-window");
    let t0 = now_secs();
    match store
        .remember(NewMemory {
            id: Some("w1".to_string()),
            body: "the catenary davit post minutes".to_string(),
            valid_from: Some(t0 - 10 * DAY),
            valid_to: Some(t0 + 10 * DAY),
            ..Default::default()
        })
        .expect("remember with a window")
    {
        WriteResult::Created(m) => assert_eq!(m.lifecycle, Lifecycle::Working),
        WriteResult::Conflict(c) => panic!("unexpected conflict: {}", c.id),
    }
    store
        .set_lifecycle(
            "w1",
            Lifecycle::LongTerm,
            LifecycleRule::ReuseEvidence,
            t0 + 3_600,
        )
        .expect("move");

    // Inside the window and as of the move: the recorded tier. A validity
    // window down-ranks a row outside it; it never hides one, and it does
    // not change the tier a query answers (the row is still found before its
    // move, carrying the tier it was written with).
    let inside = store
        .search_ranked_as_of("catenary", t0 + 7_200, None)
        .expect("as-of search");
    assert_eq!(inside.len(), 1);
    assert_eq!(inside[0].0.lifecycle, Lifecycle::LongTerm);
    let before = store
        .search_ranked_as_of("catenary", t0 + 60, None)
        .expect("as-of search before the move");
    assert_eq!(before.len(), 1, "before the tier move, still found");
    assert_eq!(before[0].0.lifecycle, Lifecycle::Working);
    // The live read still answers the tier recorded now.
    assert_eq!(store.get("w1").unwrap().lifecycle, Lifecycle::LongTerm);
}

/// A pack at a past instant carries the tier of *that* instant for every row
/// it packs, not only for the ranked candidates it starts from: the
/// one-hop neighbour expansion and the alias re-add fill leftover budget
/// from outside that list, and taking those rows through the live reader put
/// today's tier into an otherwise replayed pack.
#[test]
fn an_as_of_pack_carries_the_then_tier_outside_the_candidate_list() {
    let (_path, mut store) = open("asof-neighbour");
    let t0 = remember(&mut store, "m1", "the catenary davit post minutes").created_at;
    let long = long_body("lighthouse");
    remember(&mut store, "m2", &long);
    remember(&mut store, "m3", "the argosy tannin vault");
    // m2 only ever reaches the pack as m1's neighbour; m3 only through its
    // alias (its body never carries the query term).
    store.link("m1", "m2", LinkRelation::Relates).expect("link");
    store.alias_add("obsidian", "m3").expect("alias");
    // Both consolidate *after* the instant we ask about, so the tier then
    // was `working` for both.
    let later = t0 + 1_000;
    store
        .set_lifecycle(
            "m2",
            Lifecycle::LongTerm,
            LifecycleRule::ReuseEvidence,
            later,
        )
        .expect("m2 move");
    store
        .set_lifecycle(
            "m3",
            Lifecycle::LongTerm,
            LifecycleRule::ReuseEvidence,
            later,
        )
        .expect("m3 move");
    assert_eq!(store.get("m2").unwrap().lifecycle, Lifecycle::LongTerm);
    assert_eq!(store.get("m3").unwrap().lifecycle, Lifecycle::LongTerm);

    let as_of = t0 + 10;
    // What the pack's own candidate reader answers for the same instant.
    let then: Vec<(String, Lifecycle)> = store
        .list_live_as_of(as_of)
        .unwrap()
        .into_iter()
        .map(|m| (m.id, m.lifecycle))
        .collect();
    assert_eq!(
        then,
        vec![
            ("m1".to_string(), Lifecycle::Working),
            ("m2".to_string(), Lifecycle::Working),
            ("m3".to_string(), Lifecycle::Working),
        ]
    );

    let packed = |store: &Store, question: &str| -> Vec<(String, Lifecycle, String)> {
        recommend::context_with_filter_fused_detail(
            store,
            question,
            4_000,
            Some(as_of),
            None,
            &[],
            &[],
            false,
            None,
            PackDetail::Tiered,
        )
        .expect("as-of pack")
        .pack
        .items
        .into_iter()
        .map(|i| (i.memory.id, i.memory.lifecycle, i.memory.body))
        .collect()
    };

    // The neighbour arm: m1 is the ranked candidate, m2 fills leftover
    // budget one hop out, and both must carry the then-tier — which also
    // means m2's body, not the summary its *later* tier would choose.
    let neighbour = packed(&store, "catenary");
    assert_eq!(
        neighbour
            .iter()
            .map(|(id, _, _)| id.as_str())
            .collect::<Vec<_>>(),
        vec!["m1", "m2"],
        "m2 reaches the pack as m1's neighbour"
    );
    assert_eq!(neighbour[0].1, Lifecycle::Working, "m1 at the instant");
    assert_eq!(
        neighbour[1].1,
        Lifecycle::Working,
        "a neighbour packed into an as-of pack must carry the tier of then"
    );
    assert_eq!(
        neighbour[1].2, long,
        "the then-tier is `working`, so its body is the honest text"
    );

    // The alias arm: m3 is pulled in by the alias the question names, so the
    // FTS arm never matched it and it is not in the ranked list either.
    let alias = packed(&store, "obsidian");
    assert_eq!(
        alias
            .iter()
            .map(|(id, _, _)| id.as_str())
            .collect::<Vec<_>>(),
        vec!["m3"],
        "m3 reaches the pack through its alias"
    );
    assert_eq!(
        alias[0].1,
        Lifecycle::Working,
        "an alias-only row must carry the tier of the instant too"
    );
    assert_eq!(alias[0].2, "the argosy tannin vault");
}

/// The other half of the same reader: a row that did not exist at the
/// instant must not enter an as-of pack either, even as a one-hop neighbour.
/// (The candidate list has always excluded it; the neighbour expansion now
/// goes through the same as-of reader, so it does too.)
#[test]
fn a_neighbour_created_after_the_instant_is_not_packed_into_an_as_of_pack() {
    let (path, mut store) = open("asof-neighbour-late");
    let t0 = remember(&mut store, "m1", "the catenary davit post minutes").created_at;
    remember(&mut store, "m2", "a late companion note");
    store.link("m1", "m2", LinkRelation::Relates).expect("link");
    // Move m2's write clock past the instant the pack asks about. The store
    // is closed first: this is a clock fixture, not a product path (nothing
    // in the CLI takes `--at`).
    drop(store);
    let as_of = t0 + 10;
    {
        let conn = rusqlite::Connection::open(path.as_path()).expect("raw open");
        conn.pragma_update(None, "key", KEY).expect("key");
        let n = conn
            .execute(
                "UPDATE memories SET created_at = ?1, updated_at = ?1 WHERE id = 'm2'",
                rusqlite::params![as_of + 3_600],
            )
            .expect("shift m2");
        assert_eq!(n, 1, "one row moved");
    }
    let store = Store::open(path.as_path(), KEY).expect("reopen");

    // It is not in the set the pack starts from...
    assert_eq!(
        store
            .list_live_as_of(as_of)
            .unwrap()
            .iter()
            .map(|m| m.id.as_str())
            .collect::<Vec<_>>(),
        vec!["m1"]
    );
    // ... and the neighbour expansion does not smuggle it in.
    assert_eq!(store.live_as_of("m2", as_of).unwrap(), None);
    let pack = recommend::context_with_filter_fused_detail(
        &store,
        "catenary",
        4_000,
        Some(as_of),
        None,
        &[],
        &[],
        false,
        None,
        PackDetail::Tiered,
    )
    .expect("as-of pack");
    assert_eq!(
        pack.pack
            .items
            .iter()
            .map(|i| i.memory.id.as_str())
            .collect::<Vec<_>>(),
        vec!["m1"],
        "a memory written after the instant is not in a pack about it"
    );
    // The live pack still carries it: this is about the instant, not hiding.
    let live = recommend::context_with_filter_fused_detail(
        &store,
        "catenary",
        4_000,
        None,
        None,
        &[],
        &[],
        false,
        None,
        PackDetail::Tiered,
    )
    .expect("live pack");
    assert!(live.pack.items.iter().any(|i| i.memory.id == "m2"));
}

// --- the never-delete property ------------------------------------------

#[test]
fn no_tier_change_deletes_hides_or_tombstones() {
    let (_path, mut store) = open("never-delete");
    remember(&mut store, "keep1", "the halcyon drumlin review");
    let counts = store.row_counts().unwrap();
    let local = store.local_only_change_count().unwrap();

    // Walk a memory through every direction a tier can move: up, decay, up.
    let moves = [
        (Lifecycle::Episodic, LifecycleRule::QuietSession),
        (Lifecycle::LongTerm, LifecycleRule::ReuseEvidence),
        (Lifecycle::Episodic, LifecycleRule::ReuseStale),
    ];
    for (i, (tier, rule)) in moves.iter().enumerate() {
        store
            .set_lifecycle("keep1", *tier, *rule, 1_000 + i as i64)
            .expect("move");
        // Found by search, listed by history, body intact for --detail, and
        // never tombstoned — after *every* move, not only the last.
        let hits = store.search_ranked("halcyon").unwrap();
        assert_eq!(hits.len(), 1, "search after move {i}");
        assert_eq!(hits[0].0.id, "keep1");
        let history = store.history("keep1").unwrap();
        assert_eq!(history.len(), 1);
        assert!(!history[0].tombstone, "tombstone after move {i}");
        assert_eq!(history[0].body, "the halcyon drumlin review");
        assert_eq!(
            store.get("keep1").unwrap().body,
            "the halcyon drumlin review"
        );
        assert_eq!(store.list_live().unwrap().len(), 1);
        let after = store.row_counts().unwrap();
        assert_eq!(
            (after.versions, after.live, after.fts_rows),
            (counts.versions, counts.live, counts.fts_rows)
        );
        assert_eq!(store.local_only_change_count().unwrap(), local);
    }
    // `forget` (tombstone) is the only path that removes a memory from the
    // live set, and a tier move never did it for us.
    store.tombstone("keep1").expect("forget");
    assert!(store.list_live().unwrap().is_empty());
    assert_eq!(store.history("keep1").unwrap().len(), 1, "history keeps it");
}

// --- L3: the tier decides packing detail, never membership ---------------

/// The `--entity` pack as `(id, packed text)` pairs, in pack order.
fn pack_body(
    store: &Store,
    entity: &str,
    detail: PackDetail,
    budget: usize,
) -> Vec<(String, String)> {
    let pack = recommend::context_entity_explained_detail(store, entity, budget, false, detail)
        .expect("entity pack");
    pack.pack
        .items
        .iter()
        .map(|i| (i.memory.id.clone(), i.memory.body.clone()))
        .collect()
}

#[test]
fn packing_detail_follows_the_recorded_tier() {
    let (_path, mut store) = open("packing");
    let body = long_body("atlas");
    // Id order decides pack order on the curated path: e1, l1, w1.
    remember(&mut store, "e1", &body);
    remember(&mut store, "l1", &body);
    remember(&mut store, "w1", &body);
    for id in ["w1", "e1", "l1"] {
        store.alias_add("atlas-pack", id).expect("alias");
    }
    store
        .set_lifecycle("e1", Lifecycle::Episodic, LifecycleRule::QuietSession, 10)
        .expect("episodic");
    store
        .set_lifecycle("l1", Lifecycle::LongTerm, LifecycleRule::ReuseEvidence, 11)
        .expect("long-term");

    // Tiered: every row is still packed (membership is not the tier's
    // business), and the tier picks how much of it travels.
    let tiered = pack_body(&store, "atlas-pack", PackDetail::Tiered, 4_000);
    assert_eq!(
        tiered.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(),
        vec!["e1", "l1", "w1"]
    );
    let summary = recommend::summarize(&body);
    assert!(summary.chars().count() <= recommend::SUMMARY_MAX_CHARS);
    assert_eq!(tiered[0].1, body, "episodic packs its body while it fits");
    assert_eq!(tiered[1].1, summary, "long-term packs its summary");
    assert_eq!(tiered[2].1, body, "working packs its body");

    // `--detail` packs every stored body, tier or not.
    let full = pack_body(&store, "atlas-pack", PackDetail::Full, 4_000);
    assert_eq!(
        full.iter().map(|(_, t)| t.clone()).collect::<Vec<_>>(),
        vec![body.clone(), body.clone(), body.clone()]
    );

    // The pre-packet default packs every summary, tier or not.
    let summaries = pack_body(&store, "atlas-pack", PackDetail::Summary, 4_000);
    assert_eq!(
        summaries.iter().map(|(_, t)| t.clone()).collect::<Vec<_>>(),
        vec![summary.clone(), summary.clone(), summary.clone()]
    );
}

#[test]
fn an_episodic_body_that_does_not_fit_packs_its_summary_instead() {
    let (_path, mut store) = open("budget");
    let body = long_body("harbor");
    remember(&mut store, "e1", &body);
    store.alias_add("harbor-pack", "e1").expect("alias");
    store
        .set_lifecycle("e1", Lifecycle::Episodic, LifecycleRule::QuietSession, 10)
        .expect("episodic");

    // Enough for the body: the body.
    let roomy = pack_body(&store, "harbor-pack", PackDetail::Tiered, 4_000);
    assert_eq!(roomy, vec![("e1".to_string(), body.clone())]);
    // Enough for the summary, not the body: the summary, not a drop.
    let tight = pack_body(
        &store,
        "harbor-pack",
        PackDetail::Tiered,
        recommend::SUMMARY_MAX_CHARS,
    );
    assert_eq!(tight, vec![("e1".to_string(), recommend::summarize(&body))]);
    // Not enough for anything: the curated path abstains exactly as it
    // always did when nothing fits, and the row is still reachable
    // everywhere else (`search`, `history`, `--detail`).
    let err = recommend::context_entity_explained_detail(
        &store,
        "harbor-pack",
        10,
        true,
        PackDetail::Tiered,
    )
    .expect_err("nothing fits");
    assert!(matches!(err, recommend::CtxError::Abstain(_)), "{err:?}");
    assert_eq!(store.search_ranked("harbor").unwrap().len(), 1);
    assert_eq!(store.get("e1").unwrap().body, body);
}

// --- L1: the migration backfills an existing store -----------------------

/// A store in the shape written before this packet: the v7 schema without
/// `memories.lifecycle`, so opening it runs the additive migration.
fn write_pre_lifecycle_store(
    path: &Path,
    rows: &[(&str, &str, i64)],
    served: &[(&str, &str, i64)],
) {
    let conn = rusqlite::Connection::open(path).expect("raw open");
    conn.pragma_update(None, "key", KEY).expect("key");
    conn.execute_batch(
        "CREATE TABLE memories(
             id TEXT NOT NULL, version INTEGER NOT NULL, body TEXT NOT NULL,
             facets TEXT NOT NULL DEFAULT '[]', tags TEXT NOT NULL DEFAULT '[]',
             provenance TEXT, tombstone INTEGER NOT NULL DEFAULT 0,
             valid_from INTEGER, valid_to INTEGER, origin TEXT NOT NULL DEFAULT '',
             fts_rowid INTEGER, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL,
             PRIMARY KEY (id, version));
         CREATE TABLE serve_log(
             body_hash TEXT PRIMARY KEY, memory_id TEXT NOT NULL, packed_at INTEGER NOT NULL);",
    )
    .expect("pre-lifecycle schema");
    for (id, body, created_at) in rows {
        conn.execute(
            "INSERT INTO memories(id, version, body, created_at, updated_at)
             VALUES (?1, 1, ?2, ?3, ?3)",
            rusqlite::params![id, body, created_at],
        )
        .expect("seed row");
    }
    for (id, body, at) in served {
        conn.execute(
            "INSERT INTO serve_log(body_hash, memory_id, packed_at) VALUES (?1, ?2, ?3)",
            rusqlite::params![anamn_core::store::body_hash(body), id, at],
        )
        .expect("seed serve log");
    }
    conn.pragma_update(None, "user_version", 7i64)
        .expect("stamp v7");
    assert_eq!(
        conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        7
    );
}

#[test]
fn an_existing_store_is_backfilled_with_a_derived_tier_for_every_row() {
    let path = common::file("anamn-lifecycle-migrate");
    let now = now_secs();
    let old = now - 40 * DAY;
    let fresh = now - 60;
    write_pre_lifecycle_store(
        path.as_path(),
        &[
            ("a1", "quiet for a month", old),
            ("b1", "reused lately", old),
            ("f1", "written this minute", fresh),
        ],
        &[("b1", "reused lately", now - 2 * DAY)],
    );
    let store = Store::open(path.as_path(), KEY).expect("open and migrate");

    // Every row has a tier, derived from the facts the row already carried.
    assert_eq!(store.get("a1").unwrap().lifecycle, Lifecycle::Episodic);
    assert_eq!(store.get("b1").unwrap().lifecycle, Lifecycle::LongTerm);
    assert_eq!(store.get("f1").unwrap().lifecycle, Lifecycle::Working);

    // The store is usable after the additive migration: no schema bump, and
    // the index repair path still reaches the rows the old binary wrote.
    assert_eq!(
        store.row_counts().unwrap().fts_rows,
        0,
        "fixture is unindexed"
    );
    assert_eq!(store.rebuild_fts().expect("rebuild"), 3);
    assert_eq!(store.search_ranked("reused").unwrap().len(), 1);

    // The backfill is the same rule the pass uses, so opening the migrated
    // store proposes nothing: every row already sits where the facts put it.
    let gauge = store.lifecycle_gauge(now).unwrap();
    assert_eq!((gauge.working, gauge.episodic, gauge.long_term), (1, 1, 1));
    assert!(gauge.moves.is_empty(), "{:?}", gauge.moves);
    drop(store);
    let reopened = Store::open(path.as_path(), KEY).expect("reopen");
    assert_eq!(
        reopened.lifecycle_gauge(now).unwrap(),
        gauge,
        "reopening is a no-op for the tier"
    );
    // The migration is not re-run into a second tier derivation: the column
    // is what the first open derived.
    assert_eq!(reopened.get("a1").unwrap().lifecycle, Lifecycle::Episodic);
}

/// The `--as-of` boundary, pinned as it behaves (packet 4, #280).
///
/// A pre-packet bank has no *recorded transitions*: the migration derives a
/// tier from the facts each row then carried, and there is no timeline to
/// replay because none was ever written. So a tier reported for an instant
/// before the store's first open under this schema is that derivation — the
/// honest best answer — and `docs/cli.md` states exactly that instead of
/// pretending to a replay. `doctor` reports the instant, so the boundary is
/// visible without reading docs. A recorded move from that instant on
/// replays exactly, as the rest of this file shows.
#[test]
fn a_migrated_store_answers_the_derived_tier_before_its_first_open_and_says_so() {
    let path = common::file("anamn-lifecycle-boundary");
    let now = now_secs();
    let written = now - 40 * DAY;
    write_pre_lifecycle_store(path.as_path(), &[("b1", "quiet for a month", written)], &[]);
    let opened_at = now_secs();
    let mut store = Store::open(path.as_path(), KEY).expect("open and migrate");

    // A store that had the column from its first open was never derived: it
    // records tiers, so every instant in it replays.
    let (_fresh_path, fresh) = open("boundary-fresh");
    assert_eq!(fresh.lifecycle_backfilled_at().unwrap(), None);

    // The migration records the instant it derived the tiers.
    let backfilled = store
        .lifecycle_backfilled_at()
        .expect("read the instant")
        .expect("the additive migration derived this store's tiers");
    assert!(
        backfilled >= opened_at && backfilled <= now_secs(),
        "the instant is this open: {backfilled} vs {opened_at}"
    );

    // Nothing to replay for the pre-packet bank...
    assert!(store.lifecycle_history("b1").unwrap().is_empty());
    // ... so an instant before the first open is answered with the derived
    // tier (a month-old row nothing reused is `episodic`), which is the
    // documented boundary rather than a replay.
    assert_eq!(
        store.get_as_of("b1", written + 3_600).unwrap().lifecycle,
        Lifecycle::Episodic,
        "the migration's derivation is the honest answer before the boundary"
    );
    assert_eq!(
        store.history_as_of("b1", written + 3_600).unwrap()[0].lifecycle,
        Lifecycle::Episodic
    );

    // A move recorded after the boundary replays exactly, like every other:
    // before it the boundary answer stands, at and after it the move does.
    let moved_at = now + DAY;
    store
        .set_lifecycle(
            "b1",
            Lifecycle::LongTerm,
            LifecycleRule::ReuseEvidence,
            moved_at,
        )
        .expect("recorded move");
    assert_eq!(
        store.get_as_of("b1", written + 3_600).unwrap().lifecycle,
        Lifecycle::Episodic,
        "the pre-boundary instant is still the derivation"
    );
    assert_eq!(
        store.get_as_of("b1", moved_at - 1).unwrap().lifecycle,
        Lifecycle::Episodic
    );
    assert_eq!(
        store.get_as_of("b1", moved_at + 1).unwrap().lifecycle,
        Lifecycle::LongTerm,
        "a recorded move replays from its instant on"
    );
    // The boundary is reported once and does not move with later opens.
    drop(store);
    let reopened = Store::open(path.as_path(), KEY).expect("reopen");
    assert_eq!(
        reopened.lifecycle_backfilled_at().unwrap(),
        Some(backfilled),
        "the instant is written once, by the open that derived the tiers"
    );
}

#[test]
fn a_tier_outside_the_vocabulary_on_disk_is_refused_not_guessed() {
    let path = common::file("anamn-lifecycle-bogus");
    write_pre_lifecycle_store(path.as_path(), &[("m1", "a fact", now_secs())], &[]);
    // The migration adds the column; then an outside-the-vocabulary value is
    // written behind the store's back, as corruption would be.
    {
        let _store = Store::open(path.as_path(), KEY).expect("migrate");
    }
    {
        let conn = rusqlite::Connection::open(path.as_path()).expect("raw open");
        conn.pragma_update(None, "key", KEY).expect("key");
        conn.execute("UPDATE memories SET lifecycle = 'archived'", [])
            .expect("corrupt tier");
    }
    let store = Store::open(path.as_path(), KEY).expect("open");
    let err = store.get("m1").expect_err("corrupt tier is refused");
    assert!(format!("{err}").contains("unknown lifecycle tier"), "{err}");
}
