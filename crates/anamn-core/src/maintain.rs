//! Deterministic review + maintenance proposals (R1/M1). No LLM, no
//! network, no automatic deletion: every candidate is listed with a
//! reason, and every destructive transition needs an explicit caller
//! action (`tombstone` via review drop / maintain apply).
//!
//! All time comparisons take an explicit `now` (seconds) so tests are
//! deterministic without backdating rows.

use std::collections::{HashMap, HashSet};

use crate::store::Store;

/// Default review age: memories untouched for this long count as stale.
pub const DEFAULT_STALE_SECS: i64 = 90 * 86_400;
/// Jaccard similarity at or above which two bodies count as near-duplicates.
pub const DUP_JACCARD_THRESHOLD: f64 = 0.85;

/// Hard cap on candidate pairs compared in one near-duplicate pass. The
/// scan is blocked by shared tokens, so unrelated rows are never
/// compared; the cap only exists so a pathological bank (thousands of
/// near-identical rows) cannot pin the CPU. Hitting it is reported as a
/// [`ProposalKind::Truncated`] proposal, never silently (P3e, #167/#162).
pub const DUP_PAIR_BUDGET: usize = 250_000;

/// Why a memory (or conflict) surfaced in review.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewReason {
    /// Live memory not updated within the threshold.
    Stale,
    /// Live memory whose `valid_to` has passed.
    Expired,
    /// Conflict still open past the threshold.
    OpenConflict,
}

impl ReviewReason {
    pub fn name(self) -> &'static str {
        match self {
            ReviewReason::Stale => "stale",
            ReviewReason::Expired => "expired",
            ReviewReason::OpenConflict => "open_conflict",
        }
    }
}

/// One review row: what to look at and why. Keep is the default (do
/// nothing); drop tombstones the memory or dismisses nothing by itself
/// for conflicts (use `resolve`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ReviewCandidate {
    pub id: String,
    /// Memory id this row concerns (equals `id` except for conflicts,
    /// where `id` is the conflict id).
    pub memory_id: String,
    pub reason: ReviewReason,
    pub detail: String,
    pub updated_at: i64,
    pub version: i64,
}

/// What kind of maintenance a proposal suggests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProposalKind {
    /// Two live memories look like duplicates; apply tombstones `drop_id`.
    Duplicate,
    /// Validity window passed; apply tombstones the id.
    Expired,
    /// Open conflict wants a human decision; apply does nothing
    /// (surface-only — resolve it explicitly).
    ConflictNudge,
    /// The near-duplicate scan hit its pair budget and stopped early;
    /// apply does nothing. Not an error, but never silent (P3e, #167).
    Truncated,
    /// A memory's recorded lifecycle tier is not the tier the deterministic
    /// rules put it in (packet 4, #280). `apply` records the move; nothing
    /// is tombstoned, hidden or re-versioned, and the same move is what the
    /// `profile`/`doctor` gauge reports.
    Lifecycle,
    /// A fact `hook settle` distilled from captured turns (J3b, #353).
    /// `apply` writes it, links it to its sources (`ids`) with `derives`,
    /// and retires them; it is skipped as stale if a source is gone.
    Distil,
    /// A distilled fact that contradicts the live memory `ids[0]` (J3b,
    /// #353). `apply` supersedes that memory with it, only while the memory
    /// is still at the version the proposal saw; never an overwrite before.
    Supersede,
}

/// One maintenance proposal. `apply` tombstones `drop_id` for
/// Duplicate/Expired kinds, records the move for Lifecycle kinds, and
/// skips ConflictNudge rows.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Proposal {
    pub kind: ProposalKind,
    pub ids: Vec<String>,
    /// Id tombstoned on apply (`None` for nudges and lifecycle moves).
    pub drop_id: Option<String>,
    pub detail: String,
    /// The move to record, on [`ProposalKind::Lifecycle`] only: carried as
    /// data (not re-parsed from `detail`) so apply and the gauge act on
    /// exactly the same move.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lifecycle: Option<crate::store::lifecycle::LifecycleMove>,
    /// The pending proposal's id, on Distil/Supersede kinds only: the id
    /// `review --drop` takes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending: Option<String>,
    /// The proposed fact, on Distil/Supersede kinds only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
}

/// Review surface: stale live memories, expired validity windows, and
/// long-open conflicts. Ordered oldest-first. Read-only.
pub fn review_candidates(
    store: &Store,
    now: i64,
    older_than_secs: i64,
) -> Result<Vec<ReviewCandidate>, crate::store::Error> {
    let mut out = Vec::new();
    for m in store.list_live()? {
        if let Some(to) = m.valid_to
            && to < now
        {
            out.push(ReviewCandidate {
                id: m.id.clone(),
                memory_id: m.id.clone(),
                reason: ReviewReason::Expired,
                detail: format!("valid_to {} is past", to),
                updated_at: m.updated_at,
                version: m.version,
            });
            continue;
        }
        if now.saturating_sub(m.updated_at) >= older_than_secs {
            out.push(ReviewCandidate {
                id: m.id.clone(),
                memory_id: m.id.clone(),
                reason: ReviewReason::Stale,
                detail: format!("untouched for {}s", now.saturating_sub(m.updated_at)),
                updated_at: m.updated_at,
                version: m.version,
            });
        }
    }
    for c in store.all_open_conflicts()? {
        if now.saturating_sub(c.created_at) >= older_than_secs {
            out.push(ReviewCandidate {
                id: c.id.clone(),
                memory_id: c.memory_id.clone(),
                reason: ReviewReason::OpenConflict,
                detail: format!(
                    "conflict open for {}s (base v{:?})",
                    now.saturating_sub(c.created_at),
                    c.base_version
                ),
                updated_at: c.created_at,
                version: c.current_version,
            });
        }
    }
    out.sort_by_key(|c| c.updated_at);
    Ok(out)
}

/// Maintenance proposals: near-duplicate pairs (normalized-body Jaccard
/// at or above [`DUP_JACCARD_THRESHOLD`]), expired validity windows,
/// and open-conflict nudges. Deterministic; dry-run prints, apply
/// tombstones. Ordered: expiries, then duplicates, then a truncation
/// notice (when the pair budget stopped the scan early), then nudges.
pub fn maintain_proposals(
    store: &Store,
    now: i64,
    older_than_secs: i64,
) -> Result<Vec<Proposal>, crate::store::Error> {
    maintain_proposals_with(store, now, older_than_secs, DUP_PAIR_BUDGET)
}

/// Like [`maintain_proposals`], with an explicit near-duplicate pair
/// budget (the CLI always passes [`DUP_PAIR_BUDGET`]; tests pass a small
/// one to exercise the truncation path).
pub fn maintain_proposals_with(
    store: &Store,
    now: i64,
    older_than_secs: i64,
    pair_budget: usize,
) -> Result<Vec<Proposal>, crate::store::Error> {
    let mut out = Vec::new();
    let live = store.list_live()?;
    let mut seen_expired = HashSet::new();
    for m in &live {
        if let Some(to) = m.valid_to
            && to < now
        {
            seen_expired.insert(m.id.clone());
            out.push(Proposal {
                kind: ProposalKind::Expired,
                ids: vec![m.id.clone()],
                drop_id: Some(m.id.clone()),
                detail: format!("valid_to {} is past", to),
                lifecycle: None,
                pending: None,
                body: None,
            });
        }
    }
    // Pairwise normalized similarity, skipping expired ids (already
    // proposed above) and identical bodies only once per pair.
    let toks: HashMap<&str, HashSet<String>> = live
        .iter()
        .filter(|m| !seen_expired.contains(&m.id))
        .map(|m| (m.id.as_str(), normalize_tokens(&m.body)))
        .collect();
    let mut ids: Vec<&str> = toks.keys().copied().collect();
    ids.sort();
    // Explicit user-declared duplicates first: linked pairs propose
    // regardless of similarity score.
    let mut proposed: HashSet<(String, String)> = HashSet::new();
    for (a, b) in store.duplicate_links()? {
        if !toks.contains_key(a.as_str()) || !toks.contains_key(b.as_str()) {
            continue;
        }
        let (keep, drop) = if a < b {
            (a.clone(), b.clone())
        } else {
            (b.clone(), a.clone())
        };
        proposed.insert((keep.clone(), drop.clone()));
        out.push(Proposal {
            kind: ProposalKind::Duplicate,
            ids: vec![keep, drop.clone()],
            drop_id: Some(drop),
            detail: "user-linked duplicates".to_string(),
            lifecycle: None,
            pending: None,
            body: None,
        });
    }
    // Blocking: a Jaccard at or above the threshold requires a shared
    // token, so only pairs that share one can match. An inverted index
    // over normalized tokens enumerates exactly those pairs instead of
    // sweeping every pair; token order and pair order are sorted, so the
    // result (and any truncation) is deterministic.
    let mut postings: HashMap<&str, Vec<&str>> = HashMap::new();
    for id in &ids {
        for tok in &toks[id] {
            postings.entry(tok.as_str()).or_default().push(id);
        }
    }
    let mut tokens: Vec<&str> = postings.keys().copied().collect();
    tokens.sort_unstable();
    let mut pairs: Vec<(&str, &str)> = Vec::new();
    // A pair shares many tokens, so without this a single pair could eat
    // the whole budget many times over and truncate unrelated pairs.
    let mut seen_pairs: HashSet<(&str, &str)> = HashSet::new();
    let mut truncated = false;
    'outer: for tok in tokens {
        let docs = &postings[tok];
        for (i, a) in docs.iter().enumerate() {
            for b in &docs[i + 1..] {
                let (x, y) = if a < b { (*a, *b) } else { (*b, *a) };
                if !seen_pairs.insert((x, y)) {
                    continue;
                }
                pairs.push((x, y));
                if pairs.len() >= pair_budget.max(1) {
                    truncated = true;
                    break 'outer;
                }
            }
        }
    }
    pairs.sort_unstable();
    for (a, b) in &pairs {
        let a = *a;
        let b = *b;
        {
            let (sa, sb) = (&toks[a], &toks[b]);
            if sa.is_empty() || sb.is_empty() {
                continue;
            }
            let inter = sa.intersection(sb).count() as f64;
            let union = sa.union(sb).count() as f64;
            if inter / union >= DUP_JACCARD_THRESHOLD {
                // Deterministic loser: higher id tombstones (documented).
                let (keep, drop) = if a < b {
                    (a.to_string(), b.to_string())
                } else {
                    (b.to_string(), a.to_string())
                };
                if proposed.contains(&(keep.clone(), drop.clone())) {
                    continue;
                }
                out.push(Proposal {
                    kind: ProposalKind::Duplicate,
                    ids: vec![keep, drop.clone()],
                    drop_id: Some(drop),
                    detail: format!("near-duplicate pair (Jaccard >= {DUP_JACCARD_THRESHOLD})"),
                    lifecycle: None,
                    pending: None,
                    body: None,
                });
            }
        }
    }
    if truncated {
        out.push(Proposal {
            kind: ProposalKind::Truncated,
            ids: Vec::new(),
            drop_id: None,
            detail: format!(
                "near-duplicate scan stopped after {} candidate pairs; resolve the proposals above and re-run",
                pair_budget.max(1)
            ),
            lifecycle: None,
            pending: None,
            body: None,
        });
    }
    for c in store.all_open_conflicts()? {
        if now.saturating_sub(c.created_at) >= older_than_secs {
            out.push(Proposal {
                kind: ProposalKind::ConflictNudge,
                ids: vec![c.memory_id.clone(), c.id.clone()],
                drop_id: None,
                detail: format!("open conflict {} needs an explicit resolve", c.id),
                lifecycle: None,
                pending: None,
                body: None,
            });
        }
    }
    // Lifecycle moves last (packet 4, #280), in id order, and taken from the
    // gauge the `profile`/`doctor` report reads — one computation, so the dry
    // run and the gauge cannot disagree. `drop_id` stays `None`: a tier move
    // is not a deletion, and `--apply` records it instead of tombstoning.
    for m in store.lifecycle_gauge(now)?.moves {
        out.push(Proposal {
            ids: vec![m.id.clone()],
            detail: format!("{} -> {} ({})", m.from.name(), m.to.name(), m.rule),
            kind: ProposalKind::Lifecycle,
            drop_id: None,
            lifecycle: Some(m),
            pending: None,
            body: None,
        });
    }
    // Pending settle proposals last (J3b, #353), oldest first: the facts a
    // model distilled, kept until applied or dropped.
    for p in store.pending_proposals()? {
        let (kind, ids) = match p.kind {
            crate::store::PendingKind::Distil => (ProposalKind::Distil, p.sources.clone()),
            crate::store::PendingKind::Supersede => {
                let mut ids: Vec<String> = p.target.iter().cloned().collect();
                ids.extend(p.sources.iter().cloned());
                (ProposalKind::Supersede, ids)
            }
        };
        out.push(Proposal {
            kind,
            ids,
            drop_id: None,
            detail: format!("settle proposal ({})", p.provenance),
            lifecycle: None,
            pending: Some(p.id),
            body: Some(p.body),
        });
    }
    Ok(out)
}

/// Lowercase alphanumeric tokens for similarity. Mirrors the spirit of
/// the recommend tokenizer without importing query stopwords: dedup
/// cares about content overlap, not search signal.
fn normalize_tokens(body: &str) -> HashSet<String> {
    body.split(|c: char| !c.is_alphanumeric())
        .map(|t| t.to_lowercase())
        .filter(|t| t.chars().count() >= 3)
        .collect()
}

/// The live memory that `body` duplicates (normalized-token Jaccard at or
/// above `threshold`), with the similarity, if any. Deterministic: the
/// lowest matching id wins, so a re-run reports the same pair. Linear in
/// the live set, so it is opt-in on the write path (#201 item 7).
pub fn near_duplicate_of(
    store: &Store,
    body: &str,
    threshold: f64,
) -> Result<Option<(String, f64)>, crate::store::Error> {
    near_duplicate_of_where(store, body, threshold, |_| true)
}

/// Like [`near_duplicate_of`], but only rows the predicate admits.
/// `reflect --consolidate` looks among existing observations only, so a
/// fact that happens to read alike cannot absorb a belief (#201 item 1).
pub fn near_duplicate_of_where(
    store: &Store,
    body: &str,
    threshold: f64,
    only: impl Fn(&crate::store::Memory) -> bool,
) -> Result<Option<(String, f64)>, crate::store::Error> {
    let want = normalize_tokens(body);
    if want.is_empty() {
        return Ok(None);
    }
    let mut best: Option<(String, f64)> = None;
    for m in store.list_live()? {
        if !only(&m) {
            continue;
        }
        let have = normalize_tokens(&m.body);
        if have.is_empty() {
            continue;
        }
        let inter = want.intersection(&have).count() as f64;
        let score = inter / want.union(&have).count() as f64;
        if score >= threshold {
            // Lowest id wins, so a re-run reports the same pair.
            let better = match &best {
                None => true,
                Some((id, _)) => m.id < *id,
            };
            if better {
                best = Some((m.id.clone(), score));
            }
        }
    }
    Ok(best)
}

/// True when two bodies count as near-duplicates (unit-testable core
/// of the Duplicate proposal rule).
pub fn is_near_duplicate(a: &str, b: &str) -> bool {
    let (sa, sb) = (normalize_tokens(a), normalize_tokens(b));
    if sa.is_empty() || sb.is_empty() {
        return false;
    }
    let inter = sa.intersection(&sb).count() as f64;
    inter / sa.union(&sb).count() as f64 >= DUP_JACCARD_THRESHOLD
}
