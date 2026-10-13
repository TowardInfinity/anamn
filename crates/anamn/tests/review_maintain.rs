//! R1/M1 at the CLI: review listing + drop, maintain dry-run + apply.
//!
//! Each command gets env explicitly (parallel-safe). Temp paths unique
//! per process + counter. `--older-than 0` forces the age gate so
//! headless tests need no clock tricks.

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
        "anamn-review-cli-{}-{}-{}.db",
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

fn run(db: &std::path::Path, args: &[&str]) -> Child {
    let out = Command::new(bin())
        .args(args)
        .env("ANAMN_DB", db)
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env("ANAMN_TEST_KEY", "wp-review-key")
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

fn data(stdout: &str) -> serde_json::Value {
    let env: serde_json::Value = serde_json::from_str(stdout).expect("envelope");
    assert_eq!(env["ok"], true);
    env["data"].clone()
}

fn cleanup(db: &std::path::Path) {
    let _ = std::fs::remove_file(db);
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut os = db.as_os_str().to_owned();
        os.push(suffix);
        let _ = std::fs::remove_file(PathBuf::from(os));
    }
}

#[test]
fn review_empty_reports_nothing_stale() {
    let db = tmp_db("empty");
    let r = run(&db, &["remember", "--text", "fresh wisteria one", "--json"]);
    assert_eq!(r.code, 0, "seed: {}", r.stderr);
    let r = run(&db, &["review", "--json"]);
    assert_eq!(r.code, 0, "review: {}", r.stderr);
    assert_eq!(
        data(&r.stdout)["candidates"]
            .as_array()
            .expect("list")
            .len(),
        0
    );
    let r = run(&db, &["review"]);
    assert_eq!(r.code, 0, "review: {}", r.stderr);
    assert!(r.stdout.contains("nothing stale"), "got: {}", r.stdout);
    cleanup(&db);
}

#[test]
fn review_drop_tombstones_and_history_recovers() {
    let db = tmp_db("drop");
    let r = run(
        &db,
        &["remember", "--text", "doomed wisteria two", "--json"],
    );
    assert_eq!(r.code, 0, "seed: {}", r.stderr);
    let id = data(&r.stdout)["id"].as_str().expect("id").to_string();
    // Forced age gate surfaces it.
    let r = run(&db, &["review", "--older-than", "0", "--json"]);
    assert_eq!(r.code, 0, "review: {}", r.stderr);
    let cands = data(&r.stdout)["candidates"]
        .as_array()
        .expect("list")
        .clone();
    assert_eq!(cands.len(), 1);
    assert_eq!(cands[0]["reason"], "stale");
    assert_eq!(cands[0]["id"].as_str().unwrap(), id);
    // Drop hides from live surfaces but keeps history.
    let r = run(&db, &["review", "--drop", &id, "--json"]);
    assert_eq!(r.code, 0, "drop: {}", r.stderr);
    assert_eq!(data(&r.stdout)["dropped"], true);
    let r = run(&db, &["search", "--json", "doomed"]);
    assert_eq!(r.code, 0, "search: {}", r.stderr);
    assert_eq!(data(&r.stdout).as_array().expect("hits").len(), 0);
    let r = run(&db, &["history", "--json", &id]);
    assert_eq!(r.code, 0, "history: {}", r.stderr);
    assert!(
        !data(&r.stdout)["versions"]
            .as_array()
            .expect("versions")
            .is_empty()
    );
    // Unknown ids fail loudly.
    let r = run(&db, &["review", "--drop", "no-such-id", "--json"]);
    assert_ne!(r.code, 0, "unknown drop must fail");
    assert!(r.stdout.contains("not-found"), "got: {}", r.stdout);
    cleanup(&db);
}

#[test]
fn maintain_dry_run_writes_nothing_and_apply_drops() {
    let db = tmp_db("maint");
    for body in [
        "duplicate wisteria ledger entry",
        "duplicate wisteria ledger entry",
        "unrelated wisteria solo",
    ] {
        let r = run(&db, &["remember", "--text", body, "--json"]);
        assert_eq!(r.code, 0, "seed: {}", r.stderr);
    }
    // Dry run (default): proposes, writes nothing.
    let r = run(&db, &["maintain", "--json"]);
    assert_eq!(r.code, 0, "maintain: {}", r.stderr);
    let d = data(&r.stdout);
    assert_eq!(d["dry_run"], true);
    let props = d["proposals"].as_array().expect("proposals").clone();
    assert_eq!(props.len(), 1, "one dup pair: {props:?}");
    assert_eq!(props[0]["kind"], "duplicate");
    let r = run(&db, &["search", "--json", "duplicate"]);
    assert_eq!(data(&r.stdout).as_array().expect("hits").len(), 2);
    // Apply: higher id tombstoned, solo untouched.
    let r = run(&db, &["maintain", "--apply", "--json"]);
    assert_eq!(r.code, 0, "apply: {}", r.stderr);
    let d = data(&r.stdout);
    assert_eq!(d["dry_run"], false);
    assert_eq!(d["applied"].as_array().expect("applied").len(), 1);
    let r = run(&db, &["search", "--json", "duplicate"]);
    assert_eq!(data(&r.stdout).as_array().expect("hits").len(), 1);
    let r = run(&db, &["search", "--json", "unrelated"]);
    assert_eq!(data(&r.stdout).as_array().expect("hits").len(), 1);
    cleanup(&db);
}

#[test]
fn maintain_nudges_never_auto_resolve() {
    let db = tmp_db("nudge");
    let r = run(&db, &["remember", "--text", "contested wisteria", "--json"]);
    assert_eq!(r.code, 0, "seed: {}", r.stderr);
    let id = data(&r.stdout)["id"].as_str().expect("id").to_string();
    let r = run(
        &db,
        &[
            "remember",
            "--text",
            "rival wisteria",
            "--id",
            &id,
            "--json",
        ],
    );
    assert_eq!(r.code, 0, "conflict: {}", r.stderr);
    // Fresh conflict needs a forced age gate (default threshold is 90d).
    let r = run(&db, &["maintain", "--apply", "--older-than", "0", "--json"]);
    assert_eq!(r.code, 0, "apply: {}", r.stderr);
    let d = data(&r.stdout);
    assert_eq!(d["skipped_nudges"], 1);
    assert_eq!(d["applied"].as_array().expect("applied").len(), 0);
    let r = run(&db, &["history", "--json", &id]);
    assert_eq!(r.code, 0, "history: {}", r.stderr);
    cleanup(&db);
}

#[test]
fn review_surfaces_expired_validity_window() {
    let db = tmp_db("validity");
    // A window that closed in the past is expired immediately.
    let r = run(
        &db,
        &[
            "remember",
            "--text",
            "expiring wisteria token",
            "--valid-until",
            "1",
            "--json",
        ],
    );
    assert_eq!(r.code, 0, "seed: {}", r.stderr);
    let id = data(&r.stdout)["id"].as_str().expect("id").to_string();
    // The window is persisted and visible via get.
    let r = run(&db, &["get", "--json", &id]);
    assert_eq!(r.code, 0, "get: {}", r.stderr);
    assert_eq!(data(&r.stdout)["valid_to"], serde_json::json!(1));

    // review surfaces it as expired (expiry needs no age gate).
    let r = run(&db, &["review", "--json"]);
    assert_eq!(r.code, 0, "review: {}", r.stderr);
    let cands = data(&r.stdout)["candidates"]
        .as_array()
        .expect("list")
        .clone();
    assert_eq!(cands.len(), 1, "one expired: {cands:?}");
    assert_eq!(cands[0]["reason"], "expired");
    assert_eq!(cands[0]["id"].as_str().unwrap(), id);

    // A still-open window (duration form) is not expired.
    let r = run(
        &db,
        &[
            "remember",
            "--text",
            "open wisteria window",
            "--valid-until",
            "30d",
            "--json",
        ],
    );
    assert_eq!(r.code, 0, "seed2: {}", r.stderr);
    let r = run(&db, &["review", "--json"]);
    let cands = data(&r.stdout)["candidates"]
        .as_array()
        .expect("list")
        .clone();
    assert_eq!(cands.len(), 1, "only the expired one: {cands:?}");

    // maintain dry-run proposes the expiry (deterministic, writes nothing).
    let r = run(&db, &["maintain", "--json"]);
    assert_eq!(r.code, 0, "maintain: {}", r.stderr);
    let props = data(&r.stdout)["proposals"]
        .as_array()
        .expect("proposals")
        .clone();
    assert!(
        props
            .iter()
            .any(|p| p["kind"] == "expired" && p["ids"][0].as_str() == Some(id.as_str())),
        "expired proposal present: {props:?}"
    );

    // Bad input is a clean usage error, not a panic.
    let r = run(
        &db,
        &["remember", "--text", "bad", "--valid-until", "3q", "--json"],
    );
    assert_ne!(r.code, 0, "bad unit must fail: {}", r.stdout);
    // Inverted window refused.
    let r = run(
        &db,
        &[
            "remember",
            "--text",
            "inverted",
            "--valid-from",
            "200",
            "--valid-until",
            "100",
            "--json",
        ],
    );
    assert_ne!(r.code, 0, "inverted window must fail: {}", r.stdout);

    cleanup(&db);
}
