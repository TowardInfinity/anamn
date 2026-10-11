//! WP2 CLI context tests: relevance packing, budget, abstention exit codes.
//!
//! NOTE: `context_flow` mutates process env, so it is the only test here
//! that touches `ANAMN_DB` / `ANAMN_TEST_KEY`.

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_anamn"))
}

fn tmp_db() -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!("anamn-ctx-{}-{}.db", std::process::id(), n))
}

fn run(db: &std::path::Path, args: &[&str]) -> (i32, String) {
    let out = Command::new(bin())
        .args(args)
        .env("ANAMN_DB", db)
        .env("ANAMN_TEST_KEY", "wp2-cli-key")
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
    let saved_db = std::env::var("ANAMN_DB").ok();
    let saved_key = std::env::var("ANAMN_TEST_KEY").ok();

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

    match saved_db {
        Some(v) => std::env::set_var("ANAMN_DB", v),
        None => std::env::remove_var("ANAMN_DB"),
    }
    match saved_key {
        Some(v) => std::env::set_var("ANAMN_TEST_KEY", v),
        None => std::env::remove_var("ANAMN_TEST_KEY"),
    }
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
        .env("ANAMN_TEST_KEY", "wp2-cli-key")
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
