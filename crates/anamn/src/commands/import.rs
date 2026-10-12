//! `anamn import`, `import-md` and `import-hermes` (P5a slice 12): the
//! write-side importers. Bodies moved verbatim from `main.rs` (#103).

use std::path::PathBuf;

use anamn_core::portable;
use anamn_core::scrub::{NoiseMode, ScrubMode};
use anamn_core::store::{Error, NewMemory, Store, WriteResult};

use crate::{emit, import_hermes, import_md, Failure};

/// Parse a `--scrub`-style mode flag, naming the flag in the error so a
/// typo points at the right one. A bad value is a usage error even when
/// there would be nothing to scrub.
pub(crate) fn parse_mode<T>(
    flag: &str,
    value: Option<&str>,
    parse: fn(&str) -> Option<T>,
) -> Result<Option<T>, Failure> {
    match value {
        None => Ok(None),
        Some(v) => parse(v).map(Some).ok_or_else(|| {
            Failure::new(Error::Invalid(format!(
                "unknown {flag} value `{v}` (want redact|block)"
            )))
        }),
    }
}

/// A split section's body keeps its own ATX heading (see
/// [`import_md::sections_for`]). A heading is structure, not content, so it is
/// dropped before asking whether the section has anything left but chatter:
/// otherwise a section titled `# Heartbeat` whose only line is `HEARTBEAT`
/// would never count as noise-only.
fn section_is_noise_only(body: &str) -> bool {
    let content: String = body
        .lines()
        .filter(|line| !is_atx_heading(line))
        .collect::<Vec<_>>()
        .join("\n");
    anamn_core::scrub::scrub_noise(&content, NoiseMode::Redact).noise_only
}

/// 1–6 `#` followed by a space or the end of the line, the ATX heading shape.
/// This only classifies sections for skipping; the importer's own parser stays
/// the authority on what splits.
fn is_atx_heading(line: &str) -> bool {
    let t = line.trim_start();
    let hashes = t.chars().take_while(|&c| c == '#').count();
    if !(1..=6).contains(&hashes) {
        return false;
    }
    let rest = &t[hashes..];
    rest.is_empty() || rest.starts_with(' ')
}

/// `anamn import <path>`: replay an age archive or plaintext JSON.
pub fn run(
    store: &mut Store,
    path: PathBuf,
    scrub: Option<String>,
    noise: Option<String>,
    skip_served: bool,
    json: bool,
) -> Result<(), Failure> {
    // Parse the modes once, before the read: a bad flag value is a usage
    // error even when the import would fail anyway.
    let scrub_mode = parse_mode("--scrub", scrub.as_deref(), ScrubMode::parse)?;
    let noise_mode = parse_mode("--scrub-noise", noise.as_deref(), NoiseMode::parse)?;
    let bytes = std::fs::read(&path)
        .map_err(Error::from)
        .map_err(Failure::new)?;
    // Plaintext imports need no key; age imports accept the
    // dedicated export passphrase or the DB key (P5d, #203).
    let report = portable::import_bytes_scrubbed(
        store,
        &bytes,
        &portable::export_passphrase_candidates(),
        portable::ImportScans {
            secrets: scrub_mode,
            noise: noise_mode,
            skip_served,
        },
    )
    .map_err(Failure::new)?;
    emit(json, &report, |r| {
        let mut out = format!("imported {}, conflicts {}", r.imported, r.conflicts);
        if !r.scrubbed.is_empty() {
            out.push_str(&format!(" (scrubbed: {})", r.scrubbed.join(", ")));
        }
        if !r.noise.is_empty() {
            out.push_str(&format!(" (noise: {})", r.noise.join(", ")));
        }
        if !r.blocked.is_empty() {
            out.push_str(&format!(" (blocked: {})", r.blocked.join(", ")));
        }
        if !r.skipped_noise.is_empty() {
            out.push_str(&format!(" (skipped {} noise-only)", r.skipped_noise.len()));
        }
        if !r.skipped_served.is_empty() {
            out.push_str(&format!(" (skipped {} served)", r.skipped_served.len()));
        }
        out
    });
    Ok(())
}

/// The `import-md` flags; more than a handful, so they travel together.
pub struct ImportMdOptions {
    pub paths: Vec<PathBuf>,
    pub facets: Vec<String>,
    pub tags: Vec<String>,
    pub vault: Option<PathBuf>,
    pub dry_run: bool,
    pub scrub: Option<String>,
    pub noise: Option<String>,
    pub no_split: bool,
}

/// `anamn import-md`: ingest markdown, one memory per headed section.
pub fn run_md(store: &mut Store, opts: ImportMdOptions, json: bool) -> Result<(), Failure> {
    let ImportMdOptions {
        paths,
        facets,
        tags,
        vault,
        dry_run,
        scrub,
        noise,
        no_split,
    } = opts;

    // Empty facets fall through to the per-memory project default below.
    let (files, mut skipped) = import_md::collect(&paths).map_err(Failure::new)?;
    let any_seen = !files.is_empty() || !skipped.is_empty();
    let mut budget = import_md::MAX_TOTAL_BYTES;
    let mut imported: Vec<String> = Vec::new();
    let mut conflict_ids: Vec<String> = Vec::new();
    let mut bytes = 0u64;
    let mut scrubbed: std::collections::BTreeSet<&'static str> = std::collections::BTreeSet::new();
    let mut noised: std::collections::BTreeSet<&'static str> = std::collections::BTreeSet::new();
    // Parse the modes once, before the loop: a bad flag value is a usage
    // error even when there is no file to import.
    let scrub_mode = parse_mode("--scrub", scrub.as_deref(), ScrubMode::parse)?;
    let noise_mode = parse_mode("--scrub-noise", noise.as_deref(), NoiseMode::parse)?;
    for path in &files {
        let cand = match import_md::read_candidate(path, &mut budget) {
            Ok(c) => c,
            Err(s) => {
                skipped.push(s);
                continue;
            }
        };
        bytes += cand.bytes.len() as u64;
        let body = String::from_utf8(cand.bytes)
            .map_err(|e| Failure::new(Error::Invalid(format!("import-md: {e}"))))?;
        // Opt-in secret scrub (#63): redact, or skip the file on
        // `block`. Only labels are reported, never the secret.
        let body = match scrub_mode {
            None => body,
            Some(mode) => {
                let s = anamn_core::scrub::scrub(&body, mode);
                if mode == ScrubMode::Block && s.secret_hits() > 0 {
                    skipped.push(import_md::Skipped {
                        path: cand.display.clone(),
                        reason: format!("scrub:blocked ({})", s.labels.join(", ")),
                    });
                    continue;
                }
                for label in s.labels {
                    scrubbed.insert(label);
                }
                s.text
            }
        };
        let facets = if facets.is_empty() {
            vec!["project".to_string()]
        } else {
            facets.clone()
        };
        // Stable id per source path (hash): re-imports record
        // conflicts instead of duplicating. With --vault the id and
        // provenance come from the vault-relative POSIX path.
        let (base_id, base_prov) = match vault
            .as_deref()
            .and_then(|vroot| import_md::vault_relative_posix(vroot, &cand.path))
        {
            Some(rel) => (import_md::stable_id_str(&rel), format!("vault:{rel}")),
            None => (
                import_md::stable_id(&cand.path),
                format!("import:{}", import_md::provenance_name(&cand.path)),
            ),
        };
        // P2f (#207): a structured file becomes one memory per
        // section, each with a stable id derived from the same base
        // plus its heading chain, so re-imports conflict instead of
        // duplicating. Small files stay atomic.
        let sections = import_md::sections_for(&body, !no_split);
        let split = sections.len() > 1;
        for mut section in sections {
            let (id, prov, label) = if split {
                let key = section.key.clone();
                (
                    import_md::stable_id_str(&format!("{base_id}#{key}")),
                    format!("{base_prov}#{key}"),
                    format!("{}#{key}", cand.display),
                )
            } else {
                (base_id.clone(), base_prov.clone(), cand.display.clone())
            };
            // Opt-in noise scrub (#201 item 3) is per *section*: a section
            // that is nothing but chatter is skipped, never stored as an
            // empty `[noise:..]` marker, and `block` drops only that
            // section rather than every section of the file (review fix).
            if let Some(mode) = noise_mode {
                let s = anamn_core::scrub::scrub_noise(&section.body, mode);
                // A clean section has no noise lines, and stripping its
                // headings cannot create one, so only rescan when it does.
                let reason = if s.noise_only
                    || (s.noise_hits() > 0 && section_is_noise_only(&section.body))
                {
                    Some("noise:skipped")
                } else if mode == NoiseMode::Block && s.noise_hits() > 0 {
                    Some("noise:blocked")
                } else {
                    None
                };
                if let Some(reason) = reason {
                    skipped.push(import_md::Skipped {
                        path: label,
                        reason: format!("{reason} ({})", s.noise.join(", ")),
                    });
                    continue;
                }
                for label in s.noise {
                    noised.insert(label);
                }
                section.body = s.text;
            }
            if dry_run {
                // Preview the resulting memories (one per section).
                imported.push(label);
                continue;
            }
            match store
                .remember(NewMemory {
                    id: Some(id),
                    body: section.body,
                    facets: facets.clone(),
                    tags: tags.clone(),
                    provenance: Some(prov),
                    ..Default::default()
                })
                .map_err(Failure::new)?
            {
                WriteResult::Created(mem) => imported.push(mem.id),
                WriteResult::Conflict(c) => conflict_ids.push(c.id),
            }
        }
    }
    let conflicts = conflict_ids.len();
    // Exit nonzero only if nothing was imported at all. The report below
    // never prints on this path, so name each skip here.
    if !dry_run && imported.is_empty() && conflicts == 0 && any_seen {
        let mut msg = "import-md: all files skipped".to_string();
        for s in &skipped {
            msg.push_str(&format!("\n  skipped {}: {}", s.path, s.reason));
        }
        return Err(Failure::new(Error::Invalid(msg)));
    }
    let skipped: Vec<serde_json::Value> = skipped
        .iter()
        .map(|s| serde_json::json!({"path": s.path, "reason": s.reason}))
        .collect();
    let report = serde_json::json!({
        "imported": imported,
        "conflicts": conflicts,
        "conflict_ids": conflict_ids,
        "skipped": skipped,
        "bytes": bytes,
        "scrubbed": scrubbed.iter().copied().collect::<Vec<_>>(),
        "noise": noised.iter().copied().collect::<Vec<_>>(),
        "dry_run": dry_run,
    });
    emit(json, &report, |r| {
        let mut out = format!(
            "import-md: {} imported, {} conflicts, {} skipped ({} bytes)",
            r["imported"].as_array().map(|a| a.len()).unwrap_or(0),
            r["conflicts"],
            r["skipped"].as_array().map(|a| a.len()).unwrap_or(0),
            r["bytes"]
        );
        if let Some(arr) = r["noise"].as_array() {
            let labels: Vec<&str> = arr.iter().filter_map(|v| v.as_str()).collect();
            if !labels.is_empty() {
                out.push_str(&format!(" (noise: {})", labels.join(", ")));
            }
        }
        // #194: a bare count hides which file and why; the reasons are
        // already in the JSON, so name each one in the human form.
        if let Some(arr) = r["skipped"].as_array() {
            for s in arr {
                out.push('\n');
                out.push_str(&format!(
                    "  skipped {}: {}",
                    s["path"].as_str().unwrap_or("?"),
                    s["reason"].as_str().unwrap_or("?")
                ));
            }
        }
        // A dry run previews the resulting memories, one per line
        // (a split file shows every section it would create).
        if dry_run {
            if let Some(items) = r["imported"].as_array() {
                for item in items {
                    out.push('\n');
                    out.push_str(item.as_str().unwrap_or("?"));
                }
            }
        }
        out
    });
    Ok(())
}

/// The `import-hermes` flags.
pub struct ImportHermesOptions {
    pub l1: Option<PathBuf>,
    pub omh: Option<PathBuf>,
    pub dry_run: bool,
    pub include_volatile: bool,
    pub scrub: Option<String>,
    pub noise: Option<String>,
}

/// `anamn import-hermes`: ingest Hermes L1 and OMH memory files.
pub fn run_hermes(store: &mut Store, opts: ImportHermesOptions, json: bool) -> Result<(), Failure> {
    let ImportHermesOptions {
        l1,
        omh,
        dry_run,
        include_volatile,
        scrub,
        noise,
    } = opts;

    if l1.is_none() && omh.is_none() {
        return Err(Failure::new(Error::Invalid(
            "import-hermes: pass --l1 and/or --omh".to_string(),
        )));
    }
    let scrub_mode = parse_mode("--scrub", scrub.as_deref(), ScrubMode::parse)?;
    let noise_mode = parse_mode("--scrub-noise", noise.as_deref(), NoiseMode::parse)?;
    let mut pending = Vec::new();
    let mut skipped = Vec::new();
    if let Some(p) = l1.as_deref() {
        let (mut rows, mut s) =
            import_hermes::collect_l1(p).map_err(|e| Failure::new(Error::Invalid(e)))?;
        pending.append(&mut rows);
        skipped.append(&mut s);
    }
    if let Some(p) = omh.as_deref() {
        let (mut rows, mut s) = import_hermes::collect_omh(p, include_volatile)
            .map_err(|e| Failure::new(Error::Invalid(e)))?;
        pending.append(&mut rows);
        skipped.append(&mut s);
    }
    // Proposed facet counts (the dry-run reports these).
    let mut facets: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    let entries = pending.len();
    let mut scrubbed: std::collections::BTreeSet<&'static str> = std::collections::BTreeSet::new();
    let mut noised: std::collections::BTreeSet<&'static str> = std::collections::BTreeSet::new();
    let mut to_store = Vec::new();
    for mut row in pending {
        for f in &row.facets {
            *facets.entry(f.clone()).or_insert(0) += 1;
        }
        if let Some(mode) = scrub_mode {
            let s = anamn_core::scrub::scrub(&row.body, mode);
            if mode == ScrubMode::Block && s.secret_hits() > 0 {
                skipped.push(import_md::Skipped {
                    path: row.source.clone(),
                    reason: format!("scrub:blocked ({})", s.labels.join(", ")),
                });
                continue;
            }
            for label in s.labels {
                scrubbed.insert(label);
            }
            row.body = s.text;
        }
        // Opt-in noise scrub (#201 item 3): a record that is only chatter
        // is skipped rather than stored as an empty marker.
        if let Some(mode) = noise_mode {
            let s = anamn_core::scrub::scrub_noise(&row.body, mode);
            let reason = if s.noise_only {
                Some("noise:skipped")
            } else if mode == NoiseMode::Block && s.noise_hits() > 0 {
                Some("noise:blocked")
            } else {
                None
            };
            if let Some(reason) = reason {
                skipped.push(import_md::Skipped {
                    path: row.source.clone(),
                    reason: format!("{reason} ({})", s.noise.join(", ")),
                });
                continue;
            }
            for label in s.noise {
                noised.insert(label);
            }
            row.body = s.text;
        }
        to_store.push(row);
    }
    let mut imported: Vec<String> = Vec::new();
    let mut conflict_ids: Vec<String> = Vec::new();
    if !dry_run {
        for row in to_store {
            match store
                .remember(NewMemory {
                    id: Some(row.id),
                    body: row.body,
                    facets: row.facets,
                    tags: row.tags,
                    provenance: Some(row.provenance),
                    valid_from: None,
                    valid_to: None,
                })
                .map_err(Failure::new)?
            {
                WriteResult::Created(mem) => imported.push(mem.id),
                WriteResult::Conflict(c) => conflict_ids.push(c.id),
            }
        }
    }
    let skipped_json: Vec<serde_json::Value> = skipped
        .iter()
        .map(|s| serde_json::json!({"path": s.path, "reason": s.reason}))
        .collect();
    let report = serde_json::json!({
        "dry_run": dry_run,
        "entries": entries,
        "facets": facets,
        "imported": imported,
        "conflicts": conflict_ids.len(),
        "conflict_ids": conflict_ids,
        "skipped": skipped_json,
        "scrubbed": scrubbed.iter().copied().collect::<Vec<_>>(),
        "noise": noised.iter().copied().collect::<Vec<_>>(),
    });
    emit(json, &report, |r| {
        let mut out = format!(
            "import-hermes: {} entr{}, {} imported, {} conflicts, {} skipped{}",
            r["entries"].as_u64().unwrap_or(0),
            if r["entries"].as_u64() == Some(1) {
                "y"
            } else {
                "ies"
            },
            r["imported"].as_array().map(|a| a.len()).unwrap_or(0),
            r["conflicts"],
            r["skipped"].as_array().map(|a| a.len()).unwrap_or(0),
            if r["dry_run"] == serde_json::json!(true) {
                " (dry-run)"
            } else {
                ""
            }
        );
        if let Some(arr) = r["noise"].as_array() {
            let labels: Vec<&str> = arr.iter().filter_map(|v| v.as_str()).collect();
            if !labels.is_empty() {
                out.push_str(&format!(" (noise: {})", labels.join(", ")));
            }
        }
        // #194: name each skipped record and why.
        if let Some(arr) = r["skipped"].as_array() {
            for s in arr {
                out.push('\n');
                out.push_str(&format!(
                    "  skipped {}: {}",
                    s["path"].as_str().unwrap_or("?"),
                    s["reason"].as_str().unwrap_or("?")
                ));
            }
        }
        out
    });
    Ok(())
}
