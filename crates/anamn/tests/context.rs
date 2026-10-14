//! WP2 CLI context tests: relevance packing, budget, abstention exit codes.
//!
//! The `#270`/`#280` block below also covers how much of each memory the
//! pack carries: the tier-aware default, `--detail`, and the
//! `[lifecycle] packing = "summary"` config knob that restores the #271
//! default. Those fixtures seed the recorded tier through `Store`, so they
//! open the CLI's own store (same path, same `ANAMN_TEST_KEY`).
//!
//! NOTE: `context_flow` mutates process env, so it is the only test here
//! that touches `ANAMN_DB` / `ANAMN_TEST_KEY`.

mod common;

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread;

use anamn_core::recommend::{SUMMARY_MAX_CHARS, summarize};
use anamn_core::store::lifecycle::LifecycleRule;
use anamn_core::store::{Lifecycle, Store, now_secs};

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_anamn"))
}

fn tmp_db() -> common::TempPath {
    common::file("anamn-ctx")
}

/// The key every `run` here hands the CLI, so a test can open the same
/// store itself (packet 4 seeds a lifecycle tier the CLI has no flag for).
const CLI_KEY: &str = "wp2-cli-key";

fn run(db: &Path, args: &[&str]) -> (i32, String) {
    run_in_cfg(db, &db.with_extension("cfg"), args)
}

/// [`run`] with `XDG_CONFIG_HOME` pointed at a directory the caller filled
/// in, so the CLI resolves a `[lifecycle]` policy from
/// `<cfg>/anamn/config.toml`. The plain [`run`] passes a path that never
/// exists, which is "no config.toml", the default resolution.
fn run_in_cfg(db: &Path, cfg: &Path, args: &[&str]) -> (i32, String) {
    let out = Command::new(bin())
        .args(args)
        .env("ANAMN_DB", db)
        .env("XDG_CONFIG_HOME", cfg)
        .env("ANAMN_TEST_KEY", CLI_KEY)
        .env_remove("ANAMN_KEY")
        // A leaked harness must not reach the pack: `prefer-harness`
        // reorders rows and adds a note (#260).
        .env_remove("ANAMN_HARNESS")
        .env_remove("ANAMN_SESSION")
        .output()
        .expect("run anamn");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).to_string(),
    )
}

#[test]
fn context_flow_prefers_budget_abstains() {
    let db = tmp_db();

    for body in [
        "halcyon drumlin cartography atlas",
        "bramblewick lantern ledger juxtapose",
    ] {
        let (code, _) = run(&db, &["remember", "--text", body, "--facet", "idea"]);
        assert_eq!(code, 0);
    }

    // Relevant pack prefers the matching body.
    let (code, out) = run(
        &db,
        &["context", "--json", "where is the bramblewick ledger"],
    );
    assert_eq!(code, 0, "context must exit 0, got: {out}");
    let env: serde_json::Value = serde_json::from_str(&out).expect("envelope");
    assert_eq!(env["ok"], true);
    assert_eq!(env["schema"], 1);
    let items = env["data"]["items"].as_array().expect("items");
    assert!(!items.is_empty());
    assert_eq!(items[0]["body"], "bramblewick lantern ledger juxtapose");

    // Budget respected: used_chars within budget, bodies within used_chars.
    let (code, out) = run(&db, &["context", "--json", "--budget", "50", "bramblewick"]);
    assert_eq!(code, 0, "budget context must exit 0, got: {out}");
    let env: serde_json::Value = serde_json::from_str(&out).expect("envelope");
    let used = env["data"]["used_chars"].as_u64().expect("used_chars");
    assert!(used <= 50, "used {used} over budget 50");
    let total: usize = env["data"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["body"].as_str().unwrap().chars().count())
        .sum();
    assert!(total as u64 <= used);

    // Empty store abstains: exit 3, code abstained (not a failure).
    let empty_db = tmp_db();
    let (code, out) = run(&empty_db, &["context", "--json", "anything at all"]);
    assert_eq!(code, 3, "abstain must exit 3, got: {out}");
    let env: serde_json::Value = serde_json::from_str(&out).expect("envelope");
    assert_eq!(env["ok"], false);
    assert_eq!(env["error"]["code"], "abstained");

    let _ = std::fs::remove_file(&db);
    let _ = std::fs::remove_file(&empty_db);
}

#[test]
fn context_human_abstain_exits_3_with_the_code_once() {
    // P0b (#83): without --json the human line carries the code exactly
    // once (the bare reason is not re-prefixed) and the process exits 3
    // — abstention is "no memory", not breakage.
    let db = tmp_db();
    let out = Command::new(bin())
        .args(["context", "anything at all"])
        .env("ANAMN_DB", &db)
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env("ANAMN_TEST_KEY", "wp2-cli-key")
        .env_remove("ANAMN_KEY")
        .output()
        .expect("run anamn");
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    assert_eq!(out.status.code(), Some(3), "stderr: {err}");
    assert!(out.stdout.is_empty(), "human abstain writes no stdout");
    assert!(
        err.contains("anamn: error [abstained]:"),
        "human line names the code: {err}"
    );
    assert!(
        !err.contains("[abstained]: abstained"),
        "the code must not be printed twice: {err}"
    );
    let _ = std::fs::remove_file(&db);
}

#[test]
fn context_help_works() {
    let out = Command::new(bin())
        .args(["context", "--help"])
        .output()
        .expect("run anamn");
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(text.contains("--budget"));
}

// --- #270 / #280: the tier-aware default, `--detail`, and the config knob ---
//
// #270 made every packed item carry a deterministic summary of the stored
// body. Packet 4 (#280) replaced that default with a *tier-aware* one: the
// recorded lifecycle tier picks the detail, so `working` packs its body,
// `long-term` its summary, and `episodic` its body while the budget allows
// and its summary once it does not. A freshly written memory is `working`,
// so the CLI default now packs the body — a long body is no longer cut.
//
// Two escapes keep the old behaviour reachable, and both are pinned below:
//
// * `--detail` packs every stored body, byte for byte, whatever the tier;
// * `[lifecycle] packing = "summary"` in `config.toml` restores the #271
//   default exactly — every item its deterministic summary. The tests that
//   pinned the summary default now run under that knob, so their assertions
//   survive verbatim.

/// Over the 160-character summary cap, with a searchable marker the summary
/// keeps and trailing text the summary must leave unpacked.
const SUMMARY_LONG: &str = "the bramblewick lantern ledger sits under the cartographic atlas and every entry in it names a drumlin, a hollow, and the long survey line that crosses them both near the winter boundary, and the keeper walks it twice a season to check the entries against the ground itself";

fn envelope_of(out: &str) -> serde_json::Value {
    envelope(out)["data"].clone()
}

/// A config dir holding `anamn/config.toml`, so a run resolves the policy
/// there (`XDG_CONFIG_HOME`). The directory is a guarded scratch path: it is
/// cleared before use and removed on drop.
fn config_dir(tag: &str, body: &str) -> common::TempPath {
    let dir = common::dir(&format!("anamn-ctx-cfg-{tag}"));
    std::fs::create_dir_all(dir.join("anamn")).expect("mkdir anamn");
    std::fs::write(dir.join("anamn").join("config.toml"), body).expect("write config");
    dir
}

/// Record a lifecycle tier through the product API — the same store the CLI
/// opens, same path, same key. `remember` writes `working`; this is how a
/// fixture reaches the other two tiers before the CLI can move a memory
/// itself. The rule is recorded with the move, exactly as a `maintain` pass
/// records it.
fn seed_tier(db: &Path, id: &str, to: Lifecycle, rule: LifecycleRule) {
    let mut store = Store::open(db, CLI_KEY).expect("open the CLI's store");
    store
        .set_lifecycle(id, to, rule, now_secs())
        .unwrap_or_else(|e| panic!("set_lifecycle {id} -> {}: {e}", to.name()));
}

/// The `lifecycle` field of a `--json` item, or a panic naming the item.
fn lifecycle_of(item: &serde_json::Value) -> String {
    item["lifecycle"]
        .as_str()
        .unwrap_or_else(|| panic!("every packed item carries its recorded tier: {item}"))
        .to_string()
}

/// The plan's L3 safe stop, end to end: `[lifecycle] packing = "summary"`
/// in `config.toml` restores the pre-packet (#271) default **byte for
/// byte** — every item carries its deterministic summary — while `--detail`
/// still packs the stored body. These are the assertions the old
/// `context_packs_a_summary_by_default_and_the_body_with_detail` made about
/// the default; the default itself is the tier-aware one now, pinned by
/// `context_default_packs_a_working_body_verbatim` below.
#[test]
fn context_summary_config_restores_the_pre_packet_summary_default() {
    let db = tmp_db();
    let cfg = config_dir("summary", "[lifecycle]\npacking = \"summary\"\n");
    remember(&db, SUMMARY_LONG, &[]);

    let env = envelope_of(&run_in_cfg(&db, &cfg, &["context", "--json", "bramblewick"]).1);
    let items = env["items"].as_array().expect("items");
    assert_eq!(items.len(), 1, "one matching row: {env}");
    let packed = items[0]["body"].as_str().expect("body");
    assert_ne!(
        packed, SUMMARY_LONG,
        "the summary default must not be the full body"
    );
    assert!(
        packed.chars().count() < SUMMARY_LONG.chars().count(),
        "the summary must be shorter than the body"
    );
    assert_eq!(
        packed,
        summarize(SUMMARY_LONG).as_str(),
        "#271's deterministic summary, restored byte for byte"
    );
    // The summary, not the body, is what the budget measured.
    let used = env["used_chars"].as_u64().expect("used_chars");
    assert_eq!(
        used,
        packed.chars().count() as u64,
        "the summary counts against the budget: {env}"
    );

    // Deterministic: the same body packs the same text on a second run.
    let env2 = envelope_of(&run_in_cfg(&db, &cfg, &["context", "--json", "bramblewick"]).1);
    let packed2 = env2["items"][0]["body"].as_str().expect("body");
    assert_eq!(packed, packed2, "same body must yield the same summary");

    // The knob is a *packing* policy, not a tier: the row is still
    // `working`, and reading the tier never moved it.
    assert_eq!(lifecycle_of(&items[0]), "working", "{env}");

    // `--detail` packs the body itself, byte for byte — the flag beats the
    // file.
    let env =
        envelope_of(&run_in_cfg(&db, &cfg, &["context", "--json", "--detail", "bramblewick"]).1);
    let items = env["items"].as_array().expect("items");
    assert_eq!(
        items[0]["body"], SUMMARY_LONG,
        "--detail packs the full body"
    );
}

/// The new default, on the ranked path: a freshly written memory is
/// `working`, so the pack carries its **body** — not the #271 summary — and
/// a body over the summary cap is no longer cut.
#[test]
fn context_default_packs_a_working_body_verbatim() {
    let db = tmp_db();
    remember(&db, SUMMARY_LONG, &[]);
    assert!(
        SUMMARY_LONG.chars().count() > SUMMARY_MAX_CHARS,
        "fixture: the body is over the summary cap"
    );

    let env = envelope_of(&run(&db, &["context", "--json", "bramblewick"]).1);
    let items = env["items"].as_array().expect("items");
    assert_eq!(items.len(), 1, "one matching row: {env}");
    assert_eq!(lifecycle_of(&items[0]), "working", "a fresh write: {env}");
    assert_eq!(
        items[0]["body"], SUMMARY_LONG,
        "the default packs a working memory's body, not its summary"
    );
    // The body itself is what the budget measured.
    let used = env["used_chars"].as_u64().expect("used_chars");
    assert_eq!(
        used,
        SUMMARY_LONG.chars().count() as u64,
        "the body counts against the budget: {env}"
    );
    assert!(
        used <= env["budget"].as_u64().expect("budget"),
        "used_chars never runs past the budget: {env}"
    );

    // A body packed whole displaces nothing: no note on the JSON entry.
    let (code, out) = run(&db, &["context", "--json", "--explain", "bramblewick"]);
    assert_eq!(code, 0, "context --explain: {out}");
    let env = envelope(&out);
    let entry = &env["explain"][0];
    assert!(
        entry.get("summary_displaced").is_none(),
        "a working body is packed whole, so nothing stood in for it: {entry}"
    );

    // `--detail` is the same answer here — every stored body.
    let env = envelope_of(&run(&db, &["context", "--json", "--detail", "bramblewick"]).1);
    assert_eq!(
        env["items"][0]["body"], SUMMARY_LONG,
        "--detail packs the full body"
    );
}

/// The summary path's displacement accounting, under the knob that still
/// packs summaries: `summary_displaced` is exactly the body scalars the
/// summary left out, the `…` marker excluded.
#[test]
fn context_summary_config_records_what_the_summary_displaced() {
    let db = tmp_db();
    let cfg = config_dir("summary-explain", "[lifecycle]\npacking = \"summary\"\n");
    remember(&db, SUMMARY_LONG, &[]);

    // Summary path: the displacement is recorded, per packed hit, and it
    // is exactly the body characters the summary left out.
    let (code, out) = run_in_cfg(
        &db,
        &cfg,
        &["context", "--json", "--explain", "bramblewick"],
    );
    assert_eq!(code, 0, "context --explain: {out}");
    let env: serde_json::Value = envelope(&out);
    let items = env["data"]["items"].as_array().expect("items");
    let packed = items[0]["body"].as_str().expect("body");
    let entry = &env["explain"][0];
    let displaced = entry["summary_displaced"]
        .as_u64()
        .unwrap_or_else(|| panic!("summary path records the displacement: {entry}"));
    assert_eq!(
        displaced as usize,
        SUMMARY_LONG.chars().count() - (packed.chars().count() - 1),
        "displacement is the omitted body scalars, the marker excluded: {entry}"
    );
    assert!(
        packed.chars().count() <= SUMMARY_MAX_CHARS,
        "the summary never runs past the cap, marker included: {packed:?}"
    );
    assert!(
        packed.ends_with('…'),
        "a cut carries the marker: {packed:?}"
    );

    // `--detail` packs the body: nothing was displaced and no note exists.
    let (code, out) = run_in_cfg(
        &db,
        &cfg,
        &["context", "--json", "--explain", "--detail", "bramblewick"],
    );
    assert_eq!(code, 0, "context --detail --explain: {out}");
    let env: serde_json::Value = envelope(&out);
    let entry = &env["explain"][0];
    assert!(
        entry.get("summary_displaced").is_none(),
        "no displacement note on the --detail path: {entry}"
    );
}

/// The tier the default now decides: a `long-term` memory packs its
/// **summary** — the tier, not a packing mode, is what left the body out —
/// and `--detail` still returns that body byte for byte. Nothing about the
/// row's existence changes (the never-delete rule).
#[test]
fn context_default_packs_a_long_term_summary() {
    let db = tmp_db();
    let id = remember(&db, SUMMARY_LONG, &[]);
    seed_tier(&db, &id, Lifecycle::LongTerm, LifecycleRule::ReuseEvidence);

    let (code, out) = run(&db, &["context", "--json", "--explain", "bramblewick"]);
    assert_eq!(code, 0, "context --explain: {out}");
    let env = envelope(&out);
    let items = env["data"]["items"].as_array().expect("items");
    assert_eq!(items.len(), 1, "one matching row: {env}");
    assert_eq!(lifecycle_of(&items[0]), "long-term", "{env}");
    let packed = items[0]["body"].as_str().expect("body");
    assert_eq!(
        packed,
        summarize(SUMMARY_LONG).as_str(),
        "a long-term memory packs its deterministic summary"
    );
    assert!(
        packed.chars().count() < SUMMARY_LONG.chars().count(),
        "the summary is shorter than the stored body"
    );
    // The summary path's accounting is the same here: what the summary left
    // out is reported, even though the tier rather than the mode chose it.
    assert_eq!(
        env["explain"][0]["summary_displaced"],
        (SUMMARY_LONG.chars().count() - (packed.chars().count() - 1)) as u64,
        "the omitted body scalars are reported: {out}"
    );
    // The text that was packed is what the budget measured.
    assert_eq!(
        env["data"]["used_chars"].as_u64().expect("used_chars"),
        packed.chars().count() as u64,
        "{env}"
    );

    // The body is not lost to the tier: `--detail` returns it verbatim.
    let env = envelope_of(&run(&db, &["context", "--json", "--detail", "bramblewick"]).1);
    assert_eq!(
        env["items"][0]["body"], SUMMARY_LONG,
        "--detail returns the stored body of a long-term memory"
    );
}

/// Three long bodies over the summary cap, one per tier. The fixtures below
/// pack them on the `--entity` path, which is a curated, id-ordered set: a
/// ranked pack abstains when the top two relevance values sit within 5%
/// (`weak score gap`), and the question here is the tier policy, not
/// ranking.
const TIER_WORKING: &str = "the bramblewick lantern ledger sits under the cartographic atlas and every entry in it names a drumlin, a hollow, and the long survey line that crosses both near the winter boundary, and the keeper walks that line twice a season";
const TIER_EPISODIC: &str = "the cartographic atlas keeps a marginal note on the drumlin hollow where the winter boundary crosses the long survey line, written in a hand the keeper recognizes from the ledger of the season before the lantern was hung";
const TIER_LONG: &str = "the long survey line that the keeper walked in the winter season runs from the drumlin hollow to the lantern, and the ledger records every season it was checked against the ground and against the boundary stones";

/// One pack, three tiers, each at its own detail: `working` carries its
/// body, `long-term` its summary, and `episodic` its body while the budget
/// allows. Every item reports the recorded tier that decided it.
#[test]
fn context_packs_each_tier_at_its_own_detail() {
    let db = tmp_db();
    let working = remember(&db, TIER_WORKING, &["--tag", "entity:shelf"]);
    let episodic = remember(&db, TIER_EPISODIC, &["--tag", "entity:shelf"]);
    let long = remember(&db, TIER_LONG, &["--tag", "entity:shelf"]);
    seed_tier(
        &db,
        &episodic,
        Lifecycle::Episodic,
        LifecycleRule::QuietSession,
    );
    seed_tier(
        &db,
        &long,
        Lifecycle::LongTerm,
        LifecycleRule::ReuseEvidence,
    );

    let (code, out) = run(&db, &["context", "--json", "--entity", "shelf"]);
    assert_eq!(code, 0, "context --entity: {out}");
    let env = envelope(&out);
    let items = env["data"]["items"].as_array().expect("items");
    assert_eq!(items.len(), 3, "all three rows are curated in: {env}");
    let mut seen: std::collections::BTreeMap<String, (String, String)> = Default::default();
    for item in items {
        seen.insert(
            item["id"].as_str().expect("id").to_string(),
            (
                lifecycle_of(item),
                item["body"].as_str().expect("body").to_string(),
            ),
        );
    }
    let (working_tier, working_text) = &seen[&working];
    assert_eq!(working_tier, "working", "{env}");
    assert_eq!(
        working_text, TIER_WORKING,
        "a working memory packs its body"
    );
    let (episodic_tier, episodic_text) = &seen[&episodic];
    assert_eq!(episodic_tier, "episodic", "{env}");
    assert_eq!(
        episodic_text, TIER_EPISODIC,
        "an episodic memory packs its body while the budget allows"
    );
    let (long_tier, long_text) = &seen[&long];
    assert_eq!(long_tier, "long-term", "{env}");
    assert_eq!(
        long_text,
        &summarize(TIER_LONG),
        "a long-term memory packs its summary"
    );

    // The budget still bounds the pack, and it is the packed text — not the
    // stored bodies — that was measured.
    let used = env["data"]["used_chars"].as_u64().expect("used_chars");
    let budget = env["data"]["budget"].as_u64().expect("budget");
    assert!(used <= budget, "used {used} over budget {budget}");
    let packed: u64 = items
        .iter()
        .map(|i| i["body"].as_str().unwrap().chars().count() as u64)
        .sum();
    assert!(
        packed <= used,
        "packed text {packed} over used_chars {used}: {env}"
    );
}

/// `episodic` is the budget-aware tier: a body too long for what is left is
/// not dropped, it is packed as its summary. One row's pack leaves the
/// whole budget free, so "the remaining budget" is the budget here.
#[test]
fn context_episodic_body_over_budget_packs_its_summary() {
    let db = tmp_db();
    let id = remember(&db, SUMMARY_LONG, &[]);
    seed_tier(&db, &id, Lifecycle::Episodic, LifecycleRule::QuietSession);

    let body = SUMMARY_LONG.chars().count();
    let summary = summarize(SUMMARY_LONG).chars().count();
    let budget = summary + 1;
    assert!(
        summary < body,
        "fixture: the summary must be shorter than the body (summary {summary}, body {body})"
    );
    assert!(
        body > budget && summary <= budget,
        "fixture: the body must not fit and the summary must (body {body}, summary {summary}, budget {budget})"
    );
    let budget = budget.to_string();

    let (code, out) = run(
        &db,
        &["context", "--json", "--budget", &budget, "bramblewick"],
    );
    assert_eq!(code, 0, "context: {out}");
    let env = envelope(&out);
    let items = env["data"]["items"].as_array().expect("items");
    assert_eq!(
        items.len(),
        1,
        "the over-budget episodic row is packed as its summary, not dropped: {env}"
    );
    assert_eq!(lifecycle_of(&items[0]), "episodic", "{env}");
    assert_eq!(
        items[0]["body"],
        summarize(SUMMARY_LONG),
        "the body does not fit, so the summary stands in: {env}"
    );
    let used = env["data"]["used_chars"].as_u64().expect("used_chars");
    assert_eq!(used, summary as u64, "{env}");
    assert!(
        used <= budget.parse::<u64>().unwrap(),
        "used_chars never runs past the budget: {env}"
    );

    // `--detail` has no smaller form to fall back on, so the same row is
    // dropped exactly as any over-budget body: the tier saved it, the
    // budget did not change.
    let (code, out) = run(
        &db,
        &[
            "context",
            "--json",
            "--detail",
            "--budget",
            &budget,
            "bramblewick",
        ],
    );
    assert_eq!(code, 0, "context --detail: {out}");
    let env = envelope(&out);
    assert!(
        env["data"]["items"].as_array().expect("items").is_empty(),
        "the stored body does not fit, so --detail packs nothing: {env}"
    );
    assert_eq!(
        env["data"]["used_chars"], 0,
        "an empty pack measured nothing: {env}"
    );
}

/// `--detail` packs every stored body, whatever the recorded tier — it is a
/// packing mode, not a tier filter, and the recorded tiers are still
/// reported beside the bodies they no longer shorten.
#[test]
fn context_detail_packs_every_body_regardless_of_tier() {
    let db = tmp_db();
    let working = remember(&db, TIER_WORKING, &["--tag", "entity:shelf"]);
    let episodic = remember(&db, TIER_EPISODIC, &["--tag", "entity:shelf"]);
    let long = remember(&db, TIER_LONG, &["--tag", "entity:shelf"]);
    seed_tier(
        &db,
        &episodic,
        Lifecycle::Episodic,
        LifecycleRule::QuietSession,
    );
    seed_tier(
        &db,
        &long,
        Lifecycle::LongTerm,
        LifecycleRule::ReuseEvidence,
    );

    let (code, out) = run(&db, &["context", "--json", "--detail", "--entity", "shelf"]);
    assert_eq!(code, 0, "context --detail --entity: {out}");
    let env = envelope(&out);
    let items = env["data"]["items"].as_array().expect("items");
    assert_eq!(items.len(), 3, "{env}");
    for (id, body, tier) in [
        (&working, TIER_WORKING, "working"),
        (&episodic, TIER_EPISODIC, "episodic"),
        (&long, TIER_LONG, "long-term"),
    ] {
        let item = items
            .iter()
            .find(|i| i["id"] == id.as_str())
            .unwrap_or_else(|| panic!("{id} is packed: {env}"));
        assert_eq!(
            item["body"], body,
            "--detail packs the stored body of a {tier} memory"
        );
        assert_eq!(lifecycle_of(item), tier, "{env}");
    }
    let used: u64 = items
        .iter()
        .map(|i| i["body"].as_str().unwrap().chars().count() as u64)
        .sum();
    assert_eq!(
        env["data"]["used_chars"].as_u64().expect("used_chars"),
        used,
        "every stored body was packed and measured: {env}"
    );
    assert!(used <= env["data"]["budget"].as_u64().expect("budget"));
}

/// The human line reports the same displacement under the knob, and prints
/// the summary rather than the body.
#[test]
fn context_summary_config_human_explain_line_reports_the_displacement() {
    let db = tmp_db();
    let cfg = config_dir("summary-human", "[lifecycle]\npacking = \"summary\"\n");
    remember(&db, SUMMARY_LONG, &[]);

    let (code, out) = run_in_cfg(&db, &cfg, &["context", "--explain", "bramblewick"]);
    assert_eq!(code, 0, "context --explain: {out}");
    let line = out
        .lines()
        .find(|l| l.starts_with("  explain: "))
        .unwrap_or_else(|| panic!("human output carries the explain line: {out}"));
    assert!(
        line.contains("summary-packed="),
        "the human line reports the displacement too: {out}"
    );
    assert!(
        !out.contains(SUMMARY_LONG),
        "the human pack prints the summary, not the full body: {out}"
    );
}

/// The 161-scalar false zero, end to end: the pack never runs past the cap
/// (marker included) and `summary_displaced` counts the dropped body
/// scalars, not the length delta.
#[test]
fn context_summary_config_caps_the_summary_with_the_marker_inside() {
    let db = tmp_db();
    let cfg = config_dir("summary-cap", "[lifecycle]\npacking = \"summary\"\n");
    // A searchable token, then 149 spaceless scalars: 161 in all, one over
    // the cap, with no whitespace to cut back to. The old pack emitted 161
    // scalars — the body's own length — and reported a displacement of 0.
    let body = format!("bramblewick-{}", "z".repeat(149));
    assert_eq!(body.chars().count(), 161, "fixture: cap + 1 scalars");
    remember(&db, &body, &[]);

    let (code, out) = run_in_cfg(
        &db,
        &cfg,
        &["context", "--json", "--explain", "bramblewick"],
    );
    assert_eq!(code, 0, "context --explain: {out}");
    let env = envelope(&out);
    let packed = env["data"]["items"][0]["body"]
        .as_str()
        .expect("packed body");
    assert_eq!(
        packed.chars().count(),
        SUMMARY_MAX_CHARS,
        "the marker is inside the cap: {packed:?}"
    );
    assert!(packed.ends_with('…'), "capped text carries the marker");
    assert!(
        body.starts_with(&packed[..packed.len() - '…'.len_utf8()]),
        "the summary is the body's own prefix: {packed:?}"
    );
    assert_eq!(
        env["explain"][0]["summary_displaced"], 2,
        "the two dropped body scalars: {out}"
    );
    // The human line states the same count.
    let (code, out) = run_in_cfg(&db, &cfg, &["context", "--explain", "bramblewick"]);
    assert_eq!(code, 0, "context --explain: {out}");
    assert!(
        out.contains("summary-packed=2"),
        "the human line reports the dropped scalars: {out}"
    );
}

/// A memory the summary packs unchanged reports nothing: `--explain` on a
/// short body is exactly the pre-#270 output, JSON and human alike — true
/// under both packing modes, since a short body *is* its own summary.
#[test]
fn context_short_body_displaces_nothing() {
    let db = tmp_db();
    let short = "bramblewick lantern ledger";
    assert!(short.chars().count() <= SUMMARY_MAX_CHARS);
    remember(&db, short, &[]);

    let (code, out) = run(&db, &["context", "--json", "--explain", "bramblewick"]);
    assert_eq!(code, 0, "context --explain: {out}");
    let env = envelope(&out);
    assert_eq!(
        env["data"]["items"][0]["body"], short,
        "a short body packs unchanged: {out}"
    );
    let entry = &env["explain"][0];
    assert!(
        entry.get("summary_displaced").is_none(),
        "nothing was displaced, so no field is emitted: {entry}"
    );

    let (code, out) = run(&db, &["context", "--explain", "bramblewick"]);
    assert_eq!(code, 0, "context --explain: {out}");
    assert!(
        !out.contains("summary-packed="),
        "nothing was displaced, so the human token is absent: {out}"
    );
}

/// `--detail` packs the body in the human output too, and reports nothing.
#[test]
fn context_human_detail_packs_the_body_and_reports_nothing() {
    let db = tmp_db();
    remember(&db, SUMMARY_LONG, &[]);

    let (code, out) = run(&db, &["context", "--explain", "--detail", "bramblewick"]);
    assert_eq!(code, 0, "context --detail --explain: {out}");
    assert!(
        out.contains(SUMMARY_LONG),
        "the human pack prints the full body: {out}"
    );
    assert!(
        !out.contains("summary-packed="),
        "--detail displaces nothing: {out}"
    );
}

// --- #260: `context --semantic` honours `--facet` / `--tag` ---
//
// On the arm's own path the filters narrow the candidate set *before* the
// bodies are embedded, so a row they exclude is never a scored candidate
// and never paid for. The BM25 fallback keeps the lexical path's behaviour,
// neighbour expansion included, so these fixtures assert only what they
// exercise. The stub below records how many inputs each embeddings call
// carried, which is what makes the pre-embed ordering — and the absence of
// a call — observable.

fn envelope(out: &str) -> serde_json::Value {
    serde_json::from_str(out).expect("envelope")
}

/// `remember --text`, returning the new id.
fn remember(db: &std::path::Path, text: &str, extra: &[&str]) -> String {
    let mut args = vec!["remember", "--json", "--text", text];
    args.extend_from_slice(extra);
    let (code, out) = run(db, &args);
    assert_eq!(code, 0, "remember {text:?}: {out}");
    envelope(&out)["data"]["id"]
        .as_str()
        .expect("remember returns an id")
        .to_string()
}

/// The packed bodies, sorted: the tests assert membership, not order.
fn bodies(env: &serde_json::Value) -> Vec<String> {
    let mut out: Vec<String> = env["data"]["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|i| i["body"].as_str().expect("body").to_string())
        .collect();
    out.sort();
    out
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

/// Read one request's body in full (`Content-Length`). Replying with an
/// unread body still in the socket risks a reset on the client side.
fn read_body(s: &mut TcpStream) -> Option<Vec<u8>> {
    let mut req = Vec::new();
    let mut buf = [0u8; 4096];
    let mut header_end = None;
    while let Ok(n) = s.read(&mut buf) {
        if n == 0 {
            break;
        }
        req.extend_from_slice(&buf[..n]);
        if let Some(pos) = req.windows(4).position(|w| w == b"\r\n\r\n") {
            header_end = Some(pos + 4);
            break;
        }
        if req.len() > 16384 {
            break;
        }
    }
    let header_end = header_end?;
    let content_len: usize = String::from_utf8_lossy(&req[..header_end])
        .lines()
        .skip(1)
        .filter_map(|l| l.split_once(':'))
        .find_map(|(k, v)| {
            k.trim()
                .eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse().unwrap_or(0))
        })
        .unwrap_or(0);
    while req.len() < header_end + content_len {
        match s.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => req.extend_from_slice(&buf[..n]),
        }
    }
    Some(req[header_end..].to_vec())
}

/// A loopback OpenAI-compatible `/embeddings` stub: one vector per input,
/// with the input count of every call recorded. No network beyond loopback.
fn embed_stub() -> (String, Arc<Mutex<Vec<usize>>>) {
    let (port, calls) = embed_stub_bound("127.0.0.1");
    (format!("http://127.0.0.1:{port}"), calls)
}

/// The same stub on an explicit bind address, returning the port so a
/// caller can point a URL it built itself at it (#265).
fn embed_stub_bound(bind: &str) -> (u16, Arc<Mutex<Vec<usize>>>) {
    let listener = std::net::TcpListener::bind((bind, 0)).expect("bind");
    let addr = listener.local_addr().expect("addr");
    let calls: Arc<Mutex<Vec<usize>>> = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&calls);
    thread::spawn(move || {
        for incoming in listener.incoming().take(8) {
            let Ok(mut s) = incoming else { continue };
            let Some(body) = read_body(&mut s) else {
                continue;
            };
            let inputs = serde_json::from_slice::<serde_json::Value>(&body)
                .ok()
                .and_then(|v| v["input"].as_array().map(|a| a.len()))
                .expect("an embeddings request carries input[]");
            seen.lock().expect("stub lock").push(inputs);
            let data: Vec<serde_json::Value> = (0..inputs)
                .map(|_| serde_json::json!({"embedding": [1.0, 0.0]}))
                .collect();
            let payload = serde_json::json!({"data": data}).to_string();
            let _ = write!(
                s,
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{payload}",
                payload.len()
            );
            let _ = s.flush();
            let _ = s.shutdown(std::net::Shutdown::Write);
        }
    });
    (addr.port(), calls)
}

#[test]
fn context_semantic_filters_before_embedding() {
    let db = tmp_db();
    let alpha = remember(
        &db,
        "bramblewick ledger alpha",
        // `project` is `remember`'s default facet, so the facet test needs
        // one only this row carries.
        &["--facet", "ledgerkeep", "--tag", "keepme"],
    );
    let beta = remember(&db, "bramblewick ledger beta", &[]);
    let (url, calls) = embed_stub();

    // Unfiltered, both bodies are candidates and both are packed: pinning
    // the arm's behaviour when no filter is asked for.
    let (code, out) = run(
        &db,
        &[
            "context",
            "--json",
            "--semantic",
            &url,
            "bramblewick ledger",
        ],
    );
    assert_eq!(code, 0, "unfiltered semantic pack: {out}");
    let env = envelope(&out);
    assert_eq!(env["data"]["semantic"], "ran");
    assert_eq!(env["data"]["semantic_candidates"], 2);
    assert_eq!(
        bodies(&env),
        vec!["bramblewick ledger alpha", "bramblewick ledger beta"]
    );
    assert_eq!(
        calls.lock().expect("calls").as_slice(),
        &[3],
        "question + 2 candidates"
    );

    // `--tag`: the untagged body is not a candidate at all, so it cannot
    // be scored, packed or reported — and one body fewer is embedded.
    let (code, out) = run(
        &db,
        &[
            "context",
            "--json",
            "--explain",
            "--semantic",
            &url,
            "--tag",
            "keepme",
            "bramblewick ledger",
        ],
    );
    assert_eq!(code, 0, "tag-filtered semantic pack: {out}");
    let env = envelope(&out);
    assert_eq!(bodies(&env), vec!["bramblewick ledger alpha"]);
    assert_eq!(env["data"]["semantic_candidates"], 1);
    assert_eq!(
        calls.lock().expect("calls").as_slice(),
        &[3, 2],
        "the filtered set is what gets embedded: question + 1 candidate"
    );
    let notes = all_notes(&env);
    assert!(notes.contains(&"tag-filter".to_string()), "{env}");
    assert!(
        !notes.contains(&"facet-filter".to_string()),
        "only the filter that was asked for is reported: {env}"
    );
    assert!(
        !env["explain"]
            .as_array()
            .expect("explain")
            .iter()
            .any(|e| e["id"] == beta.as_str()),
        "a filtered-out row is unreachable, not merely unlabelled: {env}"
    );

    // `--facet`, the same way.
    let (code, out) = run(
        &db,
        &[
            "context",
            "--json",
            "--explain",
            "--semantic",
            &url,
            "--facet",
            "ledgerkeep",
            "bramblewick ledger",
        ],
    );
    assert_eq!(code, 0, "facet-filtered semantic pack: {out}");
    let env = envelope(&out);
    assert_eq!(bodies(&env), vec!["bramblewick ledger alpha"]);
    assert_eq!(env["data"]["semantic_candidates"], 1);
    assert_eq!(calls.lock().expect("calls").as_slice(), &[3, 2, 2]);
    let notes = all_notes(&env);
    assert!(notes.contains(&"facet-filter".to_string()), "{env}");
    assert!(!notes.contains(&"tag-filter".to_string()), "{env}");
    assert!(
        !env["explain"]
            .as_array()
            .expect("explain")
            .iter()
            .any(|e| e["id"] == beta.as_str()),
        "{env}"
    );
    assert!(
        env["explain"]
            .as_array()
            .expect("explain")
            .iter()
            .any(|e| e["id"] == alpha.as_str()),
        "the eligible row is the one that was scored: {env}"
    );

    // A filter nothing carries abstains, and pays for no embedding at all.
    let (code, out) = run(
        &db,
        &[
            "context",
            "--json",
            "--semantic",
            &url,
            "--tag",
            "nosuchtag",
            "bramblewick ledger",
        ],
    );
    assert_eq!(code, 3, "no eligible row abstains: {out}");
    assert_eq!(envelope(&out)["error"]["code"], "abstained");
    assert_eq!(
        calls.lock().expect("calls").len(),
        3,
        "an empty candidate set embeds nothing"
    );

    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", db.display()));
    }
}

#[test]
fn context_semantic_fallback_still_applies_the_filters() {
    // The endpoint is closed, so the arm falls back to BM25. The fallback
    // keeps the lexical path's behaviour: the filter picks the candidates,
    // while its one-hop neighbour expansion is not filtered (nothing here
    // is linked, so this fixture proves only the former).
    let db = tmp_db();
    let alpha = remember(
        &db,
        "bramblewick ledger alpha",
        &["--facet", "project", "--tag", "keepme"],
    );
    let beta = remember(&db, "bramblewick ledger beta", &[]);
    let (code, out) = run(
        &db,
        &[
            "context",
            "--json",
            "--explain",
            "--semantic",
            "http://127.0.0.1:1",
            "--tag",
            "keepme",
            "bramblewick ledger",
        ],
    );
    assert_eq!(code, 0, "fallback pack: {out}");
    let env = envelope(&out);
    assert_eq!(env["data"]["semantic"], "fallback");
    assert_eq!(bodies(&env), vec!["bramblewick ledger alpha"]);
    assert!(all_notes(&env).contains(&"tag-filter".to_string()), "{env}");
    assert!(
        !env["explain"]
            .as_array()
            .expect("explain")
            .iter()
            .any(|e| e["id"] == beta.as_str()),
        "the untagged row stays out on the fallback path: {env}"
    );
    assert!(
        env["explain"]
            .as_array()
            .expect("explain")
            .iter()
            .any(|e| e["id"] == alpha.as_str()),
        "the tagged row is what the fallback packed: {env}"
    );

    let _ = std::fs::remove_file(&db);
}

#[test]
fn context_semantic_embeds_nothing_when_the_filter_empties_the_candidates() {
    // The query's only lexical match is a row the filter excludes, so the
    // candidate set is empty even though the filtered live set is not: no
    // candidate means no embedding round trip, not a lone question POST.
    let db = tmp_db();
    let untagged = remember(&db, "bramblewick ledger untagged", &[]);
    remember(&db, "quillfeather cipher row", &["--tag", "keepme"]);
    let (url, calls) = embed_stub();

    let (code, out) = run(
        &db,
        &[
            "context",
            "--json",
            "--semantic",
            &url,
            "--tag",
            "keepme",
            "bramblewick ledger",
        ],
    );
    assert_eq!(code, 3, "the filter leaves no candidate: {out}");
    let env = envelope(&out);
    assert_eq!(env["error"]["code"], "abstained");
    let seen = calls.lock().expect("calls").clone();
    assert_eq!(
        seen.len(),
        0,
        "no candidate may be embedded, the stub saw {seen:?}"
    );
    assert!(
        !out.contains(&untagged),
        "the excluded row is not reported either: {out}"
    );

    let _ = std::fs::remove_file(&db);
}

#[test]
fn context_semantic_refuses_a_cleartext_non_loopback_base() {
    // #265: the embeddings arm obeys the same transport rule as every LLM
    // call (P1a, #182) — a cleartext non-loopback base would put the
    // question and the candidate bodies (up to `--semantic-candidates`) on
    // the wire in the clear. The refusal lands in the CLI, before the arm
    // is called: an error raised inside the embedder would be swallowed by
    // the BM25 fallback in core, which still exits 0 — a guard whose error
    // a fallback absorbs is not a guard.
    let db = tmp_db();
    remember(&db, "bramblewick ledger alpha", &[]);

    // The refused base is a socket that really answers: `127.1` is the
    // historical shorthand for `127.0.0.1`, which the transport rule
    // refuses because it accepts only an *exact* loopback host
    // (`127.0.0.1` / `localhost` / `::1`, no tricks), while the resolver
    // still maps it onto the loopback stub below. Zero recorded calls
    // therefore means "never sent", not "never arrived". A genuinely
    // remote clear base is covered further down.
    let (port, calls) = embed_stub_bound("127.0.0.1");
    let remote = format!("http://127.1:{port}");
    assert_ne!(
        remote,
        format!("http://127.0.0.1:{port}"),
        "the refused fixture must not be the exact-loopback base the rule accepts"
    );

    let (code, out) = run(
        &db,
        &[
            "context",
            "--json",
            "--semantic",
            &remote,
            "bramblewick ledger",
        ],
    );
    assert_eq!(code, 1, "a cleartext non-loopback base is refused: {out}");
    let env = envelope(&out);
    assert_eq!(env["ok"], false);
    assert_eq!(env["error"]["code"], "invalid");
    let msg = env["error"]["message"].as_str().expect("message");
    assert!(
        msg.contains("semantic: refuse cleartext HTTP to a non-loopback host"),
        "the message names the arm and the rule: {msg}"
    );
    assert!(msg.contains(&remote), "the message names the base: {msg}");
    assert!(msg.contains("https://"), "the message names the fix: {msg}");
    assert!(
        msg.ends_with("(transport: refused)"),
        "the refusal names the transport class, as the LLM path's does: {msg}"
    );
    assert!(
        calls.lock().expect("calls").is_empty(),
        "a refused transport sends nothing — not even a fallback request"
    );

    // The human path refuses identically: exit 1, message on stderr, no
    // envelope.
    let out = Command::new(bin())
        .args(["context", "--semantic", &remote, "bramblewick ledger"])
        .env("ANAMN_DB", &db)
        .env("ANAMN_TEST_KEY", "wp2-cli-key")
        .env_remove("ANAMN_KEY")
        .env_remove("ANAMN_HARNESS")
        .env_remove("ANAMN_SESSION")
        .output()
        .expect("run anamn");
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    assert_eq!(out.status.code(), Some(1), "stderr: {err}");
    assert!(
        err.contains("refuse cleartext HTTP to a non-loopback host"),
        "stderr: {err}"
    );
    assert!(out.stdout.is_empty(), "a refused run packs nothing");
    assert!(calls.lock().expect("calls").is_empty(), "still no request");

    // An address that would otherwise hang (TEST-NET-2 is unroutable) is
    // refused just as fast: the refusal is the CLI guard, not a connection
    // that happened to fail.
    let started = std::time::Instant::now();
    let (code, out) = run(
        &db,
        &[
            "context",
            "--json",
            "--semantic",
            "http://198.51.100.7/v1",
            "bramblewick ledger",
        ],
    );
    assert_eq!(code, 1, "an unroutable cleartext base is refused: {out}");
    let elapsed = started.elapsed();
    assert!(
        elapsed < std::time::Duration::from_secs(5),
        "the guard must fail before the request, took {elapsed:?}"
    );

    // Loopback `http://` is still accepted — and really used.
    let (local, local_calls) = embed_stub();
    let (code, out) = run(
        &db,
        &[
            "context",
            "--json",
            "--semantic",
            &local,
            "bramblewick ledger",
        ],
    );
    assert_eq!(code, 0, "loopback http still runs the arm: {out}");
    assert_eq!(envelope(&out)["data"]["semantic"], "ran");
    assert_eq!(
        local_calls.lock().expect("calls").as_slice(),
        &[2],
        "question + 1 candidate"
    );

    // `https://` clears the guard; the connection to the closed port 1 then
    // fails, so the arm falls back as before.
    let (code, out) = run(
        &db,
        &[
            "context",
            "--json",
            "--semantic",
            "https://127.0.0.1:1",
            "bramblewick ledger",
        ],
    );
    assert_eq!(code, 0, "https is not refused: {out}");
    assert_eq!(envelope(&out)["data"]["semantic"], "fallback");
    assert!(
        !out.contains("refuse cleartext"),
        "https must not be refused: {out}"
    );

    // A reachable-but-broken endpoint keeps its documented fallback.
    let (code, out) = run(
        &db,
        &[
            "context",
            "--json",
            "--semantic",
            "http://127.0.0.1:1",
            "bramblewick ledger",
        ],
    );
    assert_eq!(
        code, 0,
        "a broken loopback endpoint still falls back: {out}"
    );
    assert_eq!(envelope(&out)["data"]["semantic"], "fallback");

    let _ = std::fs::remove_file(&db);
}
