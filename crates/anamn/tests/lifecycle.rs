//! Lifecycle tiers at the CLI (packet 4, #280): the gauge the dry run
//! agrees with, the `--apply` gate, never-delete, and the packing switch.
//!
//! The clock is the one fixture input no command can set. `remember` writes
//! `created_at = now`, `context --record` stamps `serve_log.packed_at = now`,
//! and `feedback`/`link` stamp their own tables — nothing takes a `--at`,
//! and the rules read `now_secs()` as the CLI sees it. So the fixture writes
//! the *facts* through the commands (a served body, a link, two ratings, a
//! plain write) and then shifts those recorded timestamps with one raw
//! SQLCipher pass, the same `raw` view `token_store` opens for state a
//! command claims not to have changed. Every tier change afterwards is
//! recorded by `maintain --apply`, and every assertion is a CLI run plus its
//! JSON: no test here writes a tier by hand, so a move the tests observe is
//! a move the product decided.
//!
//! `crates/anamn/tests/context.rs` owns the packing *detail* fixtures that
//! seed a tier through `Store`; this file owns the pass, the gauge, the
//! apply gate, never-delete, and the refusal of an unknown packing mode.

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;

use anamn_core::recommend::{SUMMARY_MAX_CHARS, summarize};
use anamn_core::store::now_secs;
use rusqlite::Connection;
use serde_json::{Value, json};

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_anamn"))
}

fn tmp_db(tag: &str) -> common::TempPath {
    common::file(&format!("anamn-life-cli-{tag}"))
}

/// The key every run here hands the CLI — and the one the raw pass opens
/// the store with, so the fixture's clock shift lands in the store the CLI
/// reads next.
const KEY: &str = "test-key-wp1a";

const DAY: i64 = 86_400;

/// The age the rules put a row past its session with (`quiet-session`), and
/// the age that has aged reuse evidence out (`reuse-stale`). Both are days
/// away from the 7/30-day boundaries, so no assertion here can straddle one.
const AGED: i64 = 40 * DAY;
const STALE: i64 = 90 * DAY;

// The fixture bodies, written through `remember`. Each is over the
// 160-scalar summary cap, so a summary really displaces text, and each
// carries a word no other body has: that is the token a test queries and
// searches by. Uniform bodies would trip `maintain`'s near-duplicate scan
// (Jaccard 0.85), which on `--apply` is a *deletion* — a different packet's
// behaviour, and exactly what these tests must not accidentally exercise.

const FRESH_BODY: &str = "kepler vial shelves eighty lanterns along the north quay while the tide ledger tallies salt, rope, and a dozen unopened crates of brass fittings from the early winter convoy";
const SERVED_BODY: &str = "marrowgate cistern logs the pump cycle hourly and the surveyor annotates every draw with the wind direction, the barometer reading, and a short note about cavitation in the rising main";
const LINKED_BODY: &str = "bellwether chandlery stocks tarred twine, iron thimbles, and a drawer of mismatched buttons; the clerk prices each item by weight and chalks the running total on a slate beside the door";
const ANCHOR_BODY: &str = "harrierstone quarry face shifts a hand's width with every thaw and the shot firer marks the new cracks in whitewash before the crews return to the lower bench with their sledges and a fresh roll of fuse";
const RATED_BODY: &str = "orpiment kiln schedule rotates the firing order every third day so the glaze cures evenly; the potter notes the humidity, the cone number, and whether the kiln door whistled at peak";
const AGED_BODY: &str = "vellum orchard pruning chart marks the espalier arms by season and the grower ties a coloured thread to each spur that fruited twice in the same year, so the winter prune never cuts back a spur the tree has already proved";
const DECAY_BODY: &str = "quintain millwheel repair memo lists the cracked spokes, the worn pit gear, and the day the wheel last turned freely under load; the miller initials each line as the work is finished";

/// The CLI against `db`, with the config home the caller controls and the
/// harness env scrubbed (a leaked `ANAMN_HARNESS` reorders packs and
/// promotes rows into other trust tiers).
fn run_in_cfg(db: &Path, cfg: &Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(bin())
        .args(args)
        .env("ANAMN_DB", db)
        .env("XDG_CONFIG_HOME", cfg)
        .env("ANAMN_TEST_KEY", KEY)
        .env("ANAMN_TEST_KEYSTORE", "off")
        .env_remove("ANAMN_KEY")
        .env_remove("ANAMN_HARNESS")
        .env("ANAMN_DOCTOR_PROBE", "off")
        .env_remove("ANAMN_EXTRACT_PROVIDER")
        .env_remove("ANAMN_EXTRACT_BASE_URL")
        .env_remove("ANAMN_SESSION")
        .output()
        .expect("run anamn");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

/// The default run: `XDG_CONFIG_HOME` names a path that is never created,
/// which is "no config.toml" — the packing default and an empty policy.
fn run(db: &Path, args: &[&str]) -> (i32, String, String) {
    run_in_cfg(db, &db.with_extension("cfg"), args)
}

fn envelope(out: &str) -> Value {
    serde_json::from_str(out).expect("stdout must be the JSON envelope")
}

/// Run, require exit 0 and `ok: true`, return `data`.
fn data(db: &Path, args: &[&str]) -> Value {
    let (code, out, err) = run(db, args);
    assert_eq!(code, 0, "anamn {} failed: {err}{out}", args.join(" "));
    let env = envelope(&out);
    assert_eq!(env["ok"], json!(true), "{out}");
    env["data"].clone()
}

/// `remember --text`, returning the new id.
fn remember(db: &Path, body: &str) -> String {
    let id = data(db, &["remember", "--json", "--text", body])["id"]
        .as_str()
        .expect("remember returns an id")
        .to_string();
    assert!(
        body.chars().count() > SUMMARY_MAX_CHARS,
        "fixture: every body is over the {SUMMARY_MAX_CHARS}-scalar summary cap"
    );
    id
}

fn profile(db: &Path) -> Value {
    data(db, &["profile", "--json"])
}

fn doctor(db: &Path) -> Value {
    data(db, &["doctor", "--json"])
}

/// `maintain`'s dry run — the default, and the only mode without `--apply`.
fn maintain(db: &Path) -> Value {
    data(db, &["maintain", "--json"])
}

fn maintain_apply(db: &Path) -> Value {
    data(db, &["maintain", "--apply", "--json"])
}

/// `XDG_CONFIG_HOME` holding `anamn/config.toml`, so a run resolves the
/// packing policy there. A guarded scratch path: cleared before use,
/// removed on drop.
fn config_dir(tag: &str, body: &str) -> common::TempPath {
    let dir = common::dir(&format!("anamn-life-cfg-{tag}"));
    std::fs::create_dir_all(dir.join("anamn")).expect("mkdir anamn");
    std::fs::write(dir.join("anamn").join("config.toml"), body).expect("write config.toml");
    dir
}

/// Raw SQLCipher view of the store, for the fixture's clock shift: the CLI
/// has no flag for *when* a fact was recorded, and the rules read the write
/// clock and the reuse clocks. `token_store` opens the store the same way.
fn raw(db: &Path) -> Connection {
    let conn = Connection::open(db).expect("raw open");
    conn.pragma_update(None, "key", KEY).expect("sqlcipher key");
    conn
}

/// One timestamp write, asserting it touched exactly one row: a rename, a
/// new table, or a wrong key would otherwise shift nothing and leave the
/// tier assertions to fail for the wrong reason.
fn stamp(conn: &Connection, sql: &str, at: i64, id: &str) -> usize {
    conn.execute(sql, rusqlite::params![at, id])
        .unwrap_or_else(|e| panic!("{sql} for {id}: {e}"))
}

fn set_written(conn: &Connection, id: &str, at: i64) -> usize {
    stamp(
        conn,
        "UPDATE memories SET created_at = ?1, updated_at = ?1 WHERE id = ?2",
        at,
        id,
    )
}

fn set_served(conn: &Connection, id: &str, at: i64) -> usize {
    stamp(
        conn,
        "UPDATE serve_log SET packed_at = ?1 WHERE memory_id = ?2",
        at,
        id,
    )
}

fn set_rated(conn: &Connection, id: &str, at: i64) -> usize {
    stamp(
        conn,
        "UPDATE feedback SET updated_at = ?1 WHERE memory_id = ?2",
        at,
        id,
    )
}

fn set_linked(conn: &Connection, id: &str, at: i64) -> usize {
    stamp(
        conn,
        "UPDATE links SET created_at = ?1 WHERE from_id = ?2 OR to_id = ?2",
        at,
        id,
    )
}

/// The seeded store: seven rows whose recorded facts put six of them in a
/// known tier, plus a `fresh` row the pass must leave alone. Built from the
/// CLI, then one clock shift.
struct Mix {
    fresh: String,
    served: String,
    linked: String,
    anchor: String,
    rated: String,
    aged: String,
    decay: String,
}

fn seed_mix(db: &Path) -> Mix {
    // The serve comes first: with one row in the store, the pack — and so
    // the serve log — is exactly that row.
    let served = remember(db, SERVED_BODY);
    let (code, out, err) = run(db, &["context", "--json", "--record", "marrowgate cistern"]);
    assert_eq!(code, 0, "context --record: {err}{out}");
    assert_eq!(
        envelope(&out)["data"]["recorded"],
        json!(1),
        "the serve log records the one row the pack carried: {out}"
    );

    let fresh = remember(db, FRESH_BODY);
    let linked = remember(db, LINKED_BODY);
    let anchor = remember(db, ANCHOR_BODY);
    let rated = remember(db, RATED_BODY);
    let aged = remember(db, AGED_BODY);
    let decay = remember(db, DECAY_BODY);
    let (code, out, err) = run(db, &["link", &linked, &anchor]);
    assert_eq!(code, 0, "link: {err}{out}");
    for id in [&rated, &decay] {
        let (code, out, err) = run(db, &["feedback", id, "up"]);
        assert_eq!(code, 0, "feedback {id} up: {err}{out}");
    }

    // The clock shift: written 40 days ago, and reused (or not) inside or
    // outside the 30-day reuse window. `fresh` keeps its write time.
    let now = now_secs();
    let conn = raw(db);
    for id in [&served, &linked, &rated, &aged, &decay] {
        assert_eq!(set_written(&conn, id, now - AGED), 1, "age {id}");
    }
    assert_eq!(set_served(&conn, &served, now - 2 * DAY), 1, "served at");
    assert_eq!(set_linked(&conn, &linked, now - DAY), 1, "linked at");
    assert_eq!(set_rated(&conn, &rated, now - 3 * DAY), 1, "rated at");
    assert_eq!(
        set_rated(&conn, &decay, now - 20 * DAY),
        1,
        "decay rated at"
    );
    drop(conn);

    Mix {
        fresh,
        served,
        linked,
        anchor,
        rated,
        aged,
        decay,
    }
}

/// The fixture body a packed or searched id came from.
fn stored_body(mix: &Mix, id: &str) -> &'static str {
    for (candidate, body) in [
        (&mix.fresh, FRESH_BODY),
        (&mix.served, SERVED_BODY),
        (&mix.linked, LINKED_BODY),
        (&mix.anchor, ANCHOR_BODY),
        (&mix.rated, RATED_BODY),
        (&mix.aged, AGED_BODY),
        (&mix.decay, DECAY_BODY),
    ] {
        if candidate == id {
            return body;
        }
    }
    panic!("{id} is not a fixture id");
}

/// `(id, from, to, rule)` for one move.
type MoveKey = (String, String, String, String);

fn move_key(m: &Value) -> MoveKey {
    (
        m["id"].as_str().expect("id").to_string(),
        m["from"].as_str().expect("from").to_string(),
        m["to"].as_str().expect("to").to_string(),
        m["rule"].as_str().expect("rule").to_string(),
    )
}

/// The moves of a JSON array, sorted — the comparison is about *which*
/// moves, so it does not depend on list order.
fn move_keys(moves: &Value) -> Vec<MoveKey> {
    let mut out: Vec<MoveKey> = moves
        .as_array()
        .expect("a moves array")
        .iter()
        .map(move_key)
        .collect();
    out.sort();
    out
}

/// The lifecycle proposals of a `maintain` report, asserting that *every*
/// proposal is one: the fixture bodies are distinct, none has expired, and
/// none is in conflict, so any other kind would be a `--apply` *deletion*
/// this packet never performs.
fn lifecycle_proposals(maintain: &Value) -> Vec<Value> {
    let all = maintain["proposals"].as_array().expect("proposals");
    let lc: Vec<Value> = all
        .iter()
        .filter(|p| p["kind"] == "lifecycle")
        .cloned()
        .collect();
    assert_eq!(
        lc.len(),
        all.len(),
        "every proposal here is a lifecycle move: {maintain}"
    );
    lc
}

/// The moves a dry run lists, in `(id, from, to, rule)` form.
fn proposed_moves(maintain: &Value) -> Vec<MoveKey> {
    let mut out: Vec<MoveKey> = lifecycle_proposals(maintain)
        .iter()
        .map(|p| move_key(&p["lifecycle"]))
        .collect();
    out.sort();
    out
}

/// What the recorded facts put every fixture in: `served`, `linked` and
/// `rated` were reused inside the TTL (`reuse-evidence`), `aged` was never
/// reused and is past its session (`quiet-session`), and `fresh` is still
/// in the session that wrote it — `working`, so no move at all.
fn expected_moves(mix: &Mix) -> Vec<MoveKey> {
    let mut out: Vec<MoveKey> = [
        (&mix.served, "long-term", "reuse-evidence"),
        (&mix.linked, "long-term", "reuse-evidence"),
        (&mix.rated, "long-term", "reuse-evidence"),
        (&mix.decay, "long-term", "reuse-evidence"),
        (&mix.aged, "episodic", "quiet-session"),
    ]
    .into_iter()
    .map(|(id, to, rule)| {
        (
            id.to_string(),
            "working".to_string(),
            to.to_string(),
            rule.to_string(),
        )
    })
    .collect();
    out.sort();
    out
}

/// The packed item for `id`, or a panic naming the pack.
fn item(pack: &Value, id: &str) -> Value {
    pack["items"]
        .as_array()
        .unwrap_or_else(|| panic!("a pack: {pack}"))
        .iter()
        .find(|i| i["id"] == id)
        .unwrap_or_else(|| panic!("{id} must be packed: {pack}"))
        .clone()
}

// --- 1: the gauge and the dry run agree ---------------------------------

/// `maintain`'s dry run lists exactly the moves `profile` reports and
/// `doctor` counts, and lists them without writing: this is the plan's
/// "the dry run and the gauge cannot drift" as a test, plus the default the
/// gate depends on (a bare `maintain` is a dry run).
#[test]
fn maintain_dry_run_agrees_with_the_profile_and_doctor_gauge() {
    let db = tmp_db("gauge");
    let mix = seed_mix(&db);
    let expected = expected_moves(&mix);

    let dry = maintain(&db);
    assert_eq!(dry["dry_run"], json!(true), "a bare maintain is a dry run");
    assert_eq!(dry["retiered"], json!([]), "a dry run records nothing");
    assert_eq!(dry["applied"], json!([]), "and drops nothing");
    let listed = proposed_moves(&dry);
    assert_eq!(
        listed, expected,
        "the dry run lists every move the facts support, and only those"
    );
    // The move a proposal carries is the whole move: nothing is re-parsed
    // from `detail`, and a tier move drops nothing.
    for p in lifecycle_proposals(&dry) {
        assert_eq!(p["drop_id"], json!(null), "a tier move is not a drop: {p}");
        let m = move_key(&p["lifecycle"]);
        assert_eq!(
            p["ids"],
            json!([m.0]),
            "one id per lifecycle proposal, the moved row: {p}"
        );
    }

    let report = profile(&db);
    let gauge = &report["lifecycle"];
    assert_eq!(
        move_keys(&gauge["moves"]),
        listed,
        "profile reports exactly the moves maintain lists: {report}"
    );
    assert_eq!(
        lifecycle_moves_of(&dry),
        gauge["moves"].clone(),
        "the two come from one computation, so the move arrays are equal"
    );
    // All seven rows are freshly written and still `working`: the moves are
    // what the next pass would do, not what the store already records.
    assert_eq!(gauge["working"], json!(7), "{report}");
    assert_eq!(gauge["episodic"], json!(0), "{report}");
    assert_eq!(gauge["long-term"], json!(0), "{report}");

    let census = doctor(&db)["lifecycle"].clone();
    assert_eq!(
        census["would_move"],
        json!(expected.len()),
        "doctor counts exactly the moves maintain lists: {census}"
    );
    for tier in ["working", "episodic", "long-term"] {
        assert_eq!(
            census[tier], gauge[tier],
            "doctor and profile read one gauge ({tier}): {census}"
        );
    }

    // The dry run wrote nothing: the same store still records the same
    // tiers and lists the same ids.
    assert_eq!(
        profile(&db),
        report,
        "a dry run leaves every recorded tier, count and move where it was"
    );
}

/// The lifecycle proposals' moves as a JSON array, in list order.
fn lifecycle_moves_of(maintain: &Value) -> Value {
    Value::Array(
        lifecycle_proposals(maintain)
            .iter()
            .map(|p| p["lifecycle"].clone())
            .collect(),
    )
}

// --- 2: `--apply` is the gate ------------------------------------------

/// The gate exactly as it stands: the pass writes nothing until `--apply`,
/// then records every listed move and reports none left — so a second
/// `--apply` is a no-op and no drop is ever part of it.
#[test]
fn apply_records_the_moves_then_finds_none_and_drops_nothing() {
    let db = tmp_db("apply");
    let mix = seed_mix(&db);
    let expected = expected_moves(&mix);

    let before = profile(&db);
    assert_eq!(move_keys(&before["lifecycle"]["moves"]), expected);

    // No `--apply`: the store is untouched, and the moves are still listed.
    let dry = maintain(&db);
    assert_eq!(dry["dry_run"], json!(true));
    assert_eq!(profile(&db), before, "the dry run wrote nothing");

    let applied = maintain_apply(&db);
    assert_eq!(applied["dry_run"], json!(false));
    assert_eq!(applied["applied"], json!([]), "no tombstone: {}", applied);
    assert_eq!(applied["rejected"], json!([]));
    let retiered = applied["retiered"].as_array().expect("retiered");
    let mut recorded: Vec<MoveKey> = retiered
        .iter()
        .map(|t| {
            (
                t["id"].as_str().expect("id").to_string(),
                t["from"].as_str().expect("from").to_string(),
                t["to"].as_str().expect("to").to_string(),
                t["rule"].as_str().expect("rule").to_string(),
            )
        })
        .collect();
    recorded.sort();
    assert_eq!(
        recorded, expected,
        "every listed move is recorded, from the tier it was in: {applied}"
    );

    let after = profile(&db);
    let gauge = &after["lifecycle"];
    assert_eq!(gauge["working"], json!(2), "fresh and anchor: {after}");
    assert_eq!(gauge["episodic"], json!(1), "{after}");
    assert_eq!(gauge["long-term"], json!(4), "{after}");
    assert_eq!(
        gauge["moves"],
        json!([]),
        "the pass recorded every move, so none is left: {after}"
    );
    assert_eq!(doctor(&db)["lifecycle"]["would_move"], json!(0));

    // Idempotent: a second pass proposes nothing and records nothing.
    let again = maintain_apply(&db);
    assert_eq!(again["proposals"], json!([]), "{again}");
    assert_eq!(again["retiered"], json!([]), "{again}");
    assert_eq!(again["applied"], json!([]), "{again}");
    assert_eq!(
        profile(&db)["lifecycle"],
        gauge.clone(),
        "a second pass changes no tier"
    );
}

// --- 3: a lifecycle pass deletes nothing -------------------------------

/// The plan's never-delete criteria through the CLI, on the memory the pass
/// *decays*: `long-term` whose last reuse aged past the TTL becomes
/// `episodic` (`reuse-stale`) — and is still found by `search`, still
/// listed by `history` with its body, still returned by `get`, still
/// returned in full by `context --detail`, still packed by the tier's own
/// detail (`episodic`: its body while the budget allows), and still one of
/// the store's rows.
#[test]
fn a_lifecycle_pass_decays_but_never_deletes() {
    let db = tmp_db("never-delete");
    let mix = seed_mix(&db);

    // A first pass records the tiers the facts support: the decay fixture
    // is reused inside the TTL, so it consolidates to long-term.
    let first = maintain_apply(&db);
    assert!(
        first["retiered"]
            .as_array()
            .expect("retiered")
            .iter()
            .any(|t| t["id"] == json!(mix.decay) && t["to"] == json!("long-term")),
        "the fixture is long-term before it decays: {first}"
    );
    let before = doctor(&db);
    let history_before = data(&db, &["history", "--json", &mix.decay]);
    assert_eq!(
        history_before["versions"]
            .as_array()
            .expect("versions")
            .len(),
        1,
        "one version before the decay: {history_before}"
    );

    // The reuse evidence ages out — the one thing no command can set — so
    // the next pass decays the row instead of consolidating it.
    let conn = raw(&db);
    assert_eq!(set_rated(&conn, &mix.decay, now_secs() - STALE), 1);
    drop(conn);

    let dry = maintain(&db);
    assert_eq!(
        proposed_moves(&dry),
        vec![(
            mix.decay.clone(),
            "long-term".to_string(),
            "episodic".to_string(),
            "reuse-stale".to_string(),
        )],
        "the stale reuse evidence is the only move left: {dry}"
    );

    let decayed = maintain_apply(&db);
    assert_eq!(
        decayed["applied"],
        json!([]),
        "decay tombstones nothing: {decayed}"
    );
    let retiered = decayed["retiered"].as_array().expect("retiered");
    assert_eq!(retiered.len(), 1, "{decayed}");
    assert_eq!(retiered[0]["from"], json!("long-term"));
    assert_eq!(retiered[0]["to"], json!("episodic"));
    assert_eq!(retiered[0]["rule"], json!("reuse-stale"));

    // Never-delete: the row counts, the version count, the tier census, and
    // the pack all survive it.
    let after = doctor(&db);
    assert_eq!(after["memories_live"], before["memories_live"]);
    assert_eq!(
        after["rows"], before["rows"],
        "no table gained or lost a row"
    );
    assert_eq!(
        after["lifecycle"]["episodic"],
        json!(before["lifecycle"]["episodic"].as_u64().unwrap() + 1)
    );
    assert_eq!(
        after["lifecycle"]["long-term"],
        json!(before["lifecycle"]["long-term"].as_u64().unwrap() - 1)
    );
    assert_eq!(after["lifecycle"]["would_move"], json!(0));

    // Still found by `search`, with its body.
    let hits = data(&db, &["search", "--json", "quintain millwheel"]);
    assert!(
        hits.as_array()
            .expect("hits")
            .iter()
            .any(|h| h["id"] == json!(mix.decay) && h["body"] == json!(DECAY_BODY)),
        "a decayed memory is still a search hit with its body: {hits}"
    );

    // Still listed by `history`, one version, with its body.
    let history = data(&db, &["history", "--json", &mix.decay]);
    let versions = history["versions"].as_array().expect("versions");
    assert_eq!(
        versions.len(),
        1,
        "the decay re-versions nothing: {history}"
    );
    assert_eq!(versions[0]["body"], json!(DECAY_BODY));

    // Still returned by `get`.
    assert_eq!(
        data(&db, &["get", "--json", &mix.decay])["body"],
        json!(DECAY_BODY)
    );

    // `--detail` packs the stored body, whatever the tier.
    let full = data(
        &db,
        &["context", "--json", "--detail", "quintain millwheel"],
    );
    let detail_item = item(&full, &mix.decay);
    assert_eq!(detail_item["body"], json!(DECAY_BODY), "{full}");
    assert_eq!(detail_item["lifecycle"], json!("episodic"), "{full}");

    // The plain pack carries the tier's detail. The decayed row is
    // `episodic`, so it packs its *body* while the budget allows — the same
    // answer as `--detail` here — and the long-term row in the same store
    // packs its *summary* under the same default, which is what makes the
    // first assertion about the tier rather than about the budget.
    let pack = data(&db, &["context", "--json", "quintain millwheel"]);
    let decayed_item = item(&pack, &mix.decay);
    assert_eq!(decayed_item["body"], json!(DECAY_BODY), "{pack}");
    assert_eq!(decayed_item["lifecycle"], json!("episodic"), "{pack}");

    let consolidated = item(
        &data(&db, &["context", "--json", "marrowgate cistern"]),
        &mix.served,
    );
    assert_eq!(consolidated["lifecycle"], json!("long-term"));
    let summary = consolidated["body"].as_str().expect("packed text");
    assert_ne!(
        summary, SERVED_BODY,
        "long-term packs its summary, not its body: {consolidated}"
    );
    assert_eq!(
        summary,
        summarize(SERVED_BODY),
        "and the summary is the deterministic cut of the stored body"
    );
}

// --- 4: the packing switch ---------------------------------------------

/// `[lifecycle] packing = "summary"` restores the pre-packet behaviour —
/// every packed item its deterministic summary — while the default packs
/// each tier's detail. The knob is a policy over the pack, not a tier over
/// the store: the same query packs the same summary before and after the
/// pass records the rows' tiers, where the default's answer is the tier's
/// (`working` body, `episodic` body while the budget allows, `long-term`
/// summary).
#[test]
fn packing_summary_packs_every_items_summary() {
    let db = tmp_db("packing-summary");
    let mix = seed_mix(&db);
    let cfg = config_dir("packing-summary", "[lifecycle]\npacking = \"summary\"\n");
    assert_eq!(
        profile(&db)["lifecycle"]["working"],
        json!(7),
        "the knob is a packing policy, not a tier: nothing has moved"
    );

    // One query per fixture row, each with a token only that body has, so a
    // pack is one item and the assertion is about the packing rather than
    // about which rows a query matched.
    for (id, query) in [
        (&mix.fresh, "kepler vial"),
        (&mix.served, "marrowgate cistern"),
        (&mix.aged, "vellum orchard"),
    ] {
        let body = stored_body(&mix, id);

        // No config.toml: the tier-aware default packs a working body whole.
        let plain = data(&db, &["context", "--json", query]);
        let packed = item(&plain, id);
        assert_eq!(packed["lifecycle"], json!("working"), "{plain}");
        assert_eq!(packed["body"], json!(body), "{plain}");

        // The knob: the same item, summarized.
        let (code, out, err) = run_in_cfg(&db, &cfg, &["context", "--json", query]);
        assert_eq!(code, 0, "context under [lifecycle] packing: {err}{out}");
        let env = envelope(&out);
        let packed = item(&env["data"], id);
        assert_eq!(packed["lifecycle"], json!("working"), "{out}");
        assert_eq!(
            packed["body"],
            json!(summarize(body)),
            "packing = \"summary\" packs the deterministic summary, not the body: {out}"
        );
        // `--detail` still beats the file.
        let (code, out, err) = run_in_cfg(&db, &cfg, &["context", "--json", "--detail", query]);
        assert_eq!(code, 0, "context --detail: {err}{out}");
        assert_eq!(
            item(&envelope(&out)["data"], id)["body"],
            json!(body),
            "the flag beats the file: {out}"
        );
    }

    // Record the tiers the facts support: `served` consolidates to
    // `long-term`, `aged` — never reused — leaves its session for
    // `episodic`. Then ask both policies again.
    maintain_apply(&db);
    let tiers = profile(&db)["lifecycle"].clone();
    assert_eq!(tiers["working"], json!(2), "{tiers}");
    assert_eq!(tiers["episodic"], json!(1), "{tiers}");
    assert_eq!(tiers["long-term"], json!(4), "{tiers}");

    for (id, query, tier) in [
        (&mix.aged, "vellum orchard", "episodic"),
        (&mix.served, "marrowgate cistern", "long-term"),
    ] {
        let body = stored_body(&mix, id);
        let recorded = data(&db, &["context", "--json", query]);
        assert_eq!(item(&recorded, id)["lifecycle"], json!(tier), "{recorded}");

        // The knob's answer does not move with the tier: the same summary
        // the row packed while it was `working`.
        let (code, out, err) = run_in_cfg(&db, &cfg, &["context", "--json", query]);
        assert_eq!(code, 0, "context under [lifecycle] packing: {err}{out}");
        let env = envelope(&out);
        assert_eq!(item(&env["data"], id)["lifecycle"], json!(tier), "{out}");
        assert_eq!(
            item(&env["data"], id)["body"],
            json!(summarize(body)),
            "every item's summary, whatever its tier: {out}"
        );
    }
    // ...where the default does: `episodic` packs its body while the budget
    // allows, and `long-term` its summary.
    let recorded = data(&db, &["context", "--json", "vellum orchard"]);
    assert_eq!(
        item(&recorded, &mix.aged)["body"],
        json!(AGED_BODY),
        "{recorded}"
    );
    let recorded = data(&db, &["context", "--json", "marrowgate cistern"]);
    let consolidated = item(&recorded, &mix.served);
    assert_eq!(
        consolidated["body"],
        json!(summarize(SERVED_BODY)),
        "the default is the tier's detail, so the knob is the policy: {recorded}"
    );
}

/// An unknown `[lifecycle] packing` value is refused, never ignored: the
/// closed vocabulary is the point of the switch.
#[test]
fn unknown_packing_mode_is_refused() {
    let db = tmp_db("packing-unknown");
    let mix = seed_mix(&db);
    let cfg = config_dir("packing-unknown", "[lifecycle]\npacking = \"episodic\"\n");

    // The same command with no config.toml succeeds, so the refusal is the
    // file's and not the store's.
    let ok = data(&db, &["context", "--json", "kepler vial"]);
    assert_eq!(item(&ok, &mix.fresh)["body"], json!(FRESH_BODY));

    let (code, out, err) = run_in_cfg(&db, &cfg, &["context", "--json", "kepler vial"]);
    assert_eq!(
        code, 1,
        "a bad policy is a failure, not a warning: {err}{out}"
    );
    let env = envelope(&out);
    assert_eq!(env["ok"], json!(false), "{out}");
    assert_eq!(env["error"]["code"], json!("invalid"), "{out}");
    let message = env["error"]["message"].as_str().expect("message");
    assert!(
        message.contains("unknown [lifecycle] packing"),
        "the refusal names the knob and the value: {message}"
    );
    assert!(
        message.contains("tiered or summary"),
        "and the vocabulary it accepts: {message}"
    );
}

// --- the `--as-of` boundary (packet 4, #280) --------------------------------

/// A bank that predates the tier column has no recorded transitions, so a
/// tier reported for an instant before the store's first open under this
/// schema is the migration's derivation, not a replay. `doctor` says which,
/// so the boundary is visible without reading docs — and a store that always
/// had the column records every tier it reports, so it has no boundary and
/// prints nothing.
#[test]
fn doctor_reports_the_migration_instant_on_a_pre_packet_bank_and_only_there() {
    let db = tmp_db("backfilled");
    let now = now_secs();
    let written = now - 40 * DAY;
    {
        // The shape a store written before this packet has: the v7 schema
        // without `memories.lifecycle`, stamped v7, so opening it runs the
        // additive migration and nothing else.
        let conn = raw(&db);
        conn.execute_batch(&format!(
            "CREATE TABLE memories(
                 id TEXT NOT NULL, version INTEGER NOT NULL, body TEXT NOT NULL,
                 facets TEXT NOT NULL DEFAULT '[]', tags TEXT NOT NULL DEFAULT '[]',
                 provenance TEXT, tombstone INTEGER NOT NULL DEFAULT 0,
                 valid_from INTEGER, valid_to INTEGER, origin TEXT NOT NULL DEFAULT '',
                 fts_rowid INTEGER, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL,
                 PRIMARY KEY (id, version));
             INSERT INTO memories(id, version, body, created_at, updated_at)
                 VALUES ('legacy-1', 1, 'quiet for a month', {written}, {written});"
        ))
        .expect("pre-packet schema");
        conn.pragma_update(None, "user_version", 7i64)
            .expect("stamp v7");
    }

    let report = doctor(&db);
    let at = report["lifecycle"]["backfilled_at"]
        .as_i64()
        .expect("a migrated bank reports the instant its tiers were derived");
    assert!(at >= now && at <= now_secs(), "derived by this open: {at}");
    assert_eq!(
        report["lifecycle"]["episodic"],
        json!(1),
        "the derived tier of a month-old row: {report}"
    );

    let (code, out, err) = run(&db, &["doctor"]);
    assert_eq!(code, 0, "{err}{out}");
    assert!(
        out.contains(&format!("lifecycle backfilled: {at}")),
        "the human line carries the instant: {out}"
    );

    // A store written by this binary records every tier it reports: no
    // boundary, no line, and the field is absent from the JSON.
    let fresh = tmp_db("backfilled-fresh");
    remember(&fresh, FRESH_BODY);
    let fresh_report = doctor(&fresh);
    assert!(
        fresh_report["lifecycle"].get("backfilled_at").is_none(),
        "nothing was derived here: {fresh_report}"
    );
    let (code, out, err) = run(&fresh, &["doctor"]);
    assert_eq!(code, 0, "{err}{out}");
    assert!(
        !out.contains("lifecycle backfilled:"),
        "no boundary to report: {out}"
    );
}

/// #310: a serve by the pre-turn hook is reuse evidence, exactly like
/// `context --record`. Before it, a memory every harness injected daily
/// still read as never reused and decayed on `quiet-session`.
#[test]
fn hook_recall_serve_is_reuse_evidence() {
    let db = tmp_db("hook-serve");
    let served = remember(&db, SERVED_BODY);
    let aged = remember(&db, AGED_BODY);

    let (code, out, err) = run(
        &db,
        &[
            "hook",
            "recall",
            "--budget",
            "400",
            "--",
            "marrowgate cistern",
        ],
    );
    assert_eq!(code, 0, "hook recall: {err}{out}");
    assert!(
        out.contains("marrowgate cistern"),
        "the hook injected the row: {out:?}"
    );
    assert!(err.is_empty(), "a hook says nothing: {err:?}");

    let now = now_secs();
    let conn = raw(&db);
    for id in [&served, &aged] {
        assert_eq!(set_written(&conn, id, now - AGED), 1, "age {id}");
    }
    assert_eq!(
        set_served(&conn, &served, now - 2 * DAY),
        1,
        "the hook recorded the row it served"
    );
    assert_eq!(
        set_served(&conn, &aged, now - 2 * DAY),
        0,
        "the hook recorded only what it packed"
    );
    drop(conn);

    let mut want: Vec<MoveKey> = vec![
        (
            served.clone(),
            "working".into(),
            "long-term".into(),
            "reuse-evidence".into(),
        ),
        (
            aged.clone(),
            "working".into(),
            "episodic".into(),
            "quiet-session".into(),
        ),
    ];
    want.sort();
    assert_eq!(proposed_moves(&maintain(&db)), want);
}

/// #310: the serve-log write is best effort. A store that refuses the
/// insert still gets its pack injected, silently, with exit 0.
#[test]
fn hook_recall_injects_even_when_the_serve_log_refuses() {
    let db = tmp_db("hook-serve-refused");
    let served = remember(&db, SERVED_BODY);
    let conn = raw(&db);
    conn.execute_batch(
        "CREATE TRIGGER refuse_serve BEFORE INSERT ON serve_log
         BEGIN SELECT RAISE(ABORT, 'serve log refused'); END;",
    )
    .expect("install the refusing trigger");
    drop(conn);

    let (code, out, err) = run(
        &db,
        &[
            "hook",
            "recall",
            "--budget",
            "400",
            "--",
            "marrowgate cistern",
        ],
    );
    assert_eq!(code, 0, "hook recall: {err}{out}");
    assert!(
        out.contains("marrowgate cistern"),
        "the pack is still injected: {out:?}"
    );
    assert!(err.is_empty(), "a hook says nothing: {err:?}");

    let conn = raw(&db);
    assert_eq!(
        set_served(&conn, &served, now_secs()),
        0,
        "the refused write left no row"
    );
}

/// #310 review: another writer holding the store's write lock (a long
/// `maintain --apply`, a sync) must not stall the turn for the store's
/// usual 5 s busy wait. The pack prints and the hook exits promptly.
#[test]
fn hook_recall_does_not_wait_out_a_held_write_lock() {
    let db = tmp_db("hook-serve-locked");
    remember(&db, SERVED_BODY);
    let conn = raw(&db);
    conn.execute_batch("BEGIN IMMEDIATE")
        .expect("hold the write lock");

    let started = std::time::Instant::now();
    let (code, out, err) = run(
        &db,
        &[
            "hook",
            "recall",
            "--budget",
            "400",
            "--",
            "marrowgate cistern",
        ],
    );
    let took = started.elapsed();
    conn.execute_batch("ROLLBACK").expect("release the lock");

    assert_eq!(code, 0, "hook recall: {err}{out}");
    assert!(
        out.contains("marrowgate cistern"),
        "the pack is still injected: {out:?}"
    );
    assert!(err.is_empty(), "a hook says nothing: {err:?}");
    assert!(
        took < std::time::Duration::from_millis(2_500),
        "the hook waited {took:?} on a held lock"
    );
}
