//! J4 (#342): `search --since/--until/--sort recent`, and the listing path
//! for a `*` or empty query. The store has no test clock, so the range tests
//! use unix timestamps taken around the rows they create.

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_anamn"))
}

struct Child {
    code: i32,
    stdout: String,
    stderr: String,
}

fn run(db: &Path, args: &[&str]) -> Child {
    let out = Command::new(bin())
        .args(args)
        .env("ANAMN_DB", db)
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env("ANAMN_TEST_KEY", "test-key-wp1a")
        .env("ANAMN_TEST_KEYSTORE", "off")
        .env_remove("ANAMN_KEY")
        .env_remove("ANAMN_HARNESS")
        .env_remove("ANAMN_SESSION")
        .output()
        .expect("run anamn");
    Child {
        code: out.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out.stdout).to_string(),
        stderr: String::from_utf8_lossy(&out.stderr).to_string(),
    }
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_secs() as i64
}

fn remember(db: &Path, text: &str) {
    let r = run(db, &["remember", "--json", "--text", text]);
    assert_eq!(r.code, 0, "{}", r.stderr);
}

/// Bodies of `search --json` hits, in order, plus the envelope.
fn bodies(db: &Path, args: &[&str]) -> (Vec<String>, serde_json::Value) {
    let mut argv = vec!["search", "--json"];
    argv.extend_from_slice(args);
    let r = run(db, &argv);
    assert_eq!(r.code, 0, "{argv:?}: {}", r.stderr);
    let env: serde_json::Value = serde_json::from_str(&r.stdout).expect("envelope");
    let bodies = env["data"]
        .as_array()
        .expect("data array")
        .iter()
        .map(|m| m["body"].as_str().unwrap_or("").to_string())
        .collect();
    (bodies, env)
}

/// An old row and a new row, a second apart, so `updated_at` differs.
fn two_rows(tag: &str) -> (common::TempPath, i64) {
    let db = common::file(&format!("anamn-since-{tag}.db"));
    remember(&db, "older heron note");
    std::thread::sleep(std::time::Duration::from_millis(1_100));
    let mid = now();
    remember(&db, "newer heron note");
    (db, mid)
}

#[test]
fn since_keeps_only_rows_written_at_or_after_the_bound() {
    let (db, mid) = two_rows("since");
    let (all, _) = bodies(&db, &["heron"]);
    assert_eq!(all.len(), 2);
    let (got, env) = bodies(&db, &["--since", &mid.to_string(), "heron"]);
    assert_eq!(got, vec!["newer heron note"]);
    assert_eq!(env["total"], 1, "{env}");
    // A duration is "that long before now": everything is within a day.
    let (got, _) = bodies(&db, &["--since", "1d", "heron"]);
    assert_eq!(got.len(), 2);
    // A bound in the future matches nothing.
    let (got, _) = bodies(&db, &["--since", &(now() + 3_600).to_string(), "heron"]);
    assert!(got.is_empty());
}

#[test]
fn until_keeps_only_rows_written_at_or_before_the_bound() {
    let (db, mid) = two_rows("until");
    let (got, _) = bodies(&db, &["--until", &(mid - 1).to_string(), "heron"]);
    assert_eq!(got, vec!["older heron note"]);
}

#[test]
fn sort_recent_orders_newest_first_and_default_is_unchanged() {
    let (db, _) = two_rows("sort");
    let (got, _) = bodies(&db, &["--sort", "recent", "heron"]);
    assert_eq!(got, vec!["newer heron note", "older heron note"]);
    let (relevance, _) = bodies(&db, &["--sort", "relevance", "heron"]);
    let (plain, _) = bodies(&db, &["heron"]);
    assert_eq!(relevance, plain);
}

#[test]
fn star_and_empty_query_list_the_range_and_page_after_filtering() {
    let (db, mid) = two_rows("list");
    for q in ["*", ""] {
        let (got, env) = bodies(&db, &["--since", "1d", "--sort", "recent", q]);
        assert_eq!(got, vec!["newer heron note", "older heron note"], "{q:?}");
        assert_eq!(env["total"], 2);
        let (got, env) = bodies(
            &db,
            &["--sort", "recent", "--limit", "1", "--offset", "1", q],
        );
        assert_eq!(got, vec!["older heron note"], "{q:?}");
        assert_eq!(env["total"], 2);
        assert_eq!(env["truncated"], false);
        let (got, _) = bodies(&db, &["--since", &mid.to_string(), q]);
        assert_eq!(got, vec!["newer heron note"], "{q:?}");
    }
    // Bare `*` is the unchanged whole-set dump, and a bare empty query is
    // still refused.
    let (got, _) = bodies(&db, &["--limit", "1", "*"]);
    assert_eq!(got.len(), 2);
    let r = run(&db, &["search", "--json", ""]);
    assert_ne!(r.code, 0);
}

#[test]
fn json_envelope_shape_is_unchanged() {
    let (db, _) = two_rows("shape");
    let (_, plain) = bodies(&db, &["heron"]);
    let (_, recent) = bodies(&db, &["--since", "1d", "--sort", "recent", "heron"]);
    let keys = |v: &serde_json::Value| {
        let mut k: Vec<String> = v.as_object().unwrap().keys().cloned().collect();
        k.sort();
        k
    };
    assert_eq!(keys(&plain), keys(&recent));
    assert_eq!(keys(&plain["data"][0]), keys(&recent["data"][0]));
}

#[test]
fn a_bad_duration_is_a_usage_error() {
    let db = common::file("anamn-since-bad.db");
    remember(&db, "anything");
    for args in [
        ["--since=soon", "x"],
        ["--since=5x", "x"],
        ["--until=-1d", "x"],
        ["--since=", "x"],
    ] {
        let r = run(&db, &["search", args[0], "*"]);
        assert_eq!(r.code, 2, "{args:?}: {}", r.stderr);
        assert!(r.stderr.contains("duration"), "{args:?}: {}", r.stderr);
    }
}

#[test]
fn since_after_until_is_refused() {
    let db = common::file("anamn-since-empty-range.db");
    remember(&db, "anything");
    let r = run(&db, &["search", "--since", "1d", "--until", "2d", "*"]);
    assert_eq!(r.code, 1, "{}", r.stderr);
    assert!(r.stderr.contains("after --until"), "{}", r.stderr);
}

#[test]
fn the_time_flags_are_refused_with_as_of_and_sketch() {
    let db = common::file("anamn-since-conflict.db");
    remember(&db, "anything");
    let r = run(&db, &["search", "--since", "1d", "--as-of", "5", "x"]);
    assert_eq!(r.code, 2, "{}", r.stderr);
    let r = run(&db, &["search", "--since", "1d", "--sketch", "x"]);
    assert_eq!(r.code, 2, "{}", r.stderr);
}

#[test]
fn a_file_fusion_mode_never_blocks_a_time_listing() {
    let db = common::file("anamn-since-fusion.db");
    remember(&db, "a fused heron");
    let cfg = db.with_extension("cfg").join("anamn");
    std::fs::create_dir_all(&cfg).expect("cfg dir");
    std::fs::write(cfg.join("config.toml"), "[search]\nfusion = \"rrf\"\n").expect("cfg");
    let r = run(&db, &["search", "--json", "--since", "1d", "*"]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(r.stdout.contains("heron"), "{}", r.stdout);
    let r = run(&db, &["search", "--sort", "recent", "heron"]);
    assert_eq!(r.code, 1, "a ranked query cannot honour both: {}", r.stderr);
    assert!(r.stderr.contains("--sort recent"), "{}", r.stderr);
    std::fs::remove_dir_all(db.with_extension("cfg")).ok();
}
