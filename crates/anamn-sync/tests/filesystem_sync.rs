//! WP5 filesystem sync converge test: two temp Stores, one mailbox.
//!
//! Device A remembers with facet `project=foo`; after push + pull, device
//! B finds it via search. Replicas never re-upload (B's outbox stays
//! empty). Temp paths are unique per process + counter; no shell-out.

use std::sync::atomic::{AtomicU64, Ordering};

use anamn_core::store::{NewMemory, Store};

static COUNTER: AtomicU64 = AtomicU64::new(0);

const KEY: &str = "test-key-wp1a";

fn tmp_base() -> std::path::PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!("anamn-sync-{}-{}.d", std::process::id(), n))
}

#[test]
fn same_project_converges_from_a_to_b() {
    let base = tmp_base();
    std::fs::create_dir_all(&base).expect("temp dir");
    let mailbox = base.join("mailbox");
    let db_a = base.join("a.db");
    let db_b = base.join("b.db");

    let mut a = Store::open(&db_a, KEY).expect("open A");
    let mut b = Store::open(&db_b, KEY).expect("open B");
    assert_ne!(a.device_id().unwrap(), b.device_id().unwrap());

    let body = format!(
        "sync converge wisteria-{}-{}",
        std::process::id(),
        base.display()
    );
    let created = a
        .remember(NewMemory {
            body: body.clone(),
            facets: vec!["project=foo".to_string()],
            ..Default::default()
        })
        .expect("remember on A");
    assert!(matches!(
        created,
        anamn_core::store::WriteResult::Created(_)
    ));

    // A pushes its origin events; B pulls and applies them.
    let pushed = anamn_sync::push(&mut a, &mailbox).expect("push A");
    assert_eq!(pushed, 1);
    let (pulled, applied) = anamn_sync::pull_apply(&mut b, &mailbox).expect("pull B");
    assert_eq!((pulled, applied), (1, 1));

    // B finds the memory via search, facet intact, origin preserved.
    let hits = b.search("wisteria").expect("search B");
    assert_eq!(hits.len(), 1, "B must find A's memory, got {hits:?}");
    assert_eq!(hits[0].body, body);
    assert_eq!(hits[0].facets, vec!["project=foo".to_string()]);
    assert_eq!(hits[0].origin, a.device_id().unwrap());

    // Replica never re-uploads: B's outbox stays empty, pushing writes nothing.
    assert!(b.outbox_pending().expect("outbox B").is_empty());
    assert_eq!(anamn_sync::push(&mut b, &mailbox).expect("push B"), 0);

    // Re-pull is idempotent: nothing new applied.
    let (pulled, applied) = anamn_sync::pull_apply(&mut b, &mailbox).expect("re-pull B");
    assert_eq!(pulled, 1, "mailbox still holds A's single event file");
    assert_eq!(applied, 0);

    drop(a);
    drop(b);
    let _ = std::fs::remove_dir_all(&base);
}

/// A hostile mailbox (symlinked file + over-budget file) must not
/// redirect the puller or OOM it: both are skipped, the real event
/// still applies.
#[cfg(unix)]
#[test]
fn pull_skips_symlinks_and_over_budget_files() {
    let base = tmp_base();
    std::fs::create_dir_all(&base).expect("temp dir");
    let mailbox = base.join("mailbox");
    let mut a = Store::open(&base.join("a.db"), KEY).expect("open A");
    let mut b = Store::open(&base.join("b.db"), KEY).expect("open B");
    a.remember(NewMemory {
        body: format!("linkskip wisteria-{}", std::process::id()),
        ..Default::default()
    })
    .expect("remember");
    assert_eq!(anamn_sync::push(&mut a, &mailbox).expect("push"), 1);
    // Symlink pointing outside the mailbox: must be skipped, not read.
    let outside = base.join("outside.json");
    std::fs::write(&outside, r#"{"trap": true}"#).expect("outside");
    std::os::unix::fs::symlink(&outside, mailbox.join("evil.json")).expect("link");
    // Over-budget file: a still-valid event padded past the per-file
    // cap is skipped (bodies are unbounded, the cap only stops abuse).
    let event_file = std::fs::read_dir(&mailbox)
        .expect("readdir")
        .map(|e| e.expect("entry").path())
        .find(|p| p.extension().and_then(|e| e.to_str()) == Some("json"))
        .expect("pushed event file");
    let mut padded = std::fs::read(&event_file).expect("read event");
    padded.extend(vec![b' '; 17 * 1024 * 1024]);
    std::fs::write(mailbox.join("padded.json"), &padded).expect("padded");
    let (pulled, applied) = anamn_sync::pull_apply(&mut b, &mailbox).expect("pull");
    assert_eq!((pulled, applied), (1, 1), "only the real event counts");
    drop(a);
    drop(b);
    let _ = std::fs::remove_dir_all(&base);
}
