//! WP3 CLI export/import tests: encrypted round-trip, plaintext gate.
//!
//! Each test uses unique temp paths and passes env explicitly to the child,
//! so tests are parallel-safe (no process-env mutation).

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_anamn"))
}

fn tmp(tag: &str, ext: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!(
        "anamn-exp-{}-{}-{}.{}",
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

fn run(db: &std::path::Path, args: &[&str]) -> Child {
    let out = Command::new(bin())
        .args(args)
        .env("ANAMN_DB", db)
        .env("ANAMN_TEST_KEY", "wp3-cli-key")
        .env_remove("ANAMN_KEY")
        .output()
        .expect("run anamn");
    Child {
        code: out.status.code().unwrap_or(-1),
        stdout: out.stdout,
        stderr: String::from_utf8_lossy(&out.stderr).to_string(),
    }
}

#[test]
fn encrypted_export_roundtrips_into_fresh_db() {
    let db = tmp("src", "db");
    let fresh = tmp("dst", "db");
    let archive = tmp("archive", "age");

    let r = run(
        &db,
        &["remember", "--text", "cli export caravan emberlight"],
    );
    assert_eq!(r.code, 0, "remember: {}", r.stderr);

    let r = run(&db, &["export", "--out", archive.to_str().unwrap()]);
    assert_eq!(r.code, 0, "export: {}", r.stderr);

    let bytes = std::fs::read(&archive).expect("read archive");
    assert!(
        bytes.starts_with(b"age-encryption.org"),
        "must be an age file"
    );
    assert!(
        !bytes.windows(6).any(|w| w == b"caravan"),
        "plaintext leaked in age export"
    );

    let r = run(&fresh, &["import", archive.to_str().unwrap(), "--json"]);
    assert_eq!(r.code, 0, "import: {}", r.stderr);
    let env: serde_json::Value = serde_json::from_slice(&r.stdout).expect("envelope");
    assert_eq!(env["data"]["imported"], 1);
    assert_eq!(env["data"]["conflicts"], 0);

    let r = run(&fresh, &["search", "--json", "caravan"]);
    assert_eq!(r.code, 0, "search: {}", r.stderr);
    let env: serde_json::Value = serde_json::from_slice(&r.stdout).expect("envelope");
    assert_eq!(env["data"].as_array().unwrap().len(), 1);

    // Re-import into the source db: conflict, not overwrite.
    let r = run(&db, &["import", archive.to_str().unwrap(), "--json"]);
    assert_eq!(r.code, 0, "reimport: {}", r.stderr);
    let env: serde_json::Value = serde_json::from_slice(&r.stdout).expect("envelope");
    assert_eq!(env["data"]["imported"], 0);
    assert_eq!(env["data"]["conflicts"], 1);

    for p in [&db, &fresh, &archive] {
        let _ = std::fs::remove_file(p);
    }
}

#[test]
fn plaintext_export_needs_confirm() {
    let db = tmp("plain", "db");
    let plain_file = tmp("plain", "json");

    let r = run(&db, &["remember", "--text", "cli plaintext gate gibbous"]);
    assert_eq!(r.code, 0, "remember: {}", r.stderr);

    // Without --confirm: refuse, exit 1.
    let r = run(&db, &["export", "--plaintext"]);
    assert_eq!(r.code, 1, "plaintext without --confirm must fail");
    assert!(r.stderr.contains("--confirm"), "must say why: {}", r.stderr);

    // With --confirm: raw JSON array on stdout.
    let r = run(&db, &["export", "--plaintext", "--confirm"]);
    assert_eq!(r.code, 0, "confirm export: {}", r.stderr);
    let parsed: serde_json::Value = serde_json::from_slice(&r.stdout).expect("json array");
    assert_eq!(parsed.as_array().unwrap().len(), 1);
    assert_eq!(parsed[0]["body"], "cli plaintext gate gibbous");

    // Plaintext file imports into a fresh db.
    std::fs::write(&plain_file, &r.stdout).expect("write plaintext");
    let fresh = tmp("plaindst", "db");
    let r = run(&fresh, &["import", plain_file.to_str().unwrap()]);
    assert_eq!(r.code, 0, "import plaintext: {}", r.stderr);
    let r = run(&fresh, &["search", "gibbous"]);
    assert_eq!(r.code, 0);
    assert!(String::from_utf8_lossy(&r.stdout).contains("gibbous"));

    for p in [&db, &fresh, &plain_file] {
        let _ = std::fs::remove_file(p);
    }
}
#[test]
fn plaintext_export_reminds_to_shred() {
    // #140: a plaintext export outlives the command; say so and name
    // the path when there is one.
    let db = tmp("shred", "db");
    let plain_file = tmp("shred", "json");
    let r = run(&db, &["remember", "--text", "cli shred reminder cobalt"]);
    assert_eq!(r.code, 0, "remember: {}", r.stderr);

    let r = run(&db, &["export", "--plaintext", "--confirm"]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(r.stderr.contains("unencrypted"), "{}", r.stderr);

    let path = plain_file.to_str().unwrap();
    let r = run(&db, &["export", "--plaintext", "--confirm", "--out", path]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(
        r.stderr.contains("unencrypted") && r.stderr.contains(path),
        "must name the path: {}",
        r.stderr
    );

    for p in [&db, &plain_file] {
        let _ = std::fs::remove_file(p);
    }
}
