//! `anamn doctor --vault` reports vault-side note findings without writing.

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_anamn"))
}

fn tmp_db() -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!("anamn-notes-{}-{}.db", std::process::id(), n))
}

fn tmp_vault() -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!("anamn-vault-{}-{}", std::process::id(), n))
}

fn run(db: &std::path::Path, args: &[&str]) -> serde_json::Value {
    let out = Command::new(bin())
        .args(args)
        .env("ANAMN_DB", db)
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env("ANAMN_TEST_KEY", "wp-notes-key")
        .env_remove("ANAMN_KEY")
        .output()
        .expect("run anamn");
    assert!(out.status.success(), "args={args:?}");
    serde_json::from_str(&String::from_utf8_lossy(&out.stdout)).expect("json")
}

fn write_note(vault: &std::path::Path, rel: &str, body: &str) {
    let path = vault.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, body).unwrap();
}

#[test]
fn doctor_vault_reports_findings_and_leaves_default_output_untouched() {
    let db = tmp_db();
    // One real memory so the good note has a live id to point at.
    let live = run(
        &db,
        &["remember", "--json", "--text", "vault fixture memory"],
    )["data"]["id"]
        .as_str()
        .expect("id")
        .to_string();

    let vault = tmp_vault();
    write_note(
        &vault,
        "decisions/good.md",
        &format!(
            "---\ntitle: Good\ntype: decision\nproject: t\nstatus: active\ndate: 2026-09-12\nupdated: 2026-09-12\nfacets: [project]\ntags: [t]\nanamn_ids: [{live}]\n---\n# Good\n> TL;DR: fine\n## Links\n```anamn\nvault: decisions/good.md\nids: [{live}]\n```\n"
        ),
    );
    write_note(
        &vault,
        "decisions/dangling.md",
        "---\ntitle: Dangling\ntype: decision\nproject: t\nstatus: active\ndate: 2026-09-12\nupdated: 2026-09-12\nfacets: [project]\ntags: [t]\nanamn_ids: [01AAAAAAAAAAAAAAAAAAAAAAAAAA]\n---\n# Dangling\n> TL;DR: points nowhere\n## Links\n",
    );
    write_note(
        &vault,
        "notes/fresh.md",
        "---\ntitle: Fresh\ntype: note\nproject: t\nstatus: active\ndate: 2026-09-12\nupdated: 2026-09-12\nfacets: [idea]\ntags: [t]\nanamn_ids: []\n---\n# Fresh\n> TL;DR: not yet remembered\n## Links\n",
    );
    write_note(
        &vault,
        "notes/drift.md",
        &format!(
            "---\ntitle: Drift\ntype: note\nproject: t\nstatus: active\ndate: 2026-09-12\nupdated: 2026-09-12\nfacets: [idea]\ntags: [t]\nanamn_ids: [{live}]\n---\n# Drift\n> TL;DR: fence disagrees\n## Links\n```anamn\nvault: notes/drift.md\nids: [01BBBBBBBBBBBBBBBBBBBBBBBBBB]\n```\n"
        ),
    );
    write_note(
        &vault,
        "notes/winlink.md",
        "---\ntitle: Winlink\ntype: note\nproject: t\nstatus: active\ndate: 2026-09-12\nupdated: 2026-09-12\nfacets: [tech]\ntags: [t]\nanamn_ids: []\n---\n# Winlink\n> TL;DR: bad slash\nSee [[notes\\other]] for details.\n## Links\n",
    );
    write_note(
        &vault,
        "notes/dup.md",
        "---\ntitle: Dup\ntype: note\nproject: t\nstatus: active\ndate: 2026-09-12\nupdated: 2026-09-12\nfacets: [tech]\ntags: [t]\nanamn_ids: []\n---\n# Dup\n> TL;DR: case twin\n## Links\n",
    );
    write_note(
        &vault,
        "notes/DUP.md",
        "---\ntitle: Dup upper\ntype: note\nproject: t\nstatus: active\ndate: 2026-09-12\nupdated: 2026-09-12\nfacets: [tech]\ntags: [t]\nanamn_ids: []\n---\n# Dup upper\n> TL;DR: case twin\n## Links\n",
    );
    // CRLF note.
    {
        let path = vault.join("notes/crlf.md");
        std::fs::write(
            &path,
            "---\r\ntitle: Crlf\r\nanamn_ids: []\r\n---\r\n# Crlf\r\n",
        )
        .unwrap();
    }
    // Oversize note (>256 KiB).
    {
        let big = "x".repeat(257 * 1024);
        write_note(
            &vault,
            "notes/big.md",
            &format!("---\ntitle: Big\nanamn_ids: []\n---\n# Big\n{big}\n"),
        );
    }

    // Case probe (extensionless, so the `.md`-only vault scan ignores it):
    // on case-insensitive filesystems (default macOS APFS) `dup.md` and
    // `DUP.md` below are one file and no collision is observable.
    // Probe BEFORE the doctor run and clean up immediately.
    let probe_a = vault.join("caseprobe_a");
    let probe_b = vault.join("CASEPROBE_A");
    std::fs::write(&probe_a, "a").unwrap();
    std::fs::write(&probe_b, "b").unwrap();
    let case_sensitive = std::fs::read_to_string(&probe_a).unwrap_or_default() == "a";
    let _ = std::fs::remove_file(&probe_a);
    let _ = std::fs::remove_file(&probe_b);

    let env = run(
        &db,
        &["doctor", "--json", "--vault", vault.to_str().unwrap()],
    );
    assert_eq!(env["ok"], true);
    let v = &env["data"]["vault"];
    assert_eq!(v["files_scanned"], if case_sensitive { 9 } else { 8 });
    assert!(
        v["dangling_pointers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s.as_str().unwrap().contains("decisions/dangling.md")),
        "{v}"
    );
    // Drift note also contributes a dangling id (01BBB... not in DB).
    assert!(
        v["dangling_pointers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s.as_str().unwrap().contains("notes/drift.md")),
        "{v}"
    );
    for name in [
        "notes/fresh.md",
        "notes/winlink.md",
        "notes/dup.md",
        // The `DUP.md` twin only exists as a separate file on
        // case-sensitive filesystems (see case probe above).
        "notes/DUP.md",
        "notes/crlf.md",
        "notes/big.md",
    ] {
        if name == "notes/DUP.md" && !case_sensitive {
            continue;
        }
        assert!(
            v["missing_anamn_ids"]
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s.as_str().unwrap() == name),
            "missing {name}: {v}"
        );
    }
    assert!(
        v["pointer_drift"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s.as_str().unwrap() == "notes/drift.md"),
        "{v}"
    );
    assert!(
        v["oversize_notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s.as_str().unwrap() == "notes/big.md"),
        "{v}"
    );
    assert!(
        v["crlf_notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s.as_str().unwrap() == "notes/crlf.md"),
        "{v}"
    );
    assert_eq!(
        v["case_collisions"].as_array().unwrap().len(),
        // One pair pushes both names; on case-insensitive filesystems the
        // twin collapses to a single file and no collision is observable.
        if case_sensitive { 2 } else { 0 },
        "{v}"
    );
    assert!(
        v["backslash_links"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s.as_str().unwrap() == "notes/winlink.md"),
        "{v}"
    );

    // Default doctor output is untouched: no vault key without the flag.
    let plain = run(&db, &["doctor", "--json"]);
    assert_eq!(plain["ok"], true);
    assert!(plain["data"].get("vault").is_none());
    assert!(plain["data"].get("memories_live").is_some());

    let _ = std::fs::remove_file(&db);
    let _ = std::fs::remove_dir_all(&vault);
}

#[test]
fn doctor_vault_refuses_non_directory() {
    let db = tmp_db();
    let out = Command::new(bin())
        .args(["doctor", "--json", "--vault", "/no/such/dir"])
        .env("ANAMN_DB", &db)
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env("ANAMN_TEST_KEY", "wp-notes-key")
        .env_remove("ANAMN_KEY")
        .output()
        .expect("run anamn");
    assert!(!out.status.success());
    let env: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&out.stdout)).expect("json");
    assert_eq!(env["ok"], false);
    let _ = std::fs::remove_file(&db);
}

#[test]
fn doctor_vault_edge_cases() {
    let db = tmp_db();
    let vault = tmp_vault();
    // Non-UTF8 bytes: unreadable, not counted as scanned.
    std::fs::create_dir_all(vault.join("notes")).unwrap();
    std::fs::write(vault.join("notes/bin.md"), [0xff, 0xfe, 0x00, 0x41]).unwrap();
    // Fence pointing at a missing file inside the vault.
    write_note(
        &vault,
        "notes/ghost.md",
        "---\ntitle: Ghost\ntype: note\nproject: t\nstatus: active\ndate: 2026-09-12\nupdated: 2026-09-12\nfacets: [idea]\ntags: [t]\nanamn_ids: []\n---\n# Ghost\n> TL;DR: points at air\n## Links\n```anamn\nvault: notes/nope.md\nids: []\n```\n",
    );
    // Fences escaping the vault root: reported, never probed.
    write_note(
        &vault,
        "notes/escape.md",
        "---\ntitle: Escape\ntype: note\nproject: t\nstatus: active\ndate: 2026-09-12\nupdated: 2026-09-12\nfacets: [idea]\ntags: [t]\nanamn_ids: []\n---\n# Escape\n> TL;DR: tries to leave\n## Links\n```anamn\nvault: /etc/hostname\nids: []\n```\n",
    );
    write_note(
        &vault,
        "notes/up.md",
        "---\ntitle: Up\ntype: note\nproject: t\nstatus: active\ndate: 2026-09-12\nupdated: 2026-09-12\nfacets: [idea]\ntags: [t]\nanamn_ids: []\n---\n# Up\n> TL;DR: tries dotdot\n## Links\n```anamn\nvault: ../up.md\nids: []\n```\n",
    );
    // Skipped silently: dotfile, non-md, symlinked md.
    write_note(
        &vault,
        "notes/.hidden.md",
        "---\ntitle: H\nanamn_ids: []\n---\n# H\n",
    );
    std::fs::write(vault.join("notes/plain.txt"), "not markdown").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(vault.join("notes/ghost.md"), vault.join("notes/link.md")).ok();

    let env = run(
        &db,
        &["doctor", "--json", "--vault", vault.to_str().unwrap()],
    );
    assert_eq!(env["ok"], true);
    let v = &env["data"]["vault"];
    // 3 real notes scanned (ghost, escape, up); bin.md unreadable; rest skipped.
    assert_eq!(v["files_scanned"], 3, "{v}");
    assert!(
        v["unreadable"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s.as_str().unwrap() == "notes/bin.md"),
        "{v}"
    );
    assert!(
        v["dangling_pointers"].as_array().unwrap().iter().any(|s| s
            .as_str()
            .unwrap()
            .contains("notes/ghost.md fence -> notes/nope.md")),
        "{v}"
    );
    assert_eq!(
        v["dangling_pointers"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|s| s.as_str().unwrap().contains("escapes vault"))
            .count(),
        2,
        "{v}"
    );

    // Human output carries the vault summary line only with the flag.
    let out = Command::new(bin())
        .args(["doctor", "--vault", vault.to_str().unwrap()])
        .env("ANAMN_DB", &db)
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env("ANAMN_TEST_KEY", "wp-notes-key")
        .env_remove("ANAMN_KEY")
        .output()
        .expect("run anamn");
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("vault: 3 files"), "{text}");
    let out = Command::new(bin())
        .args(["doctor"])
        .env("ANAMN_DB", &db)
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env("ANAMN_TEST_KEY", "wp-notes-key")
        .env_remove("ANAMN_KEY")
        .output()
        .expect("run anamn");
    assert!(out.status.success());
    assert!(!String::from_utf8_lossy(&out.stdout).contains("vault:"));

    let _ = std::fs::remove_file(&db);
    let _ = std::fs::remove_dir_all(&vault);
}

#[test]
fn notes_init_scaffolds_folders_and_readme() {
    let vault = tmp_vault();
    let target = vault.join("my-project");

    // 1. First init creates folders and README.md
    let out = Command::new(bin())
        .args(["notes", "init", target.to_str().unwrap(), "--json"])
        .output()
        .expect("notes init");
    assert!(out.status.success());
    let env: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&out.stdout)).expect("json");
    assert_eq!(env["ok"], true);
    assert_eq!(env["data"]["project"], "my-project");
    assert_eq!(env["data"]["created_dirs"].as_array().unwrap().len(), 4);
    assert_eq!(env["data"]["created_files"].as_array().unwrap().len(), 1);

    assert!(target.join("decisions").is_dir());
    assert!(target.join("flow").is_dir());
    assert!(target.join("refs").is_dir());
    assert!(target.join("notes").is_dir());
    assert!(target.join("README.md").is_file());

    // 2. Second init is idempotent: no new dirs/files
    let out2 = Command::new(bin())
        .args(["notes", "init", target.to_str().unwrap(), "--json"])
        .output()
        .expect("notes init rerun");
    assert!(out2.status.success());
    let env2: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&out2.stdout)).expect("json");
    assert_eq!(env2["data"]["created_dirs"].as_array().unwrap().len(), 0);
    assert_eq!(env2["data"]["created_files"].as_array().unwrap().len(), 0);

    let _ = std::fs::remove_dir_all(&vault);
}

#[test]
fn notes_new_creates_valid_notes_checked_by_doctor() {
    let db = tmp_db();
    let vault = tmp_vault();

    // Scaffold project
    let out = Command::new(bin())
        .args([
            "notes",
            "init",
            vault.join("acme").to_str().unwrap(),
            "--json",
        ])
        .output()
        .expect("notes init");
    assert!(out.status.success());

    // Create a decision note
    let out_dec = Command::new(bin())
        .args([
            "notes",
            "new",
            "decision",
            "Cutover to new cluster",
            "--vault",
            vault.to_str().unwrap(),
            "--project",
            "acme",
            "--tag",
            "infra",
            "--json",
        ])
        .output()
        .expect("notes new decision");
    assert!(out_dec.status.success());
    let env_dec: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&out_dec.stdout)).expect("json");
    assert_eq!(env_dec["ok"], true);
    assert_eq!(env_dec["data"]["note_type"], "decision");
    assert!(
        env_dec["data"]["vault_rel"]
            .as_str()
            .unwrap()
            .starts_with("acme/decisions/")
    );
    assert!(
        env_dec["data"]["vault_rel"]
            .as_str()
            .unwrap()
            .ends_with("-cutover-to-new-cluster.md")
    );

    // Attempting to create the exact same note again fails (file already exists)
    let out_dec_dup = Command::new(bin())
        .args([
            "notes",
            "new",
            "decision",
            "Cutover to new cluster",
            "--vault",
            vault.to_str().unwrap(),
            "--project",
            "acme",
            "--json",
        ])
        .output()
        .expect("notes new decision dup");
    assert!(!out_dec_dup.status.success());

    // Create a ref note
    let out_ref = Command::new(bin())
        .args([
            "notes",
            "new",
            "ref",
            "Cluster Topology",
            "--vault",
            vault.to_str().unwrap(),
            "--project",
            "acme",
            "--json",
        ])
        .output()
        .expect("notes new ref");
    assert!(out_ref.status.success());

    // Create a flow note
    let out_flow = Command::new(bin())
        .args([
            "notes",
            "new",
            "flow",
            "Migration Sprint 1",
            "--vault",
            vault.to_str().unwrap(),
            "--project",
            "acme",
            "--json",
        ])
        .output()
        .expect("notes new flow");
    assert!(out_flow.status.success());

    // Create a general note
    let out_note = Command::new(bin())
        .args([
            "notes",
            "new",
            "note",
            "Latency observations",
            "--vault",
            vault.to_str().unwrap(),
            "--project",
            "acme",
            "--json",
        ])
        .output()
        .expect("notes new note");
    assert!(out_note.status.success());

    // Now run doctor --vault on this vault:
    // - 5 files scanned: README.md, 1 decision, 1 ref, 1 flow, 1 note
    // - 0 dangling pointers, 0 oversize, 0 crlf, 0 case collisions, 0 backslash links, 0 unreadable
    // - All 5 notes have missing_anamn_ids because anamn_ids: []
    let env_doc = run(
        &db,
        &["doctor", "--json", "--vault", vault.to_str().unwrap()],
    );
    assert_eq!(env_doc["ok"], true);
    let v = &env_doc["data"]["vault"];
    assert_eq!(v["files_scanned"], 5);
    assert_eq!(v["dangling_pointers"].as_array().unwrap().len(), 0);
    assert_eq!(v["oversize_notes"].as_array().unwrap().len(), 0);
    assert_eq!(v["crlf_notes"].as_array().unwrap().len(), 0);
    assert_eq!(v["case_collisions"].as_array().unwrap().len(), 0);
    assert_eq!(v["backslash_links"].as_array().unwrap().len(), 0);
    assert_eq!(v["pointer_drift"].as_array().unwrap().len(), 0);
    assert_eq!(v["unreadable"].as_array().unwrap().len(), 0);
    assert_eq!(v["missing_anamn_ids"].as_array().unwrap().len(), 5);

    let _ = std::fs::remove_file(&db);
    let _ = std::fs::remove_dir_all(&vault);
}

#[test]
fn notes_link_updates_frontmatter_and_fence() {
    let vault = tmp_vault();
    std::fs::create_dir_all(&vault).unwrap();
    // Create note via notes new
    let out = Command::new(bin())
        .args([
            "notes",
            "new",
            "decision",
            "Architecture choice",
            "--vault",
            vault.to_str().unwrap(),
            "--project",
            "acme",
            "--json",
        ])
        .output()
        .expect("notes new");
    assert!(out.status.success());
    let env: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&out.stdout)).expect("json");
    let note_path = env["data"]["path"].as_str().unwrap();

    // Link a memory ID into this note
    let out_link = Command::new(bin())
        .args([
            "notes",
            "link",
            note_path,
            "01K4MOCKULID00000000000001",
            "--vault",
            vault.to_str().unwrap(),
            "--json",
        ])
        .output()
        .expect("notes link");
    assert!(out_link.status.success());
    let env_link: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&out_link.stdout)).expect("json");
    assert_eq!(env_link["ok"], true);
    assert_eq!(
        env_link["data"]["all_ids"].as_array().unwrap(),
        &["01K4MOCKULID00000000000001"]
    );

    // Read the file and check frontmatter and fence
    let content = std::fs::read_to_string(note_path).unwrap();
    assert!(content.contains("anamn_ids: [01K4MOCKULID00000000000001]"));
    assert!(content.contains("ids: [01K4MOCKULID00000000000001]"));

    // Link a second ID (idempotent for the first, appends second)
    let out_link2 = Command::new(bin())
        .args([
            "notes",
            "link",
            note_path,
            "01K4MOCKULID00000000000001",
            "01K4MOCKULID00000000000002",
            "--vault",
            vault.to_str().unwrap(),
            "--json",
        ])
        .output()
        .expect("notes link 2");
    assert!(out_link2.status.success());
    let env_link2: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&out_link2.stdout)).expect("json");
    assert_eq!(
        env_link2["data"]["all_ids"].as_array().unwrap(),
        &["01K4MOCKULID00000000000001", "01K4MOCKULID00000000000002"]
    );

    let content2 = std::fs::read_to_string(note_path).unwrap();
    assert!(
        content2.contains("anamn_ids: [01K4MOCKULID00000000000001, 01K4MOCKULID00000000000002]")
    );
    assert!(content2.contains("ids: [01K4MOCKULID00000000000001, 01K4MOCKULID00000000000002]"));

    let _ = std::fs::remove_dir_all(&vault);
}

const OUTSIDE_NOTE: &str = "---\ntitle: Outside\ntype: decision\nproject: t\nstatus: active\ndate: 2026-01-01\nupdated: 2026-01-01\nfacets: [project]\ntags: [t]\nanamn_ids: []\n---\n# Outside\n## Links\n```anamn\nvault: outside.md\nids: []\n```\n";

/// P1c (#189): the write path must refuse the escapes the read path
/// refuses — `..`, an absolute path outside the vault, and a symlinked
/// note — and must never touch a file outside the vault.
#[test]
fn notes_link_refuses_dotdot_and_outside_absolute() {
    let vault = tmp_vault();
    std::fs::create_dir_all(&vault).unwrap();
    let outside = vault.parent().unwrap().join(format!(
        "anamn-outside-{}-{}.md",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::SeqCst)
    ));
    std::fs::write(&outside, OUTSIDE_NOTE).unwrap();
    let name = outside.file_name().unwrap().to_str().unwrap().to_string();

    let cases = vec![
        ("dotdot".to_string(), format!("../{name}")),
        (
            "outside-absolute".to_string(),
            outside.display().to_string(),
        ),
    ];
    for (label, note_arg) in cases {
        let out = Command::new(bin())
            .args([
                "notes",
                "link",
                &note_arg,
                "01K4MOCKULID00000000000009",
                "--vault",
                vault.to_str().unwrap(),
                "--json",
            ])
            .output()
            .expect("notes link");
        assert!(!out.status.success(), "{label}: must be refused");
        let env: serde_json::Value =
            serde_json::from_str(&String::from_utf8_lossy(&out.stdout)).expect("json");
        assert_eq!(env["error"]["code"], "invalid", "{label}");
        assert_eq!(
            std::fs::read_to_string(&outside).unwrap(),
            OUTSIDE_NOTE,
            "{label}: the file outside the vault must be untouched"
        );
    }

    let _ = std::fs::remove_file(&outside);
    let _ = std::fs::remove_dir_all(&vault);
}

/// A symlinked note is refused, not followed (the read path never
/// follows one either).
#[test]
fn notes_link_refuses_symlinked_note() {
    let vault = tmp_vault();
    std::fs::create_dir_all(vault.join("notes")).unwrap();
    let target = vault.parent().unwrap().join(format!(
        "anamn-symlink-target-{}-{}.md",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::SeqCst)
    ));
    std::fs::write(&target, OUTSIDE_NOTE).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&target, vault.join("notes/link.md")).unwrap();

    let out = Command::new(bin())
        .args([
            "notes",
            "link",
            "notes/link.md",
            "01K4MOCKULID00000000000009",
            "--vault",
            vault.to_str().unwrap(),
            "--json",
        ])
        .output()
        .expect("notes link");
    assert!(!out.status.success(), "symlinked note must be refused");
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        OUTSIDE_NOTE,
        "the symlink target must be untouched"
    );

    let _ = std::fs::remove_file(&target);
    let _ = std::fs::remove_dir_all(&vault);
}

#[test]
fn notes_link_warns_about_ids_that_do_not_exist() {
    // P6g (#205): a typo must not become a silent dangling pointer; the
    // warning names it when a store is reachable.
    let db = tmp_db();
    let vault = tmp_vault();
    write_note(
        &vault,
        "notes/target.md",
        "---\ntitle: Target\ntype: note\nproject: t\nstatus: active\ndate: 2026-09-12\nupdated: 2026-09-12\nfacets: [tech]\ntags: [t]\nanamn_ids: []\n---\n# Target\n> TL;DR: target\n## Links\n",
    );
    let live = run(&db, &["remember", "--json", "--text", "notes link probe"])["data"]["id"]
        .as_str()
        .expect("id")
        .to_string();

    let out = Command::new(bin())
        .args([
            "notes",
            "link",
            "notes/target.md",
            &live,
            "01NOPE",
            "--vault",
            vault.to_str().unwrap(),
            "--json",
        ])
        .env("ANAMN_DB", &db)
        .env("XDG_CONFIG_HOME", db.with_extension("cfg"))
        .env("ANAMN_TEST_KEY", "wp-notes-key")
        .env_remove("ANAMN_KEY")
        .output()
        .expect("run notes link");
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert_eq!(out.status.code().unwrap_or(-1), 0, "{stderr}");
    assert!(
        stderr.contains("no live memory with id 01NOPE"),
        "warns per unknown id: {stderr}"
    );
    assert!(
        !stderr.contains(&live),
        "the real id is not warned about: {stderr}"
    );

    let _ = std::fs::remove_dir_all(&vault);
    let _ = std::fs::remove_file(&db);
}
