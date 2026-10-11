//! `anamn link` and `anamn unlink` (P5a slice 9): the explicit edge verbs.
//! Moved verbatim from `main.rs` (#103).

use anamn_core::store::Store;

use crate::{emit, Failure};

/// Add a typed edge between two memories.
pub fn link(
    store: &mut Store,
    from: String,
    to: String,
    as_: String,
    json: bool,
) -> Result<(), Failure> {
    let relation = anamn_core::store::LinkRelation::parse(&as_).ok_or_else(|| Failure {
        code: "invalid".to_string(),
        message: "invalid: relation must be follows, relates, duplicates, extends, or derives"
            .to_string(),
    })?;
    store.link(&from, &to, relation).map_err(Failure::new)?;
    let rel = relation.name();
    let report = serde_json::json!({"from": from, "to": to, "relation": rel});
    emit(json, &report, |_| format!("linked {from} -> {to} ({rel})"));
    Ok(())
}

/// Remove a typed edge between two memories.
pub fn unlink(
    store: &mut Store,
    from: String,
    to: String,
    as_: Option<String>,
    json: bool,
) -> Result<(), Failure> {
    let relation = match as_.as_deref() {
        None => None,
        Some(s) => Some(anamn_core::store::LinkRelation::parse(s).ok_or_else(|| {
            Failure {
                code: "invalid".to_string(),
                message:
                    "invalid: relation must be follows, relates, duplicates, extends, or derives"
                        .to_string(),
            }
        })?),
    };
    let removed = store.unlink(&from, &to, relation).map_err(Failure::new)?;
    let report = serde_json::json!({"from": from, "to": to, "removed": removed});
    emit(json, &report, |_| {
        format!("unlinked {from} <-> {to} ({removed})")
    });
    Ok(())
}
