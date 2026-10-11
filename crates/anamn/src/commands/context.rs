//! `anamn context` (P5a slice 14): pack memories for a question. Body moved
//! verbatim from `main.rs` (#103).

use anamn_core::recommend::{self, CtxError};
use anamn_core::store::{Error, Store};

use crate::{caller_harness, emit, semantic, Failure, ABSTAIN_CODE};

/// The `context` flags.
pub struct ContextOptions {
    pub budget: usize,
    pub question: Vec<String>,
    pub as_of: Option<i64>,
    pub prefer_harness: Option<String>,
    pub entity: Option<String>,
    pub semantic: Option<String>,
    pub semantic_model: Option<String>,
    pub semantic_candidates: usize,
    pub facet: Vec<String>,
    pub tag: Vec<String>,
}

/// Pack the best-fitting memories within the character budget.
pub fn run(store: &Store, opts: ContextOptions, json: bool) -> Result<(), Failure> {
    let ContextOptions {
        budget,
        question,
        as_of,
        prefer_harness,
        entity,
        semantic,
        semantic_model,
        semantic_candidates,
        facet,
        tag,
    } = opts;

    if budget == 0 {
        return Err(Failure {
            code: "invalid".to_string(),
            message: "invalid: budget must be > 0".to_string(),
        });
    }
    // `--entity` packs a curated, deterministic set; the ranking
    // flags cannot apply to it. Refusing beats accepting them and
    // quietly ignoring them (P4d, #160). Checked before the harness
    // fallback consumes the flag.
    if entity.is_some() {
        let mut unsupported: Vec<&str> = Vec::new();
        if as_of.is_some() {
            unsupported.push("--as-of");
        }
        if prefer_harness.is_some() {
            unsupported.push("--prefer-harness");
        }
        if semantic.is_some() {
            unsupported.push("--semantic");
        }
        if !unsupported.is_empty() {
            return Err(Failure::new(Error::Invalid(format!(
                "context --entity packs a curated set: {} cannot be combined with it",
                unsupported.join(", ")
            ))));
        }
    }
    let prefer = caller_harness(prefer_harness);
    let packed = if let Some(name) = entity.as_deref() {
        recommend::context_entity(store, name, budget)
    } else if let Some(url) = semantic.as_deref() {
        // Opt-in HTTP embeddings arm; core stays network-free.
        let embedder = semantic::HttpEmbedder {
            url: url.to_string(),
            model: semantic_model.clone(),
            api_key: std::env::var("ANAMN_SEMANTIC_API_KEY")
                .ok()
                .filter(|k| !k.is_empty()),
        };
        recommend::context_with_semantic(
            store,
            &question.join(" "),
            budget,
            as_of,
            prefer.as_deref(),
            semantic_candidates,
            &embedder,
        )
    } else {
        // Facet/tag filters narrow the eligible rows; with none
        // set this is exactly `context_with` (P6g, #205).
        recommend::context_with_filter(
            store,
            &question.join(" "),
            budget,
            as_of,
            prefer.as_deref(),
            &facet,
            &tag,
        )
    };
    match packed {
        Ok(pack) => emit(json, &pack, |p| {
            if p.items.is_empty() {
                return format!("no memories fit within {budget} chars");
            }
            let mut out: Vec<String> = p.items.iter().map(|i| i.memory.body.clone()).collect();
            let note = match p.semantic {
                Some(s) => format!(" ({s})"),
                None => String::new(),
            };
            out.push(format!("---\n{}/{} chars{note}", p.used_chars, p.budget));
            out.join("\n")
        }),
        Err(CtxError::Abstain(reason)) => {
            // Bare reason: the human line already prints
            // `anamn: error [abstained]: ...`, so prefixing the
            // message again would double it (issue #83).
            return Err(Failure {
                code: ABSTAIN_CODE.to_string(),
                message: reason,
            });
        }
        Err(CtxError::Store(e)) => return Err(Failure::new(e)),
    }
    Ok(())
}
