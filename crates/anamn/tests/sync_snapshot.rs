//! P5a CLI test: `sync snapshot --out` then `sync catch-up --from`
//! into a fresh dir; the project-facet memory is searchable there.
//!
//! Each command gets env explicitly (parallel-safe, no process-env
//! mutation). Temp paths are unique per process + counter.

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_anamn"))
}

fn tmp_base() -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!("anamn-catchup-{}-{}.d", std::process::id(), n))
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
        .env("ANAMN_TEST_KEY", "wp5a-cli-key")
        .env_remove("ANAMN_KEY")
        .output()
        .expect("run anamn");
    Child {
        code: out.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out.stdout).to_string(),
        stderr: String::from_utf8_lossy(&out.stderr).to_string(),
    }
}

#[test]
fn snapshot_then_catch_up_converges_fresh_dir() {
    let base = tmp_base();
    std::fs::create_dir_all(&base).expect("temp dir");
    let db_a = base.join("a.db");
    let db_c = base.join("c.db");
    let mbox = base.join("mailbox");
    let mbox_url = format!("file://{}", mbox.display());
    let snap = base.join("snap.age");

    let token = format!("cli-catchup-wisteria-{}", std::process::id());

    // Device A: remember with the project facet, sync on, sync now.
    let r = run(
        &db_a,
        &[
            "remember",
            "--text",
            &format!("{token} grove"),
            "--facet",
            "project=foo",
        ],
    );
    assert_eq!(r.code, 0, "remember: {}", r.stderr);
    let r = run(&db_a, &["sync", "on", &mbox_url]);
    assert_eq!(r.code, 0, "sync on: {}", r.stderr);
    let r = run(&db_a, &["sync", "now"]);
    assert_eq!(r.code, 0, "sync now: {}", r.stderr);

    // Snapshot A's live set.
    let r = run(
        &db_a,
        &["sync", "snapshot", "--out", snap.to_str().unwrap()],
    );
    assert_eq!(r.code, 0, "snapshot: {}", r.stderr);
    assert!(snap.exists(), "snapshot file must exist");

    // Fresh dir catches up from the snapshot plus the mailbox tail.
    let r = run(
        &db_c,
        &[
            "sync",
            "catch-up",
            "--from",
            snap.to_str().unwrap(),
            "--mailbox",
            &mbox_url,
            "--json",
        ],
    );
    assert_eq!(r.code, 0, "catch-up: {}", r.stderr);
    let env: serde_json::Value = serde_json::from_str(&r.stdout).expect("envelope");
    assert_eq!(env["data"]["imported"], 1);
    assert_eq!(
        env["data"]["applied"], 0,
        "snapshot already covered the tail"
    );

    // Same project facet search matches on the fresh dir.
    let r = run(&db_c, &["search", "--json", &token]);
    assert_eq!(r.code, 0, "search: {}", r.stderr);
    let env: serde_json::Value = serde_json::from_str(&r.stdout).expect("envelope");
    let hits = env["data"].as_array().expect("hits array");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0]["facets"], serde_json::json!(["project=foo"]));

    // Catching up claimed no origin: nothing pending to re-upload.
    let r = run(&db_c, &["sync", "status", "--json"]);
    assert_eq!(r.code, 0, "status: {}", r.stderr);
    let env: serde_json::Value = serde_json::from_str(&r.stdout).expect("envelope");
    assert_eq!(env["data"]["pending"], 0);

    let _ = std::fs::remove_dir_all(&base);
}

/// Catch-up on a NON-empty store: a locally queued row from before the
/// import must survive. Pre-fix `clear_outbox` wiped it (silent upload
/// loss); the fix acks only the rows the import queued.
#[test]
fn catch_up_preserves_previously_queued_local_rows() {
    let base = tmp_base();
    std::fs::create_dir_all(&base).expect("temp dir");
    let db_a = base.join("a.db");
    let db_c = base.join("c.db");
    let mbox = base.join("mailbox");
    let mbox_url = format!("file://{}", mbox.display());
    let snap = base.join("snap.age");

    let token = format!("cli-catchup-local-{}", std::process::id());

    // Device A: one memory, pushed, snapshotted.
    let r = run(&db_a, &["remember", "--text", &format!("{token} grove")]);
    assert_eq!(r.code, 0, "remember A: {}", r.stderr);
    let r = run(&db_a, &["sync", "on", &mbox_url]);
    assert_eq!(r.code, 0, "sync on: {}", r.stderr);
    let r = run(&db_a, &["sync", "now"]);
    assert_eq!(r.code, 0, "sync now: {}", r.stderr);
    let r = run(
        &db_a,
        &["sync", "snapshot", "--out", snap.to_str().unwrap()],
    );
    assert_eq!(r.code, 0, "snapshot: {}", r.stderr);

    // Device C queues a genuine local write BEFORE catching up.
    let local = format!("{token} unsynced local");
    let r = run(&db_c, &["remember", "--text", &local]);
    assert_eq!(r.code, 0, "remember C: {}", r.stderr);

    let r = run(
        &db_c,
        &[
            "sync",
            "catch-up",
            "--from",
            snap.to_str().unwrap(),
            "--mailbox",
            &mbox_url,
            "--json",
        ],
    );
    assert_eq!(r.code, 0, "catch-up: {}", r.stderr);

    // C's own row is still queued for upload; only borrowed rows acked.
    let r = run(&db_c, &["sync", "status", "--json"]);
    assert_eq!(r.code, 0, "status: {}", r.stderr);
    let env: serde_json::Value = serde_json::from_str(&r.stdout).expect("envelope");
    assert_eq!(env["data"]["pending"], 1, "local row must survive catch-up");
    let r = run(&db_c, &["search", "--json", &local]);
    assert_eq!(r.code, 0, "search: {}", r.stderr);

    let _ = std::fs::remove_dir_all(&base);
}
