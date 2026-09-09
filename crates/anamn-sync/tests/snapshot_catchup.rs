//! P5a snapshot + catch-up test: two dirs sync, snapshot, third dir
//! catches up (snapshot import + mailbox tail) and finds the same
//! project-facet memory via search.
//!
//! Temp paths are unique per process + counter; no shell-out.

use std::sync::atomic::{AtomicU64, Ordering};

use anamn_core::portable;
use anamn_core::store::{NewMemory, Store, WriteResult};

static COUNTER: AtomicU64 = AtomicU64::new(0);

const KEY: &str = "test-key-wp1a";

fn tmp_base() -> std::path::PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!("anamn-sync-catchup-{}-{}.d", std::process::id(), n))
}

fn pending_ids(store: &Store) -> std::collections::HashSet<String> {
    store
        .outbox_pending()
        .expect("pending")
        .into_iter()
        .map(|ev| ev.event_id)
        .collect()
}

fn remember(store: &mut Store, body: String) {
    match store
        .remember(NewMemory {
            body,
            facets: vec!["project=foo".to_string()],
            ..Default::default()
        })
        .expect("remember")
    {
        WriteResult::Created(_) => {}
        WriteResult::Conflict(_) => panic!("unexpected conflict"),
    }
}

#[test]
fn snapshot_plus_tail_converges_third_dir() {
    let base = tmp_base();
    std::fs::create_dir_all(&base).expect("temp dir");
    let mailbox = base.join("mailbox");
    let snap = base.join("snap.age");

    let token = format!("catchup-wisteria-{}", std::process::id());
    let body_a = format!("{token} first memory");
    let body_b = format!("{token} mailbox tail");

    // Two dirs sync: A remembers, pushes; B pulls and finds it.
    let mut a = Store::open(&base.join("a.db"), KEY).expect("open A");
    let mut b = Store::open(&base.join("b.db"), KEY).expect("open B");
    remember(&mut a, body_a.clone());
    assert_eq!(anamn_sync::push(&mut a, &mailbox).expect("push A"), 1);
    let rep = anamn_sync::pull_apply(&mut b, &mailbox).expect("pull B");
    assert_eq!((rep.seen, rep.applied, rep.skipped_over_budget), (1, 1, 0));
    assert_eq!(b.search(&token).expect("search B").len(), 1);

    // Snapshot A's live set (small: single chunk), then A advances the
    // mailbox tail with a second memory.
    let bytes = portable::export_encrypted(&a, KEY).expect("export A");
    let rep = anamn_sync::write_snapshot(&bytes, &snap).expect("write snapshot");
    assert_eq!(rep.chunks, 1);
    remember(&mut a, body_b.clone());
    assert_eq!(anamn_sync::push(&mut a, &mailbox).expect("push A tail"), 1);

    // C catches up on a NON-empty store: it already queued a genuine
    // local write. Snapshot import, ack the borrowed rows, mailbox tail.
    let mut c = Store::open(&base.join("c.db"), KEY).expect("open C");
    let local_body = format!("{token} local unsynced");
    remember(&mut c, local_body.clone());
    let before = pending_ids(&c);
    let snap_bytes = anamn_sync::read_snapshot(&snap).expect("read snapshot");
    let report = portable::import_bytes(&mut c, &snap_bytes, KEY).expect("import C");
    assert_eq!((report.imported, report.conflicts), (1, 0));
    let borrowed: Vec<String> = pending_ids(&c).difference(&before).cloned().collect();
    assert_eq!(borrowed.len(), 1, "import queues exactly the borrowed row");
    c.ack_outbox(&borrowed).expect("ack borrowed C");
    let rep = anamn_sync::pull_apply(&mut c, &mailbox).expect("pull C");
    assert_eq!(rep.seen, 2);
    assert_eq!(rep.applied, 1, "only the post-snapshot tail applies");
    assert_eq!(rep.skipped_over_budget, 0);

    // Same project facet search matches on C; only C's genuine local
    // write stays queued for upload.
    let hits = c.search(&token).expect("search C");
    assert_eq!(hits.len(), 3);
    let first = hits
        .iter()
        .find(|m| m.body == body_a)
        .expect("memory A on C");
    assert_eq!(first.facets, vec!["project=foo".to_string()]);
    assert!(hits.iter().any(|m| m.body == body_b));
    assert!(hits.iter().any(|m| m.body == local_body));
    let pending = c.outbox_pending().expect("outbox C");
    assert_eq!(pending.len(), 1, "C's own row survives catch-up");
    assert_eq!(pending[0].body, local_body);

    drop(a);
    drop(b);
    drop(c);
    let _ = std::fs::remove_dir_all(&base);
}
