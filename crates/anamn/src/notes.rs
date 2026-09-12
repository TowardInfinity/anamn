//! Vault-side note checks for `doctor --vault` (read-only).
//!
//! Implements the note-contract checks against an Obsidian vault root:
//! dangling memory pointers, missing ids, oversize/CRLF files,
//! case collisions (fatal on Windows/macOS), and backslash wikilinks.
//! Never writes. Never follows symlinks.

use std::collections::HashMap;
use std::path::Path;

use anamn_core::store::{Error, Store};

use crate::import_md::MAX_FILE_BYTES;

/// Advisory findings for one vault root. All path lists are vault-relative
/// POSIX (`/`) strings, sorted for deterministic output.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct VaultReport {
    pub files_scanned: usize,
    pub unreadable: Vec<String>,
    pub dangling_pointers: Vec<String>,
    pub missing_anamn_ids: Vec<String>,
    pub pointer_drift: Vec<String>,
    pub oversize_notes: Vec<String>,
    pub crlf_notes: Vec<String>,
    pub case_collisions: Vec<String>,
    pub backslash_links: Vec<String>,
}

/// Check a vault root against the store. `root` must be a directory;
/// anything else is `Invalid` (fail-closed, never a partial report).
pub fn check_vault(root: &Path, store: &Store) -> Result<VaultReport, Error> {
    if !root.is_dir() {
        return Err(Error::Invalid(format!(
            "vault root is not a directory: {}",
            root.display()
        )));
    }
    let mut rep = VaultReport::default();
    let mut seen_lower: HashMap<String, String> = HashMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = std::fs::read_dir(&dir).map_err(Error::from)?;
        for entry in entries {
            let entry = entry.map_err(Error::from)?;
            let path = entry.path();
            // Never follow a swapped-in link out of the vault.
            if std::fs::symlink_metadata(&path)
                .map(|m| m.file_type().is_symlink())
                .unwrap_or(true)
            {
                continue;
            }
            if path.is_dir() {
                if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                    if !name.starts_with('.') {
                        stack.push(path);
                    }
                }
                continue;
            }
            if path.extension().and_then(|e| e.to_str()) != Some("md") {
                continue;
            }
            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                if name.starts_with('.') {
                    continue;
                }
            }
            check_file(root, &path, store, &mut rep, &mut seen_lower)?;
        }
    }
    for list in [
        &mut rep.unreadable,
        &mut rep.dangling_pointers,
        &mut rep.missing_anamn_ids,
        &mut rep.pointer_drift,
        &mut rep.oversize_notes,
        &mut rep.crlf_notes,
        &mut rep.case_collisions,
        &mut rep.backslash_links,
    ] {
        list.sort();
        list.dedup();
    }
    Ok(rep)
}

/// True when no memory with this id exists. Any other store error is a
/// real DB fault and propagates loudly instead of masquerading as a
/// dangling vault pointer.
fn is_missing(store: &Store, id: &str) -> Result<bool, Error> {
    match store.get(id) {
        Ok(_) => Ok(false),
        Err(Error::NotFound(_)) => Ok(true),
        Err(e) => Err(e),
    }
}

fn rel_posix(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .map(|p| {
            p.components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/")
        })
        .unwrap_or_else(|_| path.display().to_string())
}

fn check_file(
    root: &Path,
    path: &Path,
    store: &Store,
    rep: &mut VaultReport,
    seen_lower: &mut HashMap<String, String>,
) -> Result<(), Error> {
    let rel = rel_posix(root, path);
    let bytes = std::fs::read(path).map_err(Error::from)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        rep.oversize_notes.push(rel.clone());
    }
    if bytes.windows(2).any(|w| w == b"\r\n") {
        rep.crlf_notes.push(rel.clone());
    }
    let lowered = rel.to_lowercase();
    if let Some(first) = seen_lower.get(&lowered) {
        rep.case_collisions.push(first.clone());
        rep.case_collisions.push(rel.clone());
    } else {
        seen_lower.insert(lowered, rel.clone());
    }
    let text = match String::from_utf8(bytes) {
        Ok(t) => t,
        Err(_) => {
            rep.unreadable.push(rel);
            return Ok(());
        }
    };
    rep.files_scanned += 1;
    if has_backslash_wikilink(&text) {
        rep.backslash_links.push(rel.clone());
    }
    let (front_ids, fence) = parse_note_pointers(&text);
    match &front_ids {
        Some(ids) if !ids.is_empty() => {
            for id in ids {
                if is_missing(store, id)? {
                    rep.dangling_pointers.push(format!("{rel} -> {id}"));
                }
            }
        }
        _ => {
            rep.missing_anamn_ids.push(rel.clone());
        }
    }
    if let Some((fence_vault, fence_ids)) = fence {
        // Confine the fence target to the vault root: absolute paths and
        // `..` escapes are reported, never probed. `symlink_metadata`
        // (not `is_file`) so symlinked targets do not resolve outside.
        let confined = std::path::Path::new(&fence_vault);
        let escapes = confined.is_absolute()
            || confined
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir));
        if escapes {
            rep.dangling_pointers
                .push(format!("{rel} fence escapes vault -> {fence_vault}"));
        } else {
            let fence_path = root.join(&fence_vault);
            let is_plain_file = std::fs::symlink_metadata(&fence_path)
                .map(|m| m.file_type().is_file())
                .unwrap_or(false);
            if !is_plain_file {
                rep.dangling_pointers
                    .push(format!("{rel} fence -> {fence_vault}"));
            }
        }
        for id in &fence_ids {
            if is_missing(store, id)? {
                rep.dangling_pointers.push(format!("{rel} fence -> {id}"));
            }
        }
        if let Some(ids) = front_ids {
            let mut a = ids.clone();
            let mut b = fence_ids.clone();
            a.sort();
            b.sort();
            if a != b {
                rep.pointer_drift.push(rel.clone());
            }
        }
    }
    Ok(())
}

/// True when any `[[...]]` segment contains a backslash.
fn has_backslash_wikilink(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i] == b'[' && bytes[i + 1] == b'[' {
            if let Some(end) = text[i + 2..].find("]]") {
                if text[i + 2..i + 2 + end].contains('\\') {
                    return true;
                }
                i += 2 + end + 2;
                continue;
            }
            return false;
        }
        i += 1;
    }
    false
}

/// Parse `anamn_ids:` from the frontmatter block plus the optional
/// ` ```anamn ` fence (`vault:` + `ids:`) from `## Links`.
/// Returns (frontmatter ids or None when no frontmatter/ids key, fence).
/// Frontmatter `anamn_ids` (or None) plus the optional pointer fence.
type NotePointers = (Option<Vec<String>>, Option<(String, Vec<String>)>);

fn parse_note_pointers(text: &str) -> NotePointers {
    let mut front_ids: Option<Vec<String>> = None;
    let mut rest = text;
    if let Some(body) = text.strip_prefix("---") {
        if let Some(end) = body.find("\n---") {
            let front = &body[..end];
            rest = &body[end + 4..];
            for line in front.lines() {
                let line = line.trim();
                if let Some(val) = line.strip_prefix("anamn_ids:") {
                    front_ids = Some(parse_id_list(val.trim()));
                    break;
                }
            }
        }
    }
    let mut fence: Option<(String, Vec<String>)> = None;
    if let Some(start) = rest.find("```anamn") {
        let after = &rest[start + "```anamn".len()..];
        if let Some(end) = after.find("```") {
            let mut vault = String::new();
            let mut ids = Vec::new();
            for line in after[..end].lines() {
                let line = line.trim();
                if let Some(v) = line.strip_prefix("vault:") {
                    vault = v.trim().to_string();
                } else if let Some(v) = line.strip_prefix("ids:") {
                    ids = parse_id_list(v.trim());
                }
            }
            if !vault.is_empty() {
                fence = Some((vault, ids));
            }
        }
    }
    (front_ids, fence)
}

/// Parse `[a, b]` or `[]` (also tolerates a bare single id).
fn parse_id_list(val: &str) -> Vec<String> {
    let inner = val
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(val);
    inner
        .split(',')
        .map(|s| s.trim().trim_matches('"').trim_matches('\'').to_string())
        .filter(|s| !s.is_empty())
        .collect()
}
