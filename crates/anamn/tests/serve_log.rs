//! #201 item 2: the local serve log and the opt-in served-content skip.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_anamn"))
}

fn tmp(tag: &str, ext: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!(
        "anamn-serve-{}-{}-{}.{}",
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

fn run(db: &Path, args: &[&str]) -> Child {
    let out = Command::new(bin())
        .args(args)
        .env("ANAMN_DB", db)
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env("ANAMN_TEST_KEY", "wp-serve-key")
        .env_remove("ANAMN_KEY")
        .output()
        .expect("run anamn");
    Child {
        code: out.status.code().unwrap_or(-1),
        stdout: out.stdout,
        stderr: String::from_utf8_lossy(&out.stderr).to_string(),
    }
}

fn data(r: &Child) -> serde_json::Value {
    let env: serde_json::Value = serde_json::from_slice(&r.stdout).expect("json envelope");
    env["data"].clone()
}

#[test]
fn context_record_then_import_skip_served() {
    let db = tmp("src", "db");
    let plain = tmp("plain", "json");
    let body = "the packed decision about otters";
    let r = run(&db, &["remember", "--json", "--text", body]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    let id = data(&r)["id"].as_str().unwrap().to_string();

    // `--record` remembers what the pack handed out.
    let r = run(&db, &["context", "--json", "--record", body]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(data(&r)["recorded"], serde_json::json!(1), "{:?}", r.stdout);
    // Without it the pack is unchanged: no `recorded` key at all.
    let r = run(&db, &["context", "--json", body]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(data(&r).get("recorded").is_none(), "{:?}", r.stdout);

    let r = run(
        &db,
        &[
            "export",
            "--plaintext",
            "--confirm",
            "--out",
            plain.to_str().unwrap(),
        ],
    );
    assert_eq!(r.code, 0, "{}", r.stderr);

    // The re-import of a served body is refused and named.
    let r = run(
        &db,
        &["import", "--json", "--skip-served", plain.to_str().unwrap()],
    );
    assert_eq!(r.code, 0, "{}", r.stderr);
    let d = data(&r);
    assert_eq!(d["imported"], 0, "{:?}", r.stdout);
    assert_eq!(
        d["skipped_served"],
        serde_json::json!([id]),
        "{:?}",
        r.stdout
    );

    // Off by default: the same import is an ordinary conflict.
    let r = run(&db, &["import", "--json", plain.to_str().unwrap()]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    let d = data(&r);
    assert_eq!(d["conflicts"], 1, "{:?}", r.stdout);
    assert_eq!(d["skipped_served"], serde_json::json!([]), "{:?}", r.stdout);

    // A store whose serve log is empty imports the same file normally:
    // the flag alone refuses nothing.
    let fresh = tmp("fresh", "db");
    let r = run(
        &fresh,
        &["import", "--json", "--skip-served", plain.to_str().unwrap()],
    );
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(data(&r)["imported"], 1, "{:?}", r.stdout);

    for p in [&db, &fresh, &plain] {
        let _ = std::fs::remove_file(p);
    }
}

#[test]
fn reflect_skip_served_drops_served_sources() {
    let db = tmp("reflect", "db");
    let body = "source alpha about river otters";
    let r = run(&db, &["remember", "--json", "--text", body]);
    assert_eq!(r.code, 0, "{}", r.stderr);

    // Before recording, reflect packs the source (no provider: pack only).
    let r = run(&db, &["reflect", "--json", "river otters"]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(
        data(&r)["ids"].as_array().unwrap().len(),
        1,
        "{:?}",
        r.stdout
    );

    let r = run(&db, &["context", "--json", "--record", "river otters"]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(data(&r)["recorded"], serde_json::json!(1), "{:?}", r.stdout);

    // With the skip, the only source is gone and nothing is derived.
    let r = run(&db, &["reflect", "--json", "--skip-served", "river otters"]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    let d = data(&r);
    assert_eq!(d["wrote"], false, "{:?}", r.stdout);
    assert_eq!(d["reason"], "all sources already served", "{:?}", r.stdout);

    let _ = std::fs::remove_file(&db);
}
