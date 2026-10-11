//! WP2 recommendation: offline context packing, no LLM, no embeddings.
//!
//! Pipeline (all local, one FTS query):
//!
//! 1. Extract searchable terms from the question (lowercased, stopwords and
//!    short tokens dropped) and query FTS5 with `OR` semantics, fetching the
//!    `bm25` rank per hit.
//! 2. Score each hit: `2.0 * (-bm25) + 1.0 * recency + facet boost`, where
//!    recency is exponential decay with a 30-day half-life on `updated_at`.
//! 3. Abstain with an empty pack when nothing matches, when the question has
//!    no searchable terms, or when the top two hits tie on relevance
//!    (relative BM25 gap under 5%): recency and facet boosts order clear
//!    winners but never rescue a tied field.
//! 4. Pack winners in score order with first-fit under `budget` characters of
//!    body text. The budget is never exceeded.

use crate::store::{self, Memory, Store};

/// FTS5 `bm25()` weight (more negative rank = more relevant).
const W_BM25: f64 = 2.0;
/// Recency (30-day half-life) weight.
const W_RECENCY: f64 = 1.0;
/// Half-life for recency decay, in seconds.
const HALF_LIFE_SECS: f64 = 30.0 * 86_400.0;
/// Minimum relative relevance gap `(r1 - r2) / r1` between the top two hits;
/// below it the signal is too weak and we abstain.
const MIN_REL_GAP: f64 = 0.05;
/// Trust penalty: quarantined tiers lose a flat amount. Calibrated so a
/// penalty never hides (BM25 gaps dominate within a tier) but always
/// demotes across tiers: imported below any same-relevance local hit,
/// foreign below imported.
const PENALTY_IMPORTED: f64 = 1.0;
const PENALTY_FOREIGN: f64 = 2.0;
/// Link boost: memories wired to any live edge rank modestly higher.
/// Deliberately smaller than any facet boost so links nudge packing
/// order without overriding trust or relevance.
/// Rows carrying an entity the query names (an `entity:NAME` tag, or an
/// explicit alias) get this boost, so an entity query outranks equal-BM25
/// rows without it. Smaller than `PENALTY_IMPORTED`: a boost must never
/// lift a quarantined row above an equivalent local one (P3b, #171).
const ENTITY_BOOST: f64 = 0.3;

/// Local feedback (P3c, #170) nudges the pack by at most
/// `FEEDBACK_WEIGHT * FEEDBACK_MAX` = 0.45, well under the quarantined
/// tier penalties: feedback is a boost, trust stays the gate.
const FEEDBACK_WEIGHT: f64 = 0.15;

/// A row whose validity window has not started yet, or has expired, is
/// down-ranked in packing — never hidden: the window says the fact
/// stopped being true, not that it never happened (P3d, #199).
const VALIDITY_PENALTY: f64 = 0.5;

/// Penalty for a row outside its validity window at `now`.
fn validity_penalty(memory: &Memory, now: i64) -> f64 {
    let expired = memory.valid_to.is_some_and(|t| t < now);
    let not_yet = memory.valid_from.is_some_and(|f| f > now);
    if expired || not_yet {
        VALIDITY_PENALTY
    } else {
        0.0
    }
}

const LINK_BOOST: f64 = 0.05;
/// Same-harness precedence boost: when the caller names its harness,
/// its own agent's rows rank first within a trust tier. Smaller than
/// the link boost so chains still beat authorship.
const HARNESS_BOOST: f64 = 0.02;
/// Semantic-arm weight added to `W_BM25 * relevance` when an embedder is
/// supplied. Cosine similarity is in `[-1, 1]`, so this dominates the tiny
/// BM25 magnitudes for a paraphrase that shares no content words, while
/// BM25 still leads on an exact term hit.
const W_SEMANTIC: f64 = 4.0;

/// Tokens too common to carry signal for MATCH queries.
const STOPWORDS: &[&str] = &[
    "what", "when", "where", "which", "who", "whom", "whose", "how", "why", "is", "are", "was",
    "were", "be", "been", "do", "does", "did", "the", "a", "an", "of", "to", "for", "in", "on",
    "and", "or", "me", "my", "you", "your", "it", "tell", "about", "show", "find", "get", "with",
];

/// One packed memory with its final score.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Item {
    #[serde(flatten)]
    pub memory: Memory,
    pub score: f64,
    /// `stable` for durable facts, `recent` for captured episodes (a row
    /// facetted `experience`), so a caller — or a model reading the pack —
    /// can tell a fact from a turn transcript (P3f, #124).
    pub section: &'static str,
}

/// Section label for a packed row (P3f, #124).
pub fn section_of(memory: &Memory) -> &'static str {
    if memory.facets.iter().any(|f| f == "experience") {
        "recent"
    } else {
        "stable"
    }
}

/// Packed context: winners in score order, within budget.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Pack {
    pub items: Vec<Item>,
    /// Character budget for packed bodies.
    pub budget: usize,
    /// Characters of body text actually packed. Always `<= budget`.
    pub used_chars: usize,
    /// `Some("ran"|"fallback")` only when the optional semantic arm was
    /// requested. Absent (byte-identical output) for plain `context`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub semantic: Option<&'static str>,
    /// Bodies actually sent to the embedder by the semantic arm. The arm
    /// is per-query billed, so the caller gets to see the cost (P3a #136).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub semantic_candidates: Option<usize>,
}

/// Upper bound on bodies embedded in one `context --semantic` call. Without
/// it the arm is O(whole bank) per query: one HTTP round trip per live row
/// plus the user's token bill (P3a, #136). Callers can raise it.
pub const SEMANTIC_CANDIDATE_CAP: usize = 200;

/// Failure modes: abstention (empty pack, caller reports code `abstain`)
/// or a storage error.
#[derive(Debug)]
pub enum CtxError {
    Abstain(String),
    Store(store::Error),
}

impl std::fmt::Display for CtxError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CtxError::Abstain(reason) => write!(f, "abstain: {reason}"),
            CtxError::Store(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for CtxError {}

impl From<store::Error> for CtxError {
    fn from(e: store::Error) -> Self {
        CtxError::Store(e)
    }
}
/// Build context for `question` within `budget` body characters.
///
/// Entity names the question mentions: known entity names (case
/// insensitive) or an explicit `entity:NAME` token. Offline, no model.
fn query_entities(store: &Store, question: &str) -> Vec<String> {
    let known = store.entity_names().unwrap_or_default();
    let mut out: Vec<String> = Vec::new();
    for raw in question.split_whitespace() {
        let token =
            raw.trim_matches(|c: char| !c.is_alphanumeric() && c != ':' && c != '_' && c != '-');
        if token.is_empty() {
            continue;
        }
        let lower = token.to_ascii_lowercase();
        let name = match lower.strip_prefix("entity:") {
            Some(name) if !name.is_empty() => name.to_string(),
            Some(_) => continue,
            None => match known.iter().find(|(n, _)| n.eq_ignore_ascii_case(&lower)) {
                Some((n, _)) => n.clone(),
                None => continue,
            },
        };
        if !out.iter().any(|x| x.eq_ignore_ascii_case(&name)) {
            out.push(name);
        }
    }
    out
}

/// Ids aliased to any of `names` (one query per name, not per row).
fn aliased_ids(store: &Store, names: &[String]) -> std::collections::BTreeSet<String> {
    let mut ids = std::collections::BTreeSet::new();
    for name in names {
        if let Ok(found) = store.alias_ids(name) {
            ids.extend(found);
        }
    }
    ids
}

/// Entity coverage for one row: an `entity:NAME` tag or an explicit alias.
fn entity_boost(
    memory: &Memory,
    names: &[String],
    aliased: &std::collections::BTreeSet<String>,
) -> f64 {
    if names.is_empty() {
        return 0.0;
    }
    let tagged = names.iter().any(|name| {
        let tag = format!("entity:{name}");
        memory.tags.iter().any(|t| t.eq_ignore_ascii_case(&tag))
    });
    if tagged || aliased.contains(&memory.id) {
        ENTITY_BOOST
    } else {
        0.0
    }
}

/// One FTS query, no extra DB opens, no network.
pub fn context(store: &Store, question: &str, budget: usize) -> Result<Pack, CtxError> {
    context_with(store, question, budget, None, None)
}

/// Like [`context`], over the live set as of `as_of` (unix seconds)
/// when given, boosting rows from `prefer_harness` within their trust
/// tier when given. `None`/`None` is exactly [`context`].
pub fn context_with(
    store: &Store,
    question: &str,
    budget: usize,
    as_of: Option<i64>,
    prefer_harness: Option<&str>,
) -> Result<Pack, CtxError> {
    context_with_filter(store, question, budget, as_of, prefer_harness, &[], &[])
}

/// Like [`context_with`], but only rows carrying every listed facet and tag
/// are eligible (P6g, #205). Empty lists are exactly [`context_with`].
/// Neighbor expansion is deliberately not filtered: it adds surrounding
/// context to already-eligible winners, not new candidates.
pub fn context_with_filter(
    store: &Store,
    question: &str,
    budget: usize,
    as_of: Option<i64>,
    prefer_harness: Option<&str>,
    require_facets: &[String],
    require_tags: &[String],
) -> Result<Pack, CtxError> {
    let Some(match_query) = match_query(question) else {
        return Err(CtxError::Abstain("no searchable terms".to_string()));
    };
    let ranked = match as_of {
        Some(ts) => store.search_ranked_as_of(&match_query, ts, prefer_harness)?,
        None => store.search_ranked_preferring(&match_query, prefer_harness)?,
    };
    // An as-of pack judges validity and candidacy at the queried instant,
    // not at wall-clock now.
    let now = as_of.unwrap_or_else(store::now_secs);
    let linked = linked_ids(store);
    let want = prefer_harness.filter(|h| !h.trim().is_empty());
    let mentioned = query_entities(store, question);
    let aliased = aliased_ids(store, &mentioned);
    let feedback = store.feedback_scores()?;
    // Aliases live outside the FTS index, so a row carrying only the alias
    // would never be a BM25 candidate: add those rows back (relevance 0)
    // so the entity boost can rank them. This happens *before* the
    // emptiness check: an alias-only query has no FTS match at all and
    // must still pack its rows.
    let mut ranked = ranked;
    if !aliased.is_empty() {
        let present: std::collections::HashSet<String> =
            ranked.iter().map(|(m, _)| m.id.clone()).collect();
        for id in &aliased {
            if present.contains(id) {
                continue;
            }
            if let Ok(mem) = store.get(id) {
                if !mem.tombstone && mem.created_at <= now {
                    ranked.push((mem, 0.0));
                }
            }
        }
    }
    // Facet/tag filters narrow the eligible set before scoring, so a pack
    // under a filter abstains rather than quietly including a row that does
    // not match (P6g, #205).
    if !require_facets.is_empty() || !require_tags.is_empty() {
        ranked.retain(|(m, _)| store::matches_filter(m, require_facets, require_tags));
    }
    if ranked.is_empty() {
        return Err(CtxError::Abstain("no matches".to_string()));
    }
    let mut scored: Vec<(Memory, f64, f64)> = ranked
        .into_iter()
        .map(|(memory, rank)| {
            let relevance = (-rank).max(0.0);
            let penalty = match store.trust_tier(&memory) {
                Ok(store::TrustTier::Imported) => PENALTY_IMPORTED,
                Ok(store::TrustTier::Foreign) => PENALTY_FOREIGN,
                _ => 0.0,
            };
            let boost = if linked.contains(memory.id.as_str()) {
                LINK_BOOST
            } else {
                0.0
            };
            let mine = match (
                want,
                store::provenance_harness(memory.provenance.as_deref()),
            ) {
                (Some(w), Some(h)) if w == h => HARNESS_BOOST,
                _ => 0.0,
            };
            let score = W_BM25 * relevance
                + W_RECENCY * recency(now, memory.updated_at)
                + facet_boost(&memory.facets)
                - penalty
                + boost
                + mine
                + entity_boost(&memory, &mentioned, &aliased)
                + FEEDBACK_WEIGHT * feedback.get(&memory.id).copied().unwrap_or(0) as f64
                - validity_penalty(&memory, now);
            (memory, relevance, score)
        })
        .collect();
    // Score ties break by id, so packing is deterministic even for rows
    // that only entered through an alias (relevance 0).
    scored.sort_by(|a, b| b.2.total_cmp(&a.2).then_with(|| a.0.id.cmp(&b.0.id)));

    // Field-strength guard on relevance, not score order: trust penalties
    // reorder scores by design, so measuring the gap in score order would
    // abstain on every penalty-flipped field — even a decisive one. It only
    // applies when something matched lexically: an entity-named query whose
    // candidates came from an alias is curated by that alias, not by BM25,
    // and must not abstain just because every relevance is zero.
    if scored.len() >= 2 && scored.iter().any(|(_, r, _)| *r > 0.0) {
        let mut rels: Vec<f64> = scored.iter().map(|(_, r, _)| *r).collect();
        rels.sort_by(|a, b| b.total_cmp(a));
        if rels[0] <= 0.0 || (rels[0] - rels[1]) / rels[0].max(f64::EPSILON) < MIN_REL_GAP {
            return Err(CtxError::Abstain("weak score gap".to_string()));
        }
    }

    // First-fit in score order: take what fits, skip what doesn't.
    let mut items = Vec::new();
    let mut used_chars = 0usize;
    let mut packed: std::collections::HashSet<String> = std::collections::HashSet::new();
    for (memory, _, score) in scored {
        let len: usize = memory.body.chars().count();
        if used_chars + len <= budget {
            used_chars += len;
            packed.insert(memory.id.clone());
            items.push(Item {
                section: section_of(&memory),
                memory,
                score,
            });
        }
    }
    // One-hop expansion: neighbors of packed winners fill leftover
    // budget in neighbor-creation order (never re-ranked, never
    // exceeding budget). Chains surface without graph traversal.
    if used_chars < budget {
        for item in items.clone() {
            let neighbors = store.neighbors(&item.memory.id)?;
            for n in neighbors {
                if packed.contains(&n.id) {
                    continue;
                }
                let Ok(mem) = store.get(&n.id) else {
                    continue;
                };
                if mem.tombstone {
                    continue;
                }
                let len: usize = mem.body.chars().count();
                if used_chars + len <= budget {
                    used_chars += len;
                    packed.insert(mem.id.clone());
                    items.push(Item {
                        section: section_of(&mem),
                        memory: mem,
                        score: 0.0,
                    });
                }
            }
            if used_chars >= budget {
                break;
            }
        }
    }
    Ok(Pack {
        items,
        budget,
        used_chars,
        semantic: None,
        semantic_candidates: None,
    })
}

/// Pack the memories carrying `entity` (explicit alias or `entity:<name>`
/// tag) within `budget` body characters. Abstains when none match. This is
/// a curated set, not a query: deterministic id order, no BM25.
pub fn context_entity(store: &Store, entity: &str, budget: usize) -> Result<Pack, CtxError> {
    let name = entity.trim();
    if name.is_empty() {
        return Err(CtxError::Abstain("empty entity".to_string()));
    }
    let tag = format!("entity:{name}");
    let aliased = store.alias_ids(name)?;
    let mut items = Vec::new();
    let mut used_chars = 0usize;
    for memory in store.list_live()? {
        let matches =
            memory.tags.iter().any(|t| t == &tag) || aliased.iter().any(|id| id == &memory.id);
        if !matches {
            continue;
        }
        let len: usize = memory.body.chars().count();
        if used_chars + len <= budget {
            used_chars += len;
            items.push(Item {
                section: section_of(&memory),
                memory,
                score: 0.0,
            });
        }
    }
    if items.is_empty() {
        return Err(CtxError::Abstain("no memories for entity".to_string()));
    }
    Ok(Pack {
        items,
        budget,
        used_chars,
        semantic: None,
        semantic_candidates: None,
    })
}

/// Text embedder for the optional semantic recall arm. Implemented by the
/// CLI over HTTP; core stays network-free and dependency-free.
pub trait Embedder {
    /// Embed each text, same order out. `Err` → the caller falls back to BM25.
    fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, String>;
}

/// Cosine similarity in `[-1, 1]`; `0.0` on a dimension mismatch or a
/// zero-length vector.
fn cosine(a: &[f32], b: &[f32]) -> f64 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let (mut dot, mut na, mut nb) = (0.0f64, 0.0f64, 0.0f64);
    for (x, y) in a.iter().zip(b) {
        let (x, y) = (*x as f64, *y as f64);
        dot += x * y;
        na += x * x;
        nb += y * y;
    }
    if na == 0.0 || nb == 0.0 {
        0.0
    } else {
        dot / (na.sqrt() * nb.sqrt())
    }
}

/// Like [`context_with`], plus the optional semantic arm (issue #60): the
/// query and every live body are embedded through `embedder`, and each row is
/// scored `W_BM25 * bm25_relevance + W_SEMANTIC * cosine`. If the embedder
/// fails, the pack falls back to BM25 and is tagged `semantic: "fallback"`;
/// a successful arm is tagged `semantic: "ran"`. Off by default — callers opt
/// in per run, and `remember` never calls it.
pub fn context_with_semantic(
    store: &Store,
    question: &str,
    budget: usize,
    as_of: Option<i64>,
    prefer_harness: Option<&str>,
    candidate_cap: usize,
    embedder: &dyn Embedder,
) -> Result<Pack, CtxError> {
    if budget == 0 {
        return Err(CtxError::Abstain("budget must be > 0".to_string()));
    }
    // BM25 relevance per id (0.0 when the query does not match a row).
    let mut bm25: std::collections::HashMap<String, f64> = std::collections::HashMap::new();
    if let Some(q) = match_query(question) {
        let ranked = match as_of {
            Some(ts) => store.search_ranked_as_of(&q, ts, prefer_harness)?,
            None => store.search_ranked_preferring(&q, prefer_harness)?,
        };
        for (m, rank) in ranked {
            bm25.insert(m.id, (-rank).max(0.0));
        }
    }
    let live = match as_of {
        Some(ts) => store.list_live_as_of(ts)?,
        None => store.list_live()?,
    };
    if live.is_empty() {
        return Err(CtxError::Abstain("no matches".to_string()));
    }
    let mentioned = query_entities(store, question);
    let aliased = aliased_ids(store, &mentioned);
    let feedback = store.feedback_scores()?;
    // P3a (#136): embed a bounded candidate set, not the whole bank. With
    // lexical matches, those come first, best-BM25 first; with no match at
    // all (a pure paraphrase), the newest rows stand in so the arm can
    // still recall something. Either way the count is reported.
    let cap = candidate_cap.max(1);
    let mut idx: Vec<usize> = (0..live.len()).collect();
    if bm25.is_empty() {
        idx.sort_by(|a, b| live[*b].created_at.cmp(&live[*a].created_at));
    } else {
        // Alias-only rows are not in the FTS index but are still
        // entity candidates (they enter at relevance 0 and are boosted).
        idx.retain(|i| bm25.contains_key(&live[*i].id) || aliased.contains(&live[*i].id));
        idx.sort_by(|a, b| {
            let (x, y) = (
                bm25.get(&live[*a].id).copied().unwrap_or(0.0),
                bm25.get(&live[*b].id).copied().unwrap_or(0.0),
            );
            y.total_cmp(&x)
        });
    }
    idx.truncate(cap);
    let candidates: Vec<&Memory> = idx.iter().map(|i| &live[*i]).collect();
    let embedded = candidates.len();
    let mut texts = Vec::with_capacity(embedded + 1);
    texts.push(question.to_string());
    texts.extend(candidates.iter().map(|m| m.body.clone()));
    let vectors = match embedder.embed(&texts) {
        Ok(v) if v.len() == texts.len() => v,
        _ => {
            // Endpoint down or a bad payload: BM25 only, flagged.
            let mut pack = context_with(store, question, budget, as_of, prefer_harness)?;
            pack.semantic = Some("fallback");
            return Ok(pack);
        }
    };
    let qv = &vectors[0];
    let mut scored: Vec<(Memory, f64)> = Vec::new();
    for (i, memory) in candidates.into_iter().enumerate() {
        // Same tier rule as `context_with`: quarantined and foreign rows are
        // down-ranked, never hidden.
        let penalty = match store.trust_tier(memory) {
            Ok(store::TrustTier::Imported) => PENALTY_IMPORTED,
            Ok(store::TrustTier::Foreign) => PENALTY_FOREIGN,
            _ => 0.0,
        };
        let rel = bm25.get(&memory.id).copied().unwrap_or(0.0);
        let sim = cosine(qv, &vectors[i + 1]);
        scored.push((
            memory.clone(),
            W_BM25 * rel + W_SEMANTIC * sim - penalty
                + entity_boost(memory, &mentioned, &aliased)
                + FEEDBACK_WEIGHT * feedback.get(&memory.id).copied().unwrap_or(0) as f64
                - validity_penalty(memory, as_of.unwrap_or_else(store::now_secs)),
        ));
    }
    scored.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.id.cmp(&b.0.id)));
    if scored.is_empty() || scored[0].1 <= 0.0 {
        return Err(CtxError::Abstain("no matches".to_string()));
    }
    let mut items = Vec::new();
    let mut used_chars = 0usize;
    for (memory, score) in scored {
        let len: usize = memory.body.chars().count();
        if used_chars + len <= budget {
            used_chars += len;
            items.push(Item {
                section: section_of(&memory),
                memory,
                score,
            });
        }
    }
    if items.is_empty() {
        return Err(CtxError::Abstain("nothing fits the budget".to_string()));
    }
    Ok(Pack {
        items,
        budget,
        used_chars,
        semantic: Some("ran"),
        semantic_candidates: Some(embedded),
    })
}

/// Ids carrying any link edge (either direction). Failures degrade to
/// no boost (ranking still works, links just nudge).
fn linked_ids(store: &Store) -> std::collections::HashSet<String> {
    store.linked_id_set().unwrap_or_default()
}

/// Turn a question into an FTS5 `MATCH` string (`term OR term ...`),
/// or `None` when nothing searchable remains.
fn match_query(question: &str) -> Option<String> {
    let mut terms: Vec<String> = Vec::new();
    for raw in question.split(|c: char| !c.is_alphanumeric()) {
        let term = raw.to_lowercase();
        if term.chars().count() < 3 || STOPWORDS.contains(&term.as_str()) {
            continue;
        }
        // Quote each term so FTS5 syntax in input cannot break the query.
        terms.push(format!("\"{}\"", term.replace('"', "\"\"")));
    }
    terms.sort();
    terms.dedup();
    if terms.is_empty() {
        return None;
    }
    Some(terms.join(" OR "))
}

/// Exponential recency decay with a 30-day half-life. Future timestamps
/// clamp to full freshness.
fn recency(now: i64, updated_at: i64) -> f64 {
    let age = (now - updated_at).max(0) as f64;
    0.5f64.powf(age / HALF_LIFE_SECS)
}

/// Facet/importance boost: known facets carry weight, custom ones a little.
fn facet_boost(facets: &[String]) -> f64 {
    facets
        .iter()
        .map(|f| match f.as_str() {
            "project" => 0.5,
            "preference" => 0.4,
            "global" => 0.3,
            "tech" => 0.25,
            "page" => 0.2,
            "idea" => 0.15,
            _ => 0.1,
        })
        .sum()
}
