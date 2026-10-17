//! Read-path commands (P5a slice 7): get, search and history. Moved
//! verbatim from `main.rs` (#103).

use anamn_core::recommend;
use anamn_core::store::{self, Store};

use crate::{Failure, caller_harness, emit, print_search_json};

/// Appended to `get` output for a dropped/superseded row so it cannot be
/// mistaken for a live memory (#186).
const TOMBSTONE_NOTE: &str = " (tombstoned; see `anamn history <id>`)";

/// `anamn get`: one memory, with its neighbors when asked.
pub fn get(store: &mut Store, id: String, linked: bool, json: bool) -> Result<(), Failure> {
    let mem = store.get(&id).map_err(Failure::new)?;
    // Neighbors ride along for chain walks: human output always
    // shows them; `--linked` wraps the envelope (default shape
    // frozen for existing consumers).
    let neighbors = store.neighbors(&id).map_err(Failure::new)?;
    let link_lines: Vec<String> = neighbors
        .iter()
        .map(|n| {
            format!(
                "linked {} [{}:{}]",
                n.id,
                n.relation.name(),
                if n.direction == anamn_core::store::LinkDirection::Out {
                    "out"
                } else {
                    "in"
                }
            )
        })
        .collect();
    if linked {
        let report = serde_json::json!({"memory": mem, "linked": neighbors});
        emit(json, &report, |r| {
            let mut s = format!(
                "{} (v{}, facets: {}){}\n{}",
                r["memory"]["id"].as_str().unwrap_or("?"),
                r["memory"]["version"].as_i64().unwrap_or(0),
                r["memory"]["facets"]
                    .as_array()
                    .map(|a| a
                        .iter()
                        .filter_map(|v| v.as_str())
                        .collect::<Vec<_>>()
                        .join(","))
                    .unwrap_or_default(),
                if r["memory"]["tombstone"].as_bool() == Some(true) {
                    TOMBSTONE_NOTE
                } else {
                    ""
                },
                r["memory"]["body"].as_str().unwrap_or("")
            );
            for l in &link_lines {
                s.push_str(&format!("\n{l}"));
            }
            s
        });
    } else {
        emit(json, &mem, |m| {
            let mut s = format!(
                "{} (v{}, facets: {}){}\n{}",
                m.id,
                m.version,
                m.facets.join(","),
                if m.tombstone { TOMBSTONE_NOTE } else { "" },
                m.body
            );
            for l in &link_lines {
                s.push_str(&format!("\n{l}"));
            }
            s
        });
    }
    Ok(())
}

/// The `search` flags, grouped so the moved body keeps its bindings.
pub struct SearchOptions {
    pub query: String,
    pub as_of: Option<i64>,
    pub prefer_harness: Option<String>,
    pub limit: usize,
    pub offset: usize,
    pub recency_half_life: f64,
    pub facet: Vec<String>,
    pub tag: Vec<String>,
    pub sketch: bool,
    pub explain: bool,
    /// `--fusion weighted|rrf`, when given (issue #261).
    pub fusion: Option<String>,
    /// `--weight NAME=VALUE`, repeatable (issue #261).
    pub weight: Vec<String>,
    /// `--since`/`--until`: as unix seconds, already resolved by clap (J4, #342).
    pub since: Option<i64>,
    pub until: Option<i64>,
    pub sort: Option<crate::SearchSort>,
}

/// `anamn search`: BM25 (optionally recency-blended), trust-partitioned,
/// paginated.
pub fn search(store: &mut Store, opts: SearchOptions, json: bool) -> Result<(), Failure> {
    let SearchOptions {
        query,
        as_of,
        prefer_harness,
        limit,
        offset,
        recency_half_life,
        facet,
        tag,
        sketch,
        explain,
        fusion,
        weight,
        since,
        until,
        sort,
    } = opts;

    // clap already parsed the bounds (a bad one is exit 2 there).
    if let (Some(s), Some(u)) = (since, until)
        && s > u
    {
        return Err(Failure::new(store::Error::Invalid(
            "search: --since is after --until; the range is empty".to_string(),
        )));
    }
    let newest_first = sort == Some(crate::SearchSort::Recent);
    let timeline = since.is_some() || until.is_some() || newest_first;

    // The named fusion is policy (`config.toml`) overridden by the flags; it
    // is `None` when neither set anything, which is the unchanged default
    // path (issue #261).
    let file = crate::config::load_file().map_err(Failure::new)?;
    let fusion_from_flags = fusion.is_some() || !weight.is_empty();
    // The recency arm exists only when `--recency-half-life` arms it, so a
    // `recency` weight typed on a run without it would be dropped silently.
    let mut armed: Vec<&str> = vec!["bm25"];
    if recency_half_life > 0.0 {
        armed.push("recency");
    }
    let fusion = crate::config::resolve_fusion(
        &file.search,
        fusion.as_deref(),
        &weight,
        &recommend::SEARCH_WEIGHTS,
        &armed,
    )
    .map_err(Failure::new)?;
    // Where the named signals do not rank, a fusion in play is refused rather
    // than accepted and ignored: `*` returns the whole live set unranked, and
    // `--sketch`/`--as-of` rank by a single arm. The flags get the same
    // refusal from clap; this catches a mode that came from the file, which
    // the user cannot see in the invocation.
    //
    // A fusion the *file* set only counts as an instruction when it names a
    // **mode**: weights are policy (`[search.weights]`), and policy a run has
    // no ranking to apply it to is simply not applied — it must never fail
    // the invocation. Compare the config's own fields, not `fusion.is_some()`.
    if fusion.is_some() && (fusion_from_flags || file.search.fusion.is_some()) {
        let mut unranked: Vec<&str> = Vec::new();
        // A time-bounded `*` or empty query is a listing, not a ranking: a
        // file fusion has nothing to apply to and is simply not applied.
        if query.trim() == "*" && !timeline {
            unranked.push("`*` returns the whole live set unranked");
        }
        if newest_first && !(query.trim() == "*" || query.trim().is_empty()) {
            unranked.push("--sort recent orders by time alone");
        }
        if sketch {
            unranked.push("--sketch ranks by Hamming distance alone");
        }
        if as_of.is_some() {
            unranked.push("--as-of ranks by term overlap alone");
        }
        if !unranked.is_empty() {
            let source = if fusion_from_flags {
                "--fusion/--weight"
            } else {
                "the fusion in [search] of config.toml"
            };
            return Err(Failure::new(store::Error::Invalid(format!(
                "search: {}; {source} cannot apply",
                unranked.join(", ")
            ))));
        }
    }

    // The sketch arm ranks current rows by Hamming distance: history has no
    // sketches, and a second ranking would contradict it (#201 item 10).
    if sketch && as_of.is_some() {
        return Err(Failure::new(store::Error::Invalid(
            "search --sketch ranks current rows only; it cannot be combined with --as-of"
                .to_string(),
        )));
    }
    if sketch && recency_half_life > 0.0 {
        return Err(Failure::new(store::Error::Invalid(
            "search --sketch ranks by Hamming distance; drop --recency-half-life".to_string(),
        )));
    }
    let prefer = caller_harness(prefer_harness);
    // `--explain` rides the same ranking path (#258): the breakdown is
    // captured, never recomputed, so the two cannot drift. Without the flag
    // nothing extra is built.
    let explained = if sketch {
        store.search_sketch_explained(
            &query,
            prefer.as_deref(),
            limit,
            offset,
            &store::RankingOptions {
                require_facets: facet,
                require_tags: tag,
                ..Default::default()
            },
            explain,
        )
    } else {
        match as_of {
            Some(ts) => store.search_ranked_as_of_explained(
                &query,
                ts,
                prefer.as_deref(),
                limit,
                offset,
                explain,
            ),
            None => store.search_ranked_preferring_page_with_explained(
                &query,
                prefer.as_deref(),
                limit,
                offset,
                anamn_core::store::RankingOptions {
                    recency_half_life_days: (recency_half_life > 0.0).then_some(recency_half_life),
                    require_facets: facet,
                    require_tags: tag,
                    fusion,
                    since,
                    until,
                    newest_first,
                },
                explain,
            ),
        }
    }
    .map_err(Failure::new)?;
    let page = explained.page;
    let total = page.total;
    let truncated = page.truncated(offset);
    let hits: Vec<store::Memory> = page.hits.into_iter().map(|(m, _)| m).collect();
    let detail = explained.detail;
    if json {
        print_search_json(
            &hits,
            total,
            truncated,
            explain.then_some(detail.as_slice()),
        );
    } else if hits.is_empty() {
        println!("no matches");
        if offset > 0 && total > 0 {
            println!(
                "(no rows at offset {}; {} matches total; page with --offset/--limit)",
                offset, total
            );
        }
    } else {
        for (i, m) in hits.iter().enumerate() {
            // Facets and tags are part of what a row is: `get` shows them,
            // so search does too (P6g, #205).
            print!("{} (v{}", m.id, m.version);
            if !m.facets.is_empty() {
                print!(", facets: {}", m.facets.join(", "));
            }
            if !m.tags.is_empty() {
                print!(", tags: {}", m.tags.join(", "));
            }
            println!("): {}", m.body);
            if let Some(entry) = detail.get(i) {
                println!("{}", crate::explain_line(entry));
            }
        }
        if truncated {
            println!(
                "(showing {} of {}; page with --offset/--limit)",
                hits.len(),
                total
            );
        }
    }
    Ok(())
}

/// `anamn history`: all versions, open conflicts, neighbors and the journey.
pub fn history(
    store: &mut Store,
    id: String,
    as_of: Option<i64>,
    json: bool,
) -> Result<(), Failure> {
    let versions = match as_of {
        Some(ts) => store.history_as_of(&id, ts).map_err(Failure::new)?,
        None => store.history(&id).map_err(Failure::new)?,
    };
    let conflicts = store.open_conflicts(&id).map_err(Failure::new)?;
    let mut lines: Vec<String> = versions
        .iter()
        .map(|m| {
            format!(
                "{} v{}{}: {}",
                m.id,
                m.version,
                if m.tombstone { " (replaced)" } else { "" },
                m.body
            )
        })
        .collect();
    for c in &conflicts {
        lines.push(format!(
            "conflict {} (base v{:?}): {}",
            c.id, c.base_version, c.body
        ));
    }
    let neighbors = store.neighbors(&id).map_err(Failure::new)?;
    for n in &neighbors {
        lines.push(format!(
            "linked {} [{}:{}]",
            n.id,
            n.relation.name(),
            if n.direction == anamn_core::store::LinkDirection::Out {
                "out"
            } else {
                "in"
            }
        ));
    }
    let msg = lines.join("\n");
    // Journey (P2d, #172): versions plus dismissed attempts, in
    // order, with why each transition happened. Under --as-of the
    // view is cut at that timestamp and the last version visible
    // then is the current one for that view.
    let mut journey = store.journey(&id).map_err(Failure::new)?;
    if let Some(ts) = as_of {
        journey.retain(|s| s.at <= ts);
        if let Some(last) = journey.iter_mut().rev().find(|s| s.version.is_some())
            && last.reason == "superseded"
        {
            last.reason = "current";
        }
    }
    let data = serde_json::json!({
        "versions": versions,
        "open_conflicts": conflicts,
        "linked": neighbors,
        "journey": journey,
    });
    emit(json, &data, |_| msg);
    Ok(())
}
