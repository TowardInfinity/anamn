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
        .env("ANAMN_TEST_KEY", "wp-notes-key")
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

    let env = run(
        &db,
        &["doctor", "--json", "--vault", vault.to_str().unwrap()],
    );
    assert_eq!(env["ok"], true);
    let v = &env["data"]["vault"];
    assert_eq!(v["files_scanned"], 9);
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
        "notes/DUP.md",
        "notes/crlf.md",
        "notes/big.md",
    ] {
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
    assert_eq!(v["case_collisions"].as_array().unwrap().len(), 2, "{v}");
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
        .env("ANAMN_TEST_KEY", "wp-notes-key")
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
        .env("ANAMN_TEST_KEY", "wp-notes-key")
        .output()
        .expect("run anamn");
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("vault: 3 files"), "{text}");
    let out = Command::new(bin())
        .args(["doctor"])
        .env("ANAMN_DB", &db)
        .env("ANAMN_TEST_KEY", "wp-notes-key")
        .output()
        .expect("run anamn");
    assert!(out.status.success());
    assert!(!String::from_utf8_lossy(&out.stdout).contains("vault:"));

    let _ = std::fs::remove_file(&db);
    let _ = std::fs::remove_dir_all(&vault);
}
