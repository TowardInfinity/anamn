//! #201 item 7: opt-in capture-time dedup.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_anamn"))
}

fn tmp(tag: &str, ext: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!(
        "anamn-dedup-{}-{}-{}.{}",
        std::process::id(),
        n,
        tag,
        ext
    ))
}

struct Child {
    code: i32,
    stdout: Vec<u8>,
    stderr: String,
}

fn run(db: &Path, args: &[&str]) -> Child {
    let out = Command::new(bin())
        .args(args)
        .env("ANAMN_DB", db)
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env("ANAMN_TEST_KEY", "wp-dedup-key")
        .env_remove("ANAMN_KEY")
        .output()
        .expect("run anamn");
    Child {
        code: out.status.code().unwrap_or(-1),
        stdout: out.stdout,
        stderr: String::from_utf8_lossy(&out.stderr).to_string(),
    }
}

fn data(r: &Child) -> serde_json::Value {
    let env: serde_json::Value = serde_json::from_slice(&r.stdout).expect("json envelope");
    env["data"].clone()
}

/// Seven shared tokens; adding one more is a Jaccard of 7/8 = 0.875.
const BASE: &str = "alpha beta gamma delta epsilon zeta eta";

#[test]
fn remember_dedup_returns_the_canonical_id() {
    let db = tmp("remember", "db");
    let r = run(&db, &["remember", "--json", "--text", BASE]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    let first = data(&r)["id"].as_str().unwrap().to_string();

    // A near-duplicate is not stored; the canonical id comes back.
    let near = format!("{BASE} theta");
    let r = run(&db, &["remember", "--json", "--dedup", "--text", &near]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    let d = data(&r);
    assert_eq!(d["deduplicated"], true, "{:?}", r.stdout);
    assert_eq!(d["id"], serde_json::json!(first), "{:?}", r.stdout);
    assert!(d["similarity"].as_f64().unwrap() >= 0.85, "{:?}", r.stdout);

    // Without the flag the same body is a second row.
    let r = run(&db, &["remember", "--json", "--text", &near]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_ne!(data(&r)["id"], serde_json::json!(first));

    // Below the threshold it is stored even with --dedup.
    let r = run(
        &db,
        &[
            "remember",
            "--json",
            "--dedup",
            "--text",
            "omicron pi rho sigma tau upsilon phi",
        ],
    );
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(data(&r).get("deduplicated").is_none(), "{:?}", r.stdout);
    assert_ne!(data(&r)["id"], serde_json::json!(first));

    let _ = std::fs::remove_file(&db);
}

#[test]
fn capture_turn_dedup_skips_a_near_duplicate() {
    let db = tmp("capture", "db");
    let r = run(&db, &["capture-turn", "--json", "--user", BASE]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(data(&r)["stored"], true, "{:?}", r.stdout);
    let first = data(&r)["id"].as_str().unwrap().to_string();

    let near = format!("{BASE} theta");
    let r = run(&db, &["capture-turn", "--json", "--dedup", "--user", &near]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    let d = data(&r);
    assert_eq!(d["stored"], false, "{:?}", r.stdout);
    assert_eq!(d["deduplicated"], true, "{:?}", r.stdout);
    assert_eq!(d["id"], serde_json::json!(first), "{:?}", r.stdout);

    // Without the flag the near turn is stored as its own row.
    let r = run(&db, &["capture-turn", "--json", "--user", &near]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(data(&r)["stored"], true, "{:?}", r.stdout);

    // Below the threshold it is stored even with --dedup.
    let r = run(
        &db,
        &[
            "capture-turn",
            "--json",
            "--dedup",
            "--user",
            "omicron pi rho sigma tau upsilon phi",
        ],
    );
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(data(&r)["stored"], true, "{:?}", r.stdout);
    assert!(data(&r).get("deduplicated").is_none(), "{:?}", r.stdout);

    let _ = std::fs::remove_file(&db);
}
