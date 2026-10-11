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

/// Supported note types under the note contract.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum NoteType {
    Decision,
    Flow,
    Ref,
    Note,
}

impl NoteType {
    pub fn as_str(&self) -> &'static str {
        match self {
            NoteType::Decision => "decision",
            NoteType::Flow => "flow",
            NoteType::Ref => "ref",
            NoteType::Note => "note",
        }
    }

    pub fn subfolder(&self) -> &'static str {
        match self {
            NoteType::Decision => "decisions",
            NoteType::Flow => "flow",
            NoteType::Ref => "refs",
            NoteType::Note => "notes",
        }
    }
}

/// Report of scaffolding created by `anamn notes init`.
#[derive(Debug, Clone, serde::Serialize)]
pub struct NotesInitReport {
    pub project: String,
    pub root: String,
    pub created_dirs: Vec<String>,
    pub created_files: Vec<String>,
}

/// Report of note created by `anamn notes new`.
#[derive(Debug, Clone, serde::Serialize)]
pub struct NotesNewReport {
    pub path: String,
    pub vault_rel: String,
    pub note_type: NoteType,
    pub title: String,
    pub project: String,
}

/// Initialize the standard project folder structure (decisions, flow, refs, notes).
pub fn init_project(
    target_dir: &Path,
    project_name: Option<&str>,
) -> Result<NotesInitReport, Error> {
    let project = match project_name {
        Some(p) => sanitize_slug(p),
        None => target_dir
            .file_name()
            .and_then(|n| n.to_str())
            .map(sanitize_slug)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "project".to_string()),
    };

    if project.is_empty() {
        return Err(Error::Invalid("invalid empty project name".to_string()));
    }

    let proj_dir = if target_dir
        .file_name()
        .and_then(|n| n.to_str())
        .map(|s| s.to_lowercase())
        == Some(project.clone())
    {
        target_dir.to_path_buf()
    } else {
        target_dir.join(&project)
    };

    let mut created_dirs = Vec::new();
    let mut created_files = Vec::new();

    for folder in ["decisions", "flow", "refs", "notes"] {
        let d = proj_dir.join(folder);
        if !d.exists() {
            std::fs::create_dir_all(&d).map_err(Error::from)?;
            created_dirs.push(folder.to_string());
        }
    }

    let readme_path = proj_dir.join("README.md");
    if !readme_path.exists() {
        let today = utc_today_ymd();
        let readme_content = format!(
            "---\ntitle: {project}\ntype: note\nproject: {project}\nstatus: active\ndate: {today}\nupdated: {today}\nfacets: [project]\ntags: [{project}]\nanamn_ids: []\n---\n# {project}\n> TL;DR: Project notes and architectural memory for {project}.\n\n## Overview\nProject overview and index.\n\n## Links\n```anamn\nvault: {project}/README.md\nids: []\n```\n"
        );
        std::fs::write(&readme_path, readme_content).map_err(Error::from)?;
        created_files.push("README.md".to_string());
    }

    Ok(NotesInitReport {
        project,
        root: proj_dir.display().to_string(),
        created_dirs,
        created_files,
    })
}

/// Create a new compliant markdown note under the given vault directory.
pub fn new_note(
    vault_root: &Path,
    project_name: Option<&str>,
    note_type: NoteType,
    title: &str,
    custom_facets: &[String],
    custom_tags: &[String],
) -> Result<NotesNewReport, Error> {
    if !vault_root.is_dir() {
        return Err(Error::Invalid(format!(
            "vault root is not a directory: {}",
            vault_root.display()
        )));
    }
    let trimmed_title = title.trim();
    if trimmed_title.is_empty() {
        return Err(Error::Invalid("note title cannot be empty".to_string()));
    }

    let slug = sanitize_slug(trimmed_title);
    if slug.is_empty() {
        return Err(Error::Invalid(format!(
            "title produces empty slug: {trimmed_title}"
        )));
    }

    let today = utc_today_ymd();
    let project = project_name
        .map(sanitize_slug)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "project".to_string());

    let filename = match note_type {
        NoteType::Decision | NoteType::Flow => format!("{today}-{slug}.md"),
        NoteType::Ref | NoteType::Note => format!("{slug}.md"),
    };

    let rel_subfolder = format!("{}/{}", project, note_type.subfolder());
    let target_folder = vault_root.join(&rel_subfolder);
    if !target_folder.exists() {
        std::fs::create_dir_all(&target_folder).map_err(Error::from)?;
    }

    let target_file = target_folder.join(&filename);
    if target_file.exists() {
        return Err(Error::Invalid(format!(
            "note file already exists: {}",
            target_file.display()
        )));
    }

    let vault_rel = format!("{rel_subfolder}/{filename}");

    let mut facets = if custom_facets.is_empty() {
        vec![match note_type {
            NoteType::Decision => "project",
            NoteType::Flow => "project",
            NoteType::Ref => "tech",
            NoteType::Note => "idea",
        }
        .to_string()]
    } else {
        custom_facets.to_vec()
    };
    facets.sort();
    facets.dedup();

    let mut tags = vec![project.clone()];
    for t in custom_tags {
        let clean = sanitize_slug(t);
        if !clean.is_empty() && !tags.contains(&clean) {
            tags.push(clean);
        }
    }
    if tags.len() > 5 {
        tags.truncate(5);
    }

    let facets_str = format!("[{}]", facets.join(", "));
    let tags_str = format!("[{}]", tags.join(", "));

    let body = match note_type {
        NoteType::Decision => format!(
            "---\ntitle: {trimmed_title}\ntype: decision\nproject: {project}\nstatus: active\ndate: {today}\nupdated: {today}\nfacets: {facets_str}\ntags: {tags_str}\nanamn_ids: []\n---\n# {trimmed_title}\n> TL;DR: Concise summary of decision (<=280 chars).\n\n## Context\nBackground and rationale.\n\n## Decision\nImperative statement of decision.\n\n## Alternatives considered\n- Alternative 1: Trade-off.\n\n## Consequences\n- Positive / negative impacts.\n\n## Links\n```anamn\nvault: {vault_rel}\nids: []\n```\n"
        ),
        NoteType::Flow => format!(
            "---\ntitle: {trimmed_title}\ntype: flow\nproject: {project}\nstatus: active\ndate: {today}\nupdated: {today}\nfacets: {facets_str}\ntags: {tags_str}\nanamn_ids: []\n---\n# {trimmed_title}\n> TL;DR: Daily log / current flow state.\n\n## State\nActive progress.\n\n## Next steps\n- [ ] Task 1\n\n## Log\n- {today}: Work started.\n\n## Links\n```anamn\nvault: {vault_rel}\nids: []\n```\n"
        ),
        NoteType::Ref => format!(
            "---\ntitle: {trimmed_title}\ntype: ref\nproject: {project}\nstatus: active\ndate: {today}\nupdated: {today}\nfacets: {facets_str}\ntags: {tags_str}\nanamn_ids: []\n---\n# {trimmed_title}\n> TL;DR: Reference spec or documentation summary.\n\n## Summary\nKey points for memory indexing.\n\n## Details\nFull specifications.\n\n## Sources\n- Documentation link\n\n## Links\n```anamn\nvault: {vault_rel}\nids: []\n```\n"
        ),
        NoteType::Note => format!(
            "---\ntitle: {trimmed_title}\ntype: note\nproject: {project}\nstatus: active\ndate: {today}\nupdated: {today}\nfacets: {facets_str}\ntags: {tags_str}\nanamn_ids: []\n---\n# {trimmed_title}\n> TL;DR: Fleeting note / idea.\n\n## Note\nObservations.\n\n## Relations\nConnections to other systems.\n\n## Open questions\n- Question 1\n\n## Links\n```anamn\nvault: {vault_rel}\nids: []\n```\n"
        ),
    };

    std::fs::write(&target_file, body).map_err(Error::from)?;

    Ok(NotesNewReport {
        path: target_file.display().to_string(),
        vault_rel,
        note_type,
        title: trimmed_title.to_string(),
        project,
    })
}

/// Turn an arbitrary string into a lowercase ASCII kebab-case slug.
fn sanitize_slug(s: &str) -> String {
    let mut slug = String::with_capacity(s.len());
    let mut prev_dash = false;
    for c in s.chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c.to_ascii_lowercase());
            prev_dash = false;
        } else if (c == '-' || c == '_' || c.is_whitespace()) && !prev_dash && !slug.is_empty() {
            slug.push('-');
            prev_dash = true;
        }
    }
    if slug.ends_with('-') {
        slug.pop();
    }
    slug
}

/// Format current UTC date as `YYYY-MM-DD` without adding third-party date dependencies.
fn utc_today_ymd() -> String {
    let secs = anamn_core::store::now_secs();
    let days = secs.div_euclid(86400);
    // Gregorian cycle algorithm (Hinnant/Neri-Schneider)
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let mut y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    if m <= 2 {
        y += 1;
    }
    format!("{y:04}-{m:02}-{d:02}")
}

/// Report of note pointer backfill by `anamn notes link`.
#[derive(Debug, Clone, serde::Serialize)]
pub struct NotesLinkReport {
    pub path: String,
    pub vault_rel: String,
    pub added_ids: Vec<String>,
    pub all_ids: Vec<String>,
}

/// Link an existing memory ID into a note's frontmatter (`anamn_ids`)
/// and pointer fence (`## Links`), safely updating without altering body text.
pub fn link_note_id(
    vault_root: &Path,
    note_path: &Path,
    ids_to_add: &[String],
) -> Result<NotesLinkReport, Error> {
    if ids_to_add.is_empty() {
        return Err(Error::Invalid("no memory ids provided to link".to_string()));
    }
    // Parity with the read path (`check_vault`): this is the one command
    // that mutates a note, so it refuses the escapes the reader refuses.
    // `..` is rejected outright; an absolute path is allowed only when it
    // resolves inside the vault; a symlinked note is never followed.
    if note_path
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(Error::Invalid(format!(
            "notes link: note path must not contain '..' ({}); pass a vault-relative path",
            note_path.display()
        )));
    }
    let vault_canon = std::fs::canonicalize(vault_root).map_err(Error::from)?;
    let full_path = if note_path.is_relative() {
        vault_root.join(note_path)
    } else {
        note_path.to_path_buf()
    };

    let meta = std::fs::symlink_metadata(&full_path)
        .map_err(|_| Error::Invalid(format!("note file not found: {}", full_path.display())))?;
    if meta.file_type().is_symlink() {
        return Err(Error::Invalid(format!(
            "notes link: refusing symlinked note ({}); link a plain file inside the vault",
            full_path.display()
        )));
    }
    if !meta.is_file() {
        return Err(Error::Invalid(format!(
            "note file not found: {}",
            full_path.display()
        )));
    }
    let full_canon = std::fs::canonicalize(&full_path).map_err(Error::from)?;
    if !full_canon.starts_with(&vault_canon) {
        return Err(Error::Invalid(format!(
            "notes link: note path escapes the vault ({}); the vault root is {}",
            note_path.display(),
            vault_root.display()
        )));
    }

    let rel = rel_posix(vault_root, &full_path);
    let bytes = std::fs::read(&full_path).map_err(Error::from)?;
    let text = String::from_utf8(bytes)
        .map_err(|_| Error::Invalid(format!("note is not valid UTF-8: {}", full_path.display())))?;

    let (updated_text, all_ids) = update_note_ids(&text, ids_to_add).ok_or_else(|| {
        Error::Invalid(format!(
            "note does not have standard frontmatter with anamn_ids: {}",
            full_path.display()
        ))
    })?;

    std::fs::write(&full_path, updated_text).map_err(Error::from)?;

    Ok(NotesLinkReport {
        path: full_path.display().to_string(),
        vault_rel: rel,
        added_ids: ids_to_add.to_vec(),
        all_ids,
    })
}

fn update_note_ids(text: &str, ids_to_add: &[String]) -> Option<(String, Vec<String>)> {
    let has_crlf = text.starts_with("---\r\n");
    let newline = if has_crlf { "\r\n" } else { "\n" };
    let sep = if has_crlf { "\r\n---\r\n" } else { "\n---\n" };

    let rest = if has_crlf {
        text.strip_prefix("---\r\n")?
    } else {
        text.strip_prefix("---\n")?
    };

    let end = rest.find(sep)?;
    let fm_body = &rest[..end];
    let body = &rest[end + sep.len()..];

    let mut new_fm_lines = Vec::new();
    let mut replaced_fm = false;
    let mut all_ids = Vec::new();

    for line in fm_body.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("anamn_ids:") {
            let mut ids = parse_id_list(trimmed.strip_prefix("anamn_ids:").unwrap_or("").trim());
            for id in ids_to_add {
                if !ids.contains(id) {
                    ids.push(id.clone());
                }
            }
            all_ids = ids.clone();
            new_fm_lines.push(format!("anamn_ids: [{}]", ids.join(", ")));
            replaced_fm = true;
        } else {
            new_fm_lines.push(line.to_string());
        }
    }
    if !replaced_fm {
        return None;
    }

    let mut new_body = body.to_string();
    if let Some(start) = new_body.find("```anamn") {
        let after = &new_body[start + "```anamn".len()..];
        if let Some(end) = after.find("```") {
            let fence_block = &after[..end];
            let mut new_fence_lines = Vec::new();
            for line in fence_block.lines() {
                let trimmed = line.trim();
                if trimmed.starts_with("ids:") {
                    let mut ids = parse_id_list(trimmed.strip_prefix("ids:").unwrap_or("").trim());
                    for id in ids_to_add {
                        if !ids.contains(id) {
                            ids.push(id.clone());
                        }
                    }
                    new_fence_lines.push(format!("ids: [{}]", ids.join(", ")));
                } else if !trimmed.is_empty() {
                    new_fence_lines.push(line.to_string());
                }
            }
            let reconstructed_fence = format!("{}{newline}", new_fence_lines.join(newline));
            new_body = format!(
                "{}```anamn{newline}{reconstructed_fence}{}",
                &new_body[..start],
                &after[end..]
            );
        }
    }

    let reconstructed_note = format!(
        "---{newline}{}{newline}---{newline}{new_body}",
        new_fm_lines.join(newline)
    );
    Some((reconstructed_note, all_ids))
}
