//! P3a (#136): the semantic arm embeds a bounded candidate set, not the
//! whole bank, and reports how many bodies it paid for.

use anamn_core::recommend::{self, CtxError, Embedder, SEMANTIC_CANDIDATE_CAP};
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
    remember_with(store, body, &[], &[]);
}

/// A row carrying `facets`/`tags`, so the filter tests can select it.
fn remember_with(store: &mut Store, body: &str, facets: &[&str], tags: &[&str]) {
    match store
        .remember(NewMemory {
            body: body.to_string(),
            facets: facets.iter().map(|f| f.to_string()).collect(),
            tags: tags.iter().map(|t| t.to_string()).collect(),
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
        &[],
        &[],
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
    let pack2 = recommend::context_with_semantic(
        &store,
        "bramblewick probe",
        4000,
        None,
        None,
        5,
        &[],
        &[],
        &tight,
    )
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
    let pack =
        recommend::context_with_semantic(&store, "zzzzqqqq", 4000, None, None, 10, &[], &[], &rec)
            .expect("pack");
    assert_eq!(rec.calls.borrow()[0], 11, "question + 10 newest rows");
    assert_eq!(pack.semantic_candidates, Some(10));
    assert_eq!(pack.semantic, Some("ran"));

    drop(store);
    cleanup(&path);
}

/// #260: the facet/tag filters narrow the candidate set *before* it is
/// embedded, so a filtered-out body is never paid for and never scored.
#[test]
fn semantic_arm_filters_the_candidate_set_before_embedding() {
    let path = tmp_path("filter");
    let mut store = Store::open(&path, "p6g-key").expect("open");
    for i in 0..4 {
        remember_with(
            &mut store,
            &format!("bramblewick ledger kept {i}"),
            &["ledgerkeep"],
            &["keepme"],
        );
    }
    for i in 0..6 {
        remember(&mut store, &format!("bramblewick ledger dropped {i}"));
    }

    let all = Recorder {
        calls: RefCell::new(Vec::new()),
    };
    let pack = recommend::context_with_semantic(
        &store,
        "bramblewick ledger",
        4000,
        None,
        None,
        SEMANTIC_CANDIDATE_CAP,
        &[],
        &[],
        &all,
    )
    .expect("unfiltered pack");
    assert_eq!(all.calls.borrow()[0], 11, "question + every match");
    assert_eq!(pack.semantic_candidates, Some(10));

    let tags = vec!["keepme".to_string()];
    let by_tag = Recorder {
        calls: RefCell::new(Vec::new()),
    };
    let explained = recommend::context_with_semantic_explained(
        &store,
        "bramblewick ledger",
        4000,
        None,
        None,
        SEMANTIC_CANDIDATE_CAP,
        &[],
        &tags,
        &by_tag,
        true,
    )
    .expect("tag-filtered pack");
    assert_eq!(
        by_tag.calls.borrow()[0],
        5,
        "question + the 4 tagged rows only: the filter runs before the embed"
    );
    assert_eq!(explained.pack.semantic_candidates, Some(4));
    assert_eq!(explained.pack.items.len(), 4);
    assert!(
        explained
            .pack
            .items
            .iter()
            .all(|i| i.memory.tags == tags && !i.memory.body.contains("dropped")),
        "a filtered-out row is unreachable, not merely unlabelled"
    );
    assert!(
        explained
            .explain
            .iter()
            .all(|e| e.notes.as_ref().is_some_and(|n| n.contains(&"tag-filter"))),
        "every scored row reports the filter: {:?}",
        explained.explain
    );

    let facets = vec!["ledgerkeep".to_string()];
    let by_facet = Recorder {
        calls: RefCell::new(Vec::new()),
    };
    let pack = recommend::context_with_semantic(
        &store,
        "bramblewick ledger",
        4000,
        None,
        None,
        SEMANTIC_CANDIDATE_CAP,
        &facets,
        &[],
        &by_facet,
    )
    .expect("facet-filtered pack");
    assert_eq!(by_facet.calls.borrow()[0], 5);
    assert_eq!(pack.semantic_candidates, Some(4));
    assert!(pack.items.iter().all(|i| i.memory.facets == facets));

    // A filter no row satisfies abstains without embedding anything.
    let none = Recorder {
        calls: RefCell::new(Vec::new()),
    };
    let err = recommend::context_with_semantic(
        &store,
        "bramblewick ledger",
        4000,
        None,
        None,
        SEMANTIC_CANDIDATE_CAP,
        &["nosuchfacet".to_string()],
        &[],
        &none,
    )
    .expect_err("no eligible row");
    assert!(matches!(err, CtxError::Abstain(_)), "{err:?}");
    assert!(none.calls.borrow().is_empty(), "nothing was embedded");

    // A filter can keep the live set non-empty while excluding every row the
    // query matched: the candidate set, not only the live set, has to be
    // non-empty before anything is embedded (#260).
    let unmatched = Recorder {
        calls: RefCell::new(Vec::new()),
    };
    let err = recommend::context_with_semantic(
        &store,
        "dropped",
        4000,
        None,
        None,
        SEMANTIC_CANDIDATE_CAP,
        &facets,
        &[],
        &unmatched,
    )
    .expect_err("no candidate matches");
    assert!(matches!(err, CtxError::Abstain(_)), "{err:?}");
    assert!(
        unmatched.calls.borrow().is_empty(),
        "an empty candidate set must not be embedded"
    );

    drop(store);
    cleanup(&path);
}
