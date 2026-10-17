//! `anamn supersede` and `anamn resolve` (P5a slice 8): the version and
//! conflict transitions. Moved verbatim from `main.rs` (#103).

use anamn_core::store::{Error, Store};

use crate::{Failure, emit, parse_when};

/// The `supersede` flags.
pub struct SupersedeOptions {
    pub old: String,
    pub text: String,
    pub valid_from: Option<String>,
    pub valid_until: Option<String>,
    pub cues: Vec<String>,
}

/// Replace a memory's current version, optionally setting its window.
pub fn supersede(store: &mut Store, opts: SupersedeOptions, json: bool) -> Result<(), Failure> {
    let SupersedeOptions {
        old,
        text,
        valid_from,
        valid_until,
        cues,
    } = opts;
    let cue_tags = crate::commands::remember::cue_tags(&cues)?;

    let valid_from = valid_from
        .as_deref()
        .map(parse_when)
        .transpose()
        .map_err(Failure::new)?;
    let valid_to = valid_until
        .as_deref()
        .map(parse_when)
        .transpose()
        .map_err(Failure::new)?;
    let mem = store
        .supersede_adding_tags(&old, &text, valid_from, valid_to, &cue_tags)
        .map_err(Failure::new)?;
    emit(json, &mem, |m| {
        format!("superseded {} -> v{}", m.id, m.version)
    });
    Ok(())
}

/// Resolve an open conflict in one direction, refusing both or neither.
pub fn resolve(
    store: &mut Store,
    conflict: String,
    promote: bool,
    keep: bool,
    json: bool,
) -> Result<(), Failure> {
    let preference = match (promote, keep) {
        (true, false) => anamn_core::store::ResolvePreference::Promote,
        (false, true) => anamn_core::store::ResolvePreference::KeepCurrent,
        _ => {
            return Err(Failure::new(Error::Invalid(
                "resolve: pass exactly one of --promote or --keep".to_string(),
            )));
        }
    };
    let mem = store.resolve(&conflict, preference).map_err(Failure::new)?;
    emit(json, &mem, |m| {
        format!("resolved -> {} v{}: {}", m.id, m.version, m.body)
    });
    Ok(())
}
