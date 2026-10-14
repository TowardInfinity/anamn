//! `anamn doctor` (P5a slice 14): the local store health report. Body moved
//! verbatim from `main.rs` (#103).

use std::path::{Path, PathBuf};

use anamn_core::keystore::KeySource;
use anamn_core::store::Store;

use crate::{Failure, doctor_report, emit};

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
        // Packet 4 (#280): the lifecycle census, and how many memories the
        // next `maintain` pass would move (the dry run lists them). The line
        // is byte-identical to `profile`'s, so a reader can compare them.
        out.push_str(&format!(
            "\nlifecycle: working {}, episodic {}, long-term {} ({} would move on the next maintain pass)",
            r.lifecycle.working, r.lifecycle.episodic, r.lifecycle.long_term, r.lifecycle.would_move
        ));
        if let Some(at) = r.lifecycle.backfilled_at {
            // The `--as-of` boundary, visible without reading docs: this
            // store's tiers were derived at migration, so an instant before
            // it is answered by that derivation, not by a replay.
            out.push_str(&format!(
                "\nlifecycle backfilled: {at} (tiers derived at migration; --as-of before that instant answers the derived tier, not a replayed one)"
            ));
        }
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
        out.push_str(&format!("\nwiring: {}", wiring_line(&r.wiring)));
        out
    });
    Ok(())
}

/// One human line for the wiring report (#256): `pi wired`, `omp not-wired`,
/// `hermes foreign (…/config.yaml)`. Anything a user has to look at is named.
fn wiring_line(wiring: &serde_json::Value) -> String {
    let Some(harnesses) = wiring["harnesses"].as_array() else {
        return "unknown".to_string();
    };
    let mut parts = Vec::new();
    for h in harnesses {
        let name = h["name"].as_str().unwrap_or("?");
        let state = h["config_state"].as_str().unwrap_or("unknown");
        let mut part = format!("{name} {state}");
        if let Some(path) = h["config"].as_str()
            && state != "not-wired"
            && state != "absent"
        {
            part.push_str(&format!(" ({path})"));
        }
        if state == "wired"
            && let Some(c) = h["companion_state"].as_str()
            && c != "ours"
        {
            part.push_str(&format!(", companion {c}"));
        }
        parts.push(part);
    }
    if !wiring["record_readable"].as_bool().unwrap_or(true) {
        parts.push("record unreadable".to_string());
    }
    parts.join(", ")
}
