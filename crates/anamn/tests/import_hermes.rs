//! #59: quarantine import of Hermes L1 (`MEMORY.md`/`USER.md`) and OMH records.

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_anamn"))
}

fn tmp_db() -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!("anamn-ih-{}-{}.db", std::process::id(), n))
}

fn run(db: &std::path::Path, args: &[&str]) -> (i32, String) {
    let out = Command::new(bin())
        .args(args)
        .env("ANAMN_DB", db)
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env("ANAMN_TEST_KEY", "wp-ih-key")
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

fn envelope(stdout: &str) -> serde_json::Value {
    serde_json::from_str(stdout).expect("json envelope")
}

fn data(stdout: &str) -> serde_json::Value {
    let env = envelope(stdout);
    assert_eq!(env["ok"], true, "{stdout}");
    env["data"].clone()
}

/// Hermes L1 fixture: MEMORY.md has two `§`-separated entries, USER.md one.
fn l1_dir() -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("anamn-l1-{}-{}", std::process::id(), n));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("MEMORY.md"),
        "ops fact alpha wisteria\n§\nops fact beta wisteria\n",
    )
    .unwrap();
    std::fs::write(dir.join("USER.md"), "prefers concise wisteria replies\n").unwrap();
    dir
}

/// OMH fixture: two approved records + one volatile.
fn omh_dir() -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("anamn-omh-{}-{}", std::process::id(), n));
    std::fs::create_dir_all(&dir).unwrap();
    let rec = |id: &str, ty: &str, ret: &str, summary: &str| {
        serde_json::json!({
            "schema_version": "project_memory_record/v1",
            "record_id": id,
            "review_status": "approved",
            "record_type": ty,
            "summary": summary,
            "retention": ret,
            "tags": ["omh"],
            "approved_at": "2026-10-08T00:00:00Z",
        })
        .to_string()
    };
    std::fs::write(
        dir.join("mem_a.json"),
        rec(
            "mem_a",
            "decision",
            "durable",
            "omh decision wisteria alpha",
        ),
    )
    .unwrap();
    std::fs::write(
        dir.join("mem_b.json"),
        rec("mem_b", "fact", "standard", "omh fact wisteria beta"),
    )
    .unwrap();
    std::fs::write(
        dir.join("mem_c.json"),
        rec("mem_c", "lesson", "volatile", "omh volatile wisteria gamma"),
    )
    .unwrap();
    dir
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
fn l1_dry_run_counts_three_and_writes_nothing() {
    let db = tmp_db();
    let dir = l1_dir();
    let (code, out) = run(
        &db,
        &[
            "import-hermes",
            "--json",
            "--l1",
            dir.to_str().unwrap(),
            "--dry-run",
        ],
    );
    assert_eq!(code, 0, "{out}");
    let d = data(&out);
    assert_eq!(d["dry_run"], true);
    assert_eq!(d["entries"], 3);
    assert_eq!(d["imported"].as_array().unwrap().len(), 0);
    assert_eq!(d["facets"]["convention"], 2);
    assert_eq!(d["facets"]["preference"], 1);
    // Nothing in the store.
    let (code, out) = run(&db, &["search", "--json", "*"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(data(&out).as_array().unwrap().len(), 0);
    cleanup(&db);
}

#[test]
fn l1_import_is_quarantined_idempotent_and_promotable() {
    let db = tmp_db();
    let dir = l1_dir();
    let (code, out) = run(
        &db,
        &["import-hermes", "--json", "--l1", dir.to_str().unwrap()],
    );
    assert_eq!(code, 0, "{out}");
    let d = data(&out);
    assert_eq!(d["entries"], 3);
    assert_eq!(d["imported"].as_array().unwrap().len(), 3);

    // Quarantined: rows carry `import:` provenance, one per source entry.
    let (code, out) = run(&db, &["search", "--json", "wisteria"]);
    assert_eq!(code, 0, "{out}");
    let hits = data(&out).as_array().unwrap().clone();
    assert_eq!(hits.len(), 3);
    assert!(
        hits.iter().all(|h| h["provenance"]
            .as_str()
            .is_some_and(|p| p.starts_with("import:"))),
        "all quarantined: {hits:?}"
    );
    let user_id = hits
        .iter()
        .find(|h| h["facets"][0] == "preference")
        .expect("USER.md row")["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Re-import is idempotent: conflicts, no duplicate rows.
    let (code, out) = run(
        &db,
        &["import-hermes", "--json", "--l1", dir.to_str().unwrap()],
    );
    assert_eq!(code, 0, "{out}");
    let d = data(&out);
    assert_eq!(d["imported"].as_array().unwrap().len(), 0);
    assert_eq!(d["conflicts"], 3);
    let (_code, out) = run(&db, &["search", "--json", "wisteria"]);
    assert_eq!(data(&out).as_array().unwrap().len(), 3, "no duplicates");

    // Promote lifts quarantine: the row becomes user-tier and ranks first.
    let (code, out) = run(&db, &["promote", &user_id, "--json"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(data(&out)["trust"], "user");
    let (_code, out) = run(&db, &["search", "--json", "wisteria"]);
    let hits = data(&out).as_array().unwrap().clone();
    assert_eq!(hits[0]["id"], user_id, "promoted row ranks first: {hits:?}");
    cleanup(&db);
}

#[test]
fn omh_skips_volatile_unless_flag() {
    let db = tmp_db();
    let dir = omh_dir();
    let (code, out) = run(
        &db,
        &["import-hermes", "--json", "--omh", dir.to_str().unwrap()],
    );
    assert_eq!(code, 0, "{out}");
    let d = data(&out);
    assert_eq!(d["entries"], 2, "volatile skipped: {d}");
    let reasons: Vec<String> = d["skipped"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["reason"].as_str().unwrap().to_string())
        .collect();
    assert!(reasons.iter().any(|r| r == "volatile"), "{reasons:?}");

    // With the flag: all three.
    let db2 = tmp_db();
    let (code, out) = run(
        &db2,
        &[
            "import-hermes",
            "--json",
            "--omh",
            dir.to_str().unwrap(),
            "--include-volatile",
        ],
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(data(&out)["entries"], 3);
    cleanup(&db);
    cleanup(&db2);
}

#[test]
fn refuses_non_l1_input_kind() {
    let db = tmp_db();
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let f = std::env::temp_dir().join(format!("anamn-transcript-{}-{}.md", std::process::id(), n));
    std::fs::write(&f, "session transcript chatter\n").unwrap();
    let (code, out) = run(
        &db,
        &["import-hermes", "--json", "--l1", f.to_str().unwrap()],
    );
    assert_ne!(code, 0, "{out}");
    assert!(out.contains("expected MEMORY.md or USER.md"), "{out}");
    let _ = std::fs::remove_file(&f);
    cleanup(&db);
}

#[test]
fn import_hermes_scrub_redacts() {
    let db = tmp_db();
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("anamn-l1s-{}-{}", std::process::id(), n));
    std::fs::create_dir_all(&dir).unwrap();
    let secret = format!("sk-{}", "a".repeat(20));
    std::fs::write(
        dir.join("MEMORY.md"),
        format!("ops note with key {secret} inside wisteria\n"),
    )
    .unwrap();
    let (code, out) = run(
        &db,
        &[
            "import-hermes",
            "--json",
            "--l1",
            dir.to_str().unwrap(),
            "--scrub=redact",
        ],
    );
    assert_eq!(code, 0, "{out}");
    let d = data(&out);
    assert_eq!(d["scrubbed"], serde_json::json!(["openai"]));
    assert!(!out.contains(&secret), "must not echo the secret: {out}");
    let (_code, out) = run(&db, &["search", "--json", "wisteria"]);
    let hits = data(&out).as_array().unwrap().clone();
    let body = hits[0]["body"].as_str().unwrap();
    assert!(body.contains("[redacted:openai]"), "{body}");
    assert!(!body.contains(&secret), "{body}");

    // An unknown mode is a usage error, and `block` refuses the whole row
    // without storing it.
    let (code, out) = run(
        &db,
        &[
            "import-hermes",
            "--json",
            "--l1",
            dir.to_str().unwrap(),
            "--scrub=bogus",
        ],
    );
    assert_ne!(code, 0, "{out}");
    assert!(out.contains("unknown --scrub value"), "{out}");

    cleanup(&db);
    let _ = std::fs::remove_dir_all(&dir);
}
/// #201 item 3: `--scrub-noise` drops the chatter class. An L1 entry that
/// is only a keep-alive is skipped, not stored as an empty marker.
#[test]
fn import_hermes_scrub_noise_skips_chatter() {
    let db = tmp_db();
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("anamn-l1n-{}-{}", std::process::id(), n));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("MEMORY.md"),
        "HEARTBEAT\n§\nthe build failed\nNO_REPLY\n",
    )
    .unwrap();
    let (code, out) = run(
        &db,
        &[
            "import-hermes",
            "--json",
            "--l1",
            dir.to_str().unwrap(),
            "--scrub-noise=redact",
        ],
    );
    assert_eq!(code, 0, "{out}");
    let d = data(&out);
    assert_eq!(d["entries"], 2, "{out}");
    assert_eq!(d["imported"].as_array().unwrap().len(), 1, "{out}");
    assert_eq!(d["noise"], serde_json::json!(["no-reply"]), "{out}");
    let reasons: Vec<String> = d["skipped"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["reason"].as_str().unwrap().to_string())
        .collect();
    assert!(
        reasons.iter().any(|r| r.contains("noise:skipped")),
        "{reasons:?}"
    );

    let (_code, out) = run(&db, &["search", "--json", "build"]);
    let hits = data(&out).as_array().unwrap().clone();
    assert_eq!(hits.len(), 1, "{hits:?}");
    let body = hits[0]["body"].as_str().unwrap();
    assert!(body.contains("[noise:no-reply]"), "{body}");
    assert!(body.contains("the build failed"), "{body}");

    // A bad noise mode names its own flag.
    let (code, out) = run(
        &db,
        &[
            "import-hermes",
            "--json",
            "--l1",
            dir.to_str().unwrap(),
            "--scrub-noise=bogus",
        ],
    );
    assert_ne!(code, 0, "{out}");
    assert!(out.contains("unknown --scrub-noise value"), "{out}");

    cleanup(&db);
    let _ = std::fs::remove_dir_all(&dir);
}
#[test]
fn import_hermes_human_output_names_each_skipped_record() {
    // #194: the count alone hides which record was skipped and why.
    let db = tmp_db();
    let dir = omh_dir();
    let (code, out) = run(&db, &["import-hermes", "--omh", dir.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("skipped"), "counts them: {out}");
    assert!(
        out.contains("mem_c.json"),
        "names the skipped record: {out}"
    );
    assert!(out.contains("volatile"), "names the reason: {out}");
    cleanup(&db);
    let _ = std::fs::remove_dir_all(&dir);
}
