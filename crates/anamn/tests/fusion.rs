//! Named fusion (issue #261): `--fusion weighted|rrf` plus tunable weights,
//! with the default ordering pinned and unchanged.
//!
//! The pins are over a freshly seeded store, so they only assert orders that
//! cannot depend on when the seed ran. The recency arm ranks by `updated_at`,
//! and a seeded store cannot put eleven inserts inside one second on every
//! machine; the tests that exercise it against fixed timestamps live in
//! `crates/anamn-core/tests/fusion.rs`, where the test can rewrite them.
//!
//! Run: `ANAMN_TEST_KEY=test-key-wp1a ANAMN_TEST_KEYSTORE=off cargo test -p anamn --test fusion`

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_anamn"))
}

fn tmp_db() -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!("anamn-fusion-{}-{}.db", std::process::id(), n))
}

/// A one-entry config dir per test: no host `~/.config/anamn/config.toml` can
/// reach the run, which would change the weights in force.
fn tmp_cfg(tag: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "anamn-fusion-cfg-{}-{}-{tag}",
        std::process::id(),
        n
    ));
    std::fs::create_dir_all(&dir).expect("mkdir");
    dir
}

fn write_cfg(dir: &std::path::Path, body: &str) {
    let path = dir.join("anamn");
    std::fs::create_dir_all(&path).expect("mkdir anamn");
    std::fs::write(path.join("config.toml"), body).expect("write config");
}

/// Same env isolation as `cli.rs`: a shell-exported `ANAMN_HARNESS` must not
/// change tiers, and the config dir is per test.
fn run_in(db: &std::path::Path, cfg: &std::path::Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(bin())
        .args(args)
        .env("ANAMN_DB", db)
        .env("ANAMN_TEST_KEY", "wp-fusion-key")
        .env("ANAMN_TEST_KEYSTORE", "off")
        .env("XDG_CONFIG_HOME", cfg)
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

fn ok(db: &std::path::Path, cfg: &std::path::Path, args: &[&str]) -> String {
    let (code, out, err) = run_in(db, cfg, args);
    assert_eq!(code, 0, "{args:?} must exit 0 (stderr: {err})");
    out
}

fn envelope(stdout: &str) -> serde_json::Value {
    serde_json::from_str(stdout).expect("stdout must be the JSON envelope")
}

/// Remember under an explicit id: the ids are fixed by the fixture, so every
/// order that falls back to id order is a pin and not a lottery over the
/// random part of a ULID.
fn remember(db: &std::path::Path, cfg: &std::path::Path, id: &str, text: &str) {
    let out = ok(db, cfg, &["remember", "--json", "--id", id, "--text", text]);
    let env = envelope(&out);
    assert_eq!(env["data"]["id"], id, "remember must keep the id: {out}");
}

fn hit_ids(env: &serde_json::Value) -> Vec<String> {
    env["data"]
        .as_array()
        .expect("data array")
        .iter()
        .map(|m| m["id"].as_str().expect("id").to_string())
        .collect()
}

fn context_ids(env: &serde_json::Value) -> Vec<String> {
    env["data"]["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|i| i["id"].as_str().expect("id").to_string())
        .collect()
}

/// The seeded store: five rows the query matches, with BM25 relevance
/// `best > alpha > mid > long > zephyr` and fixed ids ordered neither by
/// relevance nor by insertion, so an id-ordered fallback cannot be mistaken
/// for the relevance order. The six fillers keep the IDF positive (a term in
/// most of the corpus gets a negative IDF and its rank points the other
/// way).
struct Fixture {
    best: String,
    alpha: String,
    mid: String,
    long: String,
    zephyr: String,
}

impl Fixture {
    /// Best relevance first: the pin every ordering test starts from.
    fn by_relevance(&self) -> Vec<String> {
        vec![
            self.best.clone(),
            self.alpha.clone(),
            self.mid.clone(),
            self.long.clone(),
            self.zephyr.clone(),
        ]
    }

    /// Id order: the fallback a clock-free fusion lands on when every signal
    /// ties, and deliberately not the relevance order.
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

fn seed(db: &std::path::Path, cfg: &std::path::Path) -> Fixture {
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
        remember(db, cfg, &format!("fx-f{i}"), body);
    }
    // Ids ordered neither by relevance nor by insertion.
    remember(db, cfg, "fx-b", "quartz kestrel alpha alpha alpha");
    remember(db, cfg, "fx-e", "quartz kestrel alpha alpha");
    remember(db, cfg, "fx-a", "quartz kestrel alpha");
    remember(
        db,
        cfg,
        "fx-d",
        "quartz kestrel zephyr zephyr zephyr zephyr",
    );
    remember(db, cfg, "fx-c", "quartz kestrel");
    Fixture {
        best: "fx-c".to_string(),
        alpha: "fx-a".to_string(),
        mid: "fx-e".to_string(),
        long: "fx-b".to_string(),
        zephyr: "fx-d".to_string(),
    }
}

/// The default `search` order is pinned: BM25 relevance decides it, and the
/// assertion fails if that order moves.
#[test]
fn search_default_order_is_pinned() {
    let db = tmp_db();
    let cfg = tmp_cfg("search-pin");
    let fx = seed(&db, &cfg);

    let env = envelope(&ok(&db, &cfg, &["search", "--json", "quartz kestrel"]));
    assert_eq!(
        hit_ids(&env),
        fx.by_relevance(),
        "default search order moved"
    );
    let _ = std::fs::remove_file(&db);
}

/// The default `context` order is pinned the same way.
#[test]
fn context_default_order_is_pinned() {
    let db = tmp_db();
    let cfg = tmp_cfg("context-pin");
    let fx = seed(&db, &cfg);

    let env = envelope(&ok(
        &db,
        &cfg,
        &["context", "--json", "--budget", "2000", "quartz kestrel"],
    ));
    assert_eq!(
        context_ids(&env),
        fx.by_relevance(),
        "default context order moved"
    );
    let _ = std::fs::remove_file(&db);
}

/// A weight that decides the order must move it, so the pins above are
/// assertions about the ranking and not tautologies. Zeroing the lexical
/// weight leaves the id-ordered fallback, which is not the relevance order.
#[test]
fn a_perturbed_weight_moves_the_order() {
    let db = tmp_db();
    let cfg = tmp_cfg("perturb");
    let fx = seed(&db, &cfg);

    let search = hit_ids(&envelope(&ok(
        &db,
        &cfg,
        &[
            "search",
            "--json",
            "--fusion",
            "weighted",
            "--weight",
            "bm25=0",
            "quartz kestrel",
        ],
    )));
    assert_eq!(search, fx.by_id(), "zeroed bm25 is an id order");
    assert_ne!(
        search,
        fx.by_relevance(),
        "the search pin must be able to move"
    );

    let context = context_ids(&envelope(&ok(
        &db,
        &cfg,
        &[
            "context",
            "--json",
            "--budget",
            "2000",
            "--fusion",
            "weighted",
            "--weight",
            "bm25=0",
            "quartz kestrel",
        ],
    )));
    assert_ne!(
        context,
        fx.by_relevance(),
        "the context pin must be able to move"
    );
    let _ = std::fs::remove_file(&db);
}

/// `--explain` reports the mode and the weights in force when fusion is in
/// play, in both shapes.
#[test]
fn explain_reports_the_fusion_in_force() {
    let db = tmp_db();
    let cfg = tmp_cfg("explain");
    seed(&db, &cfg);

    let env = envelope(&ok(
        &db,
        &cfg,
        &[
            "search",
            "--json",
            "--explain",
            "--fusion",
            "weighted",
            "--weight",
            "recency=0.5",
            "quartz kestrel",
        ],
    ));
    let fusion = &env["explain"][0]["fusion"];
    assert_eq!(fusion["mode"], "weighted");
    assert_eq!(fusion["weights"][0]["name"], "bm25");
    assert_eq!(fusion["weights"][1]["name"], "recency");
    assert_eq!(fusion["weights"][1]["value"], 0.5);
    // A signal `search` does not rank by is not reported for it.
    assert_eq!(fusion["weights"].as_array().expect("weights").len(), 2);

    let human = ok(
        &db,
        &cfg,
        &[
            "search",
            "--explain",
            "--fusion",
            "weighted",
            "quartz kestrel",
        ],
    );
    assert!(
        human.contains("fusion=weighted") && human.contains("weights=bm25:1.00,recency:1.00"),
        "human explain must report the fusion: {human}"
    );
    let _ = std::fs::remove_file(&db);
}

/// Without a fusion flag nothing is added: the default `--explain` output is
/// what the pre-fusion CLI printed.
#[test]
fn default_explain_is_untouched() {
    let db = tmp_db();
    let cfg = tmp_cfg("untouched");
    seed(&db, &cfg);

    let env = envelope(&ok(
        &db,
        &cfg,
        &["search", "--json", "--explain", "quartz kestrel"],
    ));
    assert_eq!(
        env["explain"][0].get("fusion"),
        None,
        "the default must not report a fusion it was not asked about"
    );
    let human = ok(&db, &cfg, &["search", "--explain", "quartz kestrel"]);
    assert!(
        !human.contains("fusion="),
        "the default human line is untouched"
    );
    let _ = std::fs::remove_file(&db);
}

/// `rrf` is selectable, its order is pinned, and it repeats byte for byte.
/// The recency arm is off here so the pin cannot depend on the second the
/// store was seeded in; the recency-armed order is pinned against fixed
/// timestamps in the core test.
#[test]
fn rrf_order_is_pinned_and_deterministic() {
    let db = tmp_db();
    let cfg = tmp_cfg("rrf");
    let fx = seed(&db, &cfg);

    let args = [
        "context",
        "--json",
        "--budget",
        "2000",
        "--fusion",
        "rrf",
        "--weight",
        "recency=0",
        "quartz kestrel",
    ];
    let first = ok(&db, &cfg, &args);
    let second = ok(&db, &cfg, &args);
    assert_eq!(first, second, "rrf must repeat byte for byte");
    assert_eq!(
        context_ids(&envelope(&first)),
        fx.by_id(),
        "rrf context order moved"
    );

    let search = [
        "search",
        "--json",
        "--fusion",
        "rrf",
        "--weight",
        "recency=0",
        "quartz kestrel",
    ];
    let first = ok(&db, &cfg, &search);
    assert_eq!(first, ok(&db, &cfg, &search), "rrf search must repeat");
    assert_eq!(
        hit_ids(&envelope(&first)),
        fx.by_relevance(),
        "rrf over the lexical arm alone preserves the lexical order"
    );
    let _ = std::fs::remove_file(&db);
}

/// Unknown names and values are refused, never silently ignored.
#[test]
fn unknown_fusion_values_are_refused() {
    let db = tmp_db();
    let cfg = tmp_cfg("refuse");
    seed(&db, &cfg);

    for args in [
        vec!["search", "--json", "--fusion", "nope", "quartz"],
        vec!["search", "--json", "--weight", "bogus=1", "quartz"],
        // `facet` is a filter for `search`, not a signal it ranks by.
        vec!["search", "--json", "--weight", "facet=1", "quartz"],
        vec!["context", "--json", "--weight", "bogus=1", "quartz"],
        vec!["search", "--json", "--weight", "bm25=-1", "quartz"],
    ] {
        let (code, _out, err) = run_in(&db, &cfg, &args);
        assert_ne!(code, 0, "{args:?} must fail (stderr: {err})");
    }
    let _ = std::fs::remove_file(&db);
}

/// The fusion flags are refused where the command does not rank by the named
/// signals, and a comma-separated list is accepted.
#[test]
fn fusion_is_refused_where_it_does_not_apply() {
    let db = tmp_db();
    let cfg = tmp_cfg("conflict");
    seed(&db, &cfg);

    for args in [
        vec![
            "search", "--json", "--fusion", "rrf", "--as-of", "1", "quartz",
        ],
        vec![
            "search", "--json", "--weight", "bm25=1", "--sketch", "quartz",
        ],
        vec![
            "context",
            "--json",
            "--fusion",
            "rrf",
            "--semantic",
            "http://127.0.0.1:9/v1",
            "quartz",
        ],
        vec![
            "context", "--json", "--weight", "bm25=1", "--entity", "solstice", "quartz",
        ],
    ] {
        let (code, out, err) = run_in(&db, &cfg, &args);
        assert_eq!(
            code, 2,
            "{args:?} must be refused as usage (out: {out} {err})"
        );
    }

    // A comma-separated list sets both weights in one flag.
    let env = envelope(&ok(
        &db,
        &cfg,
        &[
            "search",
            "--json",
            "--explain",
            "--weight",
            "bm25=2,recency=0.5",
            "quartz kestrel",
        ],
    ));
    let weights = env["explain"][0]["fusion"]["weights"]
        .as_array()
        .expect("weights")
        .clone();
    assert_eq!(weights[0]["name"], "bm25");
    assert_eq!(weights[0]["value"], 2.0);
    assert_eq!(weights[1]["value"], 0.5);
    let _ = std::fs::remove_file(&db);
}

/// Weights are policy in `config.toml`, not credentials.
#[test]
fn config_carries_the_weights() {
    let db = tmp_db();
    let cfg = tmp_cfg("config");
    write_cfg(
        &cfg,
        "[search]\nfusion = \"weighted\"\n\n[search.weights]\nbm25 = 3.0\n",
    );
    seed(&db, &cfg);

    let env = envelope(&ok(
        &db,
        &cfg,
        &["search", "--json", "--explain", "quartz kestrel"],
    ));
    let fusion = &env["explain"][0]["fusion"];
    assert_eq!(fusion["mode"], "weighted");
    assert_eq!(fusion["weights"][0]["value"], 3.0);
    // The flag still wins over the file.
    let env = envelope(&ok(
        &db,
        &cfg,
        &[
            "search",
            "--json",
            "--explain",
            "--weight",
            "bm25=7",
            "quartz kestrel",
        ],
    ));
    assert_eq!(env["explain"][0]["fusion"]["weights"][0]["value"], 7.0);
    let _ = std::fs::remove_file(&db);
}

/// A signal outside a command's own fusion is refused from the file too.
#[test]
fn config_refuses_a_foreign_signal() {
    let db = tmp_db();
    let cfg = tmp_cfg("config-refuse");
    write_cfg(&cfg, "[search.weights]\nfacet = 2.0\n");
    seed(&db, &cfg);

    let (code, out, err) = run_in(&db, &cfg, &["search", "--json", "quartz"]);
    assert_ne!(code, 0, "a foreign signal must fail (stderr: {err})");
    assert!(
        out.contains("facet"),
        "the failure must name the signal: {out}"
    );
    let _ = std::fs::remove_file(&db);
}
