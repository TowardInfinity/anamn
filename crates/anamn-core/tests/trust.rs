//! Trust tiers (T1) + provenance capture (P1): derivation, promotions,
//! search partition, context penalty. No network, no TTY, no OS store.

mod common;

use anamn_core::store::{NewMemory, Store, TrustTier, WriteResult, derive_trust};

fn tmp_path(tag: &str) -> common::TempPath {
    common::file(&format!("anamn-trust-{tag}"))
}

fn cleanup(path: &std::path::Path) {
    let _ = std::fs::remove_file(path);
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut os = path.as_os_str().to_owned();
        os.push(suffix);
        let _ = std::fs::remove_file(std::path::PathBuf::from(os));
    }
}

fn remember(store: &mut Store, body: &str, provenance: Option<&str>) -> String {
    match store
        .remember(NewMemory {
            body: body.to_string(),
            provenance: provenance.map(str::to_string),
            ..Default::default()
        })
        .expect("remember")
    {
        WriteResult::Created(m) => m.id,
        WriteResult::Conflict(_) => panic!("unexpected conflict"),
    }
}

#[test]
fn derive_trust_ranks_user_agent_imported_foreign() {
    let own = "device-own";
    assert_eq!(derive_trust(None, own, own), TrustTier::User);
    assert_eq!(derive_trust(None, "", own), TrustTier::User);
    assert_eq!(
        derive_trust(Some("harness:claude os:linux"), own, own),
        TrustTier::Agent
    );
    assert_eq!(
        derive_trust(Some("extract:zen:model"), own, own),
        TrustTier::Agent
    );
    assert_eq!(
        derive_trust(Some("import:notes.md"), own, own),
        TrustTier::Imported
    );
    // A gated capture of the user's own instruction keeps user tier though a
    // harness carried it; a correction (with the reply) is agent tier, and an
    // ungated capture stays quarantined (#341).
    assert_eq!(
        derive_trust(Some("capture:explicit harness:pi session:s"), own, own),
        TrustTier::User
    );
    assert_eq!(
        derive_trust(Some("capture:correction harness:pi"), own, own),
        TrustTier::Agent
    );
    assert_eq!(
        derive_trust(Some("capture:correction"), own, own),
        TrustTier::Agent
    );
    assert_eq!(
        derive_trust(Some("import:capture capture:explicit harness:pi"), own, own),
        TrustTier::Imported
    );
    assert_eq!(
        derive_trust(Some("capture:explicitly harness:pi"), own, own),
        TrustTier::Agent
    );
    // Foreign origin beats every local signal.
    assert_eq!(
        derive_trust(Some("import:notes.md"), "device-other", own),
        TrustTier::Foreign
    );
    assert_eq!(derive_trust(None, "device-other", own), TrustTier::Foreign);
}

#[test]
fn promote_lifts_and_drop_restores() {
    let path = tmp_path("promote");
    let mut store = Store::open(&path, "trust-key-1").expect("open");
    let id = remember(
        &mut store,
        "quarantine wisteria test",
        Some("import:notes.md"),
    );
    let mem = store.get(&id).expect("get");
    assert_eq!(store.trust_tier(&mem).expect("tier"), TrustTier::Imported);
    assert!(!store.is_promoted(&id).expect("probe"));
    store.promote(&id).expect("promote");
    assert!(store.is_promoted(&id).expect("probe2"));
    let mem = store.get(&id).expect("get2");
    assert_eq!(store.trust_tier(&mem).expect("tier2"), TrustTier::User);
    // Idempotent re-promote.
    store.promote(&id).expect("repromote");
    store.unpromote(&id).expect("drop");
    let mem = store.get(&id).expect("get3");
    assert_eq!(store.trust_tier(&mem).expect("tier3"), TrustTier::Imported);
    // Unknown ids fail loudly, never silently promote.
    assert!(store.promote("no-such-id").is_err());
    drop(store);
    cleanup(&path);
}

#[test]
fn search_partitions_quarantine_below_local() {
    let path = tmp_path("partition");
    let mut store = Store::open(&path, "trust-key-2").expect("open");
    // Imported memory matches MORE terms (higher BM25) but must still
    // rank below the local one: tiers beat relevance, never hide.
    let local = remember(&mut store, "quarantine zebra", None);
    let imported = remember(
        &mut store,
        "quarantine zebra zebra zebra",
        Some("import:notes.md"),
    );
    let hits = store.search("quarantine zebra").expect("search");
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].id, local, "local outranks imported");
    assert_eq!(hits[1].id, imported);
    // Promotion flips it: same tier now, BM25 decides.
    store.promote(&imported).expect("promote");
    let hits = store.search("quarantine zebra").expect("search2");
    assert_eq!(hits[0].id, imported, "promoted import wins on BM25");
    assert_eq!(hits[1].id, local);
    drop(store);
    cleanup(&path);
}

#[test]
fn context_penalty_demotes_without_hiding() {
    let path = tmp_path("penalty");
    let mut store = Store::open(&path, "trust-key-3").expect("open");
    // Imported matches every query term (higher raw relevance) yet must
    // pack second: the trust penalty — not the tie-break — decides the
    // order. Relevance magnitudes here are ~1e-6, so the flat 1.0
    // penalty always dominates 2x the relevance delta.
    let local = remember(&mut store, "quarantine xylophone", None);
    let imported = remember(
        &mut store,
        "quarantine xylophone harbor harbor harbor",
        Some("import:notes.md"),
    );
    let pack =
        anamn_core::recommend::context(&store, "quarantine xylophone harbor", 4000).expect("pack");
    // Both packed (penalty never hides), local first.
    let ids: Vec<&str> = pack.items.iter().map(|i| i.memory.id.as_str()).collect();
    assert_eq!(ids.len(), 2);
    assert_eq!(ids[0], local);
    assert_eq!(ids[1], imported);
    drop(store);
    cleanup(&path);
}

/// P1e (#185): the window must be taken *after* the tier partition. A
/// user-tier row whose raw BM25 rank is 60 (behind 60 imported rows)
/// must still appear on page 1 of 50, and paging must walk one stable
/// partitioned sequence.
#[test]
fn paging_is_tier_consistent() {
    let path = tmp_path("paging");
    let mut store = Store::open(&path, "trust-key-page").expect("open");
    // 60 imported rows match the probe term hard (4x term frequency).
    for i in 0..60 {
        remember(
            &mut store,
            &format!("pagingprobe pagingprobe pagingprobe pagingprobe imported row {i}"),
            Some("import:notes.md"),
        );
    }
    // The local row matches once, diluted by filler: BM25 ranks it last.
    let filler = "lorem ipsum dolor sit amet consectetur adipiscing elit ".repeat(12);
    let user = remember(&mut store, &format!("pagingprobe {filler}"), None);

    let page = store
        .search_ranked_preferring_page("pagingprobe", None, 50, 0)
        .expect("page 1");
    assert_eq!(page.total, 61, "total counts the partitioned sequence");
    assert_eq!(page.hits.len(), 50);
    assert_eq!(
        page.hits[0].0.id, user,
        "user tier ranks first regardless of raw BM25"
    );
    assert!(
        page.hits.iter().any(|(m, _)| m.id == user),
        "the BM25-last user row must be on page 1"
    );

    // Page 2 continues the same sequence: no repeat, no gap.
    let page2 = store
        .search_ranked_preferring_page("pagingprobe", None, 50, 50)
        .expect("page 2");
    assert_eq!(page2.hits.len(), 11, "61 partitioned rows, 50 already seen");
    assert!(
        !page2.hits.iter().any(|(m, _)| m.id == user),
        "the user row must not repeat on page 2"
    );
    let mut ids: Vec<&str> = page
        .hits
        .iter()
        .chain(page2.hits.iter())
        .map(|(m, _)| m.id.as_str())
        .collect();
    let before = ids.len();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), before, "paging must not repeat a row");
    drop(store);
    cleanup(&path);
}
