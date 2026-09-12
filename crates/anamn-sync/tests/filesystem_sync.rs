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
    let rep = anamn_sync::pull_apply(&mut b, &mailbox).expect("pull B");
    assert_eq!((rep.seen, rep.applied, rep.skipped_over_budget), (1, 1, 0));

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
    let rep = anamn_sync::pull_apply(&mut b, &mailbox).expect("re-pull B");
    assert_eq!(rep.seen, 1, "mailbox still holds A's single event file");
    assert_eq!(rep.applied, 0);
    assert_eq!(rep.skipped_over_budget, 0);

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
    let rep = anamn_sync::pull_apply(&mut b, &mailbox).expect("pull");
    assert_eq!(
        (rep.seen, rep.applied),
        (1, 1),
        "only the real event counts"
    );
    assert_eq!(
        rep.skipped_over_budget, 1,
        "padded event is counted, not silent"
    );
    drop(a);
    drop(b);
    let _ = std::fs::remove_dir_all(&base);
}

/// An event over the mailbox per-file cap must fail LOUDLY at push
/// (staying queued), never write-and-ack into a silent pull skip.
#[test]
fn push_refuses_over_budget_event_loudly() {
    let base = tmp_base();
    std::fs::create_dir_all(&base).expect("temp dir");
    let mailbox = base.join("mailbox");
    let mut a = Store::open(&base.join("a.db"), KEY).expect("open A");
    a.remember(NewMemory {
        body: "x".repeat(17 * 1024 * 1024),
        ..Default::default()
    })
    .expect("huge remember");
    let err = anamn_sync::push(&mut a, &mailbox).expect_err("oversize must fail");
    assert!(
        matches!(err, anamn_core::store::Error::Invalid(_)),
        "unexpected: {err}"
    );
    assert_eq!(
        a.outbox_pending().expect("outbox").len(),
        1,
        "oversize event stays queued for the owner to shrink"
    );
    drop(a);
    let _ = std::fs::remove_dir_all(&base);
}

/// C1 sync-half: link/unlink edge events converge across a mailbox.
/// A links two memories; after push + pull B holds the edge. A unlinks;
/// after push + pull the edge is gone on B. Neither side re-uploads.
#[test]
fn link_edges_converge_then_unlink() {
    use anamn_core::store::LinkRelation;

    let base = tmp_base();
    std::fs::create_dir_all(&base).expect("temp dir");
    let mailbox = base.join("mailbox");
    let mut a = Store::open(&base.join("a.db"), KEY).expect("open A");
    let mut b = Store::open(&base.join("b.db"), KEY).expect("open B");

    let x = match a
        .remember(NewMemory {
            body: format!("xray edge-{}", base.display()),
            ..Default::default()
        })
        .expect("remember x")
    {
        anamn_core::store::WriteResult::Created(m) => m.id,
        anamn_core::store::WriteResult::Conflict(_) => panic!("conflict"),
    };
    let y = match a
        .remember(NewMemory {
            body: format!("yankee edge-{}", base.display()),
            ..Default::default()
        })
        .expect("remember y")
    {
        anamn_core::store::WriteResult::Created(m) => m.id,
        anamn_core::store::WriteResult::Conflict(_) => panic!("conflict"),
    };
    std::thread::sleep(std::time::Duration::from_millis(5));
    a.link(&x, &y, LinkRelation::Follows).expect("link on A");
    // Two creates + one link event.
    assert_eq!(anamn_sync::push(&mut a, &mailbox).expect("push A"), 3);
    let rep = anamn_sync::pull_apply(&mut b, &mailbox).expect("pull B");
    assert_eq!(rep.applied, 3, "creates plus edge apply");
    assert_eq!(b.neighbors(&x).expect("edge on B").len(), 1);

    // Replicas never re-upload edges either.
    assert!(b.outbox_pending().expect("outbox B").is_empty());
    assert_eq!(anamn_sync::push(&mut b, &mailbox).expect("push B"), 0);

    // Unlink converges the same way.
    a.unlink(&x, &y, None).expect("unlink on A");
    assert_eq!(anamn_sync::push(&mut a, &mailbox).expect("push A2"), 1);
    let rep = anamn_sync::pull_apply(&mut b, &mailbox).expect("pull B2");
    assert_eq!(rep.applied, 1, "unlink applies");
    assert!(b.neighbors(&x).expect("edge gone on B").is_empty());

    drop(a);
    drop(b);
    let _ = std::fs::remove_dir_all(&base);
}
