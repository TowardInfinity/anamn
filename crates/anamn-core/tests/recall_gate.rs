//! #431: automatic recall's relevance gate, over a fixture store.
//!
//! The fixture mirrors what broke on real stores: a project name most rows
//! carry, notes full of saved GitHub links, a captured prompt made of task
//! filler, and generic words ("bug", "code", "level") scattered one per row.
//! `context` packs junk for vague and URL-heavy prompts there; `recall` must
//! abstain on them and still pack the topical row for short and long
//! on-topic prompts.
//!
//! Run: `ANAMN_TEST_KEY=test-key-wp1a cargo test -p anamn-core --test recall_gate`

mod common;

use std::collections::HashSet;

use anamn_core::recall::{DF_MIN_ROWS, MAX_LOOKUPS, prompt_terms, recall};
use anamn_core::recommend::{CtxError, Pack, context};
use anamn_core::store::{LinkRelation, NewMemory, RECALL_SERVED_TTL_SECS, Store, WriteResult};

const TOPICAL: &[(&str, &str)] = &[
    (
        "t_cargo",
        "Moving CARGO_TARGET_DIR to the data disk leaves stale test binaries; \
         run cargo clean after moving the target directory.",
    ),
    (
        "t_sync",
        "The lumen sync worker deploys with wrangler on Cloudflare; roll back \
         with wrangler rollback to the previous version.",
    ),
    (
        "t_qwen",
        "Background LLM jobs use qwen3 8b locally; the 27b model is too heavy \
         for helper tasks.",
    ),
    (
        "t_wrapper",
        "On the a1 box the hermes hook runs through a wrapper script that \
         reads db.key; a stale cargo binary in ~/.cargo/bin shadows the new \
         build because PATH lists it first.",
    ),
    (
        "t_tie_a",
        "Grafana dashboard panels read the prometheus scrape interval.",
    ),
    (
        "t_tie_b",
        "Grafana dashboard alerts read the prometheus scrape interval.",
    ),
    (
        "t_printer",
        "The office printer toner is in the second drawer.",
    ),
    (
        "t_capture",
        "yes i prefer cli over mcp, check all open issues and make a plan \
         which to pick, very important for all of them",
    ),
];

/// Filler rows: a project name in most of them, saved links in many, and
/// the generic words a vague prompt carries — at most one per row, as in a
/// real store.
const FILLER: &[&str] = &[
    "lumen release notes live at https://github.com/towardinfinity/lumen/releases and list every bug fixed.",
    "lumen issue triage: https://github.com/towardinfinity/lumen/issues is checked every monday.",
    "lumen code review happens on https://github.com/towardinfinity/lumen/pulls before merge.",
    "lumen log level defaults to info; debug is opt in.",
    "lumen plan for the quarter: all docs move to the new site.",
    "lumen keeps its changelog in keep-a-changelog format.",
    "lumen CI runs on the self-hosted runner.",
    "lumen config lives under the xdg config home.",
    "lumen stores attachments next to the database.",
    "lumen telemetry is off by default.",
    "lumen uses semantic versioning for tags.",
    "lumen docs are built with mdbook.",
    "lumen supports linux and macos only.",
    "lumen has a weekly dependency drift report.",
    "The garden hose is stored behind the shed door.",
    "Tea tastes best brewed at eighty degrees for three minutes.",
    "The bicycle tyre pressure should sit near sixty psi.",
    "Library books are due back on the fifteenth.",
    "The dentist appointment moved to thursday afternoon.",
    "Passport renewal needs two photos and the old passport.",
    "The car insurance renews every april.",
    "Bread dough rises faster near the oven.",
    "The piano tuner visits twice a year.",
    "Houseplants get watered on sundays.",
    "The router admin page is on the default gateway address.",
    "Winter coats are in the hallway cupboard.",
    "The neighbour's cat is called biscuit.",
    "Recycling goes out on wednesday night.",
];

fn build() -> (common::TempPath, Store) {
    let path = common::file("anamn-recall-gate");
    let mut store = Store::open(&path, "recall-gate-key").expect("open store");
    let rows = TOPICAL
        .iter()
        .map(|(id, body)| (id.to_string(), *body))
        .chain(
            FILLER
                .iter()
                .enumerate()
                .map(|(i, body)| (format!("f{i:02}"), *body)),
        );
    for (id, body) in rows {
        match store
            .remember(NewMemory {
                id: Some(id.clone()),
                body: body.to_string(),
                ..Default::default()
            })
            .expect("remember")
        {
            WriteResult::Created(_) => {}
            WriteResult::Conflict(_) => panic!("fixture id collision: {id}"),
        }
    }
    store
        .link("t_sync", "t_printer", LinkRelation::Relates)
        .expect("link");
    (path, store)
}

fn ids(pack: &Pack) -> Vec<&str> {
    pack.items.iter().map(|i| i.memory.id.as_str()).collect()
}

fn none() -> HashSet<String> {
    HashSet::new()
}

const VAGUE: &[&str] = &[
    "how to fix it some bug in code level i feel",
    "check https://github.com/towardinfinity/lumen/issues/431 major bug we need to plan \
     and find best solution, facing this very frequently in all machines",
    "yes post",
    "ok continue",
    "what next",
    "please check all of this and make a plan, very important",
];

#[test]
fn fixture_is_big_enough_for_the_share_filter() {
    let (_path, store) = build();
    let (rows, _) = store.term_postings(&[]).expect("postings");
    assert!(rows >= DF_MIN_ROWS, "{rows} rows");
}

#[test]
fn context_packs_junk_that_recall_refuses() {
    let (_path, store) = build();
    // The bug: the ungated ranking packs these. At least the two prompts
    // #431 was filed on must pack under `context`, or this fixture no longer
    // reproduces it.
    for prompt in &VAGUE[..2] {
        let pack = context(&store, prompt, 1200).expect("context packs junk here");
        assert!(!pack.items.is_empty(), "{prompt}");
    }
    for prompt in VAGUE {
        match recall(&store, prompt, 1200, None, &none()) {
            Err(CtxError::Abstain(_)) => {}
            Ok(pack) => panic!("{prompt:?} injected {:?}", ids(&pack)),
            Err(e) => panic!("{prompt:?}: {e}"),
        }
    }
}

#[test]
fn short_topical_prompts_pack_their_row_first() {
    let (_path, store) = build();
    for (prompt, want) in [
        ("cargo target directory disk", "t_cargo"),
        ("how do we roll back the sync worker deploy", "t_sync"),
        (
            "which local LLM for background tasks, qwen3 is too heavy",
            "t_qwen",
        ),
    ] {
        let pack = recall(&store, prompt, 1200, None, &none())
            .unwrap_or_else(|e| panic!("{prompt:?}: {e}"));
        assert_eq!(ids(&pack).first(), Some(&want), "{prompt:?}");
    }
}

#[test]
fn a_long_topical_prompt_still_recalls() {
    let (_path, store) = build();
    let prompt = "I'm on the a1 box working on the hermes hook again; the wrapper reads \
                  db.key fine but a stale cargo binary keeps getting picked up instead of \
                  the new build, can you look at why PATH order is wrong and what we did \
                  last time";
    let pack = recall(&store, prompt, 1200, None, &none()).expect("long prompt recalls");
    assert_eq!(ids(&pack).first(), Some(&"t_wrapper"), "{:?}", ids(&pack));
}

#[test]
fn a_long_prompt_that_dilutes_coverage_recalls_on_shared_words() {
    let (_path, store) = build();
    // Many informative words the store holds elsewhere, and three the
    // wrapper row holds (hermes, wrapper, stale): its share of the prompt's
    // mass is under the coverage floor, so only the count of shared words
    // lets it through.
    let prompt = "while the runner rebuilds the mdbook docs, the changelog, the \
                  telemetry attachments and the weekly dependency drift report, the \
                  hermes wrapper looks stale";
    let pack = recall(&store, prompt, 4000, None, &none()).expect("long prompt recalls");
    assert!(ids(&pack).contains(&"t_wrapper"), "{:?}", ids(&pack));
}

#[test]
fn a_tie_between_strong_rows_is_not_weakness() {
    let (_path, store) = build();
    let prompt = "grafana prometheus scrape interval";
    // `context` abstains on the near-identical pair...
    assert!(matches!(
        context(&store, prompt, 1200),
        Err(CtxError::Abstain(_))
    ));
    // ...the gate judges each row on its own and packs both.
    let pack = recall(&store, prompt, 1200, None, &none()).expect("tie packs");
    let got: HashSet<&str> = ids(&pack).into_iter().collect();
    assert_eq!(got, HashSet::from(["t_tie_a", "t_tie_b"]));
}

#[test]
fn neighbours_the_prompt_never_matched_stay_out() {
    let (_path, store) = build();
    let prompt = "how do we roll back the sync worker deploy";
    let pack = context(&store, prompt, 4000).expect("context packs");
    assert!(
        ids(&pack).contains(&"t_printer"),
        "context fills with the linked row: {:?}",
        ids(&pack)
    );
    let pack = recall(&store, prompt, 4000, None, &none()).expect("recall packs");
    assert!(!ids(&pack).contains(&"t_printer"), "{:?}", ids(&pack));
}

#[test]
fn a_common_project_name_is_not_signal() {
    let (_path, store) = build();
    // "lumen" is in more than a fifth of the rows: alone it is too few
    // informative terms, and beside topical words it does not count.
    assert!(matches!(
        recall(&store, "lumen lumen", 1200, None, &none()),
        Err(CtxError::Abstain(_))
    ));
    assert!(matches!(
        recall(&store, "lumen docs", 1200, None, &none()),
        Err(CtxError::Abstain(_))
    ));
    let pack = recall(&store, "lumen sync worker", 1200, None, &none()).expect("packs");
    assert_eq!(ids(&pack), vec!["t_sync"]);
}

#[test]
fn the_skip_set_leaves_room_for_the_next_row() {
    let (_path, store) = build();
    let prompt = "grafana prometheus scrape interval";
    let skip = HashSet::from(["t_tie_a".to_string()]);
    let pack = recall(&store, prompt, 1200, None, &skip).expect("packs");
    assert_eq!(ids(&pack), vec!["t_tie_b"]);
    let skip = HashSet::from(["t_tie_a".to_string(), "t_tie_b".to_string()]);
    assert!(matches!(
        recall(&store, prompt, 1200, None, &skip),
        Err(CtxError::Abstain(_))
    ));
}

#[test]
fn the_budget_is_never_exceeded() {
    let (_path, store) = build();
    let prompt = "grafana prometheus scrape interval";
    let one = TOPICAL
        .iter()
        .find(|(id, _)| *id == "t_tie_a")
        .map(|(_, b)| b.chars().count())
        .expect("row");
    let pack = recall(&store, prompt, one + 5, None, &none()).expect("one fits");
    assert_eq!(pack.items.len(), 1);
    assert!(pack.used_chars <= one + 5);
    assert!(matches!(
        recall(&store, prompt, 10, None, &none()),
        Err(CtxError::Abstain(_))
    ));
}

#[test]
fn prompt_terms_are_what_the_gate_sees() {
    assert_eq!(
        prompt_terms(VAGUE[1]),
        vec![
            "major",
            "bug",
            "solution",
            "facing",
            "frequently",
            "machines"
        ]
    );
}

#[test]
fn a_pasted_log_is_looked_up_on_its_first_terms_only() {
    let log: String = (0..10_000).map(|i| format!("token{i} ")).collect();
    let terms = prompt_terms(&log);
    assert_eq!(terms.len(), MAX_LOOKUPS);
    assert_eq!(terms.first().map(String::as_str), Some("token0"));
}

#[test]
fn served_marks_expire_after_the_ttl() {
    let (_path, mut store) = build();
    let ids = vec!["t_sync".to_string()];
    let t0 = 1_000_000;
    store.mark_recall_served("s", &ids, t0).expect("mark");
    assert!(
        store
            .recall_served("s", t0)
            .expect("read")
            .contains("t_sync")
    );
    assert!(store.recall_served("other", t0).expect("read").is_empty());
    let later = t0 + RECALL_SERVED_TTL_SECS;
    assert!(
        store.recall_served("s", later).expect("read").is_empty(),
        "a day later the session may see it again"
    );
    // The next mark prunes the stale one rather than keeping it.
    store
        .mark_recall_served("s", &["t_qwen".to_string()], later)
        .expect("mark");
    assert_eq!(
        store.recall_served("s", later - 1).expect("read"),
        HashSet::new(),
        "the stale mark is gone, and the new one is not yet served at an earlier clock"
    );
    store.clear_recall_served("s").expect("clear");
    assert!(store.recall_served("s", later).expect("read").is_empty());
}
