//! `anamn entity` (P5a slice 14): list canonical entity names, or alias a
//! memory to one. Body moved verbatim from `main.rs` (#103).

use anamn_core::store::{Error, Store};

use crate::{emit, Failure};

/// List entity names, add an alias, or drop one.
pub fn run(
    store: &mut Store,
    name: Option<String>,
    id: Option<String>,
    drop: bool,
    json: bool,
) -> Result<(), Failure> {
    match (name, id) {
        (None, None) => {
            let names = store.entity_names().map_err(Failure::new)?;
            let report = serde_json::json!({
                "entities": names
                    .iter()
                    .map(|(n, c)| serde_json::json!({"name": n, "count": c}))
                    .collect::<Vec<_>>(),
            });
            emit(json, &report, |r| {
                let list = r["entities"].as_array().cloned().unwrap_or_default();
                if list.is_empty() {
                    return "no entities".to_string();
                }
                list.iter()
                    .map(|e| format!("{} ({})", e["name"].as_str().unwrap_or("?"), e["count"]))
                    .collect::<Vec<_>>()
                    .join("\n")
            });
        }
        (Some(n), Some(i)) => {
            if drop {
                let removed = store.alias_remove(&n, &i).map_err(Failure::new)?;
                let report = serde_json::json!({"entity": n, "id": i, "removed": removed});
                emit(json, &report, |r| {
                    format!(
                        "removed alias {} <-> {} ({})",
                        r["entity"].as_str().unwrap_or("?"),
                        r["id"].as_str().unwrap_or("?"),
                        r["removed"]
                    )
                });
            } else {
                store.alias_add(&n, &i).map_err(Failure::new)?;
                let report = serde_json::json!({"entity": n, "id": i, "aliased": true});
                emit(json, &report, |_| format!("aliased {n} <-> {i}"));
            }
        }
        _ => {
            return Err(Failure::new(Error::Invalid(
                "entity: pass both <name> and <id>, or neither to list".to_string(),
            )));
        }
    }
    Ok(())
}
