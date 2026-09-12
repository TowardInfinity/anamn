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
