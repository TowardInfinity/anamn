//! `anamn extract` (P5a slice 13): distill text into one memory through the
//! optional LLM. Body moved verbatim from `main.rs` (#103).

use std::path::PathBuf;

use anamn_core::store::{Error, NewMemory, Store, WriteResult};

use crate::{Failure, config, emit, extract, extract_dry_run};

/// The `extract` flags.
pub struct ExtractOptions {
    pub text: Option<String>,
    pub file: Option<PathBuf>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub base_url: Option<String>,
    pub protocol: Option<String>,
    pub dry_run: bool,
}

/// Distill one input (text or note file) into a memory.
pub fn run(store: &mut Store, opts: ExtractOptions, json: bool) -> Result<(), Failure> {
    let ExtractOptions {
        text,
        file: file_path,
        provider,
        model,
        base_url,
        protocol,
        dry_run,
    } = opts;

    let (input_text, is_note, prov_note) = match (text, file_path) {
        (Some(t), None) => (t, false, None),
        (None, Some(p)) => {
            let bytes = std::fs::read(&p)
                .map_err(Error::from)
                .map_err(Failure::new)?;
            let content = String::from_utf8(bytes).map_err(|_| {
                Failure::new(Error::Invalid(format!(
                    "file is not valid UTF-8: {}",
                    p.display()
                )))
            })?;
            let prov_str = format!(
                "extract:file:{}",
                p.file_name().and_then(|n| n.to_str()).unwrap_or("note")
            );
            (content, true, Some(prov_str))
        }
        (Some(_), Some(_)) => {
            return Err(Failure {
                code: "invalid".to_string(),
                message: "extract: cannot pass both --text and --file".to_string(),
            });
        }
        (None, None) => {
            return Err(Failure {
                code: "invalid".to_string(),
                message: "extract: either --text or --file is required".to_string(),
            });
        }
    };
    let file = config::load_file().map_err(Failure::new)?;
    let settings =
        config::resolve_extract(&file, provider, model, base_url, protocol).map_err(|e| {
            Failure {
                code: "extract-error".to_string(),
                message: e.to_string(),
            }
        })?;
    // #262 review: the input rule runs on the preview path too, and in the
    // same place the real path applies it (after settings resolution, before
    // any call), so `--dry-run` cannot report success for work the call
    // refuses.
    extract::check_input(&input_text).map_err(|e| Failure {
        code: "extract-error".to_string(),
        message: e.to_string(),
    })?;
    // P4f (#173): show what a call would do, send nothing. #262: the
    // preview runs the transport guard too, and reports the class it would
    // use, so it can never promise a call the real path refuses.
    if dry_run {
        let report = extract_dry_run(&settings, input_text.chars().count(), "extract-error")
            .map_err(|e| Failure {
                code: "extract-error".to_string(),
                message: e.to_string(),
            })?;
        emit(json, &report, |r| {
            format!(
                "dry run: POST {} ({}) model {} (key {}) transport={}\ninput: {} chars; nothing sent",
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
    let prompt = if is_note {
        Some(extract::note_system_prompt())
    } else {
        None
    };
    let distilled = extract::distill(&settings, &input_text, prompt).map_err(|e| Failure {
        code: "extract-error".to_string(),
        message: e.to_string(),
    })?;
    let provenance =
        prov_note.unwrap_or_else(|| format!("extract:{}:{}", settings.provider, settings.model));
    match store
        .remember(NewMemory {
            body: distilled,
            facets: vec!["idea".to_string()],
            provenance: Some(provenance),
            ..Default::default()
        })
        .map_err(Failure::new)?
    {
        WriteResult::Created(mem) => {
            let report = serde_json::json!({
                "id": mem.id,
                "body": mem.body,
                "provider": settings.provider,
                "model": settings.model,
            });
            emit(json, &report, |r| {
                format!(
                    "extracted {} ({})",
                    r["id"].as_str().unwrap_or("?"),
                    settings.model
                )
            });
        }
        WriteResult::Conflict(c) => {
            let report = serde_json::json!({"status": "conflict", "conflict": c});
            emit(json, &report, |_| format!("conflict {}", c.id));
        }
    }
    Ok(())
}
