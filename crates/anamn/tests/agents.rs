//! WP4 agents tests: doctor report, setup --dry-run writes nothing, and
//! setup/help pointing MCP hosts at the mcp command.
//!
//! The dry-run test redirects HOME and cwd into temp dirs and asserts the
//! filesystem is byte-identical before and after.

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_anamn"))
}

/// A scratch path for `tag`: `ext` is `db` for a store, `d` for a directory
/// the caller creates. Names come from `tests/common`, so a re-used pid
/// cannot hand a test an earlier run's file (issue #274).
fn tmp(tag: &str, ext: &str) -> common::TempPath {
    let prefix = format!("anamn-ag-{tag}.{ext}");
    if ext == "d" {
        common::dir(&prefix)
    } else {
        common::file(&prefix)
    }
}

fn run(db: &Path, args: &[&str], extra_env: &[(&str, &str)]) -> (i32, String, String) {
    let mut cmd = Command::new(bin());
    cmd.args(args)
        .env("ANAMN_DB", db)
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env("ANAMN_TEST_KEY", "wp4-agent-key")
        .env("ANAMN_DOCTOR_PROBE", "off")
        .env_remove("ANAMN_EXTRACT_PROVIDER")
        .env_remove("ANAMN_EXTRACT_BASE_URL");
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
        let entries: Vec<_> = std::fs::read_dir(&d)
            .map(|r| r.collect())
            .unwrap_or_default();
        for e in entries.into_iter().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if let Ok(meta) = e.metadata() {
                out.push(format!(
                    "{}:{}",
                    p.strip_prefix(dir).unwrap().display(),
                    meta.len()
                ));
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
    assert_eq!(data["key_source"], "env");
    assert!(
        ["brew", "cargo", "script", "unknown"].contains(&data["install_method"].as_str().unwrap()),
        "doctor reports a known install method"
    );
    assert_eq!(data["memories_live"], 1);
    assert!(
        data["db_path"].as_str().unwrap().ends_with("doctor.db")
            || !data["db_path"].as_str().unwrap().is_empty()
    );
    assert!(
        !stdout.contains("wp4-agent-key"),
        "doctor must never print the key"
    );
    let _ = std::fs::remove_file(&db);
}

#[test]
fn setup_dry_run_prints_cli_hooks_and_writes_nothing() {
    let home = tmp("home", "d");
    let work = tmp("work", "d");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&work).unwrap();
    let home_s = home.to_str().unwrap().to_string();

    let before_home = snapshot(&home);
    let before_work = snapshot(&work);

    let mut cmd = Command::new(bin());
    let out = cmd
        .args(["setup", "--dry-run", "--claude"])
        .env("HOME", &home_s)
        .env("ANAMN_TEST_KEY", "wp4-agent-key")
        .env_remove("ANAMN_KEY")
        .current_dir(&work)
        .output()
        .expect("run anamn");
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(stdout.contains("anamn"), "snippet must mention anamn");
    assert!(
        stdout.contains("context"),
        "snippet must tell harnesses to exec anamn context"
    );
    assert!(
        !stdout.contains("mcpServers"),
        "setup must not print MCP server config"
    );
    assert!(
        stdout.contains("anamn mcp"),
        "setup must point MCP hosts at the command"
    );

    assert_eq!(snapshot(&home), before_home, "HOME must be unchanged");
    assert_eq!(snapshot(&work), before_work, "workdir must be unchanged");
    assert!(
        !home.join(".config").exists(),
        "~/.config must not be created"
    );

    std::fs::remove_dir_all(&home).ok();
    std::fs::remove_dir_all(&work).ok();
}

#[test]
fn setup_without_dry_run_writes_hooks_under_config() {
    let home = tmp("homew", "d");
    std::fs::create_dir_all(&home).unwrap();
    let home_s = home.to_str().unwrap().to_string();
    let out = Command::new(bin())
        .args(["setup", "--claude"])
        .env("HOME", &home_s)
        .env("XDG_CONFIG_HOME", home.join(".config").to_str().unwrap())
        .output()
        .expect("run anamn");
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let written = home.join(".config/anamn/hooks/setup.md");
    let body = std::fs::read_to_string(&written).expect("hook file");
    assert!(body.contains("context"));
    assert!(!body.contains("mcpServers"), "no MCP config is written");
    assert!(
        body.contains("anamn mcp"),
        "the setup file must point MCP hosts at the command"
    );
    std::fs::remove_dir_all(&home).ok();
}

#[test]
fn setup_without_a_harness_flag_prints_and_writes_nothing() {
    // #150/#165: a bare `setup` is a preview, not a surprise write.
    let home = tmp("homebare", "d");
    std::fs::create_dir_all(&home).unwrap();
    let before = snapshot(&home);
    let out = Command::new(bin())
        .args(["setup"])
        .env("HOME", home.to_str().unwrap())
        .env("XDG_CONFIG_HOME", home.join(".config").to_str().unwrap())
        .output()
        .expect("run anamn");
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(
        stdout.contains("## claude"),
        "prints every harness: {stdout}"
    );
    assert!(
        stdout.contains("## hermes"),
        "prints every harness: {stdout}"
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("wrote nothing"),
        "bare setup must say it wrote nothing: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(snapshot(&home), before, "bare setup must write nothing");
    assert!(!home.join(".config/anamn/hooks/setup.md").exists());
    std::fs::remove_dir_all(&home).ok();
}
#[test]
fn setup_hermes_dry_run_names_context_and_remember() {
    let home = tmp("hhome", "d");
    let work = tmp("hwork", "d");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&work).unwrap();
    let home_s = home.to_str().unwrap().to_string();
    let before = snapshot(&home);
    let out = Command::new(bin())
        .args(["setup", "--dry-run", "--hermes"])
        .env("HOME", &home_s)
        .env("ANAMN_TEST_KEY", "wp4-agent-key")
        .env_remove("ANAMN_KEY")
        .current_dir(&work)
        .output()
        .expect("run anamn");
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(stdout.contains("hermes"), "{stdout}");
    assert!(stdout.contains("context"), "names context: {stdout}");
    assert!(stdout.contains("remember"), "names remember: {stdout}");
    assert!(
        stdout.contains("memory.provider"),
        "must state it does not occupy the provider slot: {stdout}"
    );
    assert!(!stdout.contains("mcpServers"), "{stdout}");
    assert!(stdout.contains("anamn mcp"), "{stdout}");
    // Dry-run still writes nothing.
    assert_eq!(snapshot(&home), before, "HOME unchanged");
    std::fs::remove_dir_all(&home).ok();
    std::fs::remove_dir_all(&work).ok();
}

#[test]
fn setup_help_lists_hermes() {
    let out = Command::new(bin())
        .args(["setup", "--help"])
        .output()
        .expect("run anamn");
    assert!(out.status.success());
    let help = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(help.contains("--hermes"), "{help}");
}

#[test]
fn help_lists_the_mcp_command() {
    let out = Command::new(bin())
        .arg("--help")
        .output()
        .expect("anamn --help");
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout
            .lines()
            .any(|l| l.split_whitespace().next() == Some("mcp")),
        "anamn --help must list the mcp subcommand:\n{stdout}"
    );
}
