//! `anamn import-md`: vault ingestion with symlink refusal and caps.

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_anamn"))
}

fn tmp_db() -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!("anamn-imd-{}-{}.db", std::process::id(), n))
}

fn vault() -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("anamn-vault-{}-{}", std::process::id(), n));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("good.md"), "vault memory zxqort\n").unwrap();
    std::fs::write(dir.join("b-c.md"), "dash collision one\n").unwrap();
    std::fs::write(dir.join("b_c.md"), "underscore collision two\n").unwrap();
    std::fs::write(dir.join("note.txt"), "not markdown\n").unwrap();
    std::fs::write(dir.join(".hidden.md"), "dotfile\n").unwrap();
    std::fs::write(dir.join("binary.md"), [0x66, 0x6f, 0x80, 0x0a]).unwrap();
    std::fs::write(dir.join("empty.md"), "   \n").unwrap();
    let big = vec![b'x'; 300 * 1024];
    std::fs::write(dir.join("big.md"), big).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink("/etc/hostname", dir.join("link.md")).unwrap();
    dir
}

fn run(db: &std::path::Path, args: &[&str]) -> (i32, String) {
    let out = Command::new(bin())
        .args(args)
        .env("ANAMN_DB", db)
        .env("ANAMN_TEST_KEY", "wp-imd-key")
        .output()
        .expect("run anamn");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).to_string(),
    )
}

fn envelope(stdout: &str) -> serde_json::Value {
    serde_json::from_str(stdout).expect("json envelope")
}

#[test]
fn import_md_ingests_skips_and_conflicts() {
    let db = tmp_db();
    let dir = vault();
    let dir_s = dir.to_string_lossy().to_string();

    let (code, out) = run(&db, &["import-md", "--json", &dir_s]);
    assert_eq!(code, 0, "{out}");
    let env = envelope(&out);
    assert_eq!(env["ok"], true);
    assert_eq!(env["data"]["imported"].as_array().unwrap().len(), 3);
    assert_eq!(env["data"]["conflicts"], 0);
    let reasons: Vec<String> = env["data"]["skipped"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["reason"].as_str().unwrap().to_string())
        .collect();
    for want in [
        "not-markdown",
        "dotfile",
        "too-large (307200 bytes)",
        "empty",
    ] {
        assert!(reasons.iter().any(|r| r == want), "{reasons:?}");
    }
    #[cfg(unix)]
    assert!(reasons.iter().any(|r| r == "symlink"), "{reasons:?}");
    // Distinct dash/underscore files are distinct memories (hash ids).
    for (word, body) in [
        ("one", "dash collision one\n"),
        ("two", "underscore collision two\n"),
    ] {
        let (code, out) = run(&db, &["search", "--json", word]);
        assert_eq!(code, 0);
        let hits = envelope(&out)["data"].as_array().unwrap().clone();
        assert_eq!(hits.len(), 1, "{word}");
        assert_eq!(hits[0]["body"], serde_json::json!(body));
    }

    // Searchable with default project facet and import provenance.
    let (code, out) = run(&db, &["search", "--json", "zxqort"]);
    assert_eq!(code, 0);
    let hits = envelope(&out)["data"].as_array().unwrap().clone();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0]["facets"], serde_json::json!(["project"]));
    assert_eq!(hits[0]["provenance"], serde_json::json!("import:good.md"));

    // Re-import records conflicts, never overwrites.
    let (code, out) = run(&db, &["import-md", "--json", &dir_s]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(envelope(&out)["data"]["conflicts"], 3);

    let _ = std::fs::remove_file(&db);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn import_md_dry_run_writes_nothing() {
    let db = tmp_db();
    let dir = vault();
    let dir_s = dir.to_string_lossy().to_string();

    let (code, out) = run(&db, &["import-md", "--json", "--dry-run", &dir_s]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(envelope(&out)["data"]["dry_run"], true);

    let (code, out) = run(&db, &["search", "--json", "zxqort"]);
    assert_eq!(code, 0);
    assert_eq!(envelope(&out)["data"].as_array().unwrap().len(), 0);

    let _ = std::fs::remove_file(&db);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn import_md_all_skipped_fails() {
    let db = tmp_db();
    let dir = vault();
    let txt = dir.join("note.txt");
    let (code, out) = run(&db, &["import-md", "--json", txt.to_str().unwrap()]);
    assert_ne!(code, 0);
    assert_eq!(envelope(&out)["ok"], false);

    let _ = std::fs::remove_file(&db);
    let _ = std::fs::remove_dir_all(&dir);
}
