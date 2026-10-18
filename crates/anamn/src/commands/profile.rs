//! `anamn profile` (item 4, #201): a deterministic, offline summary of the
//! bank — trust-tier mix, lifecycle-tier mix, repeated entities, and facet
//! counts. Cheap to compute and stable in order, so it can prefix a context
//! pack by hand.

use std::collections::BTreeMap;

use anamn_core::store::{Memory, Store, now_secs};

use crate::{Failure, emit};

/// Facet counts over a live set, most frequent first (ties by name). The
/// dash's facet chips use the same rows (#382).
pub(crate) fn facet_counts(live: &[Memory]) -> Vec<(String, usize)> {
    let mut facets: BTreeMap<String, usize> = BTreeMap::new();
    for m in live {
        for f in &m.facets {
            *facets.entry(f.clone()).or_insert(0) += 1;
        }
    }
    let mut rows: Vec<(String, usize)> = facets.into_iter().collect();
    rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    rows
}

/// Compute and print the profile.
pub fn run(store: &Store, json: bool) -> Result<(), Failure> {
    let live = store.list_live().map_err(Failure::new)?;
    // Packet 4 (#280): the lifecycle census and every move the next
    // `maintain` pass would make. `maintain`'s proposals come from this same
    // call, so the gauge and the dry run cannot disagree.
    let gauge = store.lifecycle_gauge(now_secs()).map_err(Failure::new)?;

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
    for m in &live {
        let tier = store.trust_tier(m).map_err(Failure::new)?;
        *by_tier.entry(tier.name()).or_insert(0) += 1;
    }
    let facet_rows = facet_counts(&live);

    let report = serde_json::json!({
        "live": live.len(),
        "by_tier": by_tier,
        "lifecycle": {
            "working": gauge.working,
            "episodic": gauge.episodic,
            "long-term": gauge.long_term,
            "moves": gauge.moves,
        },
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
        if let Some(tiers) = r["by_tier"].as_object()
            && !tiers.is_empty()
        {
            let list = tiers
                .iter()
                .map(|(k, v)| format!("{k} {v}"))
                .collect::<Vec<_>>()
                .join(", ");
            out.push_str(&format!("\nby tier: {list}"));
        }
        if let Some(lc) = r["lifecycle"].as_object() {
            // The move count is the dry run of the next `maintain` pass, so a
            // reader sees what would change without applying it.
            let moves = lc["moves"].as_array().map(|m| m.len()).unwrap_or(0);
            out.push_str(&format!(
                "\nlifecycle: working {}, episodic {}, long-term {} ({} would move on the next maintain pass)",
                lc["working"], lc["episodic"], lc["long-term"], moves
            ));
        }
        if let Some(ents) = r["repeated_entities"].as_array()
            && !ents.is_empty()
        {
            let list = ents
                .iter()
                .filter_map(|e| Some(format!("{} ({})", e["name"].as_str()?, e["count"])))
                .collect::<Vec<_>>()
                .join(", ");
            out.push_str(&format!("\nrepeated entities: {list}"));
        }
        if let Some(rows) = r["facets"].as_array()
            && !rows.is_empty()
        {
            let list = rows
                .iter()
                .filter_map(|e| Some(format!("{} ({})", e["facet"].as_str()?, e["count"])))
                .collect::<Vec<_>>()
                .join(", ");
            out.push_str(&format!("\nfacets: {list}"));
        }
        out
    });
    Ok(())
}
