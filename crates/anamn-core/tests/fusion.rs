//! Named fusion (issue #261) at the core level, where the test owns the
//! clock: `updated_at` is rewritten through a raw connection, so the recency
//! arm's rank order is fixed and the RRF orders can be pinned exactly.
//!
//! Run: `ANAMN_TEST_KEY=test-key-wp1a cargo test -p anamn-core --test fusion`

use anamn_core::recommend::{self, Fusion, FusionChoice, Weights, context_with_filter_fused};
use anamn_core::store::{NewMemory, RankingOptions, Store, WriteResult, now_secs};
use rusqlite::Connection;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn tmp_path(tag: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!(
        "anamn-fusion-{}-{}-{tag}.db",
        std::process::id(),
        n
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

/// Remember a body under an explicit id. The ids are fixed by the test, so
/// every order that falls back to id order is a pin and not a lottery over
/// ULID randomness.
fn remember(store: &mut Store, id: &str, body: &str) {
    match store
        .remember(NewMemory {
            id: Some(id.to_string()),
            body: body.to_string(),
            ..Default::default()
        })
        .expect("remember")
    {
        WriteResult::Created(_) => {}
        WriteResult::Conflict(_) => panic!("unexpected conflict"),
    }
}

fn choice(mode: Fusion, weights: &[(&str, f64)]) -> FusionChoice {
    let mut w = Weights::default();
    for (name, value) in weights {
        assert!(w.set(name, *value), "unknown weight {name}");
    }
    FusionChoice { mode, weights: w }
}

fn search_ids(store: &Store, query: &str, opts: RankingOptions) -> Vec<String> {
    let page = store
        .search_ranked_preferring_page_with(query, None, 50, 0, opts)
        .expect("page");
    page.hits.into_iter().map(|(m, _)| m.id).collect::<Vec<_>>()
}

fn context_ids(store: &Store, fusion: Option<&FusionChoice>) -> Vec<String> {
    context_with_filter_fused(
        store,
        "quartz kestrel",
        4000,
        None,
        None,
        &[],
        &[],
        false,
        fusion,
    )
    .expect("pack")
    .pack
    .items
    .iter()
    .map(|i| i.memory.id.clone())
    .collect()
}

/// The fixture roles of an id list, so an expectation reads as the ranking
/// it asserts instead of a wall of ids.
fn roles(fx: &Fixture, ids: &[String]) -> Vec<&'static str> {
    ids.iter()
        .map(|id| {
            if *id == fx.best {
                "best"
            } else if *id == fx.alpha {
                "alpha"
            } else if *id == fx.mid {
                "mid"
            } else if *id == fx.long {
                "long"
            } else if *id == fx.zephyr {
                "zephyr"
            } else {
                "unexpected"
            }
        })
        .collect()
}

/// Five rows the query matches, best BM25 first, plus fillers that keep the
/// IDF positive. Ages are assigned so the recency order is the *reverse* of
/// the relevance order: `best` is the oldest, `zephyr` the freshest, so the
/// two arms of a fusion genuinely disagree.
struct Fixture {
    best: String,
    alpha: String,
    mid: String,
    long: String,
    zephyr: String,
}

impl Fixture {
    /// BM25 relevance, best first: the default `search` order, which has no
    /// recency term at all (no `--recency-half-life`).
    fn by_relevance(&self) -> Vec<String> {
        vec![
            self.best.clone(),
            self.alpha.clone(),
            self.mid.clone(),
            self.long.clone(),
            self.zephyr.clone(),
        ]
    }

    /// Id order: the fallback a fusion lands on when every signal ties.
    fn by_id(&self) -> Vec<String> {
        let mut ids = vec![
            self.best.clone(),
            self.alpha.clone(),
            self.mid.clone(),
            self.long.clone(),
            self.zephyr.clone(),
        ];
        ids.sort();
        ids
    }
}

fn seed(tag: &str) -> (PathBuf, String, Store, Fixture) {
    let path = tmp_path(tag);
    let key = "fusion-key";
    let mut store = Store::open(&path, key).expect("open");
    for (i, body) in [
        "basalt filler one",
        "basalt filler two",
        "basalt filler three",
        "basalt filler four",
        "basalt filler five",
        "basalt filler six",
    ]
    .iter()
    .enumerate()
    {
        remember(&mut store, &format!("fx-f{i}"), body);
    }
    // Ids deliberately ordered neither by relevance nor by recency, so an
    // id-ordered fallback cannot be mistaken for either.
    let long = "fx-4";
    let mid = "fx-1";
    let alpha = "fx-5";
    let zephyr = "fx-2";
    let best = "fx-3";
    remember(&mut store, mid, "quartz kestrel alpha alpha");
    remember(&mut store, long, "quartz kestrel alpha alpha alpha");
    remember(&mut store, alpha, "quartz kestrel alpha");
    remember(
        &mut store,
        zephyr,
        "quartz kestrel zephyr zephyr zephyr zephyr",
    );
    remember(&mut store, best, "quartz kestrel");
    // One clock reading for the whole fixture: ages are the only recency the
    // ranking sees, so it is deterministic (P3d's recency test does the same).
    let now = now_secs();
    {
        let conn = raw(&path, key);
        for (id, age_days) in [best, alpha, mid, long, zephyr]
            .iter()
            .zip([400i64, 300, 200, 100, 0])
        {
            conn.execute(
                "UPDATE memories SET updated_at = ?1 WHERE id = ?2",
                rusqlite::params![now - age_days * 86_400, id],
            )
            .expect("backdate");
        }
    }
    let fx = Fixture {
        best: best.to_string(),
        alpha: alpha.to_string(),
        mid: mid.to_string(),
        long: long.to_string(),
        zephyr: zephyr.to_string(),
    };
    (path, key.to_string(), store, fx)
}

/// The default `search` order is pinned, and perturbing the recency weight
/// moves it: the assertion fails if either changes.
#[test]
fn search_default_order_is_pinned_and_a_weight_moves_it() {
    let (path, _key, store, fx) = seed("search-pin");

    let default = search_ids(&store, "quartz kestrel", RankingOptions::default());
    assert_eq!(default, fx.by_relevance(), "default search order moved");

    // Weighted fusion with no weights set and no blend is the default path:
    // the same rows in the same order.
    let weighted_default = search_ids(
        &store,
        "quartz kestrel",
        RankingOptions {
            fusion: Some(choice(Fusion::Weighted, &[])),
            ..Default::default()
        },
    );
    assert_eq!(
        weighted_default, default,
        "weighted defaults must not move it"
    );

    // The recency arm reorders the same query, so the pin above is about the
    // ranking and not about a fixture with one possible order.
    let recency_led = search_ids(
        &store,
        "quartz kestrel",
        RankingOptions {
            recency_half_life_days: Some(30.0),
            fusion: Some(choice(Fusion::Weighted, &[("recency", 4.0)])),
            ..Default::default()
        },
    );
    assert_eq!(
        roles(&fx, &recency_led),
        ["zephyr", "best", "alpha", "long", "mid"],
        "a strong recency weight must lead with the freshest row"
    );
    assert_ne!(recency_led, default, "the search pin must be able to move");

    // Zeroing the weight restores the lexical order, which is the pre-fusion
    // default: the weight is what decides, not the arm being present.
    let no_recency = search_ids(
        &store,
        "quartz kestrel",
        RankingOptions {
            recency_half_life_days: Some(30.0),
            fusion: Some(choice(Fusion::Weighted, &[("recency", 0.0)])),
            ..Default::default()
        },
    );
    assert_eq!(no_recency, default);

    // A larger lexical weight moves the order the other way, which pins the
    // weight on the other signal too.
    let lexical_led = search_ids(
        &store,
        "quartz kestrel",
        RankingOptions {
            recency_half_life_days: Some(30.0),
            fusion: Some(choice(Fusion::Weighted, &[("bm25", 40.0)])),
            ..Default::default()
        },
    );
    assert_eq!(roles(&fx, &lexical_led)[0], "best");

    cleanup(&path);
}

/// RRF ranks the arms separately, so its order is neither arm's own order,
/// and it is pinned exactly.
#[test]
fn rrf_search_order_is_pinned() {
    let (path, _key, store, fx) = seed("search-rrf");

    let opts = || RankingOptions {
        recency_half_life_days: Some(30.0),
        fusion: Some(choice(Fusion::Rrf, &[])),
        ..Default::default()
    };
    let first = search_ids(&store, "quartz kestrel", opts());
    let second = search_ids(&store, "quartz kestrel", opts());
    assert_eq!(first, second, "rrf must be deterministic");
    assert_eq!(
        roles(&fx, &first),
        ["zephyr", "best", "long", "alpha", "mid"],
        "rrf search order moved"
    );
    assert_ne!(
        roles(&fx, &first),
        ["best", "alpha", "mid", "long", "zephyr"],
        "rrf must not silently be the lexical order"
    );

    // Dropping the recency arm leaves the lexical arm alone, which preserves
    // the lexical order: still deterministic, a different fusion.
    let lexical_only = search_ids(
        &store,
        "quartz kestrel",
        RankingOptions {
            recency_half_life_days: Some(30.0),
            fusion: Some(choice(Fusion::Rrf, &[("recency", 0.0)])),
            ..Default::default()
        },
    );
    assert_eq!(lexical_only, fx.by_relevance());

    // The weights move an RRF order too: the same arms, reweighted, follow
    // the arm the weight favours.
    let recency_led = search_ids(
        &store,
        "quartz kestrel",
        RankingOptions {
            recency_half_life_days: Some(30.0),
            fusion: Some(choice(Fusion::Rrf, &[("recency", 1e6)])),
            ..Default::default()
        },
    );
    assert_eq!(
        roles(&fx, &recency_led),
        ["zephyr", "long", "mid", "alpha", "best"],
        "a recency-dominant rrf must follow the recency arm"
    );

    cleanup(&path);
}

/// The default `context` order is pinned, and a weight moves it.
#[test]
fn context_default_order_is_pinned_and_a_weight_moves_it() {
    let (path, _key, store, fx) = seed("context-pin");

    let default = context_ids(&store, None);
    assert_eq!(
        roles(&fx, &default),
        ["zephyr", "best", "alpha", "long", "mid"],
        "default context order moved"
    );
    let weighted_default = context_ids(&store, Some(&choice(Fusion::Weighted, &[])));
    assert_eq!(
        weighted_default, default,
        "weighted defaults must not move it"
    );

    // The recency weight decides: four times the base and the fresh row's
    // lead widens, and the row behind it changes.
    let recency_led = context_ids(&store, Some(&choice(Fusion::Weighted, &[("recency", 4.0)])));
    assert_eq!(
        roles(&fx, &recency_led),
        ["zephyr", "long", "best", "alpha", "mid"]
    );
    assert_ne!(recency_led, default, "the context pin must be able to move");

    // Decay off and lexical off: what is left is the constant signals, which
    // tie, so the pack falls back to id order.
    let signals_only = context_ids(
        &store,
        Some(&choice(
            Fusion::Weighted,
            &[("bm25", 0.0), ("recency", 0.0)],
        )),
    );
    assert_eq!(signals_only, fx.by_id(), "a tie falls back to id order");
    assert_ne!(signals_only, default);

    cleanup(&path);
}

/// The RRF `context` order is pinned too: opting into a different fusion is
/// deterministic and documented, not a coin flip.
#[test]
fn rrf_context_order_is_pinned() {
    let (path, _key, store, fx) = seed("context-rrf");

    let rrf = choice(Fusion::Rrf, &[]);
    let first = context_ids(&store, Some(&rrf));
    assert_eq!(
        first,
        context_ids(&store, Some(&rrf)),
        "rrf must be deterministic"
    );
    // Every signal but `bm25` and `recency` is constant in this fixture (no
    // links, no entities, no feedback, no tier penalty, one facet each), and
    // a signal that cannot discriminate carries no ranking information: it
    // contributes nothing, so the fusion is exactly these two arms. Pinned:
    // a change to the fusion moves it.
    assert_eq!(
        roles(&fx, &first),
        ["zephyr", "best", "long", "alpha", "mid"],
        "rrf context order moved"
    );
    assert_ne!(
        roles(&fx, &first),
        ["zephyr", "best", "alpha", "long", "mid"],
        "rrf must not silently be the weighted order"
    );
    assert_ne!(
        roles(&fx, &first),
        ["best", "alpha", "mid", "long", "zephyr"],
        "rrf must not silently be the lexical order"
    );
    assert_ne!(
        roles(&fx, &first),
        ["zephyr", "long", "mid", "alpha", "best"],
        "rrf must not silently be the recency order"
    );

    // The terms say which arms fused: the two that vary, and only those.
    let explained = context_with_filter_fused(
        &store,
        "quartz kestrel",
        4000,
        None,
        None,
        &[],
        &[],
        true,
        Some(&rrf),
    )
    .expect("pack");
    let names: Vec<&str> = explained.explain[0]
        .terms
        .as_deref()
        .expect("terms")
        .iter()
        .map(|t| t.name)
        .collect();
    assert_eq!(names, ["relevance", "recency"], "only varying signals fuse");

    // Weighting one arm far above the others makes the fusion follow it, in
    // both directions: RRF is a weighted rank sum, not a fixed interleave.
    let lexical_led = context_ids(&store, Some(&choice(Fusion::Rrf, &[("bm25", 1e6)])));
    assert_eq!(
        lexical_led,
        fx.by_relevance(),
        "an overwhelming lexical weight must follow the lexical arm"
    );
    let recency_led = context_ids(&store, Some(&choice(Fusion::Rrf, &[("recency", 1e6)])));
    assert_eq!(
        roles(&fx, &recency_led),
        ["zephyr", "long", "mid", "alpha", "best"],
        "an overwhelming recency weight must follow the recency arm"
    );

    cleanup(&path);
}

/// The mode and the weights in force reach `--explain` unchanged, and the
/// default run reports none.
#[test]
fn explain_reports_the_mode_and_the_weights() {
    let (path, _key, store, _fx) = seed("explain");

    let fusion = choice(Fusion::Rrf, &[("recency", 0.25)]);
    let explained = context_with_filter_fused(
        &store,
        "quartz kestrel",
        4000,
        None,
        None,
        &[],
        &[],
        true,
        Some(&fusion),
    )
    .expect("pack");
    let report = explained.explain[0].fusion.as_ref().expect("fusion report");
    assert_eq!(report.mode, "rrf");
    assert_eq!(report.weights.len(), recommend::WEIGHT_ORDER.len());
    assert_eq!(report.weights[0].name, "bm25");
    assert_eq!(report.weights[1].value, 0.25);

    let plain = context_with_filter_fused(
        &store,
        "quartz kestrel",
        4000,
        None,
        None,
        &[],
        &[],
        true,
        None,
    )
    .expect("pack");
    assert!(
        plain.explain.iter().all(|e| e.fusion.is_none()),
        "the default must not report a fusion it was not asked about"
    );

    cleanup(&path);
}
