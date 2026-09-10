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
}

/// One maintenance proposal. `apply` tombstones `drop_id` for
/// Duplicate/Expired kinds and skips ConflictNudge rows.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Proposal {
    pub kind: ProposalKind,
    pub ids: Vec<String>,
    /// Id tombstoned on apply (`None` for nudges).
    pub drop_id: Option<String>,
    pub detail: String,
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
        if let Some(to) = m.valid_to {
            if to < now {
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
/// tombstones. Ordered: expiries, then duplicates, then nudges.
pub fn maintain_proposals(
    store: &Store,
    now: i64,
    older_than_secs: i64,
) -> Result<Vec<Proposal>, crate::store::Error> {
    let mut out = Vec::new();
    let live = store.list_live()?;
    let mut seen_expired = HashSet::new();
    for m in &live {
        if let Some(to) = m.valid_to {
            if to < now {
                seen_expired.insert(m.id.clone());
                out.push(Proposal {
                    kind: ProposalKind::Expired,
                    ids: vec![m.id.clone()],
                    drop_id: Some(m.id.clone()),
                    detail: format!("valid_to {} is past", to),
                });
            }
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
        });
    }
    for (i, a) in ids.iter().enumerate() {
        for b in &ids[i + 1..] {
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
                });
            }
        }
    }
    for c in store.all_open_conflicts()? {
        if now.saturating_sub(c.created_at) >= older_than_secs {
            out.push(Proposal {
                kind: ProposalKind::ConflictNudge,
                ids: vec![c.memory_id.clone(), c.id.clone()],
                drop_id: None,
                detail: format!("open conflict {} needs an explicit resolve", c.id),
            });
        }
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
