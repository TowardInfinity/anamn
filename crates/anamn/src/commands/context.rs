//! `anamn context` (P5a slice 14): pack memories for a question. Body moved
//! verbatim from `main.rs` (#103).

use anamn_core::recommend::{self, CtxError};
use anamn_core::store::{Error, Store, now_secs};

use crate::{
    ABSTAIN_CODE, Failure, caller_harness, explain_line, print_json, print_json_explained, semantic,
};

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
    pub record: bool,
    pub explain: bool,
}

/// `context` output: the pack, plus the serve-log count when `--record`
/// asked for it. Flattened, so a plain `context` is byte-identical.
#[derive(serde::Serialize)]
struct ContextReport<'a> {
    #[serde(flatten)]
    pack: &'a recommend::Pack,
    #[serde(skip_serializing_if = "Option::is_none")]
    recorded: Option<usize>,
}

/// Pack the best-fitting memories within the character budget.
pub fn run(store: &mut Store, opts: ContextOptions, json: bool) -> Result<(), Failure> {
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
        record,
        explain,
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
    // `--explain` rides the same scoring path (#258): the breakdown is
    // captured, never recomputed, so the two cannot drift. Without the flag
    // nothing extra is built.
    let packed = if let Some(name) = entity.as_deref() {
        recommend::context_entity_explained(store, name, budget, explain)
    } else if let Some(url) = semantic.as_deref() {
        // Same transport rule as every LLM call (#265): a cleartext base
        // other than an exact loopback host would put the question and the
        // candidate bodies on the wire in the clear, and this arm is billed
        // per query. Refused here, *before* the arm runs: an error raised
        // inside the embedder is mapped by core to `semantic: "fallback"`
        // plus a normal BM25 pack, so the refusal would be invisible and
        // the command would still exit 0. The `?` drops the accepted
        // `TransportClass`: the semantic refusal is not class-carrying —
        // there is no `--dry-run` preview here, unlike the LLM path (#264).
        crate::extract::guard_base_url("semantic", url).map_err(|f| Failure::new(f.error))?;
        // Opt-in HTTP embeddings arm; core stays network-free.
        let embedder = semantic::HttpEmbedder {
            url: url.to_string(),
            model: semantic_model.clone(),
            api_key: std::env::var("ANAMN_SEMANTIC_API_KEY")
                .ok()
                .filter(|k| !k.is_empty()),
        };
        recommend::context_with_semantic_explained(
            store,
            &question.join(" "),
            budget,
            as_of,
            prefer.as_deref(),
            semantic_candidates,
            // The filters narrow the candidate set *before* it is embedded:
            // a row without the facet/tag is never a candidate of this arm
            // and never sent to the embedder (#260). The BM25 fallback
            // inside re-enters the lexical path, whose neighbour expansion
            // is deliberately unfiltered.
            &facet,
            &tag,
            &embedder,
            explain,
        )
    } else {
        // Facet/tag filters narrow the eligible rows; with none
        // set this is exactly `context_with` (P6g, #205).
        recommend::context_with_filter_explained(
            store,
            &question.join(" "),
            budget,
            as_of,
            prefer.as_deref(),
            &facet,
            &tag,
            explain,
        )
    };
    match packed {
        Ok(recommend::ExplainedContext {
            pack,
            explain: detail,
        }) => {
            // Opt-in local serve log (#201 item 2): remember which bodies
            // this pack handed out, so a later `import --skip-served` can
            // refuse to re-ingest them. Never synced.
            let recorded = if record {
                let bodies: Vec<(String, String)> = pack
                    .items
                    .iter()
                    .map(|i| (i.memory.id.clone(), i.memory.body.clone()))
                    .collect();
                Some(
                    store
                        .record_served(&bodies, now_secs())
                        .map_err(Failure::new)?,
                )
            } else {
                None
            };
            let report = ContextReport {
                pack: &pack,
                recorded,
            };
            if json {
                // The `explain` array sits beside `data`, parallel to its
                // items (`--explain` only, issue #258).
                if explain {
                    print_json_explained(&report, &detail);
                } else {
                    print_json(true, &report);
                }
                return Ok(());
            }
            if pack.items.is_empty() {
                println!("no memories fit within {budget} chars");
                return Ok(());
            }
            let mut out: Vec<String> = Vec::new();
            for (i, item) in pack.items.iter().enumerate() {
                out.push(item.memory.body.clone());
                if let Some(entry) = detail.get(i) {
                    out.push(explain_line(entry));
                }
            }
            let note = match pack.semantic {
                Some(s) => format!(" ({s})"),
                None => String::new(),
            };
            out.push(format!(
                "---\n{}/{} chars{note}",
                pack.used_chars, pack.budget
            ));
            if let Some(n) = recorded {
                out.push(format!(
                    "recorded {n} served bod{}",
                    if n == 1 { "y" } else { "ies" }
                ));
            }
            println!("{}", out.join("\n"));
        }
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
