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
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env("ANAMN_TEST_KEY", "wp-imd-key")
        .env_remove("ANAMN_KEY")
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

#[test]
fn import_md_vault_flag_produces_stable_cross_path_ids() {
    // Simulate two different machines importing the same vault note from different host directories:
    // Machine A: /tmp/machine-a/vault/acme/decisions/2026-09-12-test.md
    // Machine B: /tmp/machine-b/vault/acme/decisions/2026-09-12-test.md
    let base_a = std::env::temp_dir().join(format!("anamn-mach-a-{}", std::process::id()));
    let base_b = std::env::temp_dir().join(format!("anamn-mach-b-{}", std::process::id()));

    let note_rel = "acme/decisions/2026-09-12-test.md";
    let note_a = base_a.join(note_rel);
    let note_b = base_b.join(note_rel);

    std::fs::create_dir_all(note_a.parent().unwrap()).unwrap();
    std::fs::create_dir_all(note_b.parent().unwrap()).unwrap();

    let body = "---\ntitle: Test\n---\n# Test\n> TL;DR: identical note on two machines\n";
    std::fs::write(&note_a, body).unwrap();
    std::fs::write(&note_b, body).unwrap();

    let db_a = tmp_db();
    let db_b = tmp_db();

    // Import with --vault on Machine A
    let (code_a, out_a) = run(
        &db_a,
        &[
            "import-md",
            "--json",
            "--vault",
            base_a.to_str().unwrap(),
            note_a.to_str().unwrap(),
        ],
    );
    assert_eq!(code_a, 0, "{out_a}");
    let env_a = envelope(&out_a);
    let id_a = env_a["data"]["imported"][0].as_str().unwrap();

    // Import with --vault on Machine B
    let (code_b, out_b) = run(
        &db_b,
        &[
            "import-md",
            "--json",
            "--vault",
            base_b.to_str().unwrap(),
            note_b.to_str().unwrap(),
        ],
    );
    assert_eq!(code_b, 0, "{out_b}");
    let env_b = envelope(&out_b);
    let id_b = env_b["data"]["imported"][0].as_str().unwrap();

    // The two IDs MUST be identical because they are derived from the vault-relative POSIX path!
    assert_eq!(
        id_a, id_b,
        "vault-relative stable_id must match across different roots"
    );

    // Check provenance
    let (code_get, out_get) = run(&db_a, &["get", "--json", id_a]);
    assert_eq!(code_get, 0);
    let mem = envelope(&out_get)["data"].clone();
    assert_eq!(
        mem["provenance"],
        serde_json::json!("vault:acme/decisions/2026-09-12-test.md")
    );

    let _ = std::fs::remove_dir_all(&base_a);
    let _ = std::fs::remove_dir_all(&base_b);
    let _ = std::fs::remove_file(&db_a);
    let _ = std::fs::remove_file(&db_b);
}

#[test]
fn import_md_without_vault_flag_preserves_legacy_path_behavior() {
    let base = std::env::temp_dir().join(format!("anamn-mach-legacy-{}", std::process::id()));
    let note_path = base.join("legacy.md");
    std::fs::create_dir_all(&base).unwrap();
    std::fs::write(&note_path, "legacy note content\n").unwrap();

    let db = tmp_db();
    let (code, out) = run(&db, &["import-md", "--json", note_path.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}");
    let env = envelope(&out);
    let id = env["data"]["imported"][0].as_str().unwrap();

    let (code_get, out_get) = run(&db, &["get", "--json", id]);
    assert_eq!(code_get, 0);
    let mem = envelope(&out_get)["data"].clone();
    // Legacy provenance is import:<filename>
    assert_eq!(mem["provenance"], serde_json::json!("import:legacy.md"));

    let _ = std::fs::remove_dir_all(&base);
    let _ = std::fs::remove_file(&db);
}

#[test]
fn import_md_scrub_redacts_and_blocks() {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("anamn-scrub-vault-{}-{}", std::process::id(), n));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("secret.md"),
        format!("api key sk-{} here\n", "a".repeat(20)),
    )
    .unwrap();
    std::fs::write(dir.join("clean.md"), "just a normal note\n").unwrap();
    let dir_s = dir.to_string_lossy().to_string();

    // redact (default): both import; the raw secret is gone from the row.
    let db = tmp_db();
    let (code, out) = run(&db, &["import-md", "--json", "--scrub=redact", &dir_s]);
    assert_eq!(code, 0, "{out}");
    let env = envelope(&out);
    assert_eq!(env["data"]["imported"].as_array().unwrap().len(), 2);
    assert_eq!(env["data"]["scrubbed"], serde_json::json!(["openai"]));
    let (code, out) = run(&db, &["search", "--json", "api"]);
    assert_eq!(code, 0, "{out}");
    let hits = envelope(&out)["data"].as_array().unwrap().clone();
    assert_eq!(hits.len(), 1, "{hits:?}");
    let body = hits[0]["body"].as_str().unwrap();
    assert!(body.contains("[redacted:openai]"), "{body}");
    assert!(!body.contains("sk-"), "{body}");

    // block: the offending file is skipped, the clean one still imports.
    let db2 = tmp_db();
    let (code, out) = run(&db2, &["import-md", "--json", "--scrub=block", &dir_s]);
    assert_eq!(code, 0, "{out}");
    let env = envelope(&out);
    assert_eq!(env["data"]["imported"].as_array().unwrap().len(), 1);
    let reasons: Vec<String> = env["data"]["skipped"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["reason"].as_str().unwrap().to_string())
        .collect();
    assert!(
        reasons.iter().any(|r| r.contains("scrub:blocked")),
        "{reasons:?}"
    );
    assert!(!out.contains("sk-"), "must not echo secret: {out}");

    // Bare `--scrub` keeps the default mode and leaves the path positional;
    // an optional-value flag must not swallow the directory as its mode.
    let db3 = tmp_db();
    let (code, out) = run(&db3, &["import-md", "--json", "--scrub", &dir_s]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(
        envelope(&out)["data"]["imported"].as_array().unwrap().len(),
        2,
        "path must stay positional: {out}"
    );

    // A bad mode is a usage error even when there is nothing to import.
    let (code, out) = run(&db3, &["import-md", "--json", "--scrub=bogus", &dir_s]);
    assert_ne!(code, 0, "{out}");
    assert!(out.contains("unknown --scrub value"), "{out}");

    let _ = std::fs::remove_file(&db3);
    let _ = std::fs::remove_file(&db);
    let _ = std::fs::remove_file(&db2);
    let _ = std::fs::remove_dir_all(&dir);
}

/// #201 item 3: noise-class scrubbing is opt-in. A file that is nothing but
/// a keep-alive is skipped, not stored as an empty marker; inline chatter
/// in a real note is rewritten while the prose survives.
#[test]
fn import_md_scrub_noise_skips_chatter() {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("anamn-noise-vault-{}-{}", std::process::id(), n));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("noise.md"), "HEARTBEAT\n").unwrap();
    std::fs::write(dir.join("real.md"), "the build failed\nNO_REPLY\n").unwrap();
    let dir_s = dir.to_string_lossy().to_string();

    let db = tmp_db();
    let (code, out) = run(
        &db,
        &["import-md", "--json", "--scrub-noise=redact", &dir_s],
    );
    assert_eq!(code, 0, "{out}");
    let env = envelope(&out);
    assert_eq!(
        env["data"]["imported"].as_array().unwrap().len(),
        1,
        "the noise-only file must not be stored: {out}"
    );
    assert_eq!(env["data"]["noise"], serde_json::json!(["no-reply"]));
    let reasons: Vec<String> = env["data"]["skipped"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["reason"].as_str().unwrap().to_string())
        .collect();
    assert!(
        reasons.iter().any(|r| r.contains("noise:skipped")),
        "{reasons:?}"
    );

    let (code, out) = run(&db, &["search", "--json", "build"]);
    assert_eq!(code, 0, "{out}");
    let hits = envelope(&out)["data"].as_array().unwrap().clone();
    assert_eq!(hits.len(), 1, "{hits:?}");
    let body = hits[0]["body"].as_str().unwrap();
    assert!(body.contains("[noise:no-reply]"), "{body}");
    assert!(body.contains("the build failed"), "{body}");

    // Off by default: without the flag the chatter lands verbatim.
    let db2 = tmp_db();
    let (code, out) = run(&db2, &["import-md", "--json", &dir_s]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(
        envelope(&out)["data"]["imported"].as_array().unwrap().len(),
        2,
        "no flag => no noise scrub: {out}"
    );

    // A bad noise mode is a usage error naming its own flag.
    let (code, out) = run(
        &db2,
        &["import-md", "--json", "--scrub-noise=bogus", &dir_s],
    );
    assert_ne!(code, 0, "{out}");
    assert!(out.contains("unknown --scrub-noise value"), "{out}");

    // Every section skipped: the exit is nonzero (nothing was imported),
    // but the message names each skip rather than the bare count. Added
    // after the earlier runs so the subdirectory does not join them.
    let only = dir.join("only");
    std::fs::create_dir_all(&only).unwrap();
    std::fs::write(only.join("noise.md"), "NO_REPLY\n").unwrap();
    let db3 = tmp_db();
    let (code, out) = run(
        &db3,
        &[
            "import-md",
            "--json",
            "--scrub-noise=redact",
            only.to_str().unwrap(),
        ],
    );
    assert_ne!(code, 0, "{out}");
    assert!(out.contains("all files skipped"), "{out}");
    assert!(out.contains("noise:skipped"), "reason must survive: {out}");

    let _ = std::fs::remove_file(&db);
    let _ = std::fs::remove_file(&db2);
    let _ = std::fs::remove_file(&db3);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Review fix: noise scrubbing is per *section*, not per file. A chatter-only
/// section of a split file is skipped on its own, and `block` drops only the
/// offending section instead of the whole file.
#[test]
fn import_md_scrub_noise_is_per_section() {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("anamn-noise-sect-{}-{}", std::process::id(), n));
    std::fs::create_dir_all(&dir).unwrap();
    let filler = "lorem ipsum dolor sit amet ".repeat(80);
    std::fs::write(
        dir.join("split.md"),
        format!(
            "# Chatter\n\nHEARTBEAT\n\n# Mixed\n\nthe build failed\nNO_REPLY\n\n# Real\n\n{filler}\n"
        ),
    )
    .unwrap();
    let dir_s = dir.to_string_lossy().to_string();

    // Redact: the chatter section is skipped, the other two land; inline
    // noise in Mixed is rewritten in place.
    let db = tmp_db();
    let (code, out) = run(
        &db,
        &["import-md", "--json", "--scrub-noise=redact", &dir_s],
    );
    assert_eq!(code, 0, "{out}");
    let env = envelope(&out);
    assert_eq!(
        env["data"]["imported"].as_array().unwrap().len(),
        2,
        "{out}"
    );
    // `noise` names the labels redacted into *stored* bodies; a skipped
    // section's label is reported in its skip reason instead.
    assert_eq!(
        env["data"]["noise"],
        serde_json::json!(["no-reply"]),
        "{out}"
    );
    let reasons: Vec<String> = env["data"]["skipped"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["reason"].as_str().unwrap().to_string())
        .collect();
    assert!(
        reasons
            .iter()
            .any(|r| r.contains("noise:skipped") && r.contains("heartbeat")),
        "{reasons:?}"
    );
    let (code, out) = run(&db, &["search", "--json", "build"]);
    assert_eq!(code, 0, "{out}");
    let hits = envelope(&out)["data"].as_array().unwrap().clone();
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert!(
        hits[0]["body"]
            .as_str()
            .unwrap()
            .contains("[noise:no-reply]"),
        "{hits:?}"
    );

    // Block: only the two noisy sections go; the real section still imports.
    // Before the fix, any chatter dropped the entire file.
    let db2 = tmp_db();
    let (code, out) = run(
        &db2,
        &["import-md", "--json", "--scrub-noise=block", &dir_s],
    );
    assert_eq!(code, 0, "{out}");
    let env = envelope(&out);
    assert_eq!(
        env["data"]["imported"].as_array().unwrap().len(),
        1,
        "the clean section must survive: {out}"
    );
    let reasons: Vec<String> = env["data"]["skipped"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["reason"].as_str().unwrap().to_string())
        .collect();
    assert!(
        reasons.iter().any(|r| r.contains("noise:blocked")),
        "{reasons:?}"
    );

    // Control: with the flag absent every section lands, markers and all.
    let db3 = tmp_db();
    let (code, out) = run(&db3, &["import-md", "--json", &dir_s]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(
        envelope(&out)["data"]["imported"].as_array().unwrap().len(),
        3,
        "{out}"
    );

    let _ = std::fs::remove_file(&db);
    let _ = std::fs::remove_file(&db2);
    let _ = std::fs::remove_file(&db3);
    let _ = std::fs::remove_dir_all(&dir);
}

/// P2f (#207): a structured file above the size floor imports one memory
/// per section, with stable per-section ids so re-imports conflict
/// instead of duplicating. `--no-split` keeps a file whole.
#[test]
fn import_md_splits_sections_with_stable_ids() {
    let db = tmp_db();
    let db2 = tmp_db();
    let dir = std::env::temp_dir().join(format!(
        "anamn-split-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::SeqCst)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    // Above SPLIT_MIN_BYTES (1200) and three sections deep.
    let body = format!(
        "# Alpha\n{}## Inner\ninner zxqort body\n# Beta\nbeta zxqort body\n",
        "alpha filler zxqort line\n".repeat(80)
    );
    let file = dir.join("sections.md");
    std::fs::write(&file, &body).unwrap();
    let file_s = file.to_string_lossy().to_string();

    // Dry run previews one entry per resulting memory.
    let (code, out) = run(&db, &["import-md", "--json", "--dry-run", &file_s]);
    assert_eq!(code, 0, "{out}");
    let env = envelope(&out);
    let preview = env["data"]["imported"].as_array().unwrap();
    assert_eq!(preview.len(), 3, "{env}");
    assert!(
        preview
            .iter()
            .any(|p| p.as_str().unwrap().ends_with("#Alpha/Inner")),
        "{env}"
    );

    // Real import: three searchable memories.
    let (code, out) = run(&db, &["import-md", "--json", &file_s]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(
        envelope(&out)["data"]["imported"].as_array().unwrap().len(),
        3,
        "{out}"
    );
    let (code, out) = run(&db, &["search", "--json", "zxqort"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(
        envelope(&out)["total"],
        3,
        "one memory per section is searchable: {out}"
    );

    // Re-import: the same per-section ids conflict; nothing duplicates.
    let (code, out) = run(&db, &["import-md", "--json", &file_s]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(envelope(&out)["data"]["conflicts"], 3, "{out}");
    let (_code, out) = run(&db, &["search", "--json", "zxqort"]);
    assert_eq!(envelope(&out)["total"], 3, "no duplicates after re-import");

    // --no-split keeps the whole file as one memory.
    let (code, out) = run(&db2, &["import-md", "--json", "--no-split", &file_s]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(
        envelope(&out)["data"]["imported"].as_array().unwrap().len(),
        1,
        "{out}"
    );

    let _ = std::fs::remove_file(&db);
    let _ = std::fs::remove_file(&db2);
    let _ = std::fs::remove_dir_all(&dir);
}
#[test]
fn import_md_human_output_names_each_skipped_file() {
    // #194: the summary count alone hides which file was skipped and why.
    let db = tmp_db();
    let dir = vault();
    let dir_s = dir.to_string_lossy().to_string();
    let (code, out) = run(&db, &["import-md", &dir_s]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("skipped"), "counts them: {out}");
    assert!(
        out.contains("note.txt"),
        "names the off-extension file: {out}"
    );
    assert!(out.contains("not-markdown"), "names the reason: {out}");
    assert!(out.contains(".hidden.md"), "names the dotfile: {out}");
    assert!(out.contains("dotfile"), "{out}");
    let _ = std::fs::remove_file(&db);
    let _ = std::fs::remove_dir_all(&dir);
}
