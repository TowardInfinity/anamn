//! Markdown vault import. Never follows symlinks; every candidate is
//! canonicalized and confined to its walk root before reading.

use std::path::{Path, PathBuf};

use anamn_core::store::Error;

/// Per-file cap; larger files are skipped and counted, never fatal.
pub const MAX_FILE_BYTES: u64 = 256 * 1024;
/// Total budget per invocation; files past it are skipped as over-budget.
pub const MAX_TOTAL_BYTES: u64 = 8 * 1024 * 1024;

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
