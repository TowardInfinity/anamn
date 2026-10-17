//! `anamn remember ...` (P5a slice 5): the write path with facet defaults,
//! validity parsing and the opt-in scrub. Moved verbatim (#103).

use anamn_core::scrub::ScrubMode;
use anamn_core::store::{self, Error, NewMemory, Store, WriteResult};

use crate::{Failure, compose_provenance, emit, parse_when, print_envelope};

/// Validate `--cue` specs (A7) into the `cue:` tags that store them.
pub fn cue_tags(specs: &[String]) -> Result<Vec<String>, Failure> {
    specs
        .iter()
        .map(|spec| {
            anamn_core::cue::Cue::parse_spec(spec)
                .map(|c| c.tag())
                .map_err(|e| Failure::new(Error::Invalid(e)))
        })
        .collect()
}

/// The `remember` flags, grouped so the moved body keeps its bindings.
pub struct Options {
    pub text: String,
    pub facets: Vec<String>,
    pub tags: Vec<String>,
    pub cues: Vec<String>,
    pub id: Option<String>,
    pub harness: Option<String>,
    pub session: Option<String>,
    pub valid_from: Option<String>,
    pub valid_until: Option<String>,
    pub scrub: Option<String>,
    pub dedup: bool,
}

/// Store one memory: scrub, compose provenance, remember, report.
pub fn run(store: &mut Store, opts: Options, json: bool) -> Result<(), Failure> {
    let Options {
        text,
        facets,
        mut tags,
        cues,
        id,
        harness,
        session,
        valid_from,
        valid_until,
        scrub,
        dedup,
    } = opts;

    // A7: a cue is a tag; a bad spec is refused before anything is written.
    let cue_tags = cue_tags(&cues)?;
    tags.extend(cue_tags.iter().cloned());

    // ADR-0003: no explicit facet means `project`.
    let facets = if facets.is_empty() {
        vec!["project".to_string()]
    } else {
        facets
    };
    let valid_from = valid_from
        .as_deref()
        .map(parse_when)
        .transpose()
        .map_err(Failure::new)?;
    let valid_to = valid_until
        .as_deref()
        .map(parse_when)
        .transpose()
        .map_err(Failure::new)?;
    if matches!((valid_from, valid_to), (Some(from), Some(to)) if from > to) {
        return Err(Failure::new(Error::Invalid(
            "valid-from is after valid-until".to_string(),
        )));
    }
    // Opt-in secret scrub (#63): rewrite or refuse before storing.
    let (body, scrub_labels): (String, Option<Vec<&'static str>>) = match scrub.as_deref() {
        None => (text, None),
        Some(mode_str) => {
            let mode = ScrubMode::parse(mode_str).ok_or_else(|| {
                Failure::new(Error::Invalid(format!(
                    "unknown --scrub value `{mode_str}` (want redact|block)"
                )))
            })?;
            let s = anamn_core::scrub::scrub(&text, mode);
            if mode == ScrubMode::Block && s.hits() > 0 {
                return Err(Failure::new(Error::Invalid(format!(
                    "scrub: refusing to store {} secret(s): {}",
                    s.hits(),
                    s.labels.join(", ")
                ))));
            }
            (s.text, Some(s.labels))
        }
    };
    // Opt-in capture-time dedup (#201 item 7): refuse to accumulate a
    // near-duplicate. Nothing is written; the canonical id is returned, so
    // the caller can reuse it.
    if dedup
        && let Some((id, score)) = anamn_core::maintain::near_duplicate_of(
            store,
            &body,
            anamn_core::maintain::DUP_JACCARD_THRESHOLD,
        )
        .map_err(Failure::new)?
    {
        let mut data = serde_json::json!({
            "id": id,
            "deduplicated": true,
            "similarity": score,
        });
        // The existing memory keeps its own tags: a cue asked for here is
        // reported, and `supersede --cue` adds it.
        if !cue_tags.is_empty() {
            data["cues_not_added"] = serde_json::json!(cue_tags);
        }
        emit(json, &data, |r| {
            format!(
                "deduplicated: near-duplicate of {} (Jaccard {:.3}); nothing stored{}",
                r["id"].as_str().unwrap_or("?"),
                r["similarity"].as_f64().unwrap_or(0.0),
                if r.get("cues_not_added").is_some() {
                    " (cue not added: use supersede --cue)"
                } else {
                    ""
                }
            )
        });
        return Ok(());
    }
    match store
        .remember(NewMemory {
            id,
            body,
            facets,
            tags,
            provenance: compose_provenance(harness.as_deref(), session.as_deref()),
            valid_from,
            valid_to,
        })
        .map_err(Failure::new)?
    {
        WriteResult::Created(mem) => {
            if json {
                let mut env = serde_json::json!({
                    "ok": true,
                    "schema": store::SCHEMA_VERSION,
                    "data": mem,
                });
                if let Some(labels) = &scrub_labels {
                    env["scrubbed"] = serde_json::json!(labels);
                }
                print_envelope(&env);
            } else {
                let mut msg = format!("remembered {} (v{})", mem.id, mem.version);
                if let Some(labels) = &scrub_labels
                    && !labels.is_empty()
                {
                    msg.push_str(&format!(" (scrubbed: {})", labels.join(", ")));
                }
                println!("{msg}");
            }
        }
        WriteResult::Conflict(c) => {
            let msg = format!(
                "conflict {} on {} (current v{} kept); resolve with: anamn resolve {} --promote or --keep",
                c.id, c.memory_id, c.current_version, c.id
            );
            let data = serde_json::json!({"status": "conflict", "conflict": c});
            emit(json, &data, |_| msg);
        }
    }
    Ok(())
}
