//! A4 of the active-memory plan (#316): `anamn hook settle`, the session-end
//! consolidation step. It claims a per-device window, runs `maintain`
//! proposals without applying any, runs `sync now` when sync is on, keeps
//! its report for `doctor`, and — like the other hooks — never breaks the
//! session that called it.

mod common;

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{Value, json};

const KEY: &str = "test-key-wp1a";

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_anamn"))
}

fn tmp_db(tag: &str) -> common::TempPath {
    common::file(&format!("anamn-settle-hook-{tag}"))
}

/// Run with `stdin` piped in and the harness env the caller sets; every
/// other caller env scrubbed.
fn run_env(
    db: &Path,
    key: Option<&str>,
    env: &[(&str, &str)],
    args: &[&str],
    stdin: &str,
) -> (i32, String, String) {
    let mut cmd = Command::new(bin());
    cmd.args(args)
        .env("ANAMN_DB", db)
        .env("ANAMN_TEST_KEYSTORE", "off")
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env_remove("ANAMN_KEY")
        .env_remove("ANAMN_HARNESS")
        .env_remove("ANAMN_SESSION")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    match key {
        Some(k) => cmd.env("ANAMN_TEST_KEY", k),
        None => cmd.env_remove("ANAMN_TEST_KEY"),
    };
    for (k, v) in env {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().expect("spawn anamn");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(stdin.as_bytes())
        .expect("write stdin");
    let out = child.wait_with_output().expect("wait");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

fn settle(db: &Path, args: &[&str]) -> Value {
    let mut argv = vec!["hook", "settle", "--json"];
    argv.extend_from_slice(args);
    let (code, out, err) = run_env(db, Some(KEY), &[], &argv, "");
    assert_eq!(code, 0, "hook settle: {err}{out}");
    let env: Value = serde_json::from_str(&out).expect("settle --json is JSON");
    env["data"].clone()
}

fn data(db: &Path, args: &[&str]) -> Value {
    let (code, out, err) = run_env(db, Some(KEY), &[], args, "");
    assert_eq!(code, 0, "{args:?}: {err}{out}");
    serde_json::from_str::<Value>(&out).expect("JSON")["data"].clone()
}

/// Every live row, as the plaintext export writes it.
fn rows(db: &Path) -> Value {
    let (code, out, err) = run_env(
        db,
        Some(KEY),
        &[],
        &["export", "--plaintext", "--confirm"],
        "",
    );
    assert_eq!(code, 0, "export: {err}{out}");
    serde_json::from_str(&out).expect("export is a JSON array")
}

#[test]
fn a_settle_holds_its_window_on_the_device() {
    let db = tmp_db("window");
    data(&db, &["init", "--json"]);
    let first = settle(&db, &[]);
    assert_eq!(first["settled"], true, "{first}");
    assert_eq!(
        first["sync"],
        json!({"ran": false, "reason": "sync-not-on"})
    );
    let at = first["at"].as_i64().expect("at");

    let second = settle(&db, &[]);
    assert_eq!(
        second,
        json!({"settled": false, "reason": "rate-limited", "last_at": at})
    );
    // A zero window settles every time.
    assert_eq!(settle(&db, &["--every", "0"])["settled"], true);
}

#[test]
fn proposals_are_reported_never_applied() {
    let db = tmp_db("dry");
    data(&db, &["init", "--json"]);
    data(
        &db,
        &[
            "remember",
            "--json",
            "--text",
            "the staging host is blue",
            "--valid-until",
            "1",
        ],
    );
    // Two copies of one fact: a Duplicate proposal would tombstone one.
    for _ in 0..2 {
        data(
            &db,
            &[
                "remember",
                "--json",
                "--text",
                "the release branch is cut every friday at noon",
            ],
        );
    }
    // A quarantined capture stays quarantined: settle promotes nothing (#308).
    let cfg = db.with_extension("cfg").join("anamn");
    std::fs::create_dir_all(&cfg).expect("config dir");
    std::fs::write(cfg.join("config.toml"), "[hooks]\ncapture = true\n").expect("opt in (#320)");
    let (code, _, err) = run_env(
        &db,
        Some(KEY),
        &[],
        &["hook", "capture"],
        r#"{"user": "From now on, always squash-merge every PR"}"#,
    );
    assert_eq!(code, 0, "{err}");
    let before = data(&db, &["profile", "--json"]);
    assert_eq!(before["by_tier"]["imported"], 1, "{before}");
    let rows_before = rows(&db);

    let report = settle(&db, &[]);
    assert_eq!(report["proposals"]["expired"], 1, "{report}");
    assert_eq!(report["proposals"]["duplicate"], 1, "{report}");

    let after = data(&db, &["profile", "--json"]);
    assert_eq!(after["live"], before["live"], "nothing tombstoned");
    assert_eq!(after["by_tier"], before["by_tier"], "nothing promoted");
    assert_eq!(rows(&db), rows_before, "no row changed");
}

#[test]
fn a_switched_off_or_failing_sync_is_recorded_not_fatal() {
    let db = tmp_db("sync-off");
    let mailbox = db.with_extension("mailbox");
    std::fs::create_dir_all(&mailbox).expect("mailbox dir");
    let url = format!("file://{}", mailbox.display());
    data(&db, &["init", "--json"]);
    data(&db, &["sync", "on", url.as_str(), "--json"]);
    data(&db, &["sync", "off", "--json"]);
    let report = settle(&db, &[]);
    assert_eq!(report["sync"], json!({"ran": false, "reason": "sync-off"}));

    // A mailbox nothing answers: the round fails, settle still reports.
    let db = tmp_db("sync-fail");
    data(&db, &["init", "--json"]);
    data(&db, &["sync", "on", "http://127.0.0.1:9", "--json"]);
    let report = settle(&db, &[]);
    assert_eq!(report["settled"], true, "{report}");
    assert_eq!(report["sync"]["ran"], false, "{report}");
    assert!(report["sync"]["error"].is_string(), "{report}");
}

#[test]
fn sync_runs_when_on_and_the_report_is_kept() {
    let db = tmp_db("sync");
    let mailbox = db.with_extension("mailbox");
    std::fs::create_dir_all(&mailbox).expect("mailbox dir");
    let url = format!("file://{}", mailbox.display());
    data(&db, &["init", "--json"]);
    data(&db, &["sync", "on", url.as_str(), "--json"]);
    data(
        &db,
        &[
            "remember",
            "--json",
            "--text",
            "settle pushes this to the mailbox",
        ],
    );

    let report = settle(&db, &[]);
    assert_eq!(report["sync"]["ran"], true, "{report}");
    assert!(
        report["sync"]["report"]["pushed"].as_u64().unwrap_or(0) >= 1,
        "{report}"
    );
    // Without a mailbox key the file mailbox warns; settle keeps it in the
    // report instead of printing to stderr.
    assert!(
        !report["sync"]["warnings"]
            .as_array()
            .expect("warnings")
            .is_empty()
    );
}

#[test]
fn a_broken_store_never_breaks_the_session() {
    let db = tmp_db("broken");
    // No key at all.
    let (code, out, err) = run_env(&db, None, &[], &["hook", "settle", "--json"], "");
    assert_eq!((code, out.as_str()), (0, ""), "{err}");
    // Without --json a settle is silent.
    let (code, out, err) = run_env(&db, Some(KEY), &[], &["hook", "settle"], "");
    assert_eq!((code, out.as_str(), err.as_str()), (0, "", ""));
}
