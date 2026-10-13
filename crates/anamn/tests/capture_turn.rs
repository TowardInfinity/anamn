//! #62: opt-in Hermes turn capture that drops cron/subagent/flush.

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_anamn"))
}

fn tmp_db() -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!("anamn-cap-{}-{}.db", std::process::id(), n))
}

fn run(db: &std::path::Path, args: &[&str]) -> (i32, String) {
    let out = Command::new(bin())
        .args(args)
        .env("ANAMN_DB", db)
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env("ANAMN_TEST_KEY", "wp-cap-key")
        .env_remove("ANAMN_KEY")
        .env_remove("ANAMN_HARNESS")
        .env_remove("ANAMN_SESSION")
        .output()
        .expect("run anamn");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).to_string(),
    )
}

fn data(stdout: &str) -> serde_json::Value {
    let env: serde_json::Value = serde_json::from_str(stdout).expect("envelope");
    assert_eq!(env["ok"], true, "{stdout}");
    env["data"].clone()
}

fn cleanup(db: &std::path::Path) {
    let _ = std::fs::remove_file(db);
    for suffix in ["-wal", "-shm"] {
        let mut os = db.as_os_str().to_owned();
        os.push(suffix);
        let _ = std::fs::remove_file(PathBuf::from(os));
    }
}

#[test]
fn capture_drops_cron_subagent_flush() {
    let db = tmp_db();
    for ctx in ["cron", "subagent", "flush"] {
        let (code, out) = run(
            &db,
            &[
                "capture-turn",
                "--json",
                "--agent-context",
                ctx,
                "--user",
                "job output marker wisteria",
            ],
        );
        assert_eq!(code, 0, "{out}");
        let d = data(&out);
        assert_eq!(d["stored"], false, "ctx={ctx}: {d}");
        assert_eq!(d["skipped"], true, "ctx={ctx}: {d}");
        assert_eq!(
            d["reason"],
            serde_json::json!(format!("agent_context={ctx}"))
        );
    }
    // Zero rows stored.
    let (code, out) = run(&db, &["search", "--json", "*"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(data(&out).as_array().unwrap().len(), 0);
    cleanup(&db);
}

#[test]
fn capture_stores_primary_as_quarantined_experience() {
    let db = tmp_db();
    let (code, out) = run(
        &db,
        &[
            "capture-turn",
            "--json",
            "--user",
            "user asked about wisteria capture",
            "--assistant",
            "assistant explained wisteria capture",
        ],
    );
    assert_eq!(code, 0, "{out}");
    let d = data(&out);
    assert_eq!(d["stored"], true, "{d}");
    let id = d["id"].as_str().unwrap().to_string();

    let (code, out) = run(&db, &["get", "--json", &id]);
    assert_eq!(code, 0, "{out}");
    let mem = data(&out);
    assert!(
        mem["provenance"]
            .as_str()
            .unwrap()
            .starts_with("import:capture"),
        "quarantined: {mem}"
    );
    assert_eq!(mem["facets"], serde_json::json!(["experience"]));

    let (code, out) = run(&db, &["search", "--json", "wisteria"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(data(&out).as_array().unwrap().len(), 1);
    cleanup(&db);
}

#[test]
fn capture_refuses_oversize_body() {
    let db = tmp_db();
    let big = "x".repeat(9000);
    let (code, out) = run(&db, &["capture-turn", "--json", "--user", &big]);
    assert_eq!(code, 0, "{out}");
    let d = data(&out);
    assert_eq!(d["stored"], false);
    assert!(d["reason"].as_str().unwrap().contains("oversize"), "{d}");
    let (code, out) = run(&db, &["search", "--json", "*"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(data(&out).as_array().unwrap().len(), 0);
    cleanup(&db);
}

#[test]
fn setup_hermes_marks_capture_off_by_default() {
    let out = Command::new(bin())
        .args(["setup", "--dry-run", "--hermes"])
        .output()
        .expect("run anamn");
    assert!(out.status.success());
    let s = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(s.contains("capture-turn"), "{s}");
    assert!(s.to_lowercase().contains("off by default"), "{s}");
}
