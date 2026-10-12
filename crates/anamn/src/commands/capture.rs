//! `anamn capture-turn` (P5a slice 13): store one turn as a quarantined
//! experience row. Body moved verbatim from `main.rs` (#103).

use anamn_core::scrub::ScrubMode;
use anamn_core::store::{Error, NewMemory, Store, WriteResult};

use crate::{emit, Failure};

/// The `capture-turn` flags.
pub struct CaptureTurnOptions {
    pub user: String,
    pub assistant: Option<String>,
    pub session: Option<String>,
    pub agent_context: String,
    pub scrub: Option<String>,
    pub dedup: bool,
}

/// Store one captured turn.
pub fn run(store: &mut Store, opts: CaptureTurnOptions, json: bool) -> Result<(), Failure> {
    let CaptureTurnOptions {
        user,
        assistant,
        session,
        agent_context,
        scrub,
        dedup,
    } = opts;

    // #62: opt-in capture. Skip anything that is not a primary turn
    // (never copy Hindsight's bug of retaining cron/subagent runs).
    const CAPTURE_MAX_CHARS: usize = 8000;
    let ctx = agent_context.trim().to_ascii_lowercase();
    let body = match assistant.as_deref() {
        Some(a) if !a.trim().is_empty() => format!("{user}\n\n{a}"),
        _ => user.clone(),
    };
    let chars = body.chars().count();
    if ctx != "primary" || chars > CAPTURE_MAX_CHARS {
        let reason = if ctx != "primary" {
            format!("agent_context={ctx}")
        } else {
            format!("oversize ({chars} > {CAPTURE_MAX_CHARS} chars)")
        };
        let report = serde_json::json!({
            "stored": false,
            "skipped": true,
            "reason": reason,
        });
        emit(json, &report, |r| {
            format!("capture: skipped ({})", r["reason"].as_str().unwrap_or(""))
        });
    } else {
        let (body, scrub_labels): (String, Option<Vec<&'static str>>) = match scrub.as_deref() {
            None => (body, None),
            Some(m) => {
                let mode = ScrubMode::parse(m).ok_or_else(|| {
                    Failure::new(Error::Invalid(format!(
                        "unknown --scrub value `{m}` (want redact|block)"
                    )))
                })?;
                let s = anamn_core::scrub::scrub(&body, mode);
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
        // Opt-in capture-time dedup (#201 item 7): a turn that is a
        // near-duplicate of a live memory is not stored.
        if dedup {
            if let Some((id, score)) = anamn_core::maintain::near_duplicate_of(
                store,
                &body,
                anamn_core::maintain::DUP_JACCARD_THRESHOLD,
            )
            .map_err(Failure::new)?
            {
                let report = serde_json::json!({
                    "stored": false,
                    "deduplicated": true,
                    "id": id,
                    "similarity": score,
                });
                emit(json, &report, |r| {
                    format!(
                        "capture: deduplicated (near-duplicate of {})",
                        r["id"].as_str().unwrap_or("?")
                    )
                });
                return Ok(());
            }
        }
        let prov = match session.as_deref().filter(|s| !s.trim().is_empty()) {
            Some(s) => format!("import:capture:{s}"),
            None => "import:capture".to_string(),
        };
        match store
            .remember(NewMemory {
                id: None,
                body,
                facets: vec!["experience".to_string()],
                tags: vec!["capture".to_string()],
                provenance: Some(prov),
                valid_from: None,
                valid_to: None,
            })
            .map_err(Failure::new)?
        {
            WriteResult::Created(mem) => {
                let report = serde_json::json!({
                    "stored": true,
                    "id": mem.id,
                    "scrubbed": scrub_labels,
                });
                emit(json, &report, |r| {
                    format!(
                        "captured {} (quarantined; promote to use)",
                        r["id"].as_str().unwrap_or("?")
                    )
                });
            }
            // id is None, so a new row is always Created.
            WriteResult::Conflict(_) => {}
        }
    }
    Ok(())
}
