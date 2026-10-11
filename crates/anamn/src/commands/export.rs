//! `anamn export` and `export-md` (P5a slice 6): the age-encrypted archive
//! and the shareable MEMORY.md projection. Moved verbatim (#103).

use std::path::PathBuf;

use anamn_core::portable;
use anamn_core::scrub::ScrubMode;
use anamn_core::store::{Error, Store};

use crate::{emit, Failure};

/// The `export` flags.
pub struct Options {
    pub out: Option<PathBuf>,
    pub plaintext: bool,
    pub confirm: bool,
}

/// Remind the operator that a file just written is unencrypted and will
/// outlive the command unless removed (#140).
fn shred_reminder(shown: &str) {
    eprintln!(
        "anamn: {shown} is unencrypted; remove it when done (shred -u {shown} on GNU/Linux, rm -P {shown} on macOS)"
    );
}
/// Export the live set: age-encrypted by default, plaintext only with
/// `--plaintext --confirm`.
pub fn run(store: &mut Store, opts: Options, json: bool) -> Result<(), Failure> {
    let Options {
        out,
        plaintext,
        confirm,
    } = opts;

    if plaintext {
        if !confirm {
            return Err(Failure {
                code: "invalid".to_string(),
                message: "invalid: refusing plaintext export without --confirm".to_string(),
            });
        }
        let text = portable::export_plaintext(store).map_err(Failure::new)?;
        match out {
            Some(path) => {
                let shown = path.display().to_string();
                anamn_core::fs::write_private_file(&path, text.as_bytes())
                    .map_err(Error::from)
                    .map_err(Failure::new)?;
                emit(
                    json,
                    &serde_json::json!({"format": "plaintext", "out": path}),
                    |_| format!("exported plaintext to {shown}"),
                );
                shred_reminder(&shown);
            }
            // Raw array to stdout; already machine-readable, so
            // --json adds nothing here. The reminder still goes to
            // stderr so a redirected file is not forgotten (#140).
            None => {
                println!("{text}");
                eprintln!(
                    "anamn: this plaintext export is unencrypted; delete any file it was redirected to when done"
                );
            }
        }
    } else {
        let passphrase = portable::export_passphrase().map_err(Failure::new)?;
        let bytes = portable::export_encrypted(store, &passphrase).map_err(Failure::new)?;
        match out {
            Some(path) => {
                let n = bytes.len();
                anamn_core::fs::write_private_file(&path, &bytes)
                    .map_err(Error::from)
                    .map_err(Failure::new)?;
                emit(
                    json,
                    &serde_json::json!({"format": "age", "bytes": n, "out": path}),
                    |_| format!("exported age archive ({} bytes) to {}", n, path.display()),
                );
            }
            None => {
                if json {
                    return Err(Failure {
                        code: "invalid".to_string(),
                        message: "invalid: --json needs --out for encrypted export".to_string(),
                    });
                }
                std::io::Write::write_all(&mut std::io::stdout(), &bytes)
                    .map_err(Error::from)
                    .map_err(Failure::new)?;
            }
        }
    }
    Ok(())
}

/// Write the deterministic MEMORY.md projection, optionally scrubbed.
pub fn markdown(
    store: &mut Store,
    out: Option<PathBuf>,
    scrub: Option<String>,
    json: bool,
) -> Result<(), Failure> {
    let mut md = portable::export_markdown(store).map_err(Failure::new)?;
    // Opt-in scrub of the shared markdown (P4e, #85). `export`
    // (the encrypted backup) never scrubs: a backup has to
    // round-trip exactly.
    let mut scrub_labels: Option<Vec<&'static str>> = None;
    if let Some(mode_str) = scrub.as_deref() {
        let mode = ScrubMode::parse(mode_str).ok_or_else(|| Failure {
            code: "invalid".to_string(),
            message: format!("unknown --scrub value `{mode_str}` (want redact|block)"),
        })?;
        let found = anamn_core::scrub::scrub(&md, mode);
        if !found.labels.is_empty() {
            if mode == ScrubMode::Block {
                return Err(Failure {
                    code: "scrubbed".to_string(),
                    message: format!(
                        "scrub: refusing to export {} secret(s): {}",
                        found.labels.len(),
                        found.labels.join(", ")
                    ),
                });
            }
            md = found.text;
        }
        scrub_labels = Some(found.labels);
    }
    match out {
        Some(path) => {
            let n = md.len();
            anamn_core::fs::write_private_file(&path, md.as_bytes())
                .map_err(Error::from)
                .map_err(Failure::new)?;
            let count = store.list_live().map_err(Failure::new)?.len();
            let mut report = serde_json::json!({
                "format": "memory-md", "memories": count, "bytes": n, "out": path
            });
            let mut note = String::new();
            if let Some(labels) = &scrub_labels {
                report["scrubbed"] = serde_json::json!(labels);
                if !labels.is_empty() {
                    note = format!(" (scrubbed: {})", labels.join(", "));
                }
            }
            emit(json, &report, |_| {
                format!(
                    "exported MEMORY.md ({count} memories) to {}{note}",
                    path.display()
                )
            });
        }
        // Raw markdown to stdout; already machine-readable, so
        // --json adds nothing here.
        None => {
            if json {
                return Err(Failure {
                    code: "invalid".to_string(),
                    message: "invalid: --json needs --out for MEMORY.md export".to_string(),
                });
            }
            if let Some(labels) = &scrub_labels {
                if !labels.is_empty() {
                    eprintln!("scrubbed: {}", labels.join(", "));
                }
            }
            print!("{md}");
        }
    }
    Ok(())
}
