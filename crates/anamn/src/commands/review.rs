//! `anamn feedback` and `anamn review` (P5a slice 11): the local ranking
//! signal and the staleness sweep. Moved from `main.rs` (#103).

use anamn_core::store::{self, Error, Store};

use crate::{Failure, emit};

/// Add to, subtract from, or clear a memory's local feedback score.
pub fn feedback(store: &mut Store, id: String, action: String, json: bool) -> Result<(), Failure> {
    let score = match action.as_str() {
        "up" => store
            .feedback_set(&id, store.feedback_of(&id).map_err(Failure::new)? + 1)
            .map_err(Failure::new)?,
        "down" => store
            .feedback_set(&id, store.feedback_of(&id).map_err(Failure::new)? - 1)
            .map_err(Failure::new)?,
        "clear" => {
            store.feedback_clear(&id).map_err(Failure::new)?;
            0
        }
        other => {
            return Err(Failure::new(Error::Invalid(format!(
                "unknown feedback action `{other}` (want up|down|clear)"
            ))));
        }
    };
    let report = serde_json::json!({"id": id, "action": action, "feedback": score});
    emit(json, &report, |r| {
        format!(
            "{}: feedback {}",
            r["action"].as_str().unwrap_or("?"),
            r["feedback"]
        )
    });
    Ok(())
}

/// List stale candidates, or tombstone one memory by id.
pub fn review(
    store: &mut Store,
    older_than: u64,
    drop: Option<String>,
    json: bool,
) -> Result<(), Failure> {
    use anamn_core::maintain;
    if let Some(id) = drop.as_deref().filter(|id| id.starts_with("sp_")) {
        // A pending settle proposal (J3b, #353) is discarded; no memory changes.
        if !store.drop_pending_proposal(id).map_err(Failure::new)? {
            return Err(Failure::new(Error::NotFound(id.to_string())));
        }
        let report = serde_json::json!({"id": id, "dropped": true, "proposal": true});
        emit(json, &report, |_| format!("dropped proposal {id}"));
    } else if let Some(id) = drop {
        // Drops target memories only; open conflicts on the id
        // stay open for explicit resolve (never auto-dismissed).
        store.tombstone(&id).map_err(Failure::new)?;
        let report = serde_json::json!({"id": id, "dropped": true});
        emit(json, &report, |_| {
            format!("dropped {id} (tombstoned; recover via history + supersede)")
        });
    } else {
        let now = store::now_secs();
        let cands =
            maintain::review_candidates(store, now, (older_than as i64).saturating_mul(86_400))
                .map_err(Failure::new)?;
        let report = serde_json::json!({"candidates": cands});
        emit(json, &report, |r| {
            let list = r["candidates"].as_array().cloned().unwrap_or_default();
            if list.is_empty() {
                return "review: nothing stale".to_string();
            }
            let mut lines = vec![format!("review: {} candidate(s)", list.len())];
            for c in &list {
                lines.push(format!(
                    "- {} [{}] {}",
                    c["id"].as_str().unwrap_or("?"),
                    c["reason"].as_str().unwrap_or("?"),
                    c["detail"].as_str().unwrap_or("")
                ));
            }
            lines.join("\n")
        });
    }
    Ok(())
}
