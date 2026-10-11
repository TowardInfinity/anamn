//! `anamn notes` (P5a slice 10): vault-file operations that need neither the
//! encrypted store nor the key. Moved from `main.rs` (#103).

use anamn_core::store::{self, Error, Store};

use crate::{emit, notes, Failure, NotesAction};

/// Dispatch `anamn notes`. None of these open the encrypted store for their
/// own sake: `link` verifies ids opportunistically, and only when that is
/// free (a key already in the environment and a store that exists).
pub fn run(action: &NotesAction, json: bool) -> Result<(), Failure> {
    match action {
        NotesAction::Init { dir, project } => {
            let rep = notes::init_project(dir, project.as_deref()).map_err(Failure::new)?;
            emit(json, &rep, |r| {
                format!(
                        "initialized notes structure for '{}' at {}\ncreated folders: {}\ncreated files: {}",
                        r.project,
                        r.root,
                        if r.created_dirs.is_empty() { "none (already present)".to_string() } else { r.created_dirs.join(", ") },
                        if r.created_files.is_empty() { "none".to_string() } else { r.created_files.join(", ") }
                    )
            });
            Ok(())
        }
        NotesAction::New {
            note_type,
            title,
            vault,
            project,
            facets,
            tags,
        } => {
            let rep = notes::new_note(vault, project.as_deref(), *note_type, title, facets, tags)
                .map_err(Failure::new)?;
            emit(json, &rep, |r| {
                format!("created {} note: {}", r.note_type.as_str(), r.vault_rel)
            });
            Ok(())
        }
        NotesAction::Link { note, ids, vault } => {
            // Verify the ids when that is free: an existing store and
            // a key already in the environment. `notes link` is
            // documented to need neither, so it must not create a store
            // as a side effect and must not touch the OS keystore (which
            // can prompt) - a missing store or key simply skips the
            // check (W6 review).
            if store::key_from_env().is_some() {
                if let Ok(path) = Store::default_path() {
                    if path.exists() {
                        if let Ok((store, _)) = Store::open_with_resolved_key(&path) {
                            let unknown: Vec<&str> = ids
                                .iter()
                                .filter(|id| match store.get(id) {
                                    Ok(m) => m.tombstone,
                                    Err(Error::NotFound(_)) => true,
                                    // A busy or corrupt store is not a
                                    // verdict about the id: stay quiet.
                                    Err(_) => false,
                                })
                                .map(String::as_str)
                                .collect();
                            if !unknown.is_empty() {
                                eprintln!(
                                        "anamn: warning: no live memory with id {} (linked anyway; the note will point at a missing or tombstoned memory)",
                                        unknown.join(", ")
                                    );
                            }
                        }
                    }
                }
            }
            let rep = notes::link_note_id(vault, note, ids).map_err(Failure::new)?;
            emit(json, &rep, |r| {
                format!(
                    "linked [{}] to note {}: total [{}]",
                    r.added_ids.join(", "),
                    r.vault_rel,
                    r.all_ids.join(", ")
                )
            });
            Ok(())
        }
    }
}
