//! `anamn doctor` (P5a slice 14): the local store health report. Body moved
//! verbatim from `main.rs` (#103).

use std::path::{Path, PathBuf};

use anamn_core::keystore::KeySource;
use anamn_core::store::Store;

use crate::{doctor_report, emit, Failure};

/// Report store health, optionally with vault-side note checks.
pub fn run(
    store: &Store,
    path: &Path,
    key_source: KeySource,
    vault: Option<PathBuf>,
    rebuild_fts: bool,
    rebuild_sketches: bool,
    json: bool,
) -> Result<(), Failure> {
    let report = doctor_report(
        path,
        store,
        key_source.name(),
        vault,
        rebuild_fts,
        rebuild_sketches,
    )
    .map_err(Failure::new)?;
    emit(json, &report, |r| {
        let mut out = format!(
            "db: {}\njournal_mode: {}\nfile_mode: {}\nkey_source: {}\ninstall_method: {}\nmemories_live: {}\ndb_bytes: {}\nversions: {} conflicts_open: {} sync_applied: {} fts_rows: {}",
            r.db_path,
            r.journal_mode,
            r.file_mode,
            r.key_source,
            r.install_method,
            r.memories_live,
            r.db_bytes,
            r.rows.versions,
            r.rows.conflicts_open,
            r.rows.sync_applied,
            r.rows.fts_rows
        );
        if let Some(n) = r.sketches_rebuilt {
            out.push_str(&format!("\nsketches_rebuilt: {n}"));
        }
        if let Some(v) = r.vault.as_ref() {
            out.push_str(&format!(
                "\nvault: {} files, {} dangling, {} missing-ids, {} drift, {} oversize, {} crlf, {} case-collisions, {} backslash-links, {} unreadable",
                v.files_scanned,
                v.dangling_pointers.len(),
                v.missing_anamn_ids.len(),
                v.pointer_drift.len(),
                v.oversize_notes.len(),
                v.crlf_notes.len(),
                v.case_collisions.len(),
                v.backslash_links.len(),
                v.unreadable.len()
            ));
        }
        out
    });
    Ok(())
}
