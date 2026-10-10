//! `anamn init` key bootstrap: fresh homes get a working key with no
//! prior setup (headless here: no OS store, piped stdin).
//!
//! Each command gets env explicitly (parallel-safe). Temp paths unique
//! per process + counter. The interactive confirm gate needs a TTY plus
//! a working OS store, so it is unit-pinned (recovery roundtrip) and
//! review-covered; these tests pin every headless path.

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_anamn"))
}

fn tmp_db(tag: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!(
        "anamn-init-key-{}-{}-{}.db",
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

fn run(db: &std::path::Path, args: &[&str], key: Option<&str>) -> Child {
    let mut cmd = Command::new(bin());
    cmd.args(args)
        .env("ANAMN_DB", db)
        .env("ANAMN_TEST_KEYSTORE", "off")
        .env_remove("ANAMN_TEST_KEY")
        .env_remove("ANAMN_HARNESS")
        .env_remove("ANAMN_SESSION");
    if let Some(k) = key {
        cmd.env("ANAMN_TEST_KEY", k);
    }
    let out = cmd.output().expect("run anamn");
    Child {
        code: out.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out.stdout).to_string(),
        stderr: String::from_utf8_lossy(&out.stderr).to_string(),
    }
}

fn cleanup(db: &std::path::Path) {
    let _ = std::fs::remove_file(db);
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut os = db.as_os_str().to_owned();
        os.push(suffix);
        let _ = std::fs::remove_file(PathBuf::from(os));
    }
}

fn export_of(stdout: &str) -> String {
    let env: serde_json::Value = serde_json::from_str(stdout).expect("envelope");
    assert_eq!(env["ok"], true);
    assert_eq!(env["data"]["key_source"], "generated-printed");
    env["data"]["export"]
        .as_str()
        .expect("export line")
        .split('"')
        .nth(1)
        .expect("quoted key")
        .to_string()
}

/// Fresh home, headless: init prints a working export line and the
/// exported key opens the store (remember + search prove the loop).
#[test]
fn headless_fresh_init_prints_working_export() {
    let db = tmp_db("fresh");
    let r = run(&db, &["init", "--json"], None);
    assert_eq!(r.code, 0, "init: {}", r.stderr);
    let key = export_of(&r.stdout);
    assert!(db.exists(), "store file must exist");
    let r = run(
        &db,
        &["remember", "--text", "bootstrap loop wisteria"],
        Some(&key),
    );
    assert_eq!(r.code, 0, "remember: {}", r.stderr);
    let r = run(&db, &["search", "--json", "wisteria"], Some(&key));
    assert_eq!(r.code, 0, "search: {}", r.stderr);
    let env: serde_json::Value = serde_json::from_str(&r.stdout).expect("envelope");
    assert_eq!(env["data"].as_array().expect("hits").len(), 1);
    cleanup(&db);
}

/// Existing database plus missing key: clear join guidance, no
/// silent re-key, no store wipe.
#[test]
fn existing_db_missing_key_errors_loudly() {
    let db = tmp_db("kept");
    let r = run(&db, &["init", "--json"], None);
    assert_eq!(r.code, 0, "setup init: {}", r.stderr);
    let key = export_of(&r.stdout);
    let r = run(&db, &["init", "--json"], None);
    assert_ne!(r.code, 0, "second keyless init must fail");
    assert!(r.stdout.contains("key set"), "got: {}", r.stdout);
    // The original key still opens the untouched store.
    let r = run(&db, &["search", "--json", "wisteria"], Some(&key));
    assert_eq!(r.code, 0, "original key must survive: {}", r.stderr);
    cleanup(&db);
}

/// Env-provided keys behave exactly as before: no export field, no
/// recovery display, source reported as env.
#[test]
fn env_key_init_unchanged() {
    let db = tmp_db("env");
    let r = run(&db, &["init", "--json"], Some("wp1-init-key"));
    assert_eq!(r.code, 0, "init: {}", r.stderr);
    let env: serde_json::Value = serde_json::from_str(&r.stdout).expect("envelope");
    assert_eq!(env["data"]["key_source"], "env");
    assert!(
        env["data"].get("export").is_none(),
        "no export for env keys"
    );
    cleanup(&db);
}

/// Human headless output carries the export line on stdout.
#[test]
fn human_headless_prints_export_line() {
    let db = tmp_db("human");
    let r = run(&db, &["init"], None);
    assert_eq!(r.code, 0, "init: {}", r.stderr);
    assert!(
        r.stdout.contains("export ANAMN_TEST_KEY="),
        "got: {}",
        r.stdout
    );
    cleanup(&db);
}
