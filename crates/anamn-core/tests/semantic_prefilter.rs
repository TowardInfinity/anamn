//! P3a (#136): the semantic arm embeds a bounded candidate set, not the
//! whole bank, and reports how many bodies it paid for.

use anamn_core::recommend::{self, Embedder, SEMANTIC_CANDIDATE_CAP};
use anamn_core::store::{NewMemory, Store, WriteResult};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn tmp_path(tag: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!(
        "anamn-semfilter-{}-{}-{}.db",
        std::process::id(),
        n,
        tag
    ))
}

fn cleanup(path: &Path) {
    let _ = std::fs::remove_file(path);
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut os = path.as_os_str().to_owned();
        os.push(suffix);
        let _ = std::fs::remove_file(PathBuf::from(os));
    }
}

fn remember(store: &mut Store, body: &str) {
    match store
        .remember(NewMemory {
            body: body.to_string(),
            ..Default::default()
        })
        .expect("remember")
    {
        WriteResult::Created(_) => {}
        WriteResult::Conflict(_) => panic!("unexpected conflict"),
    }
}

/// Records how many texts each embed call was asked for.
struct Recorder {
    calls: RefCell<Vec<usize>>,
}

impl Embedder for Recorder {
    fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, String> {
        self.calls.borrow_mut().push(texts.len());
        Ok(texts.iter().map(|_| vec![1.0f32, 0.0]).collect())
    }
}

#[test]
fn semantic_arm_embeds_at_most_the_candidate_cap() {
    let path = tmp_path("cap");
    let mut store = Store::open(&path, "p3a-key").expect("open");
    // Half the bank matches the query lexically; the rest does not.
    for i in 0..260 {
        if i % 2 == 0 {
            remember(&mut store, &format!("bramblewick probe row {i}"));
        } else {
            remember(&mut store, &format!("unrelated filler row {i}"));
        }
    }

    let rec = Recorder {
        calls: RefCell::new(Vec::new()),
    };
    let pack = recommend::context_with_semantic(
        &store,
        "bramblewick probe",
        4000,
        None,
        None,
        SEMANTIC_CANDIDATE_CAP,
        &rec,
    )
    .expect("pack");
    let calls = rec.calls.borrow();
    assert_eq!(calls.len(), 1, "one embedding round trip");
    assert_eq!(pack.semantic, Some("ran"));
    assert!(
        calls[0] <= SEMANTIC_CANDIDATE_CAP + 1,
        "the question plus at most the cap: {}",
        calls[0]
    );
    assert!(calls[0] > 1, "something was embedded: {}", calls[0]);
    assert_eq!(
        pack.semantic_candidates,
        Some(calls[0] - 1),
        "the envelope reports the bodies it paid for"
    );
    assert!(
        calls[0] - 1 < 260,
        "the whole bank was not embedded: {}",
        calls[0]
    );

    // A tighter cap embeds exactly that many candidates.
    let tight = Recorder {
        calls: RefCell::new(Vec::new()),
    };
    let pack2 =
        recommend::context_with_semantic(&store, "bramblewick probe", 4000, None, None, 5, &tight)
            .expect("pack2");
    assert_eq!(tight.calls.borrow()[0], 6, "question + 5 candidates");
    assert_eq!(pack2.semantic_candidates, Some(5));

    drop(store);
    cleanup(&path);
}

#[test]
fn semantic_arm_falls_back_to_the_newest_rows_without_a_lexical_match() {
    let path = tmp_path("recency");
    let mut store = Store::open(&path, "p3a-key-2").expect("open");
    for i in 0..40 {
        remember(&mut store, &format!("lexically unrelated memory {i}"));
    }
    let rec = Recorder {
        calls: RefCell::new(Vec::new()),
    };
    // A pure paraphrase: no FTS term overlap at all.
    let pack = recommend::context_with_semantic(&store, "zzzzqqqq", 4000, None, None, 10, &rec)
        .expect("pack");
    assert_eq!(rec.calls.borrow()[0], 11, "question + 10 newest rows");
    assert_eq!(pack.semantic_candidates, Some(10));
    assert_eq!(pack.semantic, Some("ran"));

    drop(store);
    cleanup(&path);
}
