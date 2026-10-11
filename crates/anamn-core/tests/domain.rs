//! WP1 domain tests: facets, versions, conflicts, tombstones.
//!
//! These fail if the domain is fake: FTS must find remembered bodies, `get`
//! must return the full facet set, a second write to the same id must leave
//! a conflict row (never a silent overwrite), and the db file must hold no
//! plaintext.
//!
//! Run: `ANAMN_TEST_KEY=test-key-wp1a cargo test`

use anamn_core::store::{Error, Memory, NewMemory, ResolvePreference, Store, WriteResult};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn tmp_path(tag: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!("anamn-wp1-{}-{}-{}.db", std::process::id(), n, tag))
}

fn cleanup(path: &Path) {
    let _ = std::fs::remove_file(path);
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut os = path.as_os_str().to_owned();
        os.push(suffix);
        let _ = std::fs::remove_file(PathBuf::from(os));
    }
}

fn new_memory(id: Option<&str>, body: &str, facets: &[&str]) -> NewMemory {
    NewMemory {
        id: id.map(str::to_string),
        body: body.to_string(),
        facets: facets.iter().map(|s| s.to_string()).collect(),
        ..Default::default()
    }
}

fn created(store: &mut Store, m: NewMemory) -> Memory {
    match store.remember(m).expect("remember") {
        WriteResult::Created(mem) => mem,
        WriteResult::Conflict(_) => panic!("unexpected conflict"),
    }
}

#[test]
fn remember_then_search_finds_it_via_fts() {
    let path = tmp_path("fts");
    let mut store = Store::open(&path, "wp1-key-1").expect("open");
    let mem = created(
        &mut store,
        new_memory(None, "bramblewick lantern ledger juxtapose", &["idea"]),
    );
    assert_eq!(mem.version, 1);
    assert!(!mem.id.is_empty());
    let hits = store.search("bramblewick").expect("search");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].id, mem.id);
    assert_eq!(hits[0].body, "bramblewick lantern ledger juxtapose");
    drop(store);
    cleanup(&path);
}

#[test]
fn facets_are_a_set_and_roundtrip_through_get() {
    let path = tmp_path("facets");
    let mut store = Store::open(&path, "wp1-key-2").expect("open");
    let mem = created(
        &mut store,
        new_memory(
            None,
            "facet roundtrip body indigo",
            &["project", "tech", "project", "custom-thing"],
        ),
    );
    let got = store.get(&mem.id).expect("get");
    assert_eq!(got.facets, vec!["custom-thing", "project", "tech"]);
    assert_eq!(got.version, 1);
    assert!(!got.tombstone);
    drop(store);
    cleanup(&path);
}

#[test]
fn second_write_same_id_records_conflict_not_overwrite() {
    let path = tmp_path("conflict");
    let mut store = Store::open(&path, "wp1-key-3").expect("open");
    let first = created(
        &mut store,
        new_memory(Some("mem-conflict-1"), "original claim alpha", &["project"]),
    );
    assert_eq!(first.version, 1);

    // Second writer, same id, no version bump: must conflict.
    match store
        .remember(new_memory(
            Some("mem-conflict-1"),
            "rival claim beta",
            &["project"],
        ))
        .expect("remember")
    {
        WriteResult::Created(_) => panic!("second write must not silently overwrite"),
        WriteResult::Conflict(c) => {
            assert_eq!(c.memory_id, "mem-conflict-1");
            assert_eq!(c.current_version, 1);
            assert_eq!(c.body, "rival claim beta");
            assert_eq!(c.status, "open");
        }
    }

    // Current version is untouched.
    let got = store.get("mem-conflict-1").expect("get");
    assert_eq!(got.body, "original claim alpha");
    assert_eq!(got.version, 1);

    // Conflict row is visible for resolution.
    let open = store
        .open_conflicts("mem-conflict-1")
        .expect("open_conflicts");
    assert_eq!(open.len(), 1);

    // Resolve by preferring the incoming attempt: new current version.
    let won = store
        .resolve(&open[0].id, ResolvePreference::Promote)
        .expect("resolve incoming");
    assert_eq!(won.body, "rival claim beta");
    assert_eq!(won.version, 2);
    assert!(store
        .open_conflicts("mem-conflict-1")
        .expect("conflicts")
        .is_empty());
    drop(store);
    cleanup(&path);
}

#[test]
fn resolve_preferring_current_keeps_body() {
    let path = tmp_path("resolve-keep");
    let mut store = Store::open(&path, "wp1-key-4").expect("open");
    created(
        &mut store,
        new_memory(Some("mem-keep-1"), "steady claim gamma", &["global"]),
    );
    let conflict_id = match store
        .remember(new_memory(Some("mem-keep-1"), "noisy claim delta", &[]))
        .expect("remember")
    {
        WriteResult::Conflict(c) => c.id,
        WriteResult::Created(_) => panic!("expected conflict"),
    };
    let won = store
        .resolve(&conflict_id, ResolvePreference::KeepCurrent)
        .expect("resolve");
    assert_eq!(won.body, "steady claim gamma");
    assert_eq!(won.version, 1);
    drop(store);
    cleanup(&path);
}

/// P2c (#151, #161): a promoted conflict keeps the current version's
/// validity window (it used to be silently dropped), and a supersede can
/// replace that window or carry it over.
#[test]
fn validity_windows_survive_promotion_and_supersede() {
    let path = tmp_path("validity");
    let mut store = Store::open(&path, "wp1-key-window").expect("open");
    let first = match store
        .remember(NewMemory {
            id: Some("mem-window-1".to_string()),
            body: "windowed claim".to_string(),
            facets: vec!["project".to_string()],
            valid_from: Some(1_000),
            valid_to: Some(2_000),
            ..Default::default()
        })
        .expect("remember")
    {
        WriteResult::Created(m) => m,
        WriteResult::Conflict(_) => panic!("unexpected conflict"),
    };
    assert_eq!(
        (first.valid_from, first.valid_to),
        (Some(1_000), Some(2_000))
    );

    // A conflicting write, promoted: the window must come along.
    let conflict_id = match store
        .remember(NewMemory {
            id: Some("mem-window-1".to_string()),
            body: "rival windowed claim".to_string(),
            facets: vec!["project".to_string()],
            ..Default::default()
        })
        .expect("conflict")
    {
        WriteResult::Conflict(c) => c.id,
        WriteResult::Created(_) => panic!("expected conflict"),
    };
    let promoted = store
        .resolve(&conflict_id, ResolvePreference::Promote)
        .expect("resolve promote");
    assert_eq!(promoted.version, 2);
    assert_eq!(
        (promoted.valid_from, promoted.valid_to),
        (Some(1_000), Some(2_000)),
        "promotion must not drop the validity window"
    );

    // An explicit window replaces it...
    let extended = store
        .supersede("mem-window-1", "extended claim", Some(1_000), Some(5_000))
        .expect("supersede with window");
    assert_eq!(
        (extended.valid_from, extended.valid_to),
        (Some(1_000), Some(5_000))
    );

    // ...and an omitted window carries the latest one over.
    let carried = store
        .supersede("mem-window-1", "carried claim", None, None)
        .expect("supersede carry");
    assert_eq!(
        (carried.valid_from, carried.valid_to),
        (Some(1_000), Some(5_000))
    );

    // An inverted window is refused and writes nothing.
    assert!(store
        .supersede("mem-window-1", "inverted", Some(9_000), Some(8_000))
        .is_err());
    assert_eq!(
        store.get("mem-window-1").expect("get").version,
        carried.version
    );

    drop(store);
    cleanup(&path);
}

/// P2d (#172): history exposes the ordered journey — every version plus a
/// dismissed attempt — with the reason and the trigger id.
#[test]
fn journey_records_supersede_and_conflict_outcomes() {
    let path = tmp_path("journey");
    let mut store = Store::open(&path, "wp1-key-journey").expect("open");
    created(
        &mut store,
        new_memory(Some("mem-journey-1"), "first telling", &["project"]),
    );
    store
        .supersede("mem-journey-1", "second telling", None, None)
        .expect("supersede");

    let promoted = match store
        .remember(new_memory(
            Some("mem-journey-1"),
            "third telling",
            &["project"],
        ))
        .expect("conflict")
    {
        WriteResult::Conflict(c) => c.id,
        WriteResult::Created(_) => panic!("expected conflict"),
    };
    store
        .resolve(&promoted, ResolvePreference::Promote)
        .expect("promote");

    let dismissed = match store
        .remember(new_memory(
            Some("mem-journey-1"),
            "rejected telling",
            &["project"],
        ))
        .expect("conflict")
    {
        WriteResult::Conflict(c) => c.id,
        WriteResult::Created(_) => panic!("expected conflict"),
    };
    store
        .resolve(&dismissed, ResolvePreference::KeepCurrent)
        .expect("keep");

    let journey = store.journey("mem-journey-1").expect("journey");
    let got: Vec<(Option<i64>, &str, Option<&str>)> = journey
        .iter()
        .map(|s| (s.version, s.reason, s.by.as_deref()))
        .collect();
    assert_eq!(
        got,
        vec![
            (Some(1), "superseded", None),
            (Some(2), "superseded", None),
            // The head is always `current`; `by` still names the
            // conflict that produced it.
            (Some(3), "current", Some(promoted.as_str())),
            (None, "conflict-lost", Some(dismissed.as_str())),
        ],
        "journey order, reasons and triggers"
    );
    assert_eq!(journey[2].body, "third telling");
    assert_eq!(journey[3].body, "rejected telling");

    // A dropped memory ends as `dropped`, not as a live `current`.
    let dropped_id = created(
        &mut store,
        new_memory(
            Some("mem-journey-drop"),
            "journey drop candidate",
            &["project"],
        ),
    )
    .id;
    store.tombstone(&dropped_id).expect("tombstone");
    let dropped = store.journey(&dropped_id).expect("journey");
    assert_eq!(dropped.len(), 1);
    assert_eq!(dropped[0].reason, "dropped", "{dropped:?}");

    drop(store);
    cleanup(&path);
}

#[test]
fn supersede_bumps_version_and_history_shows_both() {
    let path = tmp_path("supersede");
    let mut store = Store::open(&path, "wp1-key-5").expect("open");
    let first = created(
        &mut store,
        new_memory(Some("mem-sup-1"), "first draft epsilon", &["page"]),
    );
    let second = store
        .supersede("mem-sup-1", "second draft zeta", None, None)
        .expect("supersede");
    assert_eq!(second.version, 2);
    assert_eq!(second.facets, first.facets);

    let got = store.get("mem-sup-1").expect("get");
    assert_eq!(got.body, "second draft zeta");
    assert_eq!(got.version, 2);

    let hist = store.history("mem-sup-1").expect("history");
    assert_eq!(hist.len(), 2);
    assert_eq!(hist[0].body, "first draft epsilon");
    assert!(hist[0].tombstone);
    assert_eq!(hist[1].body, "second draft zeta");
    assert!(!hist[1].tombstone);

    // FTS follows the current version only.
    assert!(store.search("epsilon").expect("search").is_empty());
    let hits = store.search("zeta").expect("search");
    assert_eq!(hits.len(), 1);
    drop(store);
    cleanup(&path);
}

#[test]
fn stolen_file_hides_body_facets_and_provenance() {
    let path = tmp_path("stolen");
    let mut store = Store::open(&path, "wp1-key-6").expect("open");
    let mut m = new_memory(
        None,
        "quixotic umbra vaultwarden 9d3e1a",
        &["preference", "secret-facet-qz"],
    );
    m.tags = vec!["tag-sekrit-qz".to_string()];
    m.provenance = Some("provenance-sekrit-qz".to_string());
    created(&mut store, m);
    drop(store);
    let bytes = std::fs::read(&path).expect("read db bytes");
    for needle in [
        "quixotic umbra vaultwarden",
        "secret-facet-qz",
        "tag-sekrit-qz",
        "provenance-sekrit-qz",
    ] {
        let n = needle.as_bytes();
        assert!(
            !bytes.windows(n.len()).any(|w| w == n),
            "plaintext leaked: {needle}"
        );
    }
    cleanup(&path);
}

#[test]
fn get_missing_id_is_not_found() {
    let path = tmp_path("missing");
    let store = Store::open(&path, "wp1-key-7").expect("open");
    assert!(matches!(store.get("no-such-id"), Err(Error::NotFound(_))));
    drop(store);
    cleanup(&path);
}

#[test]
fn rekey_then_old_key_fails() {
    let path = tmp_path("rekey");
    let mut store = Store::open(&path, "wp15-old-key").expect("open");
    created(
        &mut store,
        new_memory(None, "rekey probe nimbus orchard", &["tech"]),
    );
    store.rekey("wp15-new-key").expect("rekey");
    drop(store);

    assert!(
        Store::open(&path, "wp15-old-key").is_err(),
        "old key must fail after rekey"
    );
    let store = Store::open(&path, "wp15-new-key").expect("open with new key");
    let hits = store.search("nimbus").expect("search");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].body, "rekey probe nimbus orchard");
    drop(store);
    cleanup(&path);
}

#[test]
fn remote_supersede_appends_version_not_conflict() {
    let path_a = tmp_path("sup-a");
    let path_b = tmp_path("sup-b");
    let mut a = Store::open(&path_a, "wp6b-key-a").expect("open A");
    let mut b = Store::open(&path_b, "wp6b-key-b").expect("open B");
    let mem = created(&mut a, new_memory(None, "first draft willow", &["tech"]));
    let pending = a.outbox_pending().expect("outbox");
    assert_eq!(pending.len(), 1);
    assert!(b.apply_remote_event(&pending[0]).expect("apply create"));
    a.ack_outbox(&[pending[0].event_id.clone()]).expect("ack");

    a.supersede(&mem.id, "second draft willow", None, None)
        .expect("supersede");
    let pending = a.outbox_pending().expect("outbox after supersede");
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].op, "supersede");
    assert!(b.apply_remote_event(&pending[0]).expect("apply supersede"));

    let hist = b.history(&mem.id).expect("history");
    assert_eq!(hist.len(), 2, "B must have both versions, not a conflict");
    assert_eq!(hist[1].body, "second draft willow");
    assert!(b.open_conflicts(&mem.id).expect("conflicts").is_empty());
    drop(a);
    drop(b);
    cleanup(&path_a);
    cleanup(&path_b);
}
#[test]
fn stale_base_remote_supersede_records_a_conflict() {
    // #119: a remote supersede based on a version this device no longer
    // holds is a concurrent edit, not a silent overwrite.
    let path_a = tmp_path("stale-a");
    let path_b = tmp_path("stale-b");
    let mut a = Store::open(&path_a, "wp119-key-a").expect("open A");
    let mut b = Store::open(&path_b, "wp119-key-b").expect("open B");

    let mem = created(&mut a, new_memory(None, "base draft fern", &["tech"]));
    let create = a.outbox_pending().expect("outbox");
    assert!(b.apply_remote_event(&create[0]).expect("apply create"));
    a.ack_outbox(&[create[0].event_id.clone()]).expect("ack");

    // A supersedes v1 -> v2; B is still at v1, so the base matches.
    a.supersede(&mem.id, "a second fern", None, None)
        .expect("a sup");
    let a2 = a.outbox_pending().expect("outbox");
    assert_eq!(a2[0].base_version, Some(1));
    assert!(b.apply_remote_event(&a2[0]).expect("apply a2"));
    a.ack_outbox(&[a2[0].event_id.clone()]).expect("ack a2");

    // B edits locally: v3 on B.
    b.supersede(&mem.id, "b third fern", None, None)
        .expect("b sup");

    // A also edits from v2 to v3. B already holds a v3, so the bases
    // differ and the remote edit must land as a conflict.
    a.supersede(&mem.id, "a third fern", None, None)
        .expect("a sup3");
    let a3 = a.outbox_pending().expect("outbox");
    assert_eq!(a3[0].base_version, Some(2));
    assert!(b.apply_remote_event(&a3[0]).expect("apply a3"));

    assert_eq!(
        b.get(&mem.id).expect("get").body,
        "b third fern",
        "B keeps its local version"
    );
    let open = b.open_conflicts(&mem.id).expect("conflicts");
    assert_eq!(open.len(), 1, "the remote edit is a conflict");
    assert_eq!(open[0].body, "a third fern");
    assert_eq!(open[0].base_version, Some(2));

    drop(a);
    drop(b);
    cleanup(&path_a);
    cleanup(&path_b);
}
#[test]
fn sync_status_helpers_report_local_state() {
    // #176: the convergence helpers are local-only and need no mailbox.
    let path = tmp_path("status");
    let path_b = tmp_path("status-b");
    let mut store = Store::open(&path, "wp17-key").expect("open");
    assert_eq!(store.open_conflict_count().expect("conflicts"), 0);
    assert_eq!(store.last_applied_at().expect("last applied"), None);
    assert_eq!(store.local_only_change_count().expect("local"), 0);

    let mem = created(
        &mut store,
        new_memory(None, "status probe larkspur", &["tech"]),
    );
    store.promote(&mem.id).expect("promote");
    assert_eq!(store.local_only_change_count().expect("local"), 1);
    store.unpromote(&mem.id).expect("unpromote");
    assert_eq!(store.local_only_change_count().expect("local"), 0);

    // Re-using the id opens a conflict that counts.
    assert!(matches!(
        store
            .remember(new_memory(Some(mem.id.as_str()), "rival larkspur", &[]))
            .expect("remember"),
        WriteResult::Conflict(_)
    ));
    assert_eq!(store.open_conflict_count().expect("conflicts"), 1);

    // Applying a remote event stamps the apply log, which is the only
    // durable last-sync timestamp.
    let mut b = Store::open(&path_b, "wp17-key-b").expect("open b");
    let pending = store.outbox_pending().expect("outbox");
    assert!(!pending.is_empty());
    assert!(b.apply_remote_event(&pending[0]).expect("apply"));
    let ts = b.last_applied_at().expect("last applied").expect("stamped");
    assert!(ts > 0);
    drop(store);
    drop(b);
    cleanup(&path);
    cleanup(&path_b);
}

fn raw_cipher_conn(path: &Path, key: &str) -> rusqlite::Connection {
    let conn = rusqlite::Connection::open(path).expect("raw open");
    conn.pragma_update(None, "key", key).expect("raw key");
    conn
}

/// On-disk corruption in a JSON list column must fail loudly, never
/// silently drop facets.
#[test]
fn corrupt_facets_json_fails_read_instead_of_masking() {
    let path = tmp_path("corrupt-facets");
    let mut store = Store::open(&path, "wp1-key-corrupt").expect("open");
    let mem = created(
        &mut store,
        new_memory(None, "quixotic zephyr corrupt mnemonic", &["idea"]),
    );
    drop(store);
    raw_cipher_conn(&path, "wp1-key-corrupt")
        .execute(
            "UPDATE memories SET facets = '[[[' WHERE id = ?1",
            [&mem.id],
        )
        .expect("corrupt");
    let store = Store::open(&path, "wp1-key-corrupt").expect("reopen");
    let err = store.get(&mem.id).expect_err("corrupt facets must fail");
    assert!(matches!(err, Error::Sqlite(_)), "unexpected: {err}");
    drop(store);
    cleanup(&path);
}

/// A present-but-unparsable pull watermark must fail, never silently
/// rewind to a full re-pull.
#[test]
fn corrupt_pull_seq_fails_instead_of_rewinding() {
    let path = tmp_path("corrupt-seq");
    let store = Store::open(&path, "wp1-key-seq").expect("open");
    assert_eq!(store.pull_seq().expect("default"), 0);
    store.set_pull_seq(7).expect("set");
    drop(store);
    raw_cipher_conn(&path, "wp1-key-seq")
        .execute("UPDATE sync_meta SET v = 'seven' WHERE k = 'pull_seq'", [])
        .expect("corrupt");
    let store = Store::open(&path, "wp1-key-seq").expect("reopen");
    let err = store.pull_seq().expect_err("corrupt seq must fail");
    assert!(matches!(err, Error::Invalid(_)), "unexpected: {err}");
    drop(store);
    cleanup(&path);
}

/// A fresh database file must be owner-only from creation: no
/// world-readable window before the first write.
#[cfg(unix)]
#[test]
fn open_precreates_owner_only_db() {
    use std::os::unix::fs::PermissionsExt;
    let path = tmp_path("mode0600");
    let store = Store::open(&path, "wp1-key-mode").expect("open");
    let mode = std::fs::metadata(&path).expect("stat").permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "db file must be owner-only");
    drop(store);
    cleanup(&path);
}
