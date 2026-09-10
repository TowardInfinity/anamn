//! Trust tiers (T1) + provenance capture (P1) at the CLI: flags, env
//! precedence, quarantine ordering, promote/drop flow.
//!
//! Each command gets env explicitly (parallel-safe). Temp paths unique
//! per process + counter. TTY confirm paths are unit/review-covered;
//! everything here runs headless.

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_anamn"))
}

fn tmp_base(tag: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!(
        "anamn-trust-cli-{}-{}-{}.d",
        std::process::id(),
        n,
        tag
    ))
}

struct Child {
    code: i32,
    stdout: String,
    stderr: String,
}

fn run(db: &std::path::Path, args: &[&str], extra: &[(&str, &str)]) -> Child {
    let mut cmd = Command::new(bin());
    cmd.args(args)
        .env("ANAMN_DB", db)
        .env("ANAMN_TEST_KEY", "wp-trust-key")
        .env_remove("ANAMN_HARNESS")
        .env_remove("ANAMN_SESSION");
    for (k, v) in extra {
        cmd.env(k, v);
    }
    let out = cmd.output().expect("run anamn");
    Child {
        code: out.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out.stdout).to_string(),
        stderr: String::from_utf8_lossy(&out.stderr).to_string(),
    }
}

fn data(stdout: &str) -> serde_json::Value {
    let env: serde_json::Value = serde_json::from_str(stdout).expect("envelope");
    assert_eq!(env["ok"], true);
    env["data"].clone()
}

fn cleanup(base: &std::path::Path) {
    let _ = std::fs::remove_dir_all(base);
}

#[test]
fn harness_flags_land_in_provenance() {
    let base = tmp_base("flags");
    std::fs::create_dir_all(&base).expect("temp dir");
    let db = base.join("t.db");
    let r = run(
        &db,
        &[
            "remember",
            "--text",
            "flagged wisteria one",
            "--harness",
            "Claude",
            "--session",
            "sess-42",
            "--json",
        ],
        &[],
    );
    assert_eq!(r.code, 0, "remember: {}", r.stderr);
    let d = data(&r.stdout);
    let prov = d["provenance"].as_str().expect("provenance string");
    assert!(prov.contains("harness:claude"), "lowercased: {prov}");
    assert!(prov.contains("session:sess-42"), "session kept: {prov}");
    assert!(prov.contains("os:"), "os recorded: {prov}");
    cleanup(&base);
}

#[test]
fn flag_beats_env_and_bare_stays_null() {
    let base = tmp_base("prec");
    std::fs::create_dir_all(&base).expect("temp dir");
    let db = base.join("t.db");
    // Env recorded when no flag.
    let r = run(
        &db,
        &["remember", "--text", "env wisteria two", "--json"],
        &[("ANAMN_HARNESS", "codex")],
    );
    assert_eq!(r.code, 0, "remember: {}", r.stderr);
    let prov = data(&r.stdout)["provenance"]
        .as_str()
        .expect("env provenance")
        .to_string();
    assert!(prov.contains("harness:codex"), "{prov}");
    // Flag overrides env.
    let r = run(
        &db,
        &[
            "remember",
            "--text",
            "flag wisteria three",
            "--harness",
            "pi",
            "--json",
        ],
        &[("ANAMN_HARNESS", "codex")],
    );
    assert_eq!(r.code, 0, "remember: {}", r.stderr);
    let prov = data(&r.stdout)["provenance"]
        .as_str()
        .expect("flag provenance")
        .to_string();
    assert!(prov.contains("harness:pi"), "{prov}");
    assert!(!prov.contains("codex"), "{prov}");
    // Bare user write: provenance null, JSON shape unchanged.
    let r = run(
        &db,
        &["remember", "--text", "bare wisteria four", "--json"],
        &[],
    );
    assert_eq!(r.code, 0, "remember: {}", r.stderr);
    assert!(data(&r.stdout)["provenance"].is_null());
    cleanup(&base);
}

#[test]
fn quarantine_orders_below_local_until_promoted() {
    let base = tmp_base("promo");
    std::fs::create_dir_all(&base).expect("temp dir");
    let db = base.join("t.db");
    // Vault import: quarantined by origin marker.
    let vault = base.join("vault");
    std::fs::create_dir_all(&vault).expect("vault");
    std::fs::write(
        vault.join("note.md"),
        "# t\n\nquarantine promotion quasar quasar quasar\n",
    )
    .expect("note");
    let r = run(&db, &["import-md", vault.to_str().unwrap(), "--json"], &[]);
    assert_eq!(r.code, 0, "import-md: {}", r.stderr);
    // Local memory matching the same terms but longer (CLI search is AND
    // over terms; length norm gives the short import higher raw BM25, so
    // pre-promote local-first proves tiers beat relevance).
    let r = run(
        &db,
        &[
            "remember",
            "--text",
            "quarantine promotion quasar with additional filler context words",
            "--json",
        ],
        &[],
    );
    assert_eq!(r.code, 0, "remember: {}", r.stderr);
    let r = run(
        &db,
        &["search", "--json", "quarantine promotion quasar"],
        &[],
    );
    assert_eq!(r.code, 0, "search: {}", r.stderr);
    let hits = data(&r.stdout).as_array().expect("hits").clone();
    assert_eq!(hits.len(), 2);
    assert!(
        hits[0]["provenance"].is_null(),
        "local first: {}",
        hits[0]["provenance"]
    );
    let imported_id = hits[1]["id"].as_str().expect("id").to_string();
    assert!(hits[1]["provenance"]
        .as_str()
        .expect("prov")
        .contains("import:"));
    // Promote: same tier now, BM25 decides (import wins).
    let r = run(&db, &["promote", &imported_id, "--json"], &[]);
    assert_eq!(r.code, 0, "promote: {}", r.stderr);
    assert_eq!(data(&r.stdout)["trust"], "user");
    let r = run(
        &db,
        &["search", "--json", "quarantine promotion quasar"],
        &[],
    );
    let hits = data(&r.stdout).as_array().expect("hits").clone();
    assert_eq!(hits[0]["id"].as_str().unwrap(), imported_id);
    // Drop restores quarantine.
    let r = run(&db, &["promote", &imported_id, "--drop", "--json"], &[]);
    assert_eq!(r.code, 0, "drop: {}", r.stderr);
    assert_eq!(data(&r.stdout)["promoted"], false);
    let r = run(
        &db,
        &["search", "--json", "quarantine promotion quasar"],
        &[],
    );
    let hits = data(&r.stdout).as_array().expect("hits").clone();
    assert!(hits[0]["provenance"].is_null(), "local first again");
    cleanup(&base);
}

#[test]
fn promote_unknown_id_errors() {
    let base = tmp_base("unknown");
    std::fs::create_dir_all(&base).expect("temp dir");
    let db = base.join("t.db");
    let r = run(&db, &["remember", "--text", "seed wisteria", "--json"], &[]);
    assert_eq!(r.code, 0, "seed: {}", r.stderr);
    let r = run(&db, &["promote", "no-such-id", "--json"], &[]);
    assert_ne!(r.code, 0, "unknown promote must fail");
    assert!(r.stdout.contains("not-found"), "got: {}", r.stdout);
    cleanup(&base);
}
