//! Track 2 tests: as-of time travel, harness precedence, MEMORY.md.
//!
//! The as-of search test is a regression guard: FTS indexes live rows
//! only, so history search must scan version-at-time rows (token
//! overlap) instead of the FTS index, or superseded text vanishes.

use anamn_core::store::{NewMemory, Store, WriteResult};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn tmp_path(tag: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!("anamn-t2-{}-{}-{}.db", std::process::id(), n, tag))
}

fn cleanup(path: &Path) {
    let _ = std::fs::remove_file(path);
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut os = path.as_os_str().to_owned();
        os.push(suffix);
        let _ = std::fs::remove_file(PathBuf::from(os));
    }
}

fn created(store: &mut Store, body: &str, harness: Option<&str>) -> String {
    let prov = harness.map(|h| format!("harness:{h}"));
    match store
        .remember(NewMemory {
            body: body.to_string(),
            provenance: prov,
            ..Default::default()
        })
        .expect("remember")
    {
        WriteResult::Created(m) => m.id,
        WriteResult::Conflict(_) => panic!("unexpected conflict"),
    }
}

#[test]
fn history_as_of_filters_versions_and_not_found_before_birth() {
    let path = tmp_path("hist");
    let mut store = Store::open(&path, "t2-key-1").expect("open");
    let id = created(&mut store, "asof history wisteria one", None);
    let v1 = store.get(&id).expect("get").created_at;
    std::thread::sleep(std::time::Duration::from_millis(1100));
    store
        .supersede(&id, "asof history wisteria two", None, None)
        .expect("supersede");
    // Before birth: not found.
    assert!(store.history_as_of(&id, v1 - 1).is_err());
    // At v1's second: only v1.
    let old = store.history_as_of(&id, v1).expect("as-of v1");
    assert_eq!(old.len(), 1);
    assert_eq!(old[0].version, 1);
    assert_eq!(old[0].body, "asof history wisteria one");
    // Full history has both.
    assert_eq!(store.history(&id).expect("history").len(), 2);
    assert_eq!(store.get_as_of(&id, v1).expect("get as-of").version, 1);
    drop(store);
    cleanup(&path);
}

#[test]
fn search_as_of_finds_superseded_text() {
    let path = tmp_path("search");
    let mut store = Store::open(&path, "t2-key-2").expect("open");
    let id = created(&mut store, "quarry asof wisteria original", None);
    let v1 = store.get(&id).expect("get").created_at;
    std::thread::sleep(std::time::Duration::from_millis(1100));
    store
        .supersede(&id, "harbor asof wisteria rewritten", None, None)
        .expect("supersede");
    // Old text is gone live but visible as-of; new text the reverse.
    assert_eq!(store.search("quarry").expect("live").len(), 0);
    let old = store.search_as_of("quarry", v1).expect("as-of");
    assert_eq!(old.len(), 1);
    assert_eq!(old[0].version, 1);
    assert_eq!(store.search_as_of("harbor", v1).expect("as-of2").len(), 0);
    assert_eq!(store.search("harbor").expect("live2").len(), 1);
    // Not-yet-created rows never leak into the past.
    assert_eq!(store.list_live_as_of(v1 - 1).expect("past").len(), 0);
    assert_eq!(store.list_live_as_of(v1).expect("then").len(), 1);
    drop(store);
    cleanup(&path);
}

#[test]
fn harness_prefer_reorders_within_tier_only() {
    let path = tmp_path("prefer");
    let mut store = Store::open(&path, "t2-key-3").expect("open");
    let plain = created(&mut store, "prefer wisteria bare", None);
    created(&mut store, "prefer wisteria from claude", Some("claude"));
    created(&mut store, "prefer wisteria from codex", Some("codex"));
    // No prefer: user-tier bare row first, agents after in BM25 order.
    let base: Vec<String> = store
        .search_ranked_preferring("prefer wisteria", None)
        .expect("search")
        .into_iter()
        .map(|(m, _)| m.id)
        .collect();
    assert_eq!(base[0], plain);
    // Prefer codex: codex jumps ahead of claude, bare user row unmoved.
    let pref: Vec<String> = store
        .search_ranked_preferring("prefer wisteria", Some("codex"))
        .expect("prefer")
        .into_iter()
        .map(|(m, _)| m.id)
        .collect();
    assert_eq!(pref[0], plain, "tiers never mix");
    let codex_pos = pref
        .iter()
        .position(|id| store.get(id).expect("get").provenance.as_deref() == Some("harness:codex"));
    let claude_pos = pref
        .iter()
        .position(|id| store.get(id).expect("get").provenance.as_deref() == Some("harness:claude"));
    assert!(
        codex_pos < claude_pos,
        "codex first within agent tier: {pref:?}"
    );
    // Exact match only: `cod` matches nothing.
    let nopref: Vec<String> = store
        .search_ranked_preferring("prefer wisteria", Some("cod"))
        .expect("noprefer")
        .into_iter()
        .map(|(m, _)| m.id)
        .collect();
    assert_eq!(nopref, base);
    drop(store);
    cleanup(&path);
}

#[test]
fn export_markdown_is_deterministic_and_shows_links() {
    let path = tmp_path("md");
    let mut store = Store::open(&path, "t2-key-4").expect("open");
    let a = created(&mut store, "md alpha wisteria", None);
    let b = created(&mut store, "md beta wisteria", Some("pi"));
    store
        .link(&a, &b, anamn_core::store::LinkRelation::Follows)
        .expect("link");
    let first = anamn_core::portable::export_markdown(&store).expect("md");
    let second = anamn_core::portable::export_markdown(&store).expect("md2");
    assert_eq!(first, second, "regeneration is byte-identical");
    // ORDER BY id: whichever id sorts first leads (same-ms ULIDs do
    // not sort by creation order).
    let mut ids = [a.clone(), b.clone()];
    ids.sort();
    assert!(first.find(&ids[0]).expect("first") < first.find(&ids[1]).expect("second"));
    assert!(first.contains("md alpha wisteria"));
    assert!(first.contains("harness:pi"));
    assert!(
        first.contains(&format!("linked: {b} [follows:out]")),
        "{first}"
    );
    assert!(!first.contains("t2-key-4"), "no key material in projection");
    drop(store);
    cleanup(&path);
}
