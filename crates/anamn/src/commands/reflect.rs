//! `anamn reflect` (P5a slice 14): read a pack and, with a provider
//! configured, write one synthesised belief. Body moved verbatim (#103).

use anamn_core::recommend::{self, CtxError};
use anamn_core::store::{self, Error, NewMemory, Store, WriteResult};

use crate::{Failure, config, emit, extract, extract_dry_run};

/// The observation prompt. Shared with the bench (#262) so the measurement
/// uses the prompt the product sends.
pub(crate) const REFLECT_SYSTEM: &str = "You are given several stored memories. Write one short, durable observation (a belief) that synthesizes them. No preamble, no markdown fences.";

/// The `reflect` flags.
pub struct ReflectOptions {
    pub question: Vec<String>,
    pub ids: Vec<String>,
    pub budget: usize,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub base_url: Option<String>,
    pub protocol: Option<String>,
    pub dry_run: bool,
    pub evidence: bool,
    pub skip_served: bool,
    pub consolidate: bool,
}

/// Reflect over the bank and store the observation.
pub fn run(store: &mut Store, opts: ReflectOptions, json: bool) -> Result<(), Failure> {
    let ReflectOptions {
        question,
        ids,
        budget,
        provider,
        model,
        base_url,
        protocol,
        dry_run,
        evidence,
        skip_served,
        consolidate,
    } = opts;

    // Never on the hot path and never a default cloud call: a model is
    // reached only when a provider is explicitly configured.
    // P2d (#122): what the verdict was based on, opt-in so the
    // default envelope stays byte-identical.
    let evidence_block = |sources: &[store::Memory]| -> Option<serde_json::Value> {
        evidence.then(|| {
            serde_json::json!({
                "count": sources.len(),
                "budget": budget,
                "sources": sources
                    .iter()
                    .map(|m| {
                        serde_json::json!({
                            "id": m.id,
                            "version": m.version,
                            "chars": m.body.chars().count(),
                            "quote": m.body.chars().take(200).collect::<String>(),
                        })
                    })
                    .collect::<Vec<_>>(),
            })
        })
    };
    let mut sources: Vec<store::Memory> = if !ids.is_empty() {
        let mut v = Vec::new();
        for id in &ids {
            v.push(store.get(id).map_err(Failure::new)?);
        }
        v
    } else {
        if budget == 0 {
            return Err(Failure {
                code: "invalid".to_string(),
                message: "invalid: budget must be > 0".to_string(),
            });
        }
        match recommend::context_with(store, &question.join(" "), budget, None, None) {
            Ok(pack) => pack.items.into_iter().map(|i| i.memory).collect(),
            Err(CtxError::Abstain(reason)) => {
                let mut report = serde_json::json!({"wrote": false, "reason": reason});
                if let Some(ev) = evidence_block(&[]) {
                    report["evidence"] = ev;
                }
                emit(json, &report, |r| {
                    format!(
                        "reflect: nothing to reflect on ({})",
                        r["reason"].as_str().unwrap_or("")
                    )
                });
                return Ok(());
            }
            Err(CtxError::Store(e)) => return Err(Failure::new(e)),
        }
    };
    // Opt-in (#201 item 2): drop sources a previous `context --record`
    // pack already served, so re-deriving from them cannot re-add packed
    // content. Off by default.
    if skip_served {
        let served = store.served_hashes().map_err(Failure::new)?;
        sources.retain(|m| !served.contains(&store::body_hash(&m.body)));
    }
    if skip_served && sources.is_empty() {
        let mut report = serde_json::json!({
            "wrote": false,
            "reason": "all sources already served",
        });
        if let Some(ev) = evidence_block(&[]) {
            report["evidence"] = ev;
        }
        emit(json, &report, |r| {
            format!(
                "reflect: nothing to reflect on ({})",
                r["reason"].as_str().unwrap_or("")
            )
        });
        return Ok(());
    }
    let source_ids: Vec<String> = sources.iter().map(|m| m.id.clone()).collect();
    let pack_text = sources
        .iter()
        .map(|m| m.body.clone())
        .collect::<Vec<_>>()
        .join("\n---\n");

    let file = config::load_file().map_err(Failure::new)?;
    let have_provider = provider.as_deref().is_some_and(|s| !s.trim().is_empty())
        || std::env::var("ANAMN_EXTRACT_PROVIDER")
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false)
        || file
            .extract
            .provider
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
    if !have_provider {
        let mut report = serde_json::json!({
            "wrote": false,
            "ids": source_ids,
            "pack": pack_text,
        });
        if let Some(ev) = evidence_block(&sources) {
            report["evidence"] = ev;
        }
        emit(json, &report, |r| {
            format!(
                "reflect: no provider configured; pack only ({} source(s))\n{}",
                r["ids"].as_array().map(|a| a.len()).unwrap_or(0),
                r["pack"].as_str().unwrap_or("")
            )
        });
        return Ok(());
    }
    let settings =
        config::resolve_extract(&file, provider, model, base_url, protocol).map_err(|e| {
            Failure {
                code: "reflect-error".to_string(),
                message: e.to_string(),
            }
        })?;
    if dry_run {
        let report = extract_dry_run(&settings, pack_text.chars().count(), "reflect-error")
            .map_err(|e| Failure {
                code: "reflect-error".to_string(),
                message: e.to_string(),
            })?;
        emit(json, &report, |r| {
            format!(
                "dry run: POST {} ({}) model {} (key {}) transport={}\npack: {} chars; nothing sent",
                r["endpoint"].as_str().unwrap_or(""),
                r["protocol"].as_str().unwrap_or(""),
                r["model"].as_str().unwrap_or(""),
                r["api_key"].as_str().unwrap_or(""),
                r["transport"].as_str().unwrap_or(""),
                r["input_chars"]
            )
        });
        return Ok(());
    }
    let observation = extract::complete(
        &settings,
        REFLECT_SYSTEM,
        &pack_text,
        "reflect-error",
        "reflect",
        None,
    )
    .map_err(|e| Failure {
        code: "reflect-error".to_string(),
        message: e.to_string(),
    })?;
    // Opt-in evidence-backed consolidation (#201 item 1): refine an
    // existing belief instead of minting an isolated observation each
    // call. The belief's body is never rewritten — only its evidence
    // grows — so repeated reflection cannot drift the text.
    if consolidate
        && let Some((existing, _score)) = anamn_core::maintain::near_duplicate_of_where(
            store,
            &observation,
            anamn_core::maintain::DUP_JACCARD_THRESHOLD,
            |m| m.facets.iter().any(|f| f == "observation"),
        )
        .map_err(Failure::new)?
    {
        for id in &source_ids {
            // The belief can itself be in the source pack (a question
            // reflect packs live observations too); a self-link is
            // refused by the store, so skip it.
            if id == &existing {
                continue;
            }
            store
                .link(&existing, id, anamn_core::store::LinkRelation::Relates)
                .map_err(Failure::new)?;
        }
        let proof = store.relates_count(&existing).map_err(Failure::new)?;
        let mut report = serde_json::json!({
            "wrote": false,
            "consolidated": true,
            "id": existing,
            "ids": &source_ids,
            "proof": proof,
        });
        if let Some(ev) = evidence_block(&sources) {
            report["evidence"] = ev;
        }
        emit(json, &report, |r| {
            format!(
                "reflected into {} (observation; proof {})",
                r["id"].as_str().unwrap_or("?"),
                r["proof"]
            )
        });
        return Ok(());
    }
    let prov = format!("import:reflect:{}:{}", settings.provider, settings.model);
    let mem = match store
        .remember(NewMemory {
            id: None,
            body: observation,
            facets: vec!["observation".to_string()],
            tags: vec!["reflect".to_string()],
            provenance: Some(prov),
            valid_from: None,
            valid_to: None,
        })
        .map_err(Failure::new)?
    {
        WriteResult::Created(m) => m,
        WriteResult::Conflict(_) => {
            return Err(Failure::new(Error::Invalid(
                "reflect: unexpected conflict".to_string(),
            )));
        }
    };
    // Source ids ride as `relates` edges so a bad belief can be
    // `review --drop`'d without losing the facts.
    for id in &source_ids {
        store
            .link(&mem.id, id, anamn_core::store::LinkRelation::Relates)
            .map_err(Failure::new)?;
    }
    // The proof count is the number of supporting sources this belief
    // carries, derivable from its `relates` edges (#201 item 1).
    let proof = store.relates_count(&mem.id).map_err(Failure::new)?;
    let mut report = serde_json::json!({
        "wrote": true,
        "id": mem.id,
        "ids": source_ids,
        "proof": proof,
        "provider": settings.provider,
        "model": settings.model,
    });
    if let Some(ev) = evidence_block(&sources) {
        report["evidence"] = ev;
    }
    emit(json, &report, |r| {
        format!(
            "reflected {} (observation; quarantined)",
            r["id"].as_str().unwrap_or("?")
        )
    });
    Ok(())
}
