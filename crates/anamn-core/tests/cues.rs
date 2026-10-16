//! A7 (#321): the store side of cue recall — the narrowed read of cued
//! memories, the once-per-session serve claim, and `supersede` adding a
//! cue tag that syncs with the memory.

mod common;

use anamn_core::store::{CUE_SERVED_TTL_SECS, NewMemory, Store, WriteResult};
use std::path::PathBuf;

fn cleanup(path: &std::path::Path) {
    for suffix in ["", "-wal", "-shm"] {
        let mut os = path.as_os_str().to_owned();
        os.push(suffix);
        let _ = std::fs::remove_file(PathBuf::from(os));
    }
}

fn add(store: &mut Store, body: &str, tags: &[&str]) -> String {
    match store
        .remember(NewMemory {
            id: None,
            body: body.to_string(),
            facets: vec!["project".to_string()],
            tags: tags.iter().map(|t| t.to_string()).collect(),
            provenance: None,
            valid_from: None,
            valid_to: None,
        })
        .expect("remember")
    {
        WriteResult::Created(m) => m.id,
        other => panic!("not created: {other:?}"),
    }
}

#[test]
fn only_live_cued_memories_are_read() {
    let path = common::file("anamn-cues-read");
    cleanup(&path);
    let mut store = Store::open(&path, "cues-key").expect("open");
    let cued = add(&mut store, "gate needs env -u", &["cue:cmd:make validate"]);
    add(&mut store, "plain fact", &["cuisine:thai"]);
    let gone = add(&mut store, "old cue", &["cue:path:*.rs"]);
    store.tombstone(&gone).expect("tombstone");

    let ids: Vec<String> = store
        .cued_live()
        .unwrap()
        .into_iter()
        .map(|m| m.id)
        .collect();
    assert_eq!(ids, vec![cued.clone()]);

    // A supersede keeps the cue: the latest version is the one read.
    let v2 = store
        .supersede(&cued, "gate needs env -u ANAMN_HARNESS", None, None)
        .unwrap();
    let read = store.cued_live().unwrap();
    assert_eq!(read.len(), 1);
    assert_eq!(read[0].version, v2.version);
    cleanup(&path);
}

#[test]
fn a_memory_is_served_once_per_session_within_the_ttl() {
    let path = common::file("anamn-cues-claim");
    cleanup(&path);
    let mut store = Store::open(&path, "cues-key").expect("open");
    let ids = vec!["a".to_string(), "b".to_string()];

    assert_eq!(store.claim_cue_serves("s1", &ids, 1_000, 9).unwrap(), ids);
    assert!(
        store
            .claim_cue_serves("s1", &ids, 1_001, 9)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        store
            .claim_cue_serves("s1", &["c".to_string(), "a".to_string()], 1_002, 9)
            .unwrap(),
        vec!["c".to_string()]
    );
    // Another session is served afresh.
    assert_eq!(store.claim_cue_serves("s2", &ids, 1_003, 9).unwrap(), ids);
    // Past the TTL the mark is pruned and the cue fires again.
    let later = 1_000 + CUE_SERVED_TTL_SECS;
    assert_eq!(store.claim_cue_serves("s1", &ids, later, 9).unwrap(), ids);
    // The limit leaves the rest unmarked for a later call.
    let three: Vec<String> = ["x", "y", "z"].map(String::from).to_vec();
    assert_eq!(
        store.claim_cue_serves("s4", &three, later, 2).unwrap(),
        &three[..2]
    );
    assert_eq!(
        store.claim_cue_serves("s4", &three, later, 2).unwrap(),
        &three[2..]
    );
    cleanup(&path);
}

#[test]
fn supersede_adding_tags_merges_them_into_the_version_and_its_sync_event() {
    let path = common::file("anamn-cues-supersede");
    cleanup(&path);
    let mut store = Store::open(&path, "cues-key").expect("open");
    let id = add(&mut store, "gate quirk", &["ops", "cue:cmd:make validate"]);
    let mem = store
        .supersede_adding_tags(
            &id,
            "gate quirk, still",
            None,
            None,
            &["cue:err:SQLITE_BUSY".to_string(), "ops".to_string()],
        )
        .unwrap();
    assert_eq!(
        mem.tags,
        vec!["cue:cmd:make validate", "cue:err:SQLITE_BUSY", "ops"]
    );
    let event = store
        .outbox_pending()
        .unwrap()
        .into_iter()
        .rfind(|e| e.memory_id == id)
        .expect("supersede event");
    assert_eq!(event.op, "supersede");
    assert_eq!(event.tags, mem.tags);
    // The added tag is searchable like any tag.
    assert!(
        store
            .search("SQLITE_BUSY")
            .unwrap()
            .iter()
            .any(|m| m.id == id)
    );
    cleanup(&path);
}
