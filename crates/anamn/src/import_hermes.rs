//! Quarantine-import of Hermes L1 (`MEMORY.md`/`USER.md`) and OMH records
//! (#59).
//!
//! Rows land with `import:` provenance, so the store files them in the
//! Imported (quarantine) tier: `search` shows them down-ranked, `context`
//! excludes them until `promote`. Ids are stable per source, so re-imports
//! conflict instead of duplicating. Symlinks are never followed and input
//! kinds are validated (L1 = `MEMORY.md`/`USER.md`; OMH = `*.json` records).
//! Parsing is local — no network, no provider.

use std::path::{Path, PathBuf};

use crate::import_md::{stable_id_str, Skipped};

/// Hermes joins L1 entries on this exact delimiter (Hermes'
/// `ENTRY_DELIMITER`), so a bare `§` inside an entry survives.
const L1_DELIMITER: &str = "\n§\n";

/// One row proposed for import.
pub struct Pending {
    pub id: String,
    pub body: String,
    pub facets: Vec<String>,
    pub tags: Vec<String>,
    pub provenance: String,
    /// Source label for reports (file name or record id).
    pub source: String,
}

/// Facet for an L1 file name, or `None` when the name is not an L1 store.
fn l1_facet(name: &str) -> Option<&'static str> {
    match name {
        "MEMORY.md" => Some("convention"),
        "USER.md" => Some("preference"),
        _ => None,
    }
}

/// L1 files an input path names: the `MEMORY.md`/`USER.md` file itself, or
/// a directory holding either/both. Unknown names are refused so a session
/// transcript or a log cannot be fed in by accident.
fn l1_files(input: &Path) -> Result<Vec<(PathBuf, &'static str)>, String> {
    let meta = std::fs::symlink_metadata(input).map_err(|e| format!("{}: {e}", input.display()))?;
    if meta.file_type().is_symlink() {
        return Err(format!("refusing symlink: {}", input.display()));
    }
    if meta.is_dir() {
        let mut out = Vec::new();
        for fname in ["MEMORY.md", "USER.md"] {
            let f = input.join(fname);
            if f.exists() {
                if let Some(facet) = l1_facet(fname) {
                    out.push((f, facet));
                }
            }
        }
        if out.is_empty() {
            return Err(format!("no MEMORY.md or USER.md under {}", input.display()));
        }
        return Ok(out);
    }
    let name = input
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string();
    let facet = l1_facet(&name)
        .ok_or_else(|| format!("refusing input kind `{name}`: expected MEMORY.md or USER.md"))?;
    Ok(vec![(input.to_path_buf(), facet)])
}

/// Parse Hermes L1 entries from `input`. Returns `(pending, skipped)`.
pub fn collect_l1(input: &Path) -> Result<(Vec<Pending>, Vec<Skipped>), String> {
    let mut pending = Vec::new();
    let mut skipped = Vec::new();
    for (file, facet) in l1_files(input)? {
        let meta =
            std::fs::symlink_metadata(&file).map_err(|e| format!("{}: {e}", file.display()))?;
        if meta.file_type().is_symlink() {
            skipped.push(Skipped {
                path: file.display().to_string(),
                reason: "symlink".to_string(),
            });
            continue;
        }
        let raw = std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
        let name = file
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("l1")
            .to_string();
        for section in raw.split(L1_DELIMITER) {
            let text = section.trim();
            if text.is_empty() {
                continue;
            }
            pending.push(Pending {
                id: stable_id_str(&format!("hermes-l1:{name}:{text}")),
                body: text.to_string(),
                facets: vec![facet.to_string()],
                tags: vec!["hermes-l1".to_string()],
                provenance: format!("import:hermes-l1:{name}"),
                source: name.clone(),
            });
        }
    }
    Ok((pending, skipped))
}

/// Parse an OMH records directory. Volatile-retention records are skipped
/// unless `include_volatile`; non-approved records and the index are skipped.
pub fn collect_omh(
    dir: &Path,
    include_volatile: bool,
) -> Result<(Vec<Pending>, Vec<Skipped>), String> {
    let meta = std::fs::symlink_metadata(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    if meta.file_type().is_symlink() {
        return Err(format!("refusing symlink: {}", dir.display()));
    }
    if !meta.is_dir() {
        return Err(format!("OMH input must be a directory: {}", dir.display()));
    }
    let mut pending = Vec::new();
    let mut skipped = Vec::new();
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    entries.sort();
    for path in entries {
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string();
        if !name.ends_with(".json") || name == "index.json" {
            continue;
        }
        match std::fs::symlink_metadata(&path) {
            Ok(m) if m.is_file() && !m.file_type().is_symlink() => {}
            _ => {
                skipped.push(Skipped {
                    path: name,
                    reason: "not-a-regular-file".to_string(),
                });
                continue;
            }
        }
        let raw = match std::fs::read_to_string(&path) {
            Ok(s) => s,
            Err(e) => {
                skipped.push(Skipped {
                    path: name,
                    reason: format!("unreadable: {e}"),
                });
                continue;
            }
        };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) else {
            skipped.push(Skipped {
                path: name,
                reason: "not-json".to_string(),
            });
            continue;
        };
        // Approval gate: only approved records are eligible.
        if let Some(rs) = v.get("review_status").and_then(|x| x.as_str()) {
            if rs != "approved" {
                skipped.push(Skipped {
                    path: name,
                    reason: format!("review_status={rs}"),
                });
                continue;
            }
        }
        if let Some(adm) = v.get("admission").and_then(|x| x.as_str()) {
            if !adm.starts_with("approved") {
                skipped.push(Skipped {
                    path: name,
                    reason: format!("admission={adm}"),
                });
                continue;
            }
        }
        let retention = v
            .get("retention")
            .and_then(|x| x.as_str())
            .unwrap_or("standard");
        if retention == "volatile" && !include_volatile {
            skipped.push(Skipped {
                path: name,
                reason: "volatile".to_string(),
            });
            continue;
        }
        // Text field: the v1 record carries `summary`; tolerate common
        // alternates so a schema bump does not silently drop every row.
        let text = ["summary", "content", "title"]
            .iter()
            .find_map(|k| v.get(*k).and_then(|x| x.as_str()))
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let Some(text) = text else {
            skipped.push(Skipped {
                path: name,
                reason: "no-text".to_string(),
            });
            continue;
        };
        let record_type = v
            .get("record_type")
            .and_then(|x| x.as_str())
            .unwrap_or("fact");
        let id_seed = match v.get("record_id").and_then(|x| x.as_str()) {
            Some(rid) => format!("omh:{rid}"),
            None => format!("omh:{name}:{text}"),
        };
        pending.push(Pending {
            id: stable_id_str(&id_seed),
            body: text.to_string(),
            facets: vec!["project".to_string()],
            tags: vec![format!("omh:{record_type}")],
            provenance: "import:omh".to_string(),
            source: name,
        });
    }
    Ok((pending, skipped))
}
