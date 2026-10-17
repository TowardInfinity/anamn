//! W4 (#206): the programmatic auto-recall hook. It must inject the packed
//! memory for a turn prompt and, on every failure path, inject nothing and
//! exit 0 — a hook never breaks a turn.

mod common;

use std::path::PathBuf;
use std::process::Command;

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_anamn"))
}

fn tmp_db() -> common::TempPath {
    common::file("anamn-hook")
}

struct Out {
    code: i32,
    stdout: String,
    stderr: String,
}

fn run(db: &std::path::Path, key: Option<&str>, args: &[&str]) -> Out {
    let mut cmd = Command::new(bin());
    cmd.args(args).env("ANAMN_DB", db);
    match key {
        Some(k) => {
            cmd.env("ANAMN_TEST_KEY", k);
        }
        None => {
            cmd.env_remove("ANAMN_TEST_KEY");
        }
    }
    // A developer with the production name exported must not change what
    // this hook observes (W5 review).
    {
        cmd.env_remove("ANAMN_KEY");
    }
    let out = cmd.output().expect("run anamn");
    Out {
        code: out.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out.stdout).to_string(),
        stderr: String::from_utf8_lossy(&out.stderr).to_string(),
    }
}

#[test]
fn hook_recall_injects_the_matching_pack() {
    let db = tmp_db();
    let r = run(
        &db,
        Some("hook-key"),
        &["remember", "--text", "bramblewick lantern decision"],
    );
    assert_eq!(r.code, 0, "{}", r.stderr);

    let r = run(
        &db,
        Some("hook-key"),
        &[
            "hook",
            "recall",
            "--budget",
            "400",
            "--",
            "bramblewick lantern",
        ],
    );
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(
        r.stdout.contains("bramblewick lantern decision"),
        "the pack is injected: {:?}",
        r.stdout
    );
    assert!(r.stderr.is_empty(), "a hook says nothing: {:?}", r.stderr);

    let _ = std::fs::remove_file(&db);
}

/// `--json` (#328) gives each injected memory's id beside its body, so the
/// pi/omp extension can skip what it already added to the session; an
/// abstention still prints nothing at all.
#[test]
fn hook_recall_json_names_each_memory_and_abstains_silently() {
    let db = tmp_db();
    let r = run(
        &db,
        Some("hook-key"),
        &[
            "--json",
            "remember",
            "--text",
            "bramblewick lantern decision",
        ],
    );
    assert_eq!(r.code, 0, "{}", r.stderr);
    let id = serde_json::from_str::<serde_json::Value>(&r.stdout).unwrap()["data"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let r = run(
        &db,
        Some("hook-key"),
        &["--json", "hook", "recall", "--", "bramblewick lantern"],
    );
    assert_eq!((r.code, r.stderr.as_str()), (0, ""));
    let v: serde_json::Value = serde_json::from_str(&r.stdout).expect("one envelope");
    assert_eq!(v["ok"], true);
    assert_eq!(
        v["data"]["items"],
        serde_json::json!([{"id": id, "body": "bramblewick lantern decision"}])
    );

    let r = run(
        &db,
        Some("hook-key"),
        &["--json", "hook", "recall", "--", "zzzzqqqq"],
    );
    assert_eq!((r.code, r.stdout.as_str(), r.stderr.as_str()), (0, "", ""));
    let r = run(
        &db,
        None,
        &["--json", "hook", "recall", "--", "bramblewick"],
    );
    assert_eq!((r.code, r.stdout.as_str(), r.stderr.as_str()), (0, "", ""));

    let _ = std::fs::remove_file(&db);
}

#[test]
fn hook_recall_injects_nothing_when_nothing_matches() {
    let db = tmp_db();
    let r = run(&db, Some("hook-key"), &["remember", "--text", "alpha fact"]);
    assert_eq!(r.code, 0, "{}", r.stderr);

    // Nothing matches the question: abstain, exit 0, empty stdout.
    let r = run(
        &db,
        Some("hook-key"),
        &["hook", "recall", "--budget", "400", "--", "zzzzqqqq"],
    );
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(
        r.stdout.is_empty(),
        "abstention injects nothing: {:?}",
        r.stdout
    );

    // A budget too small for any body is also an abstention.
    let r = run(
        &db,
        Some("hook-key"),
        &["hook", "recall", "--budget", "5", "--", "alpha fact"],
    );
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(r.stdout.is_empty(), "nothing fits: {:?}", r.stdout);

    let _ = std::fs::remove_file(&db);
}

#[test]
fn hook_recall_fails_silently_without_a_key_or_a_store() {
    // A real-looking store path with no key available.
    let db = tmp_db();
    let r = run(
        &db,
        Some("hook-key"),
        &["remember", "--text", "guarded fact"],
    );
    assert_eq!(r.code, 0, "{}", r.stderr);
    let with_no_key = run(
        &db,
        None,
        &["hook", "recall", "--budget", "400", "--", "guarded fact"],
    );
    assert_eq!(with_no_key.code, 0, "missing key must not fail the hook");
    assert!(with_no_key.stdout.is_empty(), "{:?}", with_no_key.stdout);
    assert!(with_no_key.stderr.is_empty(), "{:?}", with_no_key.stderr);

    // A file that is not an anamn store at all.
    let garbage = tmp_db();
    std::fs::write(&garbage, b"this is not a store").expect("write");
    let broken = run(
        &garbage,
        Some("hook-key"),
        &["hook", "recall", "--budget", "400", "--", "anything"],
    );
    assert_eq!(broken.code, 0, "a corrupt store must not fail the hook");
    assert!(broken.stdout.is_empty(), "{:?}", broken.stdout);

    let _ = std::fs::remove_file(&db);
    let _ = std::fs::remove_file(&garbage);
}

#[test]
fn hook_install_prints_a_wrapper() {
    let db = tmp_db();
    let r = run(&db, Some("hook-key"), &["hook", "install", "--hermes"]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(
        r.stdout.contains("hook recall"),
        "the wrapper calls the injector: {:?}",
        r.stdout
    );
    assert!(r.stdout.contains("auto-recall"), "{:?}", r.stdout);

    let r = run(
        &db,
        Some("hook-key"),
        &["hook", "install", "--hermes", "--json"],
    );
    assert_eq!(r.code, 0, "{}", r.stderr);
    let env: serde_json::Value = serde_json::from_str(&r.stdout).expect("envelope");
    assert_eq!(env["data"]["harness"], "hermes");
    assert!(
        env["data"]["snippet"]
            .as_str()
            .unwrap()
            .contains("hook recall")
    );

    let _ = std::fs::remove_file(&db);
}
