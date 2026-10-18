//! `anamn maintain ...` (P5a slice 3): proposals, optional model verdicts
//! and the prune compaction path. Moved verbatim from `main.rs` (#103).

use anamn_core::store::{self, Store};

use crate::{Failure, emit, judge};

/// The `maintain` flags, grouped so the moved body keeps its bindings.
pub struct Options {
    pub older_than: u64,
    pub apply: bool,
    pub with_llm: bool,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub protocol: Option<String>,
    pub prune: bool,
    pub keep_versions: usize,
}

/// Run maintenance: prune (compaction) or propose, with optional model
/// verdicts on duplicate pairs.
pub fn run(store: &mut Store, opts: Options, json: bool) -> Result<(), Failure> {
    let Options {
        older_than,
        apply,
        with_llm,
        provider,
        model,
        protocol,
        prune,
        keep_versions,
    } = opts;

    use anamn_core::maintain;
    if prune {
        let report = store
            .prune(anamn_core::store::PruneOptions {
                keep_versions,
                older_than_secs: (older_than as i64).saturating_mul(86_400),
                dry_run: !apply,
            })
            .map_err(Failure::new)?;
        emit(json, &report, |r| {
            format!(
                "{}\nversions: {}  conflicts: {}  sync_applied: {}  fts rows: {}\nwindow: keep {} version(s) per id, older than {} day(s)",
                if r.dry_run {
                    "prune (dry run; pass --apply to delete)"
                } else {
                    "pruned"
                },
                r.versions,
                r.conflicts,
                r.sync_applied,
                r.fts_rows,
                r.keep_versions,
                older_than
            )
        });
        return Ok(());
    }
    let now = store::now_secs();
    let props =
        maintain::maintain_proposals(store, now, (older_than as i64).saturating_mul(86_400))
            .map_err(Failure::new)?;
    // Verdicts first (all-or-nothing): every Duplicate pair is
    // judged before anything is tombstoned, so a model failure
    // aborts with zero writes. Rejected pairs leave `applied`.
    let mut verdicts: Vec<serde_json::Value> = Vec::new();
    let mut rejected: Vec<String> = Vec::new();
    if with_llm {
        let dups: Vec<&maintain::Proposal> = props
            .iter()
            .filter(|p| p.kind == maintain::ProposalKind::Duplicate)
            .collect();
        if !dups.is_empty() {
            let settings = judge::resolve_judge(provider, model, protocol).map_err(Failure::new)?;
            if !judge::is_local(&settings) {
                eprintln!(
                    "anamn: warning: judge provider `{}` is remote; candidate text leaves this machine",
                    settings.provider
                );
            }
            for p in dups {
                let bodies: Vec<String> = p
                    .ids
                    .iter()
                    .map(|id| store.get(id).map(|m| m.body.clone()).map_err(Failure::new))
                    .collect::<Result<_, _>>()?;
                let (a, b) = match bodies.as_slice() {
                    [a, b] => (a, b),
                    _ => {
                        return Err(Failure {
                            code: "internal".to_string(),
                            message: "internal: duplicate proposal left pair shape".to_string(),
                        });
                    }
                };
                let v = judge::judge_pair(&settings, a, b).map_err(Failure::new)?;
                verdicts.push(serde_json::json!({
                    "ids": p.ids,
                    "duplicate": v.duplicate,
                    "reason": v.reason,
                }));
                if !v.duplicate {
                    let rid = p.drop_id.clone().ok_or_else(|| Failure {
                        code: "internal".to_string(),
                        message: "internal: duplicate proposal left drop_id".to_string(),
                    })?;
                    rejected.push(rid);
                }
            }
        }
    }
    let mut applied: Vec<String> = Vec::new();
    let mut skipped_nudge = 0usize;
    let mut retiered: Vec<store::lifecycle::LifecycleTransition> = Vec::new();
    let mut distilled: Vec<serde_json::Value> = Vec::new();
    let mut superseded: Vec<String> = Vec::new();
    let mut stale: Vec<String> = Vec::new();
    let mut failed: Vec<serde_json::Value> = Vec::new();
    if apply {
        for p in &props {
            match (&p.kind, &p.drop_id) {
                (maintain::ProposalKind::ConflictNudge, _) => skipped_nudge += 1,
                // Lifecycle moves and settle proposals are applied in the
                // passes below: they are not drops, so they must not be
                // reported as one.
                (maintain::ProposalKind::Lifecycle, _)
                | (maintain::ProposalKind::Distil, _)
                | (maintain::ProposalKind::Supersede, _) => {}
                (_, Some(id)) if !applied.contains(id) && !rejected.contains(id) => {
                    store.tombstone(id).map_err(Failure::new)?;
                    applied.push(id.clone());
                }
                _ => {}
            }
        }
        // Lifecycle moves (packet 4, #280), after the tombstones so a memory
        // that was just dropped is not re-tiered. A move writes the recorded
        // tier and its timeline row: it deletes, hides and re-versions
        // nothing, so this is safe to re-run and safe to run alongside drops.
        let moves: Vec<store::lifecycle::LifecycleMove> = props
            .iter()
            .filter(|p| p.kind == maintain::ProposalKind::Lifecycle)
            .filter_map(|p| p.lifecycle.clone())
            .filter(|m| !applied.contains(&m.id) && !rejected.contains(&m.id))
            .collect();
        retiered = store
            .apply_lifecycle_moves(&moves, now)
            .map_err(Failure::new)?;
        // Settle proposals (J3b, #353) last, so a source or target dropped
        // above makes its proposal stale instead of resurrecting it.
        // One that fails is kept and reported, and the rest still apply.
        for p in store.pending_proposals().map_err(Failure::new)? {
            match apply_pending(store, &p) {
                Ok(Applied::Distilled(id)) => {
                    distilled.push(serde_json::json!({"id": id, "sources": p.sources}))
                }
                Ok(Applied::Superseded(id)) => superseded.push(id),
                Ok(Applied::Stale) => stale.push(p.id.clone()),
                Err(e) => {
                    failed.push(serde_json::json!({"id": p.id, "error": e.to_string()}));
                    continue;
                }
            }
            store.drop_pending_proposal(&p.id).map_err(Failure::new)?;
        }
    }
    let report = serde_json::json!({
        "proposals": props,
        "verdicts": verdicts,
        "rejected": rejected,
        "applied": applied,
        "retiered": retiered,
        "distilled": distilled,
        "superseded": superseded,
        "stale": stale,
        "failed": failed,
        "skipped_nudges": skipped_nudge,
        "dry_run": !apply,
    });
    emit(json, &report, |r| {
        let list = r["proposals"].as_array().cloned().unwrap_or_default();
        let mut lines = vec![format!(
            "maintain: {} proposal(s){}",
            list.len(),
            if r["dry_run"] == true {
                " (dry run — re-run with --apply)"
            } else {
                ""
            }
        )];
        for p in &list {
            lines.push(format!(
                "- {} {} {}",
                p["kind"].as_str().unwrap_or("?"),
                p["ids"]
                    .as_array()
                    .map(|a| a
                        .iter()
                        .filter_map(|x| x.as_str())
                        .collect::<Vec<_>>()
                        .join(","))
                    .unwrap_or_default(),
                p["detail"].as_str().unwrap_or("")
            ));
        }
        for v in r["verdicts"].as_array().cloned().unwrap_or_default() {
            lines.push(format!(
                "- verdict {}: {} ({})",
                if v["duplicate"] == true {
                    "duplicate"
                } else {
                    "keep-both"
                },
                v["ids"]
                    .as_array()
                    .map(|a| a
                        .iter()
                        .filter_map(|x| x.as_str())
                        .collect::<Vec<_>>()
                        .join(","))
                    .unwrap_or_default(),
                v["reason"].as_str().unwrap_or("")
            ));
        }
        for t in r["retiered"].as_array().cloned().unwrap_or_default() {
            lines.push(format!(
                "retiered {} -> {} ({})",
                t["from"].as_str().unwrap_or("?"),
                t["to"].as_str().unwrap_or("?"),
                t["rule"].as_str().unwrap_or("?")
            ));
        }
        for d in r["distilled"].as_array().cloned().unwrap_or_default() {
            lines.push(format!("distilled {}", d["id"].as_str().unwrap_or("?")));
        }
        for id in r["superseded"].as_array().cloned().unwrap_or_default() {
            lines.push(format!("superseded {}", id.as_str().unwrap_or("?")));
        }
        for id in r["stale"].as_array().cloned().unwrap_or_default() {
            lines.push(format!("stale {} (discarded)", id.as_str().unwrap_or("?")));
        }
        lines.join("\n")
    });
    Ok(())
}

/// What applying one pending settle proposal did.
enum Applied {
    /// The fact was written under this id.
    Distilled(String),
    /// This memory was superseded with the fact.
    Superseded(String),
    /// A source or the target changed since settle proposed it; nothing
    /// was written.
    Stale,
}

/// Whether `id` is live at exactly `version` (any version when `None`).
fn live_at(store: &Store, id: &str, version: Option<i64>) -> Result<bool, store::Error> {
    match store.get(id) {
        Ok(m) => Ok(!m.tombstone && version.is_none_or(|v| v == m.version)),
        Err(store::Error::NotFound(_)) => Ok(false),
        Err(e) => Err(e),
    }
}

/// Apply one pending settle proposal (J3b, #353). A distilled fact is
/// written, linked to each source with `derives`, and the sources retired,
/// so recall never serves the fact beside the turns it came from. A
/// supersede replaces the target only while it is still at the version
/// the proposal saw. Anything changed since is stale and writes nothing.
fn apply_pending(store: &mut Store, p: &store::PendingProposal) -> Result<Applied, store::Error> {
    for src in &p.sources {
        if !live_at(store, src, None)? {
            return Ok(Applied::Stale);
        }
    }
    let fact_id = match p.kind {
        store::PendingKind::Distil => {
            let written = store.remember(store::NewMemory {
                id: None,
                body: p.body.clone(),
                facets: vec!["experience".to_string()],
                tags: vec!["capture".to_string(), "distilled".to_string()],
                provenance: Some(p.provenance.clone()),
                valid_from: None,
                valid_to: None,
            })?;
            match written {
                store::WriteResult::Created(m) => m.id,
                store::WriteResult::Conflict(_) => return Ok(Applied::Stale),
            }
        }
        store::PendingKind::Supersede => {
            let Some(target) = p.target.as_deref() else {
                return Ok(Applied::Stale);
            };
            if !live_at(store, target, p.target_version)? {
                return Ok(Applied::Stale);
            }
            store.supersede(target, &p.body, None, None)?.id
        }
    };
    for src in &p.sources {
        store.link(&fact_id, src, store::LinkRelation::Derives)?;
        store.tombstone(src)?;
    }
    Ok(match p.kind {
        store::PendingKind::Distil => Applied::Distilled(fact_id),
        store::PendingKind::Supersede => Applied::Superseded(fact_id),
    })
}

/// The pending proposal `id`, or `not-found`.
fn pending_by_id(store: &Store, id: &str) -> Result<store::PendingProposal, store::Error> {
    store
        .pending_proposals()?
        .into_iter()
        .find(|p| p.id == id)
        .ok_or_else(|| store::Error::NotFound(id.to_string()))
}

/// Accept one pending settle proposal (#383): apply it exactly as
/// `maintain --apply` would, leave every other proposal pending, and
/// return the receipt. A stale proposal writes nothing and is discarded,
/// as `--apply` discards it; one that fails to apply is kept.
pub(crate) fn accept_proposal(
    store: &mut Store,
    id: &str,
) -> Result<serde_json::Value, store::Error> {
    let p = pending_by_id(store, id)?;
    let applied = apply_pending(store, &p)?;
    store.drop_pending_proposal(&p.id)?;
    let (result, memory, retired) = match applied {
        Applied::Distilled(m) => ("distilled", Some(m), p.sources.clone()),
        Applied::Superseded(m) => ("superseded", Some(m), p.sources.clone()),
        Applied::Stale => ("stale", None, Vec::new()),
    };
    Ok(serde_json::json!({
        "proposal": p.id,
        "kind": p.kind,
        "result": result,
        "memory": memory,
        "sources": p.sources,
        "retired": retired,
    }))
}

/// Reject one pending settle proposal (#383): discard it and write no
/// memory, returning the receipt.
pub(crate) fn reject_proposal(
    store: &mut Store,
    id: &str,
) -> Result<serde_json::Value, store::Error> {
    let p = pending_by_id(store, id)?;
    store.drop_pending_proposal(&p.id)?;
    Ok(serde_json::json!({
        "proposal": p.id,
        "kind": p.kind,
        "result": "rejected",
        "memories_changed": 0,
    }))
}

/// One human line for an accept or reject receipt.
pub(crate) fn receipt_line(r: &serde_json::Value) -> String {
    let id = r["proposal"].as_str().unwrap_or("?");
    match r["result"].as_str().unwrap_or("?") {
        "rejected" => format!("rejected proposal {id}; no memory changed"),
        "stale" => format!("proposal {id} was stale (its memories changed since); discarded"),
        result => {
            let retired = r["retired"].as_array().map_or(0, Vec::len);
            format!(
                "accepted proposal {id}: {result} {} ({retired} source turn(s) retired)",
                r["memory"].as_str().unwrap_or("?")
            )
        }
    }
}
