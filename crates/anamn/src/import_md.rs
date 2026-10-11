//! Markdown vault import. Never follows symlinks; every candidate is
//! canonicalized and confined to its walk root before reading.

use std::path::{Path, PathBuf};

use anamn_core::store::Error;

/// Per-file cap; larger files are skipped and counted, never fatal.
pub const MAX_FILE_BYTES: u64 = 256 * 1024;
/// Total budget per invocation; files past it are skipped as over-budget.
pub const MAX_TOTAL_BYTES: u64 = 8 * 1024 * 1024;
/// Below this size a file stays one memory: splitting a small note into
/// fragments dilutes recall more than it helps (P2f, #207).
pub const SPLIT_MIN_BYTES: usize = 1200;

/// One importable piece of a markdown file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    /// Heading chain, outermost first. Empty for a preamble or for a file
    /// that was not split.
    pub chain: Vec<String>,
    /// Stable key for this section within its file: the heading chain, or
    /// `preamble`. A repeated chain gets a `#2`/`#3` suffix so two
    /// sections with the same heading never share one memory. Empty for a
    /// file that was not split (the file itself is the unit).
    pub key: String,
    /// The section text, including its own heading line.
    pub body: String,
}

/// `(level, title)` for an ATX heading line, else `None`. `#tag` (no
/// space) is not a heading; trailing `#`s are decoration.
fn atx_heading(line: &str) -> Option<(usize, &str)> {
    let hashes = line.chars().take_while(|c| *c == '#').count();
    if hashes == 0 || hashes > 6 {
        return None;
    }
    let rest = &line[hashes..];
    if !rest.starts_with(' ') && !rest.starts_with('\t') {
        return None;
    }
    let title = rest.trim().trim_end_matches('#').trim();
    if title.is_empty() {
        return None;
    }
    Some((hashes, title))
}

fn flush_section(chain: &[String], body: &mut String, out: &mut Vec<Section>) {
    if body.trim().is_empty() {
        body.clear();
    } else {
        out.push(Section {
            chain: chain.to_vec(),
            key: String::new(),
            body: std::mem::take(body),
        });
    }
}

/// A fence opening or closing line: three or more backticks or tildes.
/// The character and length matter — a four-backtick block may contain
/// three-backtick lines without closing.
fn fence_marker(line: &str) -> Option<(char, usize)> {
    let mut chars = line.chars();
    let marker = chars.next()?;
    if marker != '`' && marker != '~' {
        return None;
    }
    let len = 1 + chars.take_while(|c| *c == marker).count();
    if len < 3 {
        return None;
    }
    Some((marker, len))
}

/// Split markdown on ATX headings, keeping each section's heading chain.
/// Headings inside fenced code blocks (``` or ~~~) do not split. Content
/// before the first heading becomes a preamble section (empty chain).
pub fn split_sections(text: &str) -> Vec<Section> {
    let mut out: Vec<Section> = Vec::new();
    let mut chain: Vec<String> = Vec::new();
    let mut body = String::new();
    let mut open_fence: Option<(char, usize)> = None;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if let Some((marker, len)) = fence_marker(trimmed) {
            match open_fence {
                None => open_fence = Some((marker, len)),
                // Only a matching marker of at least the opening length
                // closes the block.
                Some((open, open_len)) if open == marker && len >= open_len => open_fence = None,
                Some(_) => {}
            }
            body.push_str(line);
            continue;
        }
        if open_fence.is_none() {
            if let Some((level, title)) = atx_heading(trimmed) {
                flush_section(&chain, &mut body, &mut out);
                chain.truncate(level - 1);
                chain.push(title.to_string());
                body.push_str(line);
                continue;
            }
        }
        body.push_str(line);
    }
    flush_section(&chain, &mut body, &mut out);
    out
}

/// Sections for one file: the whole text as one atomic section when the
/// file is small, when splitting is off, or when the headings yield a
/// single section.
pub fn sections_for(text: &str, split: bool) -> Vec<Section> {
    let whole = |t: &str| {
        vec![Section {
            chain: Vec::new(),
            key: String::new(),
            body: t.to_string(),
        }]
    };
    if !split || text.len() < SPLIT_MIN_BYTES {
        return whole(text);
    }
    let mut parts = split_sections(text);
    if parts.len() <= 1 {
        return whole(text);
    }
    // Keys must be unique within a file: two `# Notes` sections would
    // otherwise share an id and the second would conflict with the first
    // during the very first import.
    let mut seen: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for part in &mut parts {
        let base = if part.chain.is_empty() {
            "preamble".to_string()
        } else {
            part.chain.join("/")
        };
        let n = seen.entry(base.clone()).or_insert(0);
        *n += 1;
        part.key = if *n == 1 { base } else { format!("{base}#{n}") };
    }
    parts
}

pub struct Candidate {
    pub path: PathBuf,
    pub display: String,
    pub bytes: Vec<u8>,
}

pub struct Skipped {
    pub path: String,
    pub reason: String,
}

/// Collect readable markdown files under `inputs`. Directories walk
/// recursively. Returns `(candidates, skipped)`.
pub fn collect(inputs: &[PathBuf]) -> Result<(Vec<PathBuf>, Vec<Skipped>), Error> {
    let mut files = Vec::new();
    let mut skipped = Vec::new();
    for input in inputs {
        let meta = match std::fs::symlink_metadata(input) {
            Ok(m) => m,
            Err(_) => {
                skipped.push(Skipped {
                    path: input.display().to_string(),
                    reason: "unreadable".to_string(),
                });
                continue;
            }
        };
        if meta.file_type().is_symlink() {
            skipped.push(Skipped {
                path: input.display().to_string(),
                reason: "symlink".to_string(),
            });
            continue;
        }
        if !meta.file_type().is_file() && !meta.file_type().is_dir() {
            skipped.push(Skipped {
                path: input.display().to_string(),
                reason: "not-regular-file".to_string(),
            });
            continue;
        }
        let root = match input.canonicalize() {
            Ok(r) => r,
            Err(_) => {
                skipped.push(Skipped {
                    path: input.display().to_string(),
                    reason: "unreadable".to_string(),
                });
                continue;
            }
        };
        if root.is_dir() {
            walk_dir(&root, &root, &mut files, &mut skipped);
        } else {
            consider_file(&root, &root, &mut files, &mut skipped);
        }
    }
    Ok((files, skipped))
}

fn walk_dir(root: &Path, dir: &Path, files: &mut Vec<PathBuf>, skipped: &mut Vec<Skipped>) {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => {
            skipped.push(Skipped {
                path: dir.display().to_string(),
                reason: "unreadable-dir".to_string(),
            });
            return;
        }
    };
    for entry in entries {
        let entry = match entry {
            Ok(e) => e,
            Err(_) => {
                skipped.push(Skipped {
                    path: dir.display().to_string(),
                    reason: "unreadable-entry".to_string(),
                });
                continue;
            }
        };
        let path = entry.path();
        let ftype = match entry.file_type() {
            Ok(t) => t,
            Err(_) => {
                skipped.push(Skipped {
                    path: path.display().to_string(),
                    reason: "unreadable".to_string(),
                });
                continue;
            }
        };
        if ftype.is_symlink() {
            skipped.push(Skipped {
                path: path.display().to_string(),
                reason: "symlink".to_string(),
            });
            continue;
        }
        if ftype.is_dir() {
            match path.canonicalize() {
                Ok(c) if c.starts_with(root) => walk_dir(root, &c, files, skipped),
                _ => skipped.push(Skipped {
                    path: path.display().to_string(),
                    reason: "outside-root".to_string(),
                }),
            }
            continue;
        }
        if ftype.is_file() {
            consider_file(root, &path, files, skipped);
        } else {
            skipped.push(Skipped {
                path: path.display().to_string(),
                reason: "not-regular-file".to_string(),
            });
        }
    }
}

fn consider_file(root: &Path, path: &Path, files: &mut Vec<PathBuf>, skipped: &mut Vec<Skipped>) {
    let display = path.display().to_string();
    if path.extension().and_then(|e| e.to_str()) != Some("md") {
        skipped.push(Skipped {
            path: display,
            reason: "not-markdown".to_string(),
        });
        return;
    }
    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
        if name.starts_with('.') {
            skipped.push(Skipped {
                path: display,
                reason: "dotfile".to_string(),
            });
            return;
        }
    }
    let canon = match path.canonicalize() {
        Ok(c) => c,
        Err(_) => {
            skipped.push(Skipped {
                path: display,
                reason: "unreadable".to_string(),
            });
            return;
        }
    };
    if !canon.starts_with(root) {
        skipped.push(Skipped {
            path: display,
            reason: "outside-root".to_string(),
        });
        return;
    }
    files.push(canon);
}

/// Basename sanitized for provenance (`import:<name>`): no separators,
/// no control characters (a file name cannot contain `/` or NUL by OS).
pub fn provenance_name(path: &Path) -> String {
    path.file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("note")
        .chars()
        .filter(|c| *c != ':' && !c.is_control())
        .collect::<String>()
}

/// Stable id for a source path (FNV-1a hex). Char-mapping collides
/// (`b-c.md` vs `b_c.md`); a hash does not.
pub fn stable_id(path: &Path) -> String {
    stable_id_str(&path.to_string_lossy())
}

/// Stable id for an arbitrary normalized path string (e.g. vault-relative POSIX).
pub fn stable_id_str(s: &str) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("import-{h:016x}")
}

/// Convert a file path to a vault-relative POSIX path if within `vault_root`.
pub fn vault_relative_posix(vault_root: &Path, file_path: &Path) -> Option<String> {
    let root = vault_root
        .canonicalize()
        .ok()
        .unwrap_or_else(|| vault_root.to_path_buf());
    let file = file_path
        .canonicalize()
        .ok()
        .unwrap_or_else(|| file_path.to_path_buf());
    file.strip_prefix(&root).ok().map(|rel| {
        rel.components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/")
    })
}

/// Read and validate one file against the remaining budget. Returns the
/// candidate or the skip reason; deducts accepted bytes from `budget`.
pub fn read_candidate(path: &Path, budget: &mut u64) -> Result<Candidate, Skipped> {
    let display = path.display().to_string();
    let skip = |reason: &str| Skipped {
        path: display.clone(),
        reason: reason.to_string(),
    };
    // Re-check immediately before read: closes the collect/read TOCTOU
    // symlink swap (fail closed on any doubt).
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_file() && !m.file_type().is_symlink() => {}
        _ => return Err(skip("not-regular-file")),
    }
    let bytes = std::fs::read(path).map_err(|_| skip("unreadable"))?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(skip(&format!("too-large ({} bytes)", bytes.len())));
    }
    if bytes.len() as u64 > *budget {
        return Err(skip("over-budget"));
    }
    if bytes.contains(&0) {
        return Err(skip("nul-bytes"));
    }
    let text = String::from_utf8(bytes).map_err(|_| skip("non-utf8"))?;
    if text.trim().is_empty() {
        return Err(skip("empty"));
    }
    *budget -= text.len() as u64;
    Ok(Candidate {
        path: path.to_path_buf(),
        display,
        bytes: text.into_bytes(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atx_heading_needs_a_space_and_a_title() {
        assert_eq!(atx_heading("# Title"), Some((1, "Title")));
        assert_eq!(atx_heading("### Deep ##"), Some((3, "Deep")));
        assert_eq!(atx_heading("#tag"), None, "a hashtag is not a heading");
        assert_eq!(atx_heading("####### too deep"), None);
        assert_eq!(atx_heading("# "), None, "no title");
        assert_eq!(atx_heading("plain text"), None);
    }

    #[test]
    fn split_sections_keeps_the_heading_chain_and_skips_code_fences() {
        let text = "preamble line
                    # Alpha
                    alpha body
                    ## Inner
                    inner body
                    ```
                    # not a heading
                    ```
                    # Beta
                    beta body
";
        let sections = split_sections(text);
        let chains: Vec<Vec<String>> = sections.iter().map(|s| s.chain.clone()).collect();
        assert_eq!(
            chains,
            vec![
                Vec::<String>::new(),
                vec!["Alpha".to_string()],
                vec!["Alpha".to_string(), "Inner".to_string()],
                vec!["Beta".to_string()],
            ]
        );
        assert!(sections[0].body.contains("preamble line"));
        assert!(sections[1].body.contains("# Alpha"));
        assert!(
            sections[2].body.contains("# not a heading"),
            "the fenced body stays with its section: {}",
            sections[2].body
        );
        assert!(sections[3].body.contains("# Beta"));
    }

    #[test]
    fn nested_fences_do_not_split() {
        let text = "````\n```\n# still code\n```\n````\n# Real\nbody\n";
        let sections = split_sections(text);
        let chains: Vec<Vec<String>> = sections.iter().map(|s| s.chain.clone()).collect();
        assert_eq!(chains.len(), 2, "{chains:?}");
        assert!(
            sections[0].body.contains("# still code"),
            "{:#?}",
            sections[0].body
        );
        assert_eq!(sections[1].chain, vec!["Real".to_string()]);
    }

    #[test]
    fn repeated_heading_chains_get_distinct_keys() {
        let text = format!(
            "# Notes\n{}\n# Notes\n{}\n",
            "a\n".repeat(SPLIT_MIN_BYTES),
            "b\n".repeat(10)
        );
        let sections = sections_for(&text, true);
        assert_eq!(sections.len(), 2);
        assert_eq!(sections[0].key, "Notes");
        assert_eq!(sections[1].key, "Notes#2");
    }

    #[test]
    fn sections_for_keeps_small_files_and_no_split_atomic() {
        let small = "# One
body
# Two
more
";
        assert_eq!(sections_for(small, true).len(), 1, "small stays atomic");
        assert!(sections_for(small, true)[0].chain.is_empty());
        let big = format!(
            "# One
{}
# Two
{}
",
            "a".repeat(SPLIT_MIN_BYTES),
            "b".repeat(100)
        );
        assert_eq!(sections_for(&big, true).len(), 2, "big splits");
        assert_eq!(
            sections_for(&big, false).len(),
            1,
            "--no-split keeps one memory"
        );
    }
}
