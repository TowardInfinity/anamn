//! `anamn profile` (item 4, #201): a deterministic, offline summary of the
//! bank — trust-tier mix, repeated entities, and facet counts. Cheap to
//! compute and stable in order, so it can prefix a context pack by hand.

use std::collections::BTreeMap;

use anamn_core::store::Store;

use crate::{emit, Failure};

/// Compute and print the profile.
pub fn run(store: &Store, json: bool) -> Result<(), Failure> {
    let live = store.list_live().map_err(Failure::new)?;

    // Static: entities already seen on two or more live memories, most
    // frequent first (ties by name). Truncated so the object stays small.
    let mut repeated: Vec<(String, usize)> = store
        .entity_names()
        .map_err(Failure::new)?
        .into_iter()
        .filter(|(_, count)| *count >= 2)
        .collect();
    repeated.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    repeated.truncate(10);

    // Dynamic: trust-tier distribution and facet counts over the live set.
    let mut by_tier: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut facets: BTreeMap<String, usize> = BTreeMap::new();
    for m in &live {
        let tier = store.trust_tier(m).map_err(Failure::new)?;
        *by_tier.entry(tier.name()).or_insert(0) += 1;
        for f in &m.facets {
            *facets.entry(f.clone()).or_insert(0) += 1;
        }
    }
    let mut facet_rows: Vec<(String, usize)> = facets.into_iter().collect();
    facet_rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let report = serde_json::json!({
        "live": live.len(),
        "by_tier": by_tier,
        "repeated_entities": repeated
            .iter()
            .map(|(name, count)| serde_json::json!({"name": name, "count": count}))
            .collect::<Vec<_>>(),
        "facets": facet_rows
            .iter()
            .map(|(facet, count)| serde_json::json!({"facet": facet, "count": count}))
            .collect::<Vec<_>>(),
    });
    emit(json, &report, |r| {
        let mut out = format!("live memories: {}", r["live"]);
        if let Some(tiers) = r["by_tier"].as_object() {
            if !tiers.is_empty() {
                let list = tiers
                    .iter()
                    .map(|(k, v)| format!("{k} {v}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                out.push_str(&format!("\nby tier: {list}"));
            }
        }
        if let Some(ents) = r["repeated_entities"].as_array() {
            if !ents.is_empty() {
                let list = ents
                    .iter()
                    .filter_map(|e| Some(format!("{} ({})", e["name"].as_str()?, e["count"])))
                    .collect::<Vec<_>>()
                    .join(", ");
                out.push_str(&format!("\nrepeated entities: {list}"));
            }
        }
        if let Some(rows) = r["facets"].as_array() {
            if !rows.is_empty() {
                let list = rows
                    .iter()
                    .filter_map(|e| Some(format!("{} ({})", e["facet"].as_str()?, e["count"])))
                    .collect::<Vec<_>>()
                    .join(", ");
                out.push_str(&format!("\nfacets: {list}"));
            }
        }
        out
    });
    Ok(())
}
