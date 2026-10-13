//! `--explain` (issue #258): per hit, which retrieval arms produced it and
//! which score terms moved it — without changing the ranking.
//!
//! Run: `ANAMN_TEST_KEY=test-key-wp1a ANAMN_TEST_KEYSTORE=off cargo test -p anamn --test explain`

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// The closed name sets the contract allows (issue #258).
const ARMS: [&str; 3] = ["bm25", "sketch", "semantic"];
const TERMS: [&str; 10] = [
    "relevance",
    "recency",
    "facet",
    "link",
    "entity",
    "harness",
    "feedback",
    "penalty-imported",
    "penalty-foreign",
    "validity",
];
const NOTES: [&str; 6] = [
    "trust-partition",
    "harness-preference",
    "facet-filter",
    "tag-filter",
    "sketch-arm",
    "semantic-arm",
];

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_anamn"))
}

/// A store path no earlier run can have left anything behind at.
///
/// A pid is unique among *live* processes, not over time: the process counter
/// wraps, so the suite can be handed a pid it used hours ago — and the temp
/// dir still holds that run's store under these exact names. `seed` would then
/// append a second copy of the fixture to the old store (doubling every hit
/// count, and making `context` abstain on the now-tied top two), and a store
/// written by a newer binary is refused outright. Clear the name's residues —
/// the store, SQLite's WAL sidecars, and the config dir `run` points
/// `XDG_CONFIG_HOME` at — so the name starts fresh.
fn tmp_db() -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let db = std::env::temp_dir().join(format!("anamn-explain-{}-{}.db", std::process::id(), n));
    let _ = std::fs::remove_file(&db);
    let _ = std::fs::remove_file(format!("{}-wal", db.display()));
    let _ = std::fs::remove_file(format!("{}-shm", db.display()));
    let cfg = db.with_extension("cfg");
    let _ = std::fs::remove_file(&cfg);
    let _ = std::fs::remove_dir_all(&cfg);
    db
}

/// Modelled on `cli.rs::run`: same env isolation, so a shell-exported
/// `ANAMN_HARNESS`/`ANAMN_SESSION` cannot change tiers or notes.
fn run(db: &std::path::Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(bin())
        .args(args)
        .env("ANAMN_DB", db)
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env("ANAMN_TEST_KEY", "wp-explain-key")
        .env("ANAMN_TEST_KEYSTORE", "off")
        .env_remove("ANAMN_KEY")
        .env_remove("ANAMN_HARNESS")
        .env_remove("ANAMN_SESSION")
        .env_remove("ANAMN_MAILBOX_TOKEN")
        .env_remove("ANAMN_MAILBOX_KEY")
        .output()
        .expect("run anamn");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

fn ok(db: &std::path::Path, args: &[&str]) -> String {
    let (code, out, err) = run(db, args);
    assert_eq!(code, 0, "{args:?} must exit 0 (stderr: {err})");
    out
}

fn envelope(stdout: &str) -> serde_json::Value {
    serde_json::from_str(stdout).expect("stdout must be the JSON envelope")
}

/// Five rows the queries match: four twins (one matched term each, same
/// length → the same BM25) plus one anchor that matches both query terms.
/// The anchor gives the relevance gap `context` needs to avoid abstaining,
/// and is long enough never to fit a 20-character budget.
const MATCHED: [&str; 5] = [
    "quartz kestrel one",
    "quartz kestrel two",
    "quartz kestrel three",
    "zephyr kestrel four",
    "quartz quartz quartz quartz quartz quartz zephyr",
];

/// Rows no query matches. They keep each query term's document frequency
/// below half the corpus: FTS5's IDF goes negative once a term appears in
/// most rows, and its `bm25` rank then points the other way — a fixture
/// quirk, not something `--explain` should paper over.
const FILLERS: [&str; 6] = [
    "basalt filler one",
    "basalt filler two",
    "basalt filler three",
    "basalt filler four",
    "basalt filler five",
    "basalt filler six",
];

/// Rows the `kestrel` search matches.
const KESTREL_HITS: usize = 4;

fn seed(db: &std::path::Path) {
    for body in MATCHED.iter().chain(FILLERS.iter()) {
        remember(db, &[], body);
    }
}

/// Rows no query matches, to keep the IDF sane in single-term corpora.
fn seed_fillers(db: &std::path::Path) {
    for body in FILLERS {
        remember(db, &[], body);
    }
}

/// `remember --text`, returning the new id. `extra` carries flags such as
/// `--harness H` / `--tag T`.
fn remember(db: &std::path::Path, extra: &[&str], text: &str) -> String {
    let mut args = vec!["remember", "--json", "--text", text];
    args.extend_from_slice(extra);
    let env = envelope(&ok(db, &args));
    env["data"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("remember must return an id: {env}"))
        .to_string()
}

/// The ids of a `search --json` page, in order.
fn hit_ids(env: &serde_json::Value) -> Vec<String> {
    env["data"]
        .as_array()
        .expect("data array")
        .iter()
        .map(|m| m["id"].as_str().expect("id").to_string())
        .collect()
}

/// The `notes` of every `explain` entry, flattened.
fn all_notes(env: &serde_json::Value) -> Vec<String> {
    env["explain"]
        .as_array()
        .expect("explain array")
        .iter()
        .flat_map(|e| {
            e["notes"]
                .as_array()
                .expect("notes array")
                .iter()
                .map(|n| n.as_str().expect("note").to_string())
        })
        .collect()
}

/// Creation stamp of the seeded rows, so `--as-of` packs a frozen view:
/// the live path carries a recency term that depends on wall-clock now.
fn created_at(db: &std::path::Path) -> i64 {
    let env = envelope(&ok(db, &["search", "--json", "*"]));
    env["data"]
        .as_array()
        .expect("data array")
        .iter()
        .map(|m| m["created_at"].as_i64().expect("created_at"))
        .max()
        .expect("seeded rows")
}

fn canonical_index(order: &[&str], name: &str, what: &str) -> i64 {
    order
        .iter()
        .position(|o| *o == name)
        .unwrap_or_else(|| panic!("{what} name {name:?} is outside the closed set")) as i64
}

/// One JSON entry: closed-set names, non-zero values, canonical order and
/// `total == Σ terms` (the contract's asserted identity).
fn check_entry(entry: &serde_json::Value) -> f64 {
    assert!(
        entry["id"].as_str().is_some_and(|s| !s.is_empty()),
        "entry needs an id: {entry}"
    );
    let arms = entry["arms"].as_array().expect("arms array");
    let mut last = -1i64;
    for arm in arms {
        let name = arm["name"].as_str().expect("arm name");
        let idx = canonical_index(&ARMS, name, "arm");
        assert!(idx > last, "arms out of canonical order: {arms:?}");
        last = idx;
        // An arm is reported even at a zero contribution when it is the arm
        // that retrieved the row (an exact sketch match); see the docs.
        arm["value"].as_f64().expect("arm value");
    }
    let terms = entry["terms"].as_array().expect("terms array");
    let mut sum = 0.0;
    let mut last = -1i64;
    for term in terms {
        let name = term["name"].as_str().expect("term name");
        let idx = canonical_index(&TERMS, name, "term");
        assert!(idx > last, "terms out of canonical order: {terms:?}");
        last = idx;
        let value = term["value"].as_f64().expect("term value");
        assert!(value != 0.0, "zero term must be omitted: {term}");
        sum += value;
    }
    let total = entry["total"].as_f64().expect("total");
    assert!(
        (total - sum).abs() <= 1e-9,
        "total {total} must equal the sum of terms {sum}"
    );
    let notes = entry["notes"].as_array().expect("notes array");
    let mut last = -1i64;
    for note in notes {
        let name = note.as_str().expect("note name");
        let idx = canonical_index(&NOTES, name, "note");
        assert!(idx > last, "notes out of canonical order: {notes:?}");
        last = idx;
    }
    total
}

/// The parts of one JSON `explain` entry the human line must mirror:
/// note names and `(arm name, value)` pairs.
type EntryParts = (Vec<String>, Vec<(String, f64)>);

/// One human `explain:` line: `  explain: total=0.94 arms=bm25:0.83
/// terms=relevance:0.83,recency:0.11 notes=trust-partition`, values at two
/// decimals, comma-separated `name:value` in the fixed order.
fn check_human_line(line: &str, want_notes: &[String], want_arms: &[(String, f64)]) {
    let rest = line
        .strip_prefix("  explain: ")
        .unwrap_or_else(|| panic!("line must start with `  explain: `: {line:?}"));
    let mut fields = rest.split(' ');
    // The human line prints two decimals, and four for a magnitude below
    // `0.1` when a named fusion is in play (RRF's contributions are ~1/60):
    // accepting both here keeps a future fusion case from silently failing.
    let printed = |raw: &str, what: &str| -> f64 {
        let value: f64 = raw
            .parse()
            .unwrap_or_else(|_| panic!("{what} value: {raw:?}"));
        assert!(
            raw == format!("{value:.2}") || raw == format!("{value:.4}"),
            "{what} must print 2 or 4 decimals: {raw:?}"
        );
        value
    };
    let total_raw = fields
        .next()
        .and_then(|f| f.strip_prefix("total="))
        .unwrap_or_else(|| panic!("missing total= in {line:?}"));
    printed(total_raw, "total");

    let pairs = |field: Option<&str>, prefix: &str| -> Vec<(String, f64)> {
        let raw = field
            .and_then(|f| f.strip_prefix(prefix))
            .unwrap_or_else(|| panic!("missing {prefix} in {line:?}"));
        if raw.is_empty() {
            return Vec::new();
        }
        raw.split(',')
            .map(|pair| {
                let (name, value) = pair
                    .split_once(':')
                    .unwrap_or_else(|| panic!("{pair:?} is not name:value"));
                (name.to_string(), printed(value, name))
            })
            .collect()
    };
    let arms = pairs(fields.next(), "arms=");
    let terms = pairs(fields.next(), "terms=");
    let notes_raw = fields
        .next()
        .and_then(|f| f.strip_prefix("notes="))
        .unwrap_or_else(|| panic!("missing notes= in {line:?}"));
    assert!(fields.next().is_none(), "trailing fields in {line:?}");

    let mut last = -1i64;
    for (name, _) in &arms {
        let idx = canonical_index(&ARMS, name, "arm");
        assert!(idx > last, "human arms out of order: {line:?}");
        last = idx;
    }
    let mut last = -1i64;
    let mut sum = 0.0;
    for (name, value) in &terms {
        let idx = canonical_index(&TERMS, name, "term");
        assert!(idx > last, "human terms out of order: {line:?}");
        last = idx;
        sum += value;
    }
    assert!(
        (printed(total_raw, "total") - sum).abs() < 0.011,
        "human total must round to the sum of the printed terms: {line:?}"
    );
    let mut last = -1i64;
    for name in notes_raw.split(',').filter(|n| !n.is_empty()) {
        let idx = canonical_index(&NOTES, name, "note");
        assert!(idx > last, "human notes out of order: {line:?}");
        last = idx;
    }
    // The human line must carry the same notes and arms the JSON does,
    // both in the fixed order.
    let human_notes: Vec<String> = notes_raw
        .split(',')
        .filter(|n| !n.is_empty())
        .map(str::to_string)
        .collect();
    let mut expected = want_notes.to_vec();
    expected.sort_by_key(|n| canonical_index(&NOTES, n, "note"));
    assert_eq!(
        human_notes, expected,
        "human notes must match JSON: {line:?}"
    );
    let mut want: Vec<&(String, f64)> = want_arms.iter().collect();
    want.sort_by_key(|(n, _)| canonical_index(&ARMS, n, "arm"));
    let got_arms: Vec<String> = arms.iter().map(|(n, _)| n.clone()).collect();
    let want_names: Vec<String> = want.iter().map(|(n, _)| n.clone()).collect();
    assert_eq!(got_arms, want_names, "human arms must match JSON: {line:?}");
}

#[test]
fn search_explain_has_one_entry_per_hit() {
    let db = tmp_db();
    seed(&db);
    let env = envelope(&ok(&db, &["search", "--json", "--explain", "kestrel"]));

    let hits = env["data"].as_array().expect("data array");
    assert_eq!(hits.len(), KESTREL_HITS, "every kestrel row matches");
    let explain = env["explain"].as_array().expect("top-level explain array");
    assert_eq!(explain.len(), hits.len(), "one entry per hit");

    for (hit, entry) in hits.iter().zip(explain) {
        assert_eq!(entry["id"], hit["id"], "explain parallels data in order");
        let total = check_entry(entry);
        // These rows are lexical hits: the bm25 arm and its relevance term
        // must be there and must be the ordering score.
        assert_eq!(entry["arms"][0]["name"], "bm25");
        assert_eq!(entry["terms"][0]["name"], "relevance");
        assert_eq!(entry["arms"][0]["value"], entry["terms"][0]["value"]);
        assert!(total > 0.0, "a lexical hit has a positive score: {entry}");
        // `packed`/`reason` are context-only.
        assert!(entry.get("packed").is_none(), "search omits packed");
        assert!(entry.get("reason").is_none(), "search omits reason");
    }
}

#[test]
fn context_explain_entity_entries_line_up_with_items() {
    let db = tmp_db();
    // A curated set in id order: a row too long for the budget first, then
    // one that fits. The skipped row must be reported *after* the packed
    // prefix, never in the slot belonging to a packed row.
    let long = "entity probe ".repeat(12);
    let long_id = remember(&db, &[], &long);
    let short = "entity probe short";
    let short_id = remember(&db, &[], short);
    for id in [&long_id, &short_id] {
        let (code, out, err) = run(&db, &["entity", "proj", id]);
        assert_eq!(code, 0, "entity {id} failed: {out}{err}");
    }

    let env = envelope(&ok(
        &db,
        &[
            "context",
            "--json",
            "--explain",
            "--budget",
            "100",
            "--entity",
            "proj",
        ],
    ));
    let items = env["data"]["items"].as_array().expect("pack items");
    assert_eq!(items.len(), 1, "only the short row fits 100 chars");
    let explain = env["explain"].as_array().expect("explain array");
    assert_eq!(
        explain.len(),
        items.len() + 1,
        "the long row is reported as over-budget: {explain:?}"
    );
    for (i, item) in items.iter().enumerate() {
        assert_eq!(
            explain[i]["id"], item["id"],
            "explain[i] must describe items[i]: {explain:?}"
        );
        assert_eq!(explain[i]["packed"], true);
    }
    for entry in &explain[items.len()..] {
        assert_eq!(entry["packed"], false, "packed entries lead: {entry}");
        assert_eq!(entry["reason"], "over-budget");
    }
    assert_eq!(explain[items.len()]["id"], serde_json::json!(long_id));
}

#[test]
fn context_explain_does_not_credit_the_lexical_arm_for_an_alias_only_row() {
    let db = tmp_db();
    seed(&db);
    // A row the query never matched lexically, wired to the query only by
    // an explicit alias: the lexical arm did not produce it, so it must not
    // be credited for it.
    let id = remember(&db, &[], "basalt filler seven");
    let (code, out, err) = run(&db, &["entity", "widget", &id]);
    assert_eq!(code, 0, "entity failed: {out}{err}");
    let env = envelope(&ok(
        &db,
        &[
            "context",
            "--json",
            "--explain",
            "--budget",
            "4000",
            "widget",
        ],
    ));
    let entries = env["explain"].as_array().expect("explain array");
    assert_eq!(entries.len(), 1, "the aliased row is the only candidate");
    let entry = &entries[0];
    assert_eq!(entry["id"], serde_json::json!(id));
    assert!(
        entry["arms"].as_array().expect("arms array").is_empty(),
        "no arm retrieved an alias-only row: {entry}"
    );
    let names: Vec<&str> = entry["terms"]
        .as_array()
        .expect("terms array")
        .iter()
        .map(|t| t["name"].as_str().expect("term name"))
        .collect();
    assert!(
        !names.contains(&"relevance"),
        "an alias match has no lexical relevance: {entry}"
    );
    assert!(
        names.contains(&"entity"),
        "the entity boost is why it was packed: {entry}"
    );
    check_entry(entry);
}

#[test]
fn search_explain_prefer_harness_reports_only_a_real_reorder() {
    // The wanted harness already leads on BM25: the prefer moves nothing,
    // so nothing is reported — the page must be the one a plain search
    // returns.
    let db = tmp_db();
    seed_fillers(&db);
    remember(&db, &["--harness", "omp"], "kestrel omp alpha");
    remember(&db, &["--harness", "omp"], "kestrel omp beta");
    remember(
        &db,
        &["--harness", "codex"],
        "kestrel codex filler filler filler filler filler filler",
    );
    let plain = envelope(&ok(&db, &["search", "--json", "kestrel"]));
    let env = envelope(&ok(
        &db,
        &[
            "search",
            "--json",
            "--explain",
            "--prefer-harness",
            "omp",
            "kestrel",
        ],
    ));
    assert_eq!(
        hit_ids(&env),
        hit_ids(&plain),
        "the preference did not reorder this page"
    );
    assert!(
        !all_notes(&env).contains(&"harness-preference".to_string()),
        "a preference that moved nothing must not be reported: {env}"
    );

    // The wanted harness ranks last on BM25: the prefer promotes it, and
    // that is reported.
    let db = tmp_db();
    seed_fillers(&db);
    remember(
        &db,
        &["--harness", "omp"],
        "kestrel omp filler filler filler filler filler filler filler filler",
    );
    remember(&db, &["--harness", "codex"], "kestrel codex");
    let plain = envelope(&ok(&db, &["search", "--json", "kestrel"]));
    let env = envelope(&ok(
        &db,
        &[
            "search",
            "--json",
            "--explain",
            "--prefer-harness",
            "omp",
            "kestrel",
        ],
    ));
    assert_ne!(
        hit_ids(&env),
        hit_ids(&plain),
        "fixture must make the preference move a row: {env}"
    );
    assert!(
        all_notes(&env).contains(&"harness-preference".to_string()),
        "a preference that moved a row must be reported: {env}"
    );
}

#[test]
fn search_explain_reports_the_filters_it_applied() {
    let db = tmp_db();
    seed(&db);
    remember(&db, &["--tag", "tagprobe"], "kestrel tagged row");

    let env = envelope(&ok(
        &db,
        &[
            "search",
            "--json",
            "--explain",
            "--facet",
            "project",
            "kestrel",
        ],
    ));
    assert!(!env["explain"].as_array().expect("explain").is_empty());
    assert!(
        all_notes(&env).contains(&"facet-filter".to_string()),
        "{env}"
    );

    let env = envelope(&ok(
        &db,
        &[
            "search",
            "--json",
            "--explain",
            "--tag",
            "tagprobe",
            "kestrel",
        ],
    ));
    assert_eq!(env["data"].as_array().expect("hits").len(), 1);
    assert!(all_notes(&env).contains(&"tag-filter".to_string()), "{env}");
}

#[test]
fn search_explain_as_of_reports_the_lexical_arm() {
    let db = tmp_db();
    seed(&db);
    let ts = (created_at(&db) + 10).to_string();
    let env = envelope(&ok(
        &db,
        &[
            "search",
            "--json",
            "--explain",
            "--as-of",
            ts.as_str(),
            "kestrel",
        ],
    ));
    let explain = env["explain"].as_array().expect("explain array");
    assert_eq!(explain.len(), KESTREL_HITS);
    for entry in explain {
        let arms = entry["arms"].as_array().expect("arms array");
        assert_eq!(arms.len(), 1, "the lexical arm produced the hit: {entry}");
        assert_eq!(arms[0]["name"], "bm25");
        assert!(
            arms[0]["value"].as_f64().expect("arm value") >= 1.0,
            "token-overlap relevance is the matched-term count: {entry}"
        );
        check_entry(entry);
    }
}

#[test]
fn search_explain_sketch_reports_the_exact_match_arm() {
    let db = tmp_db();
    seed(&db);
    // The verbatim body has Hamming distance 0 from the query's sketch: the
    // arm that retrieved it must still be reported, with a zero
    // contribution (not dropped as a "zero contribution").
    let body = MATCHED[0];
    let raw = ok(&db, &["search", "--json", "--explain", "--sketch", body]);
    let env = envelope(&raw);
    let hits = env["data"].as_array().expect("data array");
    assert_eq!(hits[0]["body"], body, "the exact match leads: {env}");
    let entry = &env["explain"].as_array().expect("explain array")[0];
    let arms = entry["arms"].as_array().expect("arms array");
    assert_eq!(arms.len(), 1, "the sketch arm produced the hit: {entry}");
    assert_eq!(arms[0]["name"], "sketch");
    // The arm keeps a zero contribution (finding 7), and JSON must carry `0.0`
    // rather than `-0.0`: an f64 comparison cannot tell them apart, so assert
    // the serialized bytes.
    assert!(
        raw.contains("{\"name\":\"sketch\",\"value\":0.0}"),
        "the sketch arm must serialize as 0.0, not -0.0: {raw}"
    );
    assert_eq!(arms[0]["value"], 0.0);
    assert_eq!(check_entry(entry), 0.0);
}

#[test]
fn search_explain_total_orders_the_page() {
    let db = tmp_db();
    seed(&db);
    // Every arm ranks the page by the score it reports: within one trust
    // tier and with no harness preference, the totals must not increase
    // down the page. The recency blend reorders by a key that is this
    // `total` times a positive constant, so it holds there too.
    for args in [
        vec!["search", "--json", "--explain", "kestrel"],
        vec![
            "search",
            "--json",
            "--explain",
            "--recency-half-life",
            "0.0001",
            "kestrel",
        ],
        vec!["search", "--json", "--explain", "--sketch", "kestrel"],
        vec!["search", "--json", "--explain", "*"],
    ] {
        let env = envelope(&ok(&db, &args));
        let hits = env["data"].as_array().expect("data array");
        let explain = env["explain"].as_array().expect("explain array");
        let mut previous = f64::INFINITY;
        for (hit, entry) in hits.iter().zip(explain) {
            assert_eq!(entry["id"], hit["id"], "{args:?}");
            let total = check_entry(entry);
            assert!(
                total <= previous,
                "{args:?}: total must not increase down the page: {explain:?}"
            );
            previous = total;
        }
    }
}

#[test]
fn search_explain_human_output_lines_up_with_hits() {
    let db = tmp_db();
    seed(&db);
    let out = ok(&db, &["search", "--explain", "kestrel"]);
    let json = envelope(&ok(&db, &["search", "--json", "--explain", "kestrel"]));
    let entries: Vec<EntryParts> = json["explain"]
        .as_array()
        .expect("explain array")
        .iter()
        .map(|e| {
            let notes = e["notes"]
                .as_array()
                .expect("notes")
                .iter()
                .map(|n| n.as_str().expect("note").to_string())
                .collect::<Vec<_>>();
            let arms = e["arms"]
                .as_array()
                .expect("arms")
                .iter()
                .map(|a| {
                    (
                        a["name"].as_str().expect("name").to_string(),
                        a["value"].as_f64().expect("value"),
                    )
                })
                .collect::<Vec<_>>();
            (notes, arms)
        })
        .collect();

    let lines: Vec<&str> = out.lines().collect();
    let hit_lines: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|l| l.contains(" (v") && !l.starts_with("  explain:"))
        .collect();
    let explain_lines: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|l| l.starts_with("  explain: "))
        .collect();
    assert_eq!(
        hit_lines.len(),
        KESTREL_HITS,
        "human output lists the hits: {out}"
    );
    assert_eq!(
        explain_lines.len(),
        hit_lines.len(),
        "exactly one explain line per hit: {out}"
    );
    for (i, line) in explain_lines.iter().enumerate() {
        // After the hit line, before the next hit.
        assert_eq!(lines[2 * i + 1], *line, "explain follows its hit: {out}");
        let (notes, arms) = &entries[i];
        check_human_line(line, notes, arms);
    }
}

#[test]
fn search_explain_whole_set_has_an_empty_breakdown() {
    let db = tmp_db();
    seed(&db);
    let out = ok(&db, &["search", "--json", "--explain", "*"]);
    // A total of "-0.00" would read as a negative ordering score.
    assert!(!out.contains("-0.0"), "no negative zero total: {out}");
    let env = envelope(&out);
    let hits = env["data"].as_array().expect("data array");
    assert_eq!(
        hits.len(),
        MATCHED.len() + FILLERS.len(),
        "'*' is the whole set"
    );
    let explain = env["explain"].as_array().expect("explain array");
    assert_eq!(explain.len(), hits.len());
    for (hit, entry) in hits.iter().zip(explain) {
        assert_eq!(entry["id"], hit["id"]);
        assert!(
            entry["arms"].as_array().expect("arms").is_empty(),
            "no arm retrieved a '*' row: {entry}"
        );
        assert!(
            entry["terms"].as_array().expect("terms").is_empty(),
            "nothing was scored for a '*' row: {entry}"
        );
        assert_eq!(check_entry(entry), 0.0);
    }
    let human = ok(&db, &["search", "--explain", "*"]);
    assert!(
        human.contains("  explain: total=0.00 arms= terms= notes=\n"),
        "{human}"
    );
}

#[test]
fn explain_key_is_absent_without_the_flag() {
    let db = tmp_db();
    seed(&db);
    for args in [
        vec!["search", "--json", "kestrel"],
        vec!["context", "--json", "--budget", "4000", "quartz", "zephyr"],
        vec!["context", "--json", "--budget", "20", "quartz", "zephyr"],
    ] {
        let out = ok(&db, &args);
        assert!(
            !out.contains("explain"),
            "{args:?} without --explain must not mention explain: {out}"
        );
        let env = envelope(&out);
        assert!(
            env.get("explain").is_none(),
            "{args:?}: no envelope explain"
        );
        assert!(
            env["data"].get("explain").is_none(),
            "{args:?}: no data.explain"
        );
    }
}

#[test]
fn search_output_is_byte_identical_across_runs() {
    let db = tmp_db();
    seed(&db);
    for args in [
        vec!["search", "--json", "kestrel"],
        vec!["search", "--json", "--explain", "kestrel"],
        vec!["search", "--explain", "kestrel"],
        vec!["search", "--json", "--explain", "*"],
    ] {
        let first = ok(&db, &args);
        let second = ok(&db, &args);
        assert_eq!(first, second, "{args:?} must be deterministic");
    }
}

#[test]
fn context_explain_marks_packed_items_and_over_budget_rows() {
    let db = tmp_db();
    seed(&db);
    let env = envelope(&ok(
        &db,
        &[
            "context",
            "--json",
            "--explain",
            "--budget",
            "20",
            "quartz",
            "zephyr",
        ],
    ));
    let items = env["data"]["items"].as_array().expect("pack items");
    assert_eq!(items.len(), 1, "only one short row fits 20 chars");
    let explain = env["explain"].as_array().expect("top-level explain array");
    assert!(
        explain.len() > items.len(),
        "some rows did not fit: {explain:?}"
    );

    for (item, entry) in items.iter().zip(explain) {
        assert_eq!(entry["id"], item["id"], "explain pages alongside items");
        assert_eq!(entry["packed"], true, "a packed item is marked packed");
        assert!(
            entry.get("reason").is_none(),
            "packed entries carry no reason"
        );
        // The reported total is the score the item was packed with.
        let total = check_entry(entry);
        assert!(
            (total - item["score"].as_f64().expect("item score")).abs() <= 1e-9,
            "total must be the packing score: {entry} vs {item}"
        );
        assert_eq!(entry["terms"][0]["name"], "relevance");
    }

    for entry in &explain[items.len()..] {
        assert_eq!(entry["packed"], false, "unpacked row: {entry}");
        assert_eq!(entry["reason"], "over-budget");
        assert!(
            entry["id"].as_str().is_some_and(|s| !s.is_empty()),
            "unpacked entry names its row: {entry}"
        );
        assert!(
            entry.get("total").is_none(),
            "an unpacked row has no ordering score: {entry}"
        );
    }
}

#[test]
fn context_explain_packs_every_scored_row_with_a_large_budget() {
    let db = tmp_db();
    seed(&db);
    let env = envelope(&ok(
        &db,
        &[
            "context",
            "--json",
            "--explain",
            "--budget",
            "4000",
            "quartz",
            "zephyr",
        ],
    ));
    let items = env["data"]["items"].as_array().expect("pack items");
    assert_eq!(items.len(), MATCHED.len(), "every scored row fits");
    let explain = env["explain"].as_array().expect("explain array");
    assert_eq!(explain.len(), items.len(), "one entry per packed item");
    for (item, entry) in items.iter().zip(explain) {
        assert_eq!(entry["id"], item["id"]);
        assert_eq!(entry["packed"], true);
        check_entry(entry);
    }
}

#[test]
fn context_explain_is_byte_identical_across_runs() {
    let db = tmp_db();
    seed(&db);
    // `--as-of` freezes the view: the live pack carries a recency term that
    // depends on wall-clock now, so only a frozen view can be compared
    // byte-for-byte.
    let ts = (created_at(&db) + 10).to_string();
    for extra in [vec![], vec!["--explain"]] {
        let mut args = vec![
            "context",
            "--json",
            "--budget",
            "60",
            "--as-of",
            ts.as_str(),
            "quartz",
            "zephyr",
        ];
        args.extend(extra);
        let first = ok(&db, &args);
        let second = ok(&db, &args);
        assert_eq!(first, second, "{args:?} must be deterministic");
        assert_eq!(
            envelope(&first)["data"]["items"]
                .as_array()
                .expect("items")
                .len(),
            1,
            "the fixture packs the 48-char anchor"
        );
    }
}
