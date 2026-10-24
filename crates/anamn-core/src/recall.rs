//! Automatic recall's relevance gate (#431): what a hook injects before a
//! turn, as opposed to what an agent asks `context` for.
//!
//! `context` ranks by a BM25 sum over the prompt's terms OR'd together, so
//! its score grows with the number of terms a row shares, however generic.
//! A long task prompt with a URL in it ("check https://github.com/... plan
//! ... all ... very") outscores a short topical one, and the gap check —
//! which compares the top two hits with each other — rarely fires on junk.
//! No absolute floor separates the two. A hook that injects on every turn
//! needs a precision-first gate, so this path judges each row by how much of
//! the prompt's *informative* vocabulary it covers instead:
//!
//! 1. Clean the prompt: drop URLs and fenced code, then tokens shorter than
//!    three characters, the ranking stopwords, and task filler ("check",
//!    "plan", "need", "all", ...).
//! 2. Ask the index which live rows each remaining term matches. A term no
//!    row holds says nothing about the store (a typo, a new word) and leaves
//!    the question; a term most rows hold (a project name, the owner's
//!    handle) carries no signal and leaves it too, once the store is big
//!    enough for a share to mean something. Of the rest, keep the
//!    [`MAX_TERMS`] rarest, which bounds a pasted log's vocabulary.
//! 3. Rank with the shared core on those terms, with the tie check and the
//!    neighbour fill off, then keep a row only when it matches at least
//!    [`MIN_MATCHED`] distinct kept terms *and* either covers at least
//!    [`MIN_COVERAGE`] of their IDF mass or matches [`STRONG_MATCHED`] of
//!    them. Coverage is a ratio, so piling up weak matches cannot buy a pass
//!    the way it buys a BM25 score; the count lets a long prompt, whose
//!    ratio every row dilutes, still recall a row that shares several of
//!    its informative words. Rarity alone is not topicality — "keeps" and
//!    "wrong" can be rarer in a store than the project it is about — which
//!    is why the count, not a tighter rarest-N cut, carries long prompts.
//! 4. Skip rows the caller says the session already holds, then pack the
//!    survivors first-fit under the budget. Nothing left means abstain.
//!
//! Local and offline like the rest of recommendation: one count query, one
//! FTS query per kept term, one ranked query. No LLM, no embeddings.

use std::collections::HashSet;

use crate::recommend::{self, CoreOpts, CtxError, Item, Pack, PackDetail};
use crate::store::Store;

/// The most prompt terms a recall is judged on: the rarest ones in the
/// store, so a pasted log's vocabulary stays bounded.
pub const MAX_TERMS: usize = 16;
/// The most prompt terms looked up at all, in prompt order: a word past
/// the first 64 informative ones is not seen.
pub const MAX_LOOKUPS: usize = 64;
/// Distinct kept terms a row must match. One shared word is a coincidence.
pub const MIN_MATCHED: usize = 2;
/// Share of the kept terms' IDF mass a row must cover...
pub const MIN_COVERAGE: f64 = 0.3;
/// ...unless it matches this many distinct kept terms.
pub const STRONG_MATCHED: usize = 3;
/// A term held by more than this share of live rows carries no signal...
pub const MAX_DF_SHARE: f64 = 0.2;
/// ...once the store holds at least this many rows. Below it a share is
/// noise: in a ten-row store every word is in a tenth of it.
pub const DF_MIN_ROWS: usize = 30;

/// Words a task prompt carries whatever it is about, on top of the ranking
/// stopwords: requests, hedges, quantifiers, and the generic nouns of
/// asking for work. They match every captured prompt and many notes, and
/// say nothing about which one is meant.
#[rustfmt::skip]
const FILLER: &[&str] = &[
    "actually", "after", "again", "all", "already", "also", "always", "any", "anything", "around",
    "ask", "back", "because", "before", "being", "best", "better", "but", "can", "cannot", "cant",
    "change", "changes", "check", "continue", "could", "create", "didnt", "doesnt", "doing",
    "done", "dont", "each", "even", "every", "everything", "everywhere", "feel", "first", "fix",
    "from", "gets", "getting", "give", "going", "good", "got", "had", "has", "have", "hello",
    "help", "here", "instead", "into", "isnt", "its", "just", "keep", "keeps", "kept", "know",
    "last", "let", "lets", "like", "list", "look", "looking", "looks", "make", "many", "maybe",
    "more", "most", "much", "need", "needs", "never", "new", "next", "not", "now", "okay", "one",
    "only", "open", "other", "our", "out", "over", "picked", "plan", "please", "really", "right",
    "run", "same", "see", "seem", "seems", "should", "since", "some", "something", "sorry",
    "still", "summarize", "sure", "take", "than", "thank", "thanks", "that", "their", "them",
    "then", "there", "these", "they", "thing", "things", "think", "this", "those", "time", "times",
    "too", "try", "until", "use", "used", "using", "very", "want", "wants", "way", "well", "went",
    "while", "will", "work", "worked", "working", "works", "would", "wrong", "yeah", "yes", "yet",
];

/// The prompt's searchable terms after cleaning (step 1), lowercased,
/// deduplicated, in first-seen order: at most [`MAX_LOOKUPS`] of them, so a
/// pasted log costs one pass over its text and a bounded number of lookups.
pub fn prompt_terms(prompt: &str) -> Vec<String> {
    let mut text = String::with_capacity(prompt.len());
    // Fenced code is the turn's material, not its topic.
    for (i, part) in prompt.split("```").enumerate() {
        if i % 2 == 0 {
            text.push_str(part);
            text.push(' ');
        }
    }
    let mut terms: Vec<String> = Vec::new();
    for word in text.split_whitespace() {
        let lower = word.to_lowercase();
        // A URL's scheme, host and path are where the topic was found, not
        // the topic: `https github com <owner>` match every saved link.
        if lower.contains("://") || lower.starts_with("www.") {
            continue;
        }
        for raw in lower.split(|c: char| !c.is_alphanumeric()) {
            if raw.chars().count() < 3
                || recommend::is_stopword(raw)
                || FILLER.binary_search(&raw).is_ok()
                || terms.iter().any(|t| t == raw)
            {
                continue;
            }
            terms.push(raw.to_string());
            if terms.len() == MAX_LOOKUPS {
                return terms;
            }
        }
    }
    terms
}

/// Inverse document frequency in the BM25 form, always positive.
fn idf(rows: usize, df: usize) -> f64 {
    let (n, df) = (rows as f64, df as f64);
    (1.0 + (n - df + 0.5) / (df + 0.5)).ln()
}

/// Pack what automatic recall may inject for `prompt` (see the module
/// docs), skipping the ids in `skip` — what the session already holds.
/// Bodies are packed in full. Abstains when no row passes the gate.
pub fn recall(
    store: &Store,
    prompt: &str,
    budget: usize,
    prefer_harness: Option<&str>,
    skip: &HashSet<String>,
) -> Result<Pack, CtxError> {
    let terms = prompt_terms(prompt);
    if terms.len() < MIN_MATCHED {
        return Err(CtxError::Abstain("too few informative terms".to_string()));
    }
    let (rows, postings) = store.term_postings(&terms)?;
    let mut kept: Vec<(String, HashSet<String>, f64)> = terms
        .into_iter()
        .zip(postings)
        .filter(|(_, ids)| {
            !ids.is_empty()
                && (rows < DF_MIN_ROWS || (ids.len() as f64) <= MAX_DF_SHARE * rows as f64)
        })
        .map(|(term, ids)| {
            let weight = idf(rows, ids.len());
            (term, ids, weight)
        })
        .collect();
    // Rarest first; ties keep prompt order (the sort is stable).
    kept.sort_by(|a, b| b.2.total_cmp(&a.2));
    kept.truncate(MAX_TERMS);
    if kept.len() < MIN_MATCHED {
        return Err(CtxError::Abstain("too few informative terms".to_string()));
    }
    let mass: f64 = kept.iter().map(|(_, _, w)| w).sum();
    let question = kept
        .iter()
        .map(|(t, _, _)| t.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    // Rank the whole candidate list, then gate and pack here: a row the
    // gate drops must not have spent budget a passing row could use. The
    // neighbour fill is off because the gate would drop what it adds (a
    // neighbour the prompt matched is a candidate already), so it is only
    // work; the tie check is off because the gate replaces it.
    let ranked = recommend::pack_core(
        store,
        &question,
        usize::MAX,
        None,
        prefer_harness,
        &[],
        &[],
        false,
        None,
        PackDetail::Full,
        CoreOpts {
            gap_check: false,
            neighbors: false,
        },
    )?
    .pack;
    let mut items: Vec<Item> = Vec::new();
    let mut used_chars = 0usize;
    for item in ranked.items {
        if skip.contains(&item.memory.id) {
            continue;
        }
        let matched: Vec<f64> = kept
            .iter()
            .filter(|(_, ids, _)| ids.contains(&item.memory.id))
            .map(|(_, _, w)| *w)
            .collect();
        let covers = matched.iter().sum::<f64>() >= MIN_COVERAGE * mass;
        if matched.len() < MIN_MATCHED || !(covers || matched.len() >= STRONG_MATCHED) {
            continue;
        }
        let chars = item.memory.body.chars().count();
        if used_chars + chars > budget {
            continue;
        }
        used_chars += chars;
        items.push(item);
    }
    if items.is_empty() {
        return Err(CtxError::Abstain("no row covers the prompt".to_string()));
    }
    Ok(Pack {
        items,
        budget,
        used_chars,
        semantic: None,
        semantic_candidates: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filler_is_sorted_for_binary_search() {
        let mut sorted = FILLER.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted, FILLER);
    }

    #[test]
    fn prompt_terms_drop_urls_filler_and_code() {
        let terms = prompt_terms(
            "check https://github.com/TowardInfinity/anamn/issues/431 and plan the \
             sqlcipher rekey ```let x = github_token;``` www.example.com very soon",
        );
        assert_eq!(terms, vec!["sqlcipher", "rekey", "soon"]);
    }

    #[test]
    fn prompt_terms_keep_numbers_and_dedupe() {
        assert_eq!(
            prompt_terms("Issue 431: recall gate, recall GATE"),
            vec!["issue", "431", "recall", "gate"]
        );
    }
}
