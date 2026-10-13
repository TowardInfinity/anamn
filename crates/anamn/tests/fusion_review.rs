//! Review fixes for the named fusion (issue #261), round 2: RRF must not let
//! a signal that cannot discriminate dominate, the fusion flags must not be
//! accepted where they cannot apply, and weighted-with-default-weights must
//! be the default path including ties.
//!
//! Run: `ANAMN_TEST_KEY=test-key-wp1a ANAMN_TEST_KEYSTORE=off cargo test -p anamn --test fusion_review`

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_anamn"))
}

fn tmp_db() -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!("anamn-fusion-rev-{}-{}.db", std::process::id(), n))
}

fn tmp_cfg(tag: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "anamn-fusion-revcfg-{}-{}-{tag}",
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

fn remember(db: &std::path::Path, cfg: &std::path::Path, id: &str, text: &str) {
    ok(db, cfg, &["remember", "--json", "--id", id, "--text", text]);
}

fn context_ids(env: &serde_json::Value) -> Vec<String> {
    env["data"]["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|i| i["id"].as_str().expect("id").to_string())
        .collect()
}

/// Five rows the query matches with distinct BM25 (`fx-c > fx-a > fx-e > fx-b >
/// fx-d`), and — the point of this file — *homogeneous* otherwise: one facet
/// each, no links, no entities, no feedback, no tier penalties and one
/// `updated_at` second, so only `bm25` can discriminate.
fn seed(db: &std::path::Path, cfg: &std::path::Path) {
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
}

/// Finding 1: on a homogeneous candidate set the signals that cannot
/// discriminate contribute nothing, so `rrf` is led by the one that does.
#[test]
fn rrf_ignores_signals_that_cannot_discriminate() {
    let db = tmp_db();
    let cfg = tmp_cfg("rrf-homogeneous");
    seed(&db, &cfg);

    let default = context_ids(&envelope(&ok(
        &db,
        &cfg,
        &["context", "--json", "--budget", "2000", "quartz kestrel"],
    )));
    assert_eq!(
        default,
        ["fx-c", "fx-a", "fx-e", "fx-b", "fx-d"],
        "precondition: the default is relevance-led"
    );

    // `recency=0` because this fixture seeds eleven rows in a loop: they can
    // straddle a wall-clock second, which would make the recency arm vary and
    // the test flaky. Weighted out, the arm cannot participate.
    let rrf = context_ids(&envelope(&ok(
        &db,
        &cfg,
        &[
            "context",
            "--json",
            "--budget",
            "2000",
            "--fusion",
            "rrf",
            "--weight",
            "recency=0",
            "quartz kestrel",
        ],
    )));
    assert_eq!(
        rrf, default,
        "on a homogeneous set rrf must be led by the only discriminating signal"
    );

    // And the terms prove it: the constant signals contribute nothing.
    let env = envelope(&ok(
        &db,
        &cfg,
        &[
            "context",
            "--json",
            "--budget",
            "2000",
            "--explain",
            "--fusion",
            "rrf",
            "--weight",
            "recency=0",
            "quartz kestrel",
        ],
    ));
    let terms: Vec<&str> = env["explain"][0]["terms"]
        .as_array()
        .expect("terms")
        .iter()
        .map(|t| t["name"].as_str().expect("name"))
        .collect();
    assert_eq!(
        terms,
        ["relevance"],
        "only the discriminating signal may contribute: {terms:?}"
    );

    let _ = std::fs::remove_file(&db);
}

/// Finding 1, other half: signals that *do* vary all participate, so the
/// fusion is not reduced to one arm.
#[test]
fn rrf_uses_every_signal_that_can_discriminate() {
    let db = tmp_db();
    let cfg = tmp_cfg("rrf-heterogeneous");
    seed(&db, &cfg);
    // A live edge makes `link` vary: two rows carry it, three do not.
    ok(&db, &cfg, &["link", "fx-a", "fx-c"]);

    fn args<'a>(extra: &[&'a str]) -> Vec<&'a str> {
        let mut args = vec![
            "context",
            "--json",
            "--budget",
            "2000",
            "--explain",
            "--fusion",
            "rrf",
            "--weight",
            "recency=0",
        ];
        args.extend_from_slice(extra);
        args.push("quartz kestrel");
        args
    }

    let env = envelope(&ok(&db, &cfg, &args(&[])));
    let terms: Vec<&str> = env["explain"][0]["terms"]
        .as_array()
        .expect("terms")
        .iter()
        .map(|t| t["name"].as_str().expect("name"))
        .collect();
    assert_eq!(terms, ["relevance", "link"], "both varying signals fuse");

    let both = context_ids(&env);
    let lexical_only = context_ids(&envelope(&ok(&db, &cfg, &args(&["--weight", "link=0"]))));
    let link_only = context_ids(&envelope(&ok(&db, &cfg, &args(&["--weight", "bm25=0"]))));
    assert_ne!(both, lexical_only, "the link arm changed the fused order");
    assert_ne!(both, link_only, "the lexical arm changed the fused order");

    // Deterministic, and led by the two linked rows (the sum of both arms is
    // largest for the pair the lexical arm ranks first and the link arm
    // boosts).
    assert_eq!(both, context_ids(&env));
    assert_eq!(both, ["fx-a", "fx-c", "fx-b", "fx-e", "fx-d"]);

    let _ = std::fs::remove_file(&db);
}

/// Finding 2: `search "*"` is an unranked whole-set request, so the fusion
/// flags are refused there instead of being accepted and ignored.
#[test]
fn whole_set_search_refuses_the_fusion_flags() {
    let db = tmp_db();
    let cfg = tmp_cfg("whole-set");
    seed(&db, &cfg);

    for args in [
        vec!["search", "--json", "--explain", "*", "--fusion", "rrf"],
        vec!["search", "--json", "*", "--weight", "bm25=3"],
        vec!["search", "*", "--fusion", "weighted"],
    ] {
        let (code, out, err) = run_in(&db, &cfg, &args);
        assert_ne!(
            code, 0,
            "{args:?} must be refused (out: {out} stderr: {err})"
        );
        assert!(
            out.contains("whole live set") || err.contains("whole live set"),
            "{args:?} must say why: {out} {err}"
        );
    }

    // A plain whole-set search still works and reports no fusion.
    let env = envelope(&ok(&db, &cfg, &["search", "--json", "--explain", "*"]));
    assert_eq!(env["explain"][0].get("fusion"), None);
    let _ = std::fs::remove_file(&db);
}

/// Finding 3: a fusion the *file* configures is policy, so an invocation
/// that cannot apply it is refused (the flags are already clap conflicts)
/// rather than quietly dropping the configured mode.
#[test]
fn config_fusion_is_refused_where_it_cannot_apply() {
    let db = tmp_db();
    let cfg = tmp_cfg("config-unfused");
    write_cfg(
        &cfg,
        "[context]\nfusion = \"rrf\"\n\n[search]\nfusion = \"rrf\"\n",
    );
    seed(&db, &cfg);

    for args in [
        vec![
            "context",
            "--json",
            "--budget",
            "2000",
            "--semantic",
            "http://127.0.0.1:9/v1",
            "quartz kestrel",
        ],
        vec![
            "context",
            "--json",
            "--budget",
            "2000",
            "--entity",
            "solstice",
            "quartz kestrel",
        ],
        vec!["search", "--json", "*"],
        vec!["search", "--json", "--as-of", "4102444800", "quartz"],
        vec!["search", "--json", "--sketch", "kestrel"],
    ] {
        let (code, out, err) = run_in(&db, &cfg, &args);
        assert_ne!(
            code, 0,
            "{args:?} must be refused (out: {out} stderr: {err})"
        );
        assert!(
            out.contains("config.toml") || err.contains("config.toml"),
            "{args:?} must name the config source: {out} {err}"
        );
    }

    // The ranked paths still apply it.
    let env = envelope(&ok(
        &db,
        &cfg,
        &[
            "context",
            "--json",
            "--budget",
            "2000",
            "--explain",
            "quartz kestrel",
        ],
    ));
    assert_eq!(env["explain"][0]["fusion"]["mode"], "rrf");
    let _ = std::fs::remove_file(&db);
}

/// Finding 4: `weighted` with every weight explicitly `1.0` is the default
/// path, ties included — and a positive scalar cannot move a tied pair.
#[test]
fn weighted_with_all_ones_is_the_default_including_ties() {
    let db = tmp_db();
    let cfg = tmp_cfg("ties");
    // A tied pair (identical bodies, identical BM25) plus a clearly better
    // anchor — `context` abstains when its top two relevance scores are
    // within 5%, so the tie cannot be the top pair.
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
        remember(&db, &cfg, &format!("fx-f{i}"), body);
    }
    // `fx-z1` first on purpose: the tied pair then sits in the FTS order
    // (z1, z0) while id order is the other way round, so a path that
    // tie-breaks by id is visible.
    remember(
        &db,
        &cfg,
        "fx-z1",
        "quartz kestrel zulu alpha alpha alpha alpha alpha",
    );
    remember(
        &db,
        &cfg,
        "fx-z0",
        "quartz kestrel zulu alpha alpha alpha alpha alpha",
    );
    // The anchor is shorter, so it is clearly the most relevant row: without
    // it `context` would abstain on the tie (its top two scores would be
    // within 5%).
    remember(&db, &cfg, "fx-anchor", "quartz kestrel zulu");

    let plain_search = ok(&db, &cfg, &["search", "--json", "quartz kestrel zulu"]);
    let ones_search = ok(
        &db,
        &cfg,
        &[
            "search",
            "--json",
            "--fusion",
            "weighted",
            "--weight",
            "bm25=1",
            "quartz kestrel zulu",
        ],
    );
    // The oracle for the fix: the default path, `weighted` with no weights,
    // `bm25=1` and `bm25=2` are one order — the incoming BM25 order, tied
    // pair included — byte for byte.
    let weighted_search = ok(
        &db,
        &cfg,
        &[
            "search",
            "--json",
            "--fusion",
            "weighted",
            "quartz kestrel zulu",
        ],
    );
    assert_eq!(
        plain_search, weighted_search,
        "--fusion weighted with default weights must be the default path"
    );
    assert_eq!(plain_search, ones_search, "bm25=1 must be the default path");
    let twice = ok(
        &db,
        &cfg,
        &[
            "search",
            "--json",
            "--fusion",
            "weighted",
            "--weight",
            "bm25=2",
            "quartz kestrel zulu",
        ],
    );
    assert_eq!(
        plain_search, twice,
        "a positive scalar weight cannot reorder equal scores"
    );
    // And the tied pair really is in FTS order (z1 first) in all of them, so
    // the equality above is about ties and not about the fixture having none.
    let ids: Vec<String> = envelope(&plain_search)["data"]
        .as_array()
        .expect("data")
        .iter()
        .map(|m| m["id"].as_str().expect("id").to_string())
        .collect();
    assert_eq!(ids, ["fx-anchor", "fx-z1", "fx-z0"]);

    // Zero is the exception the docs name: every score in one tie group, so
    // the fusion tie-break (id) is the whole order.
    let zeroed = envelope(&ok(
        &db,
        &cfg,
        &[
            "search",
            "--json",
            "--fusion",
            "weighted",
            "--weight",
            "bm25=0",
            "quartz kestrel zulu",
        ],
    ));
    let zeroed_ids: Vec<String> = zeroed["data"]
        .as_array()
        .expect("data")
        .iter()
        .map(|m| m["id"].as_str().expect("id").to_string())
        .collect();
    assert_eq!(zeroed_ids, ["fx-anchor", "fx-z0", "fx-z1"]);

    // `context` is the one command whose payload carries a wall-clock number
    // (the ordering `score`), and two live invocations can straddle a second:
    // the clock fields are masked, and the scores themselves are compared
    // within the clock's own tolerance below, so the assertion is about the
    // ranking and not about which second each run landed in.
    let plain_ctx = envelope(&ok(
        &db,
        &cfg,
        &[
            "context",
            "--json",
            "--budget",
            "2000",
            "quartz kestrel zulu",
        ],
    ));
    let ones_ctx = envelope(&ok(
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
            "bm25=1,recency=1,facet=1,link=1,entity=1,harness=1,feedback=1,penalty-imported=1,penalty-foreign=1,validity=1",
            "quartz kestrel zulu",
        ],
    ));
    assert_eq!(
        mask_clock(plain_ctx.clone()),
        mask_clock(ones_ctx.clone()),
        "context: weighted with every weight 1.0 must be the default path"
    );
    scores_agree(&plain_ctx, &ones_ctx);

    // With `--explain` the only permitted differences are the reported fusion
    // block and the clock-derived numbers: mask both and every remaining
    // field — ids, terms, notes, packed flags — must match exactly, with the
    // scores themselves agreeing to the clock's tolerance.
    let explained_plain = envelope(&ok(
        &db,
        &cfg,
        &[
            "context",
            "--json",
            "--explain",
            "--budget",
            "2000",
            "quartz kestrel zulu",
        ],
    ));
    let explained_ones = envelope(&ok(
        &db,
        &cfg,
        &[
            "context",
            "--json",
            "--explain",
            "--budget",
            "2000",
            "--fusion",
            "weighted",
            "--weight",
            "bm25=1,recency=1",
            "quartz kestrel zulu",
        ],
    ));
    assert_eq!(
        mask_clock(strip_fusion(explained_plain.clone())),
        mask_clock(strip_fusion(explained_ones.clone())),
        "the breakdown must match with the fusion block and the clock fields removed"
    );
    scores_agree(&explained_plain, &explained_ones);

    // And with the recency arm armed, the whole order and every total too.
    let plain_blend = ok(
        &db,
        &cfg,
        &[
            "search",
            "--json",
            "--recency-half-life",
            "30",
            "quartz kestrel zulu",
        ],
    );
    let ones_blend = ok(
        &db,
        &cfg,
        &[
            "search",
            "--json",
            "--recency-half-life",
            "30",
            "--fusion",
            "weighted",
            "--weight",
            "bm25=1,recency=1",
            "quartz kestrel zulu",
        ],
    );
    assert_eq!(plain_blend, ones_blend, "the armed blend must match too");

    // With the recency term armed the blended key can genuinely tie, and its
    // documented tie-break is id: the pair comes out the other way round from
    // the FTS order, in both the plain and the weighted invocation.
    let blend_ids: Vec<String> = envelope(&plain_blend)["data"]
        .as_array()
        .expect("data")
        .iter()
        .map(|m| m["id"].as_str().expect("id").to_string())
        .collect();
    assert_eq!(blend_ids, ["fx-anchor", "fx-z0", "fx-z1"]);

    let _ = std::fs::remove_file(&db);
}

/// The decisive rule, invocation by invocation: a config file with **only** a
/// weights table must never refuse an invocation that cannot use those
/// weights, while the same file plus `fusion = "rrf"` must refuse all five and
/// name the config file as the source. Weights are policy a run may have no
/// ranking to apply; a mode is an instruction about how to rank.
#[test]
fn weights_alone_never_refuse_an_unranked_invocation() {
    let db = tmp_db();
    // One weights-only config, and the same weights plus a configured mode.
    let weights_only = tmp_cfg("rule-weights");
    write_cfg(
        &weights_only,
        "[search.weights]\nrecency = 5.0\n\n[context.weights]\nrecency = 5.0\n",
    );
    let mode = tmp_cfg("rule-mode");
    write_cfg(
        &mode,
        "[search.weights]\nrecency = 5.0\n\n[search]\nfusion = \"rrf\"\n\n\
         [context.weights]\nrecency = 5.0\n\n[context]\nfusion = \"rrf\"\n",
    );

    // A fixture every one of the five paths can serve: lexical matches, an
    // entity to pack, and sketches (written at insert time).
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
        ok(
            &db,
            &weights_only,
            &[
                "remember",
                "--json",
                "--id",
                &format!("fx-f{i}"),
                "--text",
                body,
            ],
        );
    }
    for (id, body) in [
        ("fx-a", "quartz kestrel alpha"),
        ("fx-b", "quartz kestrel alpha alpha"),
        ("fx-c", "quartz kestrel"),
    ] {
        ok(
            &db,
            &weights_only,
            &["remember", "--json", "--id", id, "--text", body],
        );
    }
    ok(
        &db,
        &weights_only,
        &[
            "remember",
            "--json",
            "--id",
            "fx-e",
            "--tag",
            "entity:solstice",
            "--text",
            "quartz kestrel solstice ledger",
        ],
    );

    // The five invocations the rule is about, with a dead loopback endpoint
    // for the semantic arm (it falls back to BM25). The three `search` ones
    // have one right answer — they rank over the whole live set and succeed —
    // while the two `context` ones may pack **or** abstain by design, so the
    // rule's promise there is only that they are not refused.
    let search_cases: [Vec<&str>; 3] = [
        vec!["search", "--json", "*"],
        vec![
            "search",
            "--json",
            "--as-of",
            "4102444800",
            "quartz kestrel",
        ],
        vec!["search", "--json", "--sketch", "quartz kestrel"],
    ];
    let context_cases: [Vec<&str>; 2] = [
        vec![
            "context",
            "--json",
            "--budget",
            "2000",
            "--semantic",
            "http://127.0.0.1:9/v1",
            "quartz kestrel",
        ],
        vec![
            "context", "--json", "--budget", "2000", "--entity", "solstice",
        ],
    ];

    for args in &search_cases {
        let (code, out, err) = run_in(&db, &weights_only, args);
        assert_eq!(
            code, 0,
            "a weights-only config must not fail {args:?} (out: {out} stderr: {err})"
        );
        assert_not_a_refusal(args, &out, &err);
    }
    for args in &context_cases {
        // This fixture does carry the entity and a lexical pack, so both of
        // these pack today; what the rule promises is the absence of the
        // refusal, and that alone is what is asserted.
        let (code, out, err) = run_in(&db, &weights_only, args);
        assert_ne!(
            code, 1,
            "a weights-only config must not refuse {args:?} (out: {out} stderr: {err})"
        );
        assert_not_a_refusal(args, &out, &err);
    }

    for args in search_cases.iter().chain(context_cases.iter()) {
        // A configured mode: refused, and the file is named as the source.
        let (code, out, err) = run_in(&db, &mode, args);
        assert_eq!(
            code, 1,
            "a configured mode must refuse {args:?} (out: {out} stderr: {err})"
        );
        let env = envelope(&out);
        assert_eq!(env["error"]["code"], "invalid", "{args:?}: {out}");
        let msg = env["error"]["message"]
            .as_str()
            .expect("message")
            .to_string();
        assert!(
            msg.contains("config.toml"),
            "{args:?} must name the file: {msg}"
        );
        assert!(
            !msg.contains("--fusion/--weight"),
            "{args:?}: the user typed no flag: {msg}"
        );
    }

    let _ = std::fs::remove_file(&db);
}

/// A weights-only config must leave no trace of a refusal in the output.
fn assert_not_a_refusal(args: &[&str], out: &str, err: &str) {
    assert!(
        !out.contains("config.toml") && !err.contains("config.toml"),
        "{args:?} must not mention the file at all: {out} {err}"
    );
    assert!(
        !out.contains("cannot apply") && !err.contains("cannot apply"),
        "{args:?} must not refuse: {out} {err}"
    );
}

/// An unknown weight name is refused for the *name*, not for being unarmed:
/// the message must not advise `--recency-half-life` for a signal the command
/// does not have at all.
#[test]
fn an_unknown_weight_name_is_not_reported_as_unarmed() {
    let db = tmp_db();
    let cfg = tmp_cfg("name-order");
    seed(&db, &cfg);

    for weight in ["bogus=1", "facet=1"] {
        let (code, out, _err) = run_in(
            &db,
            &cfg,
            &["search", "--json", "--weight", weight, "quartz"],
        );
        assert_eq!(code, 1, "{weight}: {out}");
        let env = envelope(&out);
        assert_eq!(env["error"]["code"], "invalid", "{weight}: {out}");
        let msg = env["error"]["message"]
            .as_str()
            .expect("message")
            .to_string();
        assert!(
            msg.contains("unknown ranking weight"),
            "{weight} must be refused for its name: {msg}"
        );
        assert!(
            !msg.contains("recency-half-life"),
            "{weight} must not get arming advice: {msg}"
        );
    }

    // A known-but-unarmed name keeps the arming message, which is where that
    // advice belongs.
    let (code, out, _err) = run_in(
        &db,
        &cfg,
        &["search", "--json", "--weight", "recency=3", "quartz"],
    );
    assert_eq!(code, 1, "{out}");
    let msg = envelope(&out)["error"]["message"]
        .as_str()
        .expect("message")
        .to_string();
    assert!(
        msg.contains("not in play") && msg.contains("bm25"),
        "an unarmed known signal keeps its own message: {msg}"
    );
    let _ = std::fs::remove_file(&db);
}

/// The clock's own tolerance on a `context` score: the recency term moves
/// about `2.7e-7` per second between two runs, so a difference below this is
/// the clock. The score differences these fixtures rely on are orders of
/// magnitude larger (`0.1` and up), so the bound cannot hide a real change.
const CLOCK_SLACK: f64 = 1e-4;

/// The two runs' item scores must agree to the clock's tolerance: masking the
/// fields proves every other byte matches, and this proves the masked fields
/// themselves were only the clock.
fn scores_agree(a: &serde_json::Value, b: &serde_json::Value) {
    let scores = |env: &serde_json::Value| -> Vec<f64> {
        env["data"]["items"]
            .as_array()
            .expect("items")
            .iter()
            .map(|i| i["score"].as_f64().expect("score"))
            .collect()
    };
    let (a, b) = (scores(a), scores(b));
    assert_eq!(a.len(), b.len(), "the packs must hold the same rows");
    for (x, y) in a.iter().zip(&b) {
        assert!(
            (x - y).abs() < CLOCK_SLACK,
            "scores must agree up to the clock: {x} vs {y}"
        );
    }
}

/// Zero the fields a `context` run derives from the wall clock: each item's
/// ordering `score` and, under `--explain`, `total` and the `recency` term.
/// Nothing else in the payload is touched, so equality after this mask says
/// the rest of the two runs is identical field for field.
fn mask_clock(mut env: serde_json::Value) -> serde_json::Value {
    if let Some(items) = env["data"]["items"].as_array_mut() {
        for item in items {
            if let Some(object) = item.as_object_mut() {
                object.insert("score".to_string(), serde_json::json!(0.0));
            }
        }
    }
    if let Some(entries) = env["explain"].as_array_mut() {
        for entry in entries {
            if let Some(object) = entry.as_object_mut() {
                if object.contains_key("total") {
                    object.insert("total".to_string(), serde_json::json!(0.0));
                }
                if let Some(terms) = object.get_mut("terms").and_then(|t| t.as_array_mut()) {
                    for term in terms {
                        if term["name"] == "recency" {
                            term.as_object_mut()
                                .expect("term object")
                                .insert("value".to_string(), serde_json::json!(0.0));
                        }
                    }
                }
            }
        }
    }
    env
}

/// The same document with every `fusion` key dropped from `explain`.
fn strip_fusion(mut env: serde_json::Value) -> serde_json::Value {
    if let Some(entries) = env["explain"].as_array_mut() {
        for entry in entries {
            if let Some(object) = entry.as_object_mut() {
                object.remove("fusion");
            }
        }
    }
    env
}
