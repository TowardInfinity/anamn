//! #201 item 10: `search --sketch` and the doctor backfill.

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
        "anamn-sketch-cli-{}-{}-{tag}.{ext}",
        std::process::id(),
        n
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
        .env("ANAMN_TEST_KEY", "wp-sketch-key")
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

fn text(r: &Child) -> String {
    String::from_utf8_lossy(&r.stdout).to_string()
}

#[test]
fn search_sketch_orders_by_distance() {
    let db = tmp("search", "db");
    let body = "the quick brown fox jumps over the lazy dog";
    let r = run(&db, &["remember", "--json", "--text", body]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    let base = data(&r)["id"].as_str().unwrap().to_string();
    let r = run(
        &db,
        &[
            "remember",
            "--json",
            "--text",
            "the quick brown fox jumps over a lazy dog",
        ],
    );
    assert_eq!(r.code, 0, "{}", r.stderr);
    let near = data(&r)["id"].as_str().unwrap().to_string();
    let r = run(
        &db,
        &[
            "remember",
            "--json",
            "--text",
            "entirely different ledger of beets and carrots",
        ],
    );
    assert_eq!(r.code, 0, "{}", r.stderr);

    let r = run(&db, &["search", "--json", "--sketch", body]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    let hits = data(&r).as_array().unwrap().clone();
    assert_eq!(hits.len(), 3, "{hits:?}");
    assert_eq!(hits[0]["id"], serde_json::json!(base), "{hits:?}");
    assert_eq!(hits[1]["id"], serde_json::json!(near), "{hits:?}");

    // The empty-query contract holds here too (#127).
    let r = run(&db, &["search", "--json", "--sketch", ""]);
    assert_ne!(r.code, 0, "{}", text(&r));
    assert!(text(&r).contains("empty query"), "{}", text(&r));

    // History has no sketches, and a second ranking would contradict it.
    let r = run(
        &db,
        &["search", "--json", "--sketch", "--as-of", "1", "the quick"],
    );
    assert_ne!(r.code, 0, "{}", text(&r));
    assert!(text(&r).contains("--as-of"), "{}", text(&r));
    let r = run(
        &db,
        &[
            "search",
            "--json",
            "--sketch",
            "--recency-half-life",
            "30",
            "the quick",
        ],
    );
    assert_ne!(r.code, 0, "{}", text(&r));
    assert!(text(&r).contains("--recency-half-life"), "{}", text(&r));

    let _ = std::fs::remove_file(&db);
}

#[test]
fn doctor_rebuild_sketches_backfills() {
    let db = tmp("doctor", "db");
    let r = run(
        &db,
        &[
            "remember",
            "--json",
            "--text",
            "alpha beta gamma delta epsilon",
        ],
    );
    assert_eq!(r.code, 0, "{}", r.stderr);

    let r = run(&db, &["doctor", "--json", "--rebuild-sketches"]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(
        data(&r)["sketches_rebuilt"],
        serde_json::json!(1),
        "{:?}",
        r.stdout
    );

    // Without the flag the key is absent, so the default report is unchanged.
    let r = run(&db, &["doctor", "--json"]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(data(&r).get("sketches_rebuilt").is_none(), "{:?}", r.stdout);

    let _ = std::fs::remove_file(&db);
}
