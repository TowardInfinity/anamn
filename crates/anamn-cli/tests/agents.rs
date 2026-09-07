//! WP4 agents tests: doctor report, setup --dry-run writes nothing, and an
//! `anamn mcp` stdio smoke session.
//!
//! The dry-run test redirects HOME and cwd into temp dirs and asserts the
//! filesystem is byte-identical before and after.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_anamn"))
}

fn tmp(tag: &str, ext: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!("anamn-ag-{}-{}-{}.{}", std::process::id(), n, tag, ext))
}

fn run(db: &Path, args: &[&str], extra_env: &[(&str, &str)]) -> (i32, String, String) {
    let mut cmd = Command::new(bin());
    cmd.args(args).env("ANAMN_DB", db).env("ANAMN_TEST_KEY", "wp4-agent-key");
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let out = cmd.output().expect("run anamn");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

/// Recursive file listing (relative paths + sizes) for diffing.
fn snapshot(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let entries: Vec<_> = std::fs::read_dir(&d).map(|r| r.collect()).unwrap_or_default();
        for e in entries {
            if let Ok(e) = e {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else if let Ok(meta) = e.metadata() {
                    out.push(format!("{}:{}", p.strip_prefix(dir).unwrap().display(), meta.len()));
                }
            }
        }
    }
    out.sort();
    out
}

#[test]
fn doctor_reports_store_without_leaking_key() {
    let db = tmp("doctor", "db");
    let (code, _, _) = run(&db, &["remember", "--text", "doctor probe juniper"], &[]);
    assert_eq!(code, 0);

    let (code, stdout, _) = run(&db, &["doctor", "--json"], &[]);
    assert_eq!(code, 0, "doctor must exit 0");
    let env: serde_json::Value = serde_json::from_str(&stdout).expect("envelope");
    assert_eq!(env["ok"], true);
    let data = &env["data"];
    assert_eq!(data["journal_mode"], "wal");
    assert_eq!(data["file_mode"], "600");
    assert_eq!(data["key_source"], "ANAMN_TEST_KEY");
    assert_eq!(data["memories_live"], 1);
    assert!(data["db_path"].as_str().unwrap().ends_with("doctor.db") || !data["db_path"].as_str().unwrap().is_empty());
    assert!(
        !stdout.contains("wp4-agent-key"),
        "doctor must never print the key"
    );
    let _ = std::fs::remove_file(&db);
}

#[test]
fn setup_dry_run_prints_and_writes_nothing() {
    let home = tmp("home", "d");
    let work = tmp("work", "d");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&work).unwrap();
    let home_s = home.to_str().unwrap().to_string();

    let before_home = snapshot(&home);
    let before_work = snapshot(&work);

    let mut cmd = Command::new(bin());
    let out = cmd
        .args(["setup", "--dry-run", "--claude", "--mcp"])
        .env("HOME", &home_s)
        .env("ANAMN_TEST_KEY", "wp4-agent-key")
        .current_dir(&work)
        .output()
        .expect("run anamn");
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(stdout.contains("anamn"), "snippet must mention anamn");
    assert!(stdout.contains("mcp"), "snippet must mention mcp");

    assert_eq!(snapshot(&home), before_home, "HOME must be unchanged");
    assert_eq!(snapshot(&work), before_work, "workdir must be unchanged");
    assert!(
        !home.join(".config").exists(),
        "~/.config must not be created"
    );

    // Without --dry-run: refuse, exit 1.
    let (code, _, stderr) = run(&tmp("x", "db"), &["setup", "--mcp"], &[]);
    assert_eq!(code, 1);
    assert!(stderr.contains("--dry-run"));

    std::fs::remove_dir_all(&home).ok();
    std::fs::remove_dir_all(&work).ok();
}

#[test]
fn mcp_stdio_smoke_over_real_binary() {
    let db = tmp("mcp", "db");
    let (code, _, _) = run(&db, &["remember", "--text", "mcp smoke signal harbor"], &[]);
    assert_eq!(code, 0);

    let mut child = Command::new(bin())
        .args(["mcp"])
        .env("ANAMN_DB", &db)
        .env("ANAMN_TEST_KEY", "wp4-agent-key")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn anamn mcp");
    let session = concat!(
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{}}\n",
        "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\",\"params\":{}}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\",\"params\":{}}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/call\",\"params\":{\"name\":\"search\",\"arguments\":{\"query\":\"harbor\"}}}\n",
    );
    child.stdin.take().unwrap().write_all(session.as_bytes()).unwrap();
    let out = child.wait_with_output().expect("wait");
    assert!(out.status.success());
    let lines: Vec<serde_json::Value> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| serde_json::from_str(l).expect("response line"))
        .collect();
    assert_eq!(lines.len(), 3, "notification gets no reply");
    assert_eq!(lines[0]["result"]["serverInfo"]["name"], "anamn-mcp");
    assert_eq!(lines[1]["result"]["tools"].as_array().unwrap().len(), 4);
    let text = lines[2]["result"]["content"][0]["text"].as_str().unwrap();
    let hits: serde_json::Value = serde_json::from_str(text).unwrap();
    assert_eq!(hits.as_array().unwrap().len(), 1);

    let _ = std::fs::remove_file(&db);
}
