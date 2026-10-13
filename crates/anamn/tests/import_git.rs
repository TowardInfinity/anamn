//! `anamn import-git`: deterministic offline commit-history ingestion.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_anamn"))
}

fn tmp_db() -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!("anamn-git-{}-{}.db", std::process::id(), n))
}

fn tmp_dir(tag: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("anamn-git-{tag}-{}-{}", std::process::id(), n));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn run(db: &Path, args: &[&str]) -> (i32, String) {
    let out = Command::new(bin())
        .args(args)
        .env("ANAMN_DB", db)
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env("ANAMN_TEST_KEY", "wp-git-key")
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

fn data(stdout: &str) -> serde_json::Value {
    envelope(stdout)["data"].clone()
}

/// Run git with a fixed identity, so commits are reproducible everywhere.
fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn commit(dir: &Path, message: &str, files: &[(&str, &str)]) {
    for (name, body) in files {
        std::fs::write(dir.join(name), body).unwrap();
    }
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "--allow-empty", "-m", message]);
}

/// A repository with three commits, newest last.
fn repo() -> PathBuf {
    let dir = tmp_dir("repo");
    git(&dir, &["init", "-q", "-b", "main"]);
    commit(
        &dir,
        "feat: add the ledger\n\nWhy: it records balances.\nSecond line.",
        &[],
    );
    commit(&dir, "fix: correct the rounding", &[("a.txt", "one\n")]);
    commit(&dir, "chore: tidy the headers", &[("b.txt", "two\n")]);
    dir
}

#[test]
fn import_git_reads_commits_and_reimports_as_conflicts() {
    let dir = repo();
    let db = tmp_db();
    let repo_s = dir.to_string_lossy().to_string();
    let (code, out) = run(&db, &["import-git", "--json", "--repo", &repo_s]);
    assert_eq!(code, 0, "{out}");
    let d = data(&out);
    assert_eq!(d["commits"], 3, "{out}");
    assert_eq!(d["imported"].as_array().unwrap().len(), 3, "{out}");
    assert_eq!(d["conflicts"], 0, "{out}");

    // The subject and body both land, and provenance names the repo and
    // the short hash so a row can be traced back to its commit.
    let (code, out) = run(&db, &["search", "--json", "ledger"]);
    assert_eq!(code, 0, "{out}");
    let hits = data(&out).as_array().unwrap().clone();
    assert_eq!(hits.len(), 1, "{hits:?}");
    let body = hits[0]["body"].as_str().unwrap();
    assert!(body.contains("feat: add the ledger"), "{body}");
    assert!(body.contains("Why: it records balances."), "{body}");
    assert!(body.contains("Second line."), "{body}");
    let name = dir.file_name().unwrap().to_string_lossy().to_string();
    let prov = hits[0]["provenance"].as_str().unwrap();
    assert!(prov.starts_with(&format!("git:{name}@")), "{prov}");

    // A re-import conflicts instead of duplicating: ids are commit hashes.
    let (code, out) = run(&db, &["import-git", "--json", "--repo", &repo_s]);
    assert_eq!(code, 0, "{out}");
    let d = data(&out);
    assert_eq!(d["imported"].as_array().unwrap().len(), 0, "{out}");
    assert_eq!(d["conflicts"], 3, "{out}");

    let _ = std::fs::remove_file(&db);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn import_git_limit_after_and_dry_run() {
    let dir = repo();
    let repo_s = dir.to_string_lossy().to_string();

    // --limit reads only the newest commits.
    let db = tmp_db();
    let (code, out) = run(
        &db,
        &["import-git", "--json", "--repo", &repo_s, "--limit", "1"],
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(data(&out)["commits"], 1, "{out}");

    // --after REV reads only what follows it.
    let db2 = tmp_db();
    let (code, out) = run(
        &db2,
        &[
            "import-git",
            "--json",
            "--repo",
            &repo_s,
            "--after",
            "HEAD~1",
        ],
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(data(&out)["commits"], 1, "{out}");

    // --dry-run previews and writes nothing.
    let db3 = tmp_db();
    let (code, out) = run(
        &db3,
        &["import-git", "--json", "--repo", &repo_s, "--dry-run"],
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(data(&out)["dry_run"], true, "{out}");
    let (code, out) = run(&db3, &["search", "--json", "ledger"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(
        data(&out).as_array().unwrap().len(),
        0,
        "dry run wrote a row"
    );

    let _ = std::fs::remove_file(&db);
    let _ = std::fs::remove_file(&db2);
    let _ = std::fs::remove_file(&db3);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn import_git_skips_merges_and_names_skips() {
    let dir = repo();
    // A --no-ff merge adds a merge commit whose message is a branch name.
    git(&dir, &["checkout", "-q", "-b", "side"]);
    commit(&dir, "feat: side work", &[("c.txt", "side\n")]);
    git(&dir, &["checkout", "-q", "main"]);
    commit(&dir, "feat: main work", &[("d.txt", "main\n")]);
    git(
        &dir,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "Merge branch 'side'",
            "side",
        ],
    );
    // An empty message is skipped rather than stored blank.
    git(
        &dir,
        &[
            "commit",
            "-q",
            "--allow-empty",
            "--allow-empty-message",
            "-m",
            "",
        ],
    );
    let repo_s = dir.to_string_lossy().to_string();

    let db = tmp_db();
    let (code, out) = run(&db, &["import-git", "--json", "--repo", &repo_s]);
    assert_eq!(code, 0, "{out}");
    let d = data(&out);
    // Three base commits, two branch commits, the empty-message commit;
    // the merge commit is not among them.
    assert_eq!(d["commits"], 6, "{out}");
    assert_eq!(d["imported"].as_array().unwrap().len(), 5, "{out}");
    let reasons: Vec<String> = d["skipped"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["reason"].as_str().unwrap().to_string())
        .collect();
    assert!(reasons.iter().any(|r| r == "empty-message"), "{reasons:?}");

    // The human form names the skipped commit and why.
    let db2 = tmp_db();
    let (code, out) = run(&db2, &["import-git", "--repo", &repo_s]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("empty-message"), "{out}");

    let _ = std::fs::remove_file(&db);
    let _ = std::fs::remove_file(&db2);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn import_git_applies_the_opt_in_scans() {
    let dir = tmp_dir("scan");
    git(&dir, &["init", "-q", "-b", "main"]);
    let secret = format!("sk-{}", "a".repeat(20));
    commit(
        &dir,
        &format!("ops: rotate {secret} now"),
        &[("k.txt", "1\n")],
    );
    commit(&dir, "NO_REPLY", &[]);
    let repo_s = dir.to_string_lossy().to_string();

    let db = tmp_db();
    let (code, out) = run(
        &db,
        &[
            "import-git",
            "--json",
            "--repo",
            &repo_s,
            "--scrub=redact",
            "--scrub-noise=redact",
        ],
    );
    assert_eq!(code, 0, "{out}");
    let d = data(&out);
    assert_eq!(d["scrubbed"], serde_json::json!(["openai"]), "{out}");
    assert!(!out.contains(&secret), "must not echo the secret: {out}");
    // The chatter-only commit is skipped and named, not redacted into a row.
    assert_eq!(d["imported"].as_array().unwrap().len(), 1, "{out}");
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

    let _ = std::fs::remove_file(&db);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn import_git_errors_are_clear() {
    let db = tmp_db();
    let plain = tmp_dir("plain");

    // Not a repository.
    let (code, out) = run(
        &db,
        &["import-git", "--json", "--repo", plain.to_str().unwrap()],
    );
    assert_ne!(code, 0, "{out}");
    assert!(out.contains("is not a git repository"), "{out}");

    // A missing path.
    let (code, out) = run(
        &db,
        &["import-git", "--json", "--repo", "/no/such/anamn/path"],
    );
    assert_ne!(code, 0, "{out}");

    // A limit outside 1..=2000.
    let (code, out) = run(
        &db,
        &[
            "import-git",
            "--json",
            "--repo",
            plain.to_str().unwrap(),
            "--limit",
            "0",
        ],
    );
    assert_ne!(code, 0, "{out}");
    assert!(out.contains("--limit must be"), "{out}");

    // The upper bound is refused too.
    let (code, out) = run(
        &db,
        &[
            "import-git",
            "--json",
            "--repo",
            plain.to_str().unwrap(),
            "--limit",
            "2001",
        ],
    );
    assert_ne!(code, 0, "{out}");
    assert!(out.contains("--limit must be"), "{out}");

    let dir = repo();

    // A revision that does not exist surfaces git's own message.
    let (code, out) = run(
        &db,
        &[
            "import-git",
            "--json",
            "--repo",
            dir.to_str().unwrap(),
            "--after",
            "no-such-rev",
        ],
    );
    assert_ne!(code, 0, "{out}");

    // --after can never become a git option: a value starting with '-'
    // is refused before git runs, so `--output` cannot create a file. The
    // `=` form is used because clap would otherwise treat the value as a
    // flag and reject it first.
    let (code, out) = run(
        &db,
        &[
            "import-git",
            "--json",
            "--repo",
            dir.to_str().unwrap(),
            "--after=--output=pwn",
        ],
    );
    assert_ne!(code, 0, "{out}");
    assert!(out.contains("--after must be a revision"), "{out}");
    assert!(
        !dir.join("pwn..HEAD").exists(),
        "git wrote an injected file"
    );

    let _ = std::fs::remove_file(&db);
    let _ = std::fs::remove_dir_all(&plain);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn import_git_empty_repository_is_an_empty_import() {
    let dir = tmp_dir("empty");
    git(&dir, &["init", "-q", "-b", "main"]);
    let db = tmp_db();
    let (code, out) = run(
        &db,
        &["import-git", "--json", "--repo", dir.to_str().unwrap()],
    );
    assert_eq!(code, 0, "{out}");
    let d = data(&out);
    assert_eq!(d["commits"], 0, "{out}");
    assert!(d["imported"].as_array().unwrap().is_empty(), "{out}");
    assert!(d["skipped"].as_array().unwrap().is_empty(), "{out}");

    let _ = std::fs::remove_file(&db);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn import_git_skips_an_oversized_message() {
    let dir = tmp_dir("big");
    git(&dir, &["init", "-q", "-b", "main"]);
    // A 300 KiB message is over the 256 KiB cap.
    let msg = format!("big: {}", "x".repeat(300 * 1024));
    std::fs::write(dir.join("m.txt"), &msg).unwrap();
    git(&dir, &["add", "-A"]);
    git(&dir, &["commit", "-q", "-F", "m.txt"]);

    let db = tmp_db();
    let (code, out) = run(
        &db,
        &["import-git", "--json", "--repo", dir.to_str().unwrap()],
    );
    assert_eq!(code, 0, "{out}");
    let d = data(&out);
    assert_eq!(d["commits"], 1, "{out}");
    assert_eq!(d["imported"].as_array().unwrap().len(), 0, "{out}");
    let reasons: Vec<String> = d["skipped"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["reason"].as_str().unwrap().to_string())
        .collect();
    assert!(reasons.iter().any(|r| r == "too-large"), "{reasons:?}");

    let _ = std::fs::remove_file(&db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A fake `git` on PATH reaches the two paths real git cannot produce: a
/// malformed wire record, and a missing binary.
#[cfg(unix)]
#[test]
fn import_git_handles_a_malformed_record_and_a_missing_git() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tmp_dir("fake");
    let fake = dir.join("bin");
    std::fs::create_dir_all(&fake).unwrap();
    let script = fake.join("git");
    std::fs::write(
        &script,
        "#!/bin/sh\ncase \"$*\" in *log*) printf 'onefield\\0' ;; esac\nexit 0\n",
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

    let db = tmp_db();
    let run_with_path = |path: &std::path::Path| {
        Command::new(bin())
            .args(["import-git", "--json", "--repo", dir.to_str().unwrap()])
            .env("ANAMN_DB", &db)
            .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
            .env("ANAMN_TEST_KEY", "wp-git-key")
            .env_remove("ANAMN_KEY")
            .env("PATH", path)
            .output()
            .expect("run anamn")
    };

    // A malformed record is skipped, not stored and not panicked on.
    let out = run_with_path(&fake);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let env: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
    assert_eq!(env["data"]["commits"], 1, "{env}");
    assert_eq!(
        env["data"]["imported"].as_array().unwrap().len(),
        0,
        "{env}"
    );
    let reasons: Vec<String> = env["data"]["skipped"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["reason"].as_str().unwrap().to_string())
        .collect();
    assert!(
        reasons.iter().any(|r| r == "malformed-record"),
        "{reasons:?}"
    );

    // With no git on PATH at all, the failure names the missing binary.
    let empty = tmp_dir("nobin");
    let out = run_with_path(&empty);
    assert_ne!(out.status.code(), Some(0));
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("git is not installed"),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );

    let _ = std::fs::remove_file(&db);
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&empty);
}

/// The commit time becomes the row's world-time validity start, which is
/// distinct from the write time `--as-of` filters on.
#[test]
fn import_git_sets_valid_from_to_the_commit_time() {
    let dir = tmp_dir("date");
    git(&dir, &["init", "-q", "-b", "main"]);
    let when = 1_700_000_000i64;
    let out = Command::new("git")
        .arg("-C")
        .arg(&dir)
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "-c",
            "commit.gpgsign=false",
        ])
        .args([
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "dated: pin the clock",
        ])
        .env("GIT_AUTHOR_DATE", format!("{when} +0000"))
        .env("GIT_COMMITTER_DATE", format!("{when} +0000"))
        .output()
        .expect("git commit");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let db = tmp_db();
    let (code, out) = run(
        &db,
        &["import-git", "--json", "--repo", dir.to_str().unwrap()],
    );
    assert_eq!(code, 0, "{out}");
    let (code, out) = run(&db, &["search", "--json", "pin the clock"]);
    assert_eq!(code, 0, "{out}");
    let hits = data(&out).as_array().unwrap().clone();
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert_eq!(hits[0]["valid_from"], serde_json::json!(when), "{hits:?}");
    assert_ne!(
        hits[0]["created_at"],
        serde_json::json!(when),
        "write time is not the commit time: {hits:?}"
    );

    let _ = std::fs::remove_file(&db);
    let _ = std::fs::remove_dir_all(&dir);
}
