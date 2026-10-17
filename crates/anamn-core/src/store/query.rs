//! Read and search methods for [`Store`] (issue #149): the query side moved
//! out of `store.rs` as a pure move.

use super::*;
use crate::recommend::Explain;
use crate::store::lifecycle::LifecycleTransition;

/// What a ranked hit's `--explain` breakdown is captured from while the
/// ranking path runs (issue #258).
#[derive(Debug, Clone, Copy, Default)]
struct HitTerms {
    /// The arm that produced the row (`bm25`, `sketch`) with its
    /// contribution to `total`. `None` for the explicit whole-set `*`
    /// request, which no arm retrieved.
    arm: Option<(&'static str, f64)>,
    /// The relevance contribution (`-bm25(...)`, or the negated Hamming
    /// distance under `--sketch`).
    relevance: f64,
    /// The opt-in recency blend's contribution, 0.0 when the blend is off.
    recency: f64,
}

impl HitTerms {
    /// The `--explain` entry for one hit: the arm and terms in the canonical
    /// order, zero contributions dropped, `total` = Σ terms, and the fusion
    /// the hit was ordered by when the caller asked for one (issue #261).
    fn explain(
        &self,
        id: &str,
        notes: &[&'static str],
        packed: Option<bool>,
        fusion: Option<&crate::recommend::FusionReport>,
    ) -> Explain {
        let arms: Vec<(&'static str, f64)> = self.arm.into_iter().collect();
        let terms = [("relevance", self.relevance), ("recency", self.recency)];
        Explain::scored(id.to_string(), &arms, &terms, notes, packed).with_fusion(fusion.cloned())
    }
}

/// A ranked page plus the per-hit breakdown `--explain` prints (issue #258).
#[derive(Debug, Clone)]
pub struct ExplainedPage {
    pub page: SearchPage,
    /// Same order and length as `page.hits`. Empty unless the caller asked
    /// for the breakdown, so the default search path stays allocation-free.
    pub detail: Vec<Explain>,
}

/// What `--explain` needs beside the rows: the set-level notes the reorders
/// produced and the fusion in force, when the caller asked for one (issue
/// #261). Grouped so the ranked paths pass one thing, and so neither can be
/// left behind halfway down.
#[derive(Default)]
struct DetailContext {
    notes: Vec<&'static str>,
    fusion: Option<crate::recommend::FusionReport>,
}

/// The tail every ranked search path shares: the window, the match count
/// before it, and the detail the ranking produced.
struct RankedWindow {
    total: usize,
    hits: Vec<(Memory, f64)>,
    detail: DetailContext,
}

/// The `--explain` breakdown for a page, from the terms captured while
/// ranking. `map` is empty when the caller did not ask for detail.
fn detail_of(
    hits: &[(Memory, f64)],
    map: &std::collections::HashMap<String, HitTerms>,
    notes: &[&'static str],
    fusion: Option<&crate::recommend::FusionReport>,
) -> Vec<Explain> {
    hits.iter()
        .map(|(m, _)| {
            map.get(&m.id)
                .copied()
                .unwrap_or_default()
                .explain(&m.id, notes, None, fusion)
        })
        .collect()
}

impl Store {
    /// Fetch the current version of a memory.
    pub fn get(&self, id: &str) -> Result<Memory, Error> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, body, facets, tags, provenance, version, tombstone,
                    valid_from, valid_to, origin, created_at, updated_at, lifecycle
             FROM memories WHERE id = ?1 ORDER BY version DESC LIMIT 1",
        )?;
        stmt.query_row([id], memory_from_row).map_err(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => Error::NotFound(id.to_string()),
            other => Error::Sqlite(other),
        })
    }

    /// All current, non-tombstoned memories ordered by id. This is the
    /// export set: live data only, no replaced versions.
    pub fn list_live(&self) -> Result<Vec<Memory>, Error> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT m.id, m.body, m.facets, m.tags, m.provenance, m.version,
                    m.tombstone, m.valid_from, m.valid_to, m.origin, m.created_at, m.updated_at,
                    m.lifecycle
             FROM memories m
             WHERE m.version = (SELECT MAX(version) FROM memories m2 WHERE m2.id = m.id)
               AND m.tombstone = 0
             ORDER BY m.id ASC",
        )?;
        let rows = stmt.query_map([], memory_from_row)?;
        rows.collect::<SqliteResult<Vec<_>>>().map_err(Error::from)
    }

    /// Explicit entity aliases: `(entity, memory_id)` rows, sorted.
    pub fn aliases(&self) -> Result<Vec<(String, String)>, Error> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT entity, memory_id FROM entity_aliases ORDER BY entity, memory_id",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        rows.collect::<SqliteResult<Vec<_>>>().map_err(Error::from)
    }

    /// Memory ids explicitly aliased to `entity`.
    pub fn alias_ids(&self, entity: &str) -> Result<Vec<String>, Error> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT memory_id FROM entity_aliases WHERE entity = ?1 ORDER BY memory_id",
        )?;
        let rows = stmt.query_map([entity], |r| r.get::<_, String>(0))?;
        rows.collect::<SqliteResult<Vec<_>>>().map_err(Error::from)
    }

    /// Live memory ids carrying `entity`, from an explicit alias or an
    /// `entity:<name>` tag, ordered by id. The match happens in SQL and only
    /// the matching ids cross into Rust, so an entity pack does not
    /// materialize the whole bank (#101). `json_each` parses the tags array
    /// and compares whole values, so `entity:alice` matches neither
    /// `entity:alicia` nor a tag that merely contains the same text.
    pub fn entity_memory_ids(&self, entity: &str) -> Result<Vec<String>, Error> {
        let name = entity.trim();
        let tag = format!("entity:{name}");
        let mut stmt = self.conn.prepare_cached(
            "SELECT m.id FROM memories m
             WHERE m.version = (SELECT MAX(version) FROM memories m2 WHERE m2.id = m.id)
               AND m.tombstone = 0
               AND (
                 EXISTS (SELECT 1 FROM entity_aliases a
                         WHERE a.memory_id = m.id AND a.entity = ?1)
                 OR EXISTS (SELECT 1 FROM json_each(m.tags) t WHERE t.value = ?2)
               )
             ORDER BY m.id ASC",
        )?;
        let rows = stmt.query_map([name, tag.as_str()], |r| r.get::<_, String>(0))?;
        rows.collect::<SqliteResult<Vec<_>>>().map_err(Error::from)
    }

    /// The live memories for [`Store::entity_memory_ids`], id order. Only
    /// matching rows are read (bodies included), never the whole live set.
    pub fn memories_for_entity(&self, entity: &str) -> Result<Vec<Memory>, Error> {
        let ids = self.entity_memory_ids(entity)?;
        let mut stmt = self.conn.prepare_cached(
            "SELECT m.id, m.body, m.facets, m.tags, m.provenance, m.version,
                    m.tombstone, m.valid_from, m.valid_to, m.origin, m.created_at, m.updated_at,
                    m.lifecycle
             FROM memories m
             WHERE m.id = ?1
               AND m.version = (SELECT MAX(version) FROM memories m2 WHERE m2.id = m.id)
               AND m.tombstone = 0",
        )?;
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            out.push(stmt.query_row([id], memory_from_row).map_err(Error::from)?);
        }
        Ok(out)
    }

    /// Canonical entity names with counts, derived from `entity:<name>` tags
    /// plus explicit aliases. Each live memory counts once per entity, so a
    /// memory that is both tagged `entity:<name>` and explicitly aliased to
    /// that name is one, not two. Names are sorted (BTreeMap).
    pub fn entity_names(&self) -> Result<Vec<(String, usize)>, Error> {
        let mut aliased: std::collections::HashMap<String, Vec<String>> =
            std::collections::HashMap::new();
        for (entity, memory_id) in self.aliases()? {
            aliased.entry(memory_id).or_default().push(entity);
        }
        let mut counts: std::collections::BTreeMap<String, usize> =
            std::collections::BTreeMap::new();
        for m in self.list_live()? {
            let mut names: std::collections::BTreeSet<String> = m
                .tags
                .iter()
                .filter_map(|t| t.strip_prefix("entity:"))
                .filter(|n| !n.is_empty())
                .map(str::to_string)
                .collect();
            if let Some(extra) = aliased.get(&m.id) {
                names.extend(extra.iter().cloned());
            }
            for name in names {
                *counts.entry(name).or_insert(0) += 1;
            }
        }
        Ok(counts.into_iter().collect())
    }

    /// Full-text search over current, non-tombstoned memory bodies.
    ///
    /// The raw query goes to FTS5 `MATCH` first; if it is a syntax error,
    /// the whole query is retried as a quoted phrase; if that fails too,
    /// the result is empty (never a crash).
    pub fn search(&self, query: &str) -> Result<Vec<Memory>, Error> {
        Ok(self
            .search_ranked(query)?
            .into_iter()
            .map(|(mem, _)| mem)
            .collect())
    }

    /// Like [`Store::search`], but each hit carries its FTS5 `bm25` rank
    /// (more negative = more relevant). Exactly one FTS query per attempt.
    /// Hits return partitioned by effective trust tier (user, agent,
    /// imported, foreign); BM25 order holds within each tier.
    pub fn search_ranked(&self, query: &str) -> Result<Vec<(Memory, f64)>, Error> {
        self.search_ranked_preferring(query, None)
    }

    /// Like [`Store::search_ranked`], but rows whose provenance names
    /// `prefer_harness` sort first *within* their trust tier (stable:
    /// BM25 order otherwise preserved). Tiers never mix: precedence
    /// breaks same-scope agent ties without overriding trust.
    pub fn search_ranked_preferring(
        &self,
        query: &str,
        prefer_harness: Option<&str>,
    ) -> Result<Vec<(Memory, f64)>, Error> {
        Ok(self
            .search_ranked_preferring_page(query, prefer_harness, 50, 0)?
            .hits)
    }

    /// Like [`Store::search_ranked_preferring`], but paginated and
    /// returning the full match count. A `*`/empty query returns the
    /// whole live set unchanged and reports `total == hits.len()`.
    pub fn search_ranked_preferring_page(
        &self,
        query: &str,
        prefer_harness: Option<&str>,
        limit: usize,
        offset: usize,
    ) -> Result<SearchPage, Error> {
        self.search_ranked_preferring_page_with(
            query,
            prefer_harness,
            limit,
            offset,
            RankingOptions::default(),
        )
    }

    /// Like [`Store::search_ranked_preferring_page`], with explicit ranking
    /// options (P3d, #178). Default options are byte-identical to the
    /// plain call: the recency blend only runs when asked for.
    pub fn search_ranked_preferring_page_with(
        &self,
        query: &str,
        prefer_harness: Option<&str>,
        limit: usize,
        offset: usize,
        opts: RankingOptions,
    ) -> Result<SearchPage, Error> {
        Ok(self
            .ranked_text_page(query, prefer_harness, limit, offset, opts, false)?
            .page)
    }

    /// Like [`Store::search_ranked_preferring_page_with`], plus the per-hit
    /// breakdown `--explain` prints (issue #258): which arm produced the hit
    /// and which score terms moved it. One ranking path — the detail is
    /// captured from the values the ranking already computes, never
    /// recomputed, and the ranking itself is untouched. `explain` picks
    /// whether the breakdown is built at all (the plain call does not).
    pub fn search_ranked_preferring_page_with_explained(
        &self,
        query: &str,
        prefer_harness: Option<&str>,
        limit: usize,
        offset: usize,
        opts: RankingOptions,
        explain: bool,
    ) -> Result<ExplainedPage, Error> {
        self.ranked_text_page(query, prefer_harness, limit, offset, opts, explain)
    }

    /// The text/`*` ranking path, with `want_detail` capturing the
    /// `--explain` breakdown (off by default: the hot path allocates
    /// nothing extra).
    fn ranked_text_page(
        &self,
        query: &str,
        prefer_harness: Option<&str>,
        limit: usize,
        offset: usize,
        opts: RankingOptions,
        want_detail: bool,
    ) -> Result<ExplainedPage, Error> {
        let trimmed = query.trim();
        // An empty query is a typo or an unquoted variable, not "everything":
        // dumping the bank is a surprise and an information-leak class (P4d,
        // #127). `*` stays the explicit whole-set request.
        // A time bound or `--sort recent` is an explicit listing request, so
        // an empty query is accepted there and means `*` (J4, #342).
        if trimmed.is_empty() && !opts.is_timeline() {
            return Err(Error::Invalid(
                "search: empty query; use \"*\" for the whole live set".to_string(),
            ));
        }
        // Applied to the whole result set, so they are set-level notes.
        let mut notes: Vec<&'static str> = Vec::new();
        if want_detail {
            if !opts.require_facets.is_empty() {
                notes.push("facet-filter");
            }
            if !opts.require_tags.is_empty() {
                notes.push("tag-filter");
            }
        }
        if opts.is_timeline() && (trimmed == "*" || trimmed.is_empty()) {
            return self.timeline_page(limit, offset, &opts, notes, want_detail);
        }
        if trimmed == "*" {
            let live: Vec<Memory> = self
                .list_live()?
                .into_iter()
                .filter(|m| opts.admits(m))
                .collect();
            let hits: Vec<(Memory, f64)> = live.into_iter().map(|m| (m, 0.0)).collect();
            // No arm retrieved these rows — the explicit request did, so
            // every hit reports an empty breakdown (total 0.0, id order).
            // `*` ignores `--limit`/`--offset` by contract (#127): the whole
            // live set is the request.
            let window = self.finish_page(
                hits,
                prefer_harness,
                usize::MAX,
                0,
                want_detail,
                // `*` is the unranked whole-set request, so no fusion applies
                // on this path and none is reported. A caller that passes
                // `RankingOptions.fusion` anyway (the CLI refuses a *flag* that
                // asks for one, and a *mode* the file configured) gets today's
                // behaviour — id order, no fusion block — rather than a silent
                // partial ranking.
                DetailContext {
                    notes,
                    fusion: None,
                },
            )?;
            return Ok(self.explained_page(window, &std::collections::HashMap::new(), want_detail));
        }
        const SQL: &str = "SELECT m.id, m.body, m.facets, m.tags, m.provenance, m.version,
                    m.tombstone, m.valid_from, m.valid_to, m.origin, m.created_at, m.updated_at,
                    m.lifecycle, bm25(memories_fts)
             FROM memories m JOIN memories_fts f ON f.rowid = m.fts_rowid
             WHERE memories_fts MATCH ?1
               AND m.version = (SELECT MAX(version) FROM memories m2 WHERE m2.id = m.id)
               AND m.tombstone = 0
             ORDER BY bm25(memories_fts)";
        // Rank in SQL, then partition by tier and apply the harness
        // preference, and only then take the window. Paging the raw BM25
        // union in SQL dropped rows that belong on page 1 and made the
        // tier order page-dependent (issue #185).
        let run = |q: &str| -> Result<Vec<(Memory, f64)>, Error> {
            let mut stmt = self.conn.prepare_cached(SQL)?;
            let rows = stmt.query_map([q], |row| {
                Ok((memory_from_row(row)?, row.get::<_, f64>(13)?))
            })?;
            Ok(rows.collect::<SqliteResult<Vec<_>>>()?)
        };
        let all = match run(query) {
            Ok(all) => all,
            Err(Error::Sqlite(_)) => {
                let quoted = format!("\"{}\"", query.replace('"', "\"\""));
                run(&quoted).unwrap_or_default()
            }
            Err(e) => return Err(e),
        };
        // Facet/tag filters apply to the ranked set before paging, so
        // `total` counts only rows that can actually be returned and a
        // filtered page-2 is not empty (P6g, #205).
        let all: Vec<(Memory, f64)> =
            if opts.require_facets.is_empty() && opts.require_tags.is_empty() {
                all
            } else {
                all.into_iter().filter(|(m, _)| opts.admits(m)).collect()
            };
        // Time bounds (J4, #342) narrow the ranked set before paging for the
        // same reason: `total` counts only rows that can be returned.
        let all: Vec<(Memory, f64)> = if opts.since.is_none() && opts.until.is_none() {
            all
        } else {
            all.into_iter().filter(|(m, _)| opts.in_range(m)).collect()
        };
        if opts.newest_first {
            return Ok(self.newest_first_page(all, limit, offset, notes, want_detail));
        }
        // Recency blend (P3d, #178), opt-in: reorders the BM25 list before
        // the tier partition, so tiers still dominate and ties fall back
        // to id order.
        let half_life = opts.recency_half_life_days.filter(|h| *h > 0.0);
        // The blend normalizes by the best BM25 magnitude; `--explain`
        // reports the recency term in that same unit, which keeps `total`
        // an exact, order-preserving rescale of the blended key.
        let blend_scale = half_life.map(|_| {
            all.iter()
                .map(|(_, s)| s.abs())
                .fold(0.0f64, f64::max)
                .max(f64::EPSILON)
        });
        // One clock reading, shared by the blend and the reported recency
        // term: `total` has to be exactly the key the page was ordered by,
        // not a second look at a clock that may have ticked on. Read only
        // when the blend runs — with no blend there is no recency term to
        // report, so the default search path never pays for a clock.
        let blend_now = half_life.map(|_| now_secs());
        // Named fusion (issue #261). `None` is the pre-fusion path exactly:
        // no weights, no reordering beyond the blend. `weighted` keeps that
        // order too — its general path sorts stably on `weight × score`, and
        // a positive multiple of a score preserves its order, ties included.
        let default_weights = crate::recommend::Weights::default();
        let weights = match &opts.fusion {
            Some(choice) => &choice.weights,
            None => &default_weights,
        };
        let mut rrf_terms: std::collections::HashMap<String, Vec<(&'static str, f64)>> =
            std::collections::HashMap::new();
        let all = match &opts.fusion {
            None => match (half_life, blend_now) {
                (Some(half_life), Some(now)) => blend_recency(all, half_life, now),
                _ => all,
            },
            Some(choice) => match choice.mode {
                crate::recommend::Fusion::Weighted => {
                    // `blend_now` is `Some` only when a half-life armed the
                    // recency arm, so no clock is read for a fusion that has
                    // no recency term to compute.
                    blend_weighted(all, half_life, blend_now, weights)
                }
                crate::recommend::Fusion::Rrf => {
                    let ids: Vec<String> = all.iter().map(|(m, _)| m.id.clone()).collect();
                    let arms = search_arms(&all, half_life, blend_now);
                    let (scores, detail) =
                        crate::recommend::fuse_arms(&arms, &ids, weights, want_detail);
                    if want_detail {
                        for (id, contributions) in ids.iter().zip(detail) {
                            rrf_terms.insert(id.clone(), contributions);
                        }
                    }
                    // Best fused score first, ties by id: a total order, so
                    // the page cannot depend on the order the arms produced.
                    let mut fused: Vec<((Memory, f64), f64)> =
                        all.into_iter().zip(scores).collect();
                    fused.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.0.id.cmp(&b.0.0.id)));
                    fused.into_iter().map(|(hit, _)| hit).collect()
                }
            },
        };
        let mut terms: std::collections::HashMap<String, HitTerms> =
            std::collections::HashMap::new();
        if want_detail {
            for (memory, rank) in &all {
                // The exact ordering value, negated so larger is better: the
                // page is ordered by `bm25()` ascending, which is `-rank`
                // descending. Not clamped at zero — when a term appears in
                // over half the corpus its IDF is negative, and zeroing that
                // would report a score the ranking never used.
                let relevance = -rank;
                let recency = match (half_life, blend_scale, blend_now) {
                    (Some(half_life), Some(scale), Some(now)) => {
                        let age_days = (now - memory.updated_at).max(0) as f64 / 86_400.0;
                        weights.get("recency")
                            * RECENCY_WEIGHT
                            * scale
                            * 0.5f64.powf(age_days / half_life)
                    }
                    _ => 0.0,
                };
                // Under RRF the terms are the fused contributions — the
                // values the ordering score summed — not the raw signals.
                let (relevance, recency) = match rrf_terms.get(&memory.id) {
                    Some(contributions) => {
                        let of = |name: &str| {
                            contributions
                                .iter()
                                .find(|(n, _)| *n == name)
                                .map(|(_, v)| *v)
                                .unwrap_or(0.0)
                        };
                        (of("bm25"), of("recency"))
                    }
                    None => (weights.get("bm25") * relevance, recency),
                };
                terms.insert(
                    memory.id.clone(),
                    HitTerms {
                        arm: Some(("bm25", -rank)),
                        relevance,
                        recency,
                    },
                );
            }
        }
        let window = self.finish_page(
            all,
            prefer_harness,
            limit,
            offset,
            want_detail,
            DetailContext {
                notes,
                fusion: opts
                    .fusion
                    .as_ref()
                    .map(|c| c.report(&crate::recommend::SEARCH_WEIGHTS)),
            },
        )?;
        Ok(self.explained_page(window, &terms, want_detail))
    }

    /// The listing path behind `search "*"`/`""` with a time bound or
    /// `--sort recent` (J4, #342): one SQL scan of the current live rows
    /// inside the bounds, no FTS. Unlike the bare `*`, this page honours
    /// `limit`/`offset`. Newest first when asked, otherwise id order with
    /// the usual trust partition.
    fn timeline_page(
        &self,
        limit: usize,
        offset: usize,
        opts: &RankingOptions,
        notes: Vec<&'static str>,
        want_detail: bool,
    ) -> Result<ExplainedPage, Error> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT m.id, m.body, m.facets, m.tags, m.provenance, m.version,
                    m.tombstone, m.valid_from, m.valid_to, m.origin, m.created_at, m.updated_at,
                    m.lifecycle
             FROM memories m
             WHERE m.version = (SELECT MAX(version) FROM memories m2 WHERE m2.id = m.id)
               AND m.tombstone = 0
               AND m.updated_at >= ?1 AND m.updated_at <= ?2
             ORDER BY m.id ASC",
        )?;
        let rows = stmt.query_map(
            [
                opts.since.unwrap_or(i64::MIN),
                opts.until.unwrap_or(i64::MAX),
            ],
            memory_from_row,
        )?;
        let live = rows.collect::<SqliteResult<Vec<_>>>()?;
        let hits: Vec<(Memory, f64)> = live
            .into_iter()
            .filter(|m| opts.admits(m))
            .map(|m| (m, 0.0))
            .collect();
        if opts.newest_first {
            return Ok(self.newest_first_page(hits, limit, offset, notes, want_detail));
        }
        let window = self.finish_page(
            hits,
            None,
            limit,
            offset,
            want_detail,
            DetailContext {
                notes,
                fusion: None,
            },
        )?;
        Ok(self.explained_page(window, &std::collections::HashMap::new(), want_detail))
    }

    /// Order `hits` newest first and take the window. No trust partition or
    /// harness preference: the caller asked for a timeline.
    fn newest_first_page(
        &self,
        mut hits: Vec<(Memory, f64)>,
        limit: usize,
        offset: usize,
        notes: Vec<&'static str>,
        want_detail: bool,
    ) -> ExplainedPage {
        hits.sort_by(|a, b| {
            b.0.updated_at
                .cmp(&a.0.updated_at)
                .then_with(|| b.0.id.cmp(&a.0.id))
        });
        let total = hits.len();
        let hits: Vec<(Memory, f64)> = hits.into_iter().skip(offset).take(limit).collect();
        let window = RankedWindow {
            total,
            hits,
            detail: DetailContext {
                notes,
                fusion: None,
            },
        };
        self.explained_page(window, &std::collections::HashMap::new(), want_detail)
    }

    /// Offline sketch search (#201 item 10): rank the live rows by Hamming
    /// distance between the query's SimHash and each row's stored sketch,
    /// closest first, ties by id. Rows without a sketch (created before v6
    /// and not yet backfilled) are skipped; the same trust partition and
    /// harness preference as text search apply.
    pub fn search_sketch_page(
        &self,
        query: &str,
        prefer_harness: Option<&str>,
        limit: usize,
        offset: usize,
        opts: &RankingOptions,
    ) -> Result<SearchPage, Error> {
        Ok(self
            .sketch_page(query, prefer_harness, limit, offset, opts, false)?
            .page)
    }

    /// Like [`Store::search_sketch_page`], plus the per-hit `--explain`
    /// breakdown (issue #258) when `explain` is set.
    pub fn search_sketch_explained(
        &self,
        query: &str,
        prefer_harness: Option<&str>,
        limit: usize,
        offset: usize,
        opts: &RankingOptions,
        explain: bool,
    ) -> Result<ExplainedPage, Error> {
        self.sketch_page(query, prefer_harness, limit, offset, opts, explain)
    }

    /// The sketch ranking path, with `want_detail` capturing the
    /// `--explain` breakdown.
    fn sketch_page(
        &self,
        query: &str,
        prefer_harness: Option<&str>,
        limit: usize,
        offset: usize,
        opts: &RankingOptions,
        want_detail: bool,
    ) -> Result<ExplainedPage, Error> {
        // The same contract as text search: an empty query is a typo or an
        // unquoted variable, never "everything" (#127).
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return Err(Error::Invalid(
                "search: empty query; use \"*\" for the whole live set".to_string(),
            ));
        }
        let want = crate::sketch::sketch(trimmed);
        if crate::sketch::is_empty(&want) {
            // No usable token: there is nothing to be similar to.
            return Ok(ExplainedPage {
                page: SearchPage {
                    hits: Vec::new(),
                    total: 0,
                },
                detail: Vec::new(),
            });
        }
        let sketches = self.all_sketches()?;
        let mut hits: Vec<(Memory, f64)> = Vec::new();
        for m in self.list_live()? {
            if !opts.admits(&m) {
                continue;
            }
            let Some(sk) = sketches.get(&m.id) else {
                continue;
            };
            if crate::sketch::is_empty(sk) {
                continue;
            }
            // Higher is better, so store the negated distance and sort
            // descending: the closest row (distance 0) leads.
            hits.push((m, -(crate::sketch::hamming(&want, sk) as f64)));
        }
        hits.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.id.cmp(&b.0.id)));
        // The arm is per hit here (`--sketch` is the arm that ranked them),
        // so the note is set-level and the value is the arm's contribution.
        let mut notes: Vec<&'static str> = Vec::new();
        let mut terms: std::collections::HashMap<String, HitTerms> =
            std::collections::HashMap::new();
        if want_detail {
            notes.push("sketch-arm");
            if !opts.require_facets.is_empty() {
                notes.push("facet-filter");
            }
            if !opts.require_tags.is_empty() {
                notes.push("tag-filter");
            }
            for (memory, score) in &hits {
                terms.insert(
                    memory.id.clone(),
                    HitTerms {
                        arm: Some(("sketch", *score)),
                        relevance: *score,
                        recency: 0.0,
                    },
                );
            }
        }
        // `--sketch` ranks by Hamming distance alone, a single arm, so the
        // named fusion does not apply — see the whole-set branch above.
        let window = self.finish_page(
            hits,
            prefer_harness,
            limit,
            offset,
            want_detail,
            DetailContext {
                notes,
                fusion: None,
            },
        )?;
        Ok(self.explained_page(window, &terms, want_detail))
    }

    /// Full-text search over the live set as of `as_of` (unix seconds).
    pub fn search_as_of(&self, query: &str, as_of: i64) -> Result<Vec<Memory>, Error> {
        Ok(self
            .search_ranked_as_of(query, as_of, None)?
            .into_iter()
            .map(|(mem, _)| mem)
            .collect())
    }

    /// Ranked as-of search, with the same trust partition and optional
    /// same-harness within-tier prefer as live search. Ranking is
    /// token-overlap (matched distinct query terms), not BM25: the FTS
    /// index holds live rows only, so history search scans the
    /// version-at-time rows instead.
    pub fn search_ranked_as_of(
        &self,
        query: &str,
        as_of: i64,
        prefer_harness: Option<&str>,
    ) -> Result<Vec<(Memory, f64)>, Error> {
        Ok(self
            .search_ranked_as_of_page(query, as_of, prefer_harness, 50, 0)?
            .hits)
    }

    /// Like [`Store::search_ranked_as_of`], but paginated and returning
    /// the full match count before `limit`/`offset` (issue #65).
    pub fn search_ranked_as_of_page(
        &self,
        query: &str,
        as_of: i64,
        prefer_harness: Option<&str>,
        limit: usize,
        offset: usize,
    ) -> Result<SearchPage, Error> {
        Ok(self
            .as_of_page(query, as_of, prefer_harness, limit, offset, false)?
            .page)
    }

    /// Like [`Store::search_ranked_as_of_page`], plus the per-hit
    /// `--explain` breakdown (issue #258) when `explain` is set. The
    /// lexical arm reports the matched-term count as its relevance: under
    /// `--as-of` the FTS index holds live rows only, so ranking is term
    /// overlap, not BM25.
    pub fn search_ranked_as_of_explained(
        &self,
        query: &str,
        as_of: i64,
        prefer_harness: Option<&str>,
        limit: usize,
        offset: usize,
        explain: bool,
    ) -> Result<ExplainedPage, Error> {
        self.as_of_page(query, as_of, prefer_harness, limit, offset, explain)
    }

    /// The as-of ranking path, with `want_detail` capturing the `--explain`
    /// breakdown.
    fn as_of_page(
        &self,
        query: &str,
        as_of: i64,
        prefer_harness: Option<&str>,
        limit: usize,
        offset: usize,
        want_detail: bool,
    ) -> Result<ExplainedPage, Error> {
        let query_terms: Vec<String> = query
            .split(|c: char| !c.is_alphanumeric())
            .map(|t| t.to_lowercase())
            .filter(|t| t.chars().count() >= 3)
            .collect();
        if query_terms.is_empty() {
            return Ok(ExplainedPage {
                page: SearchPage {
                    hits: Vec::new(),
                    total: 0,
                },
                detail: Vec::new(),
            });
        }
        let live = self.list_live_as_of(as_of)?;
        let mut hits: Vec<(Memory, f64)> = live
            .into_iter()
            .filter_map(|m| {
                let body = m.body.to_lowercase();
                let matched = query_terms
                    .iter()
                    .filter(|t| body.contains(t.as_str()))
                    .count();
                if matched == 0 {
                    None
                } else {
                    // Negative rank like BM25: relevance = -rank.
                    Some((m, -(matched as f64)))
                }
            })
            .collect();
        // Most overlap first; id order breaks ties deterministically.
        hits.sort_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.0.id.cmp(&b.0.id)));
        let mut terms: std::collections::HashMap<String, HitTerms> =
            std::collections::HashMap::new();
        if want_detail {
            for (memory, rank) in &hits {
                // Negated like the live path: larger is better, and the
                // ordering (most matched terms first) is exactly this.
                let relevance = -rank;
                terms.insert(
                    memory.id.clone(),
                    HitTerms {
                        arm: Some(("bm25", relevance)),
                        relevance,
                        recency: 0.0,
                    },
                );
            }
        }
        // Same order as the live path: score -> tier partition -> harness
        // prefer -> window (issue #185). Ranking here is term overlap, one
        // arm, so the named fusion does not apply either.
        let notes: Vec<&'static str> = Vec::new();
        let window = self.finish_page(
            hits,
            prefer_harness,
            limit,
            offset,
            want_detail,
            DetailContext {
                notes,
                fusion: None,
            },
        )?;
        Ok(self.explained_page(window, &terms, want_detail))
    }

    /// Live set as of `as_of`: newest version per id whose row existed
    /// then, ordered by id. Deterministic projection input. Tombstones
    /// are in-place flags, so a superseded (non-max) version counts as
    /// live-then even though it reads tombstoned now; only a tombstoned
    /// current-max version stays excluded.
    pub fn list_live_as_of(&self, as_of: i64) -> Result<Vec<Memory>, Error> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT m.id, m.body, m.facets, m.tags, m.provenance, m.version,
                    m.tombstone, m.valid_from, m.valid_to, m.origin, m.created_at, m.updated_at,
                    m.lifecycle
             FROM memories m
             WHERE m.created_at <= ?1
               AND m.version = (SELECT MAX(version) FROM memories m2
                                WHERE m2.id = m.id AND m2.created_at <= ?1)
               AND (m.tombstone = 0
                    OR m.version < (SELECT MAX(version) FROM memories m3 WHERE m3.id = m.id))
             ORDER BY m.id ASC",
        )?;
        let rows = stmt.query_map([as_of], memory_from_row)?;
        let mut out = rows.collect::<SqliteResult<Vec<_>>>()?;
        self.lifecycle_as_of(&mut out, as_of)?;
        Ok(out)
    }

    /// Rewrite each row's recorded tier to the tier in force at `as_of`,
    /// from the recorded transition timeline (packet 4, #280). A version
    /// with no recorded move keeps the tier it was written with; a query
    /// before a version's first move answers that move's `from` tier. This
    /// is *replay*, not recomputation: the rules are never run again for a
    /// past instant, so `--as-of` cannot report today's tier for it.
    ///
    /// One read of the timeline per call — it is append-only, one row per
    /// recorded move, and every as-of reader needs it.
    fn lifecycle_as_of(&self, rows: &mut [Memory], as_of: i64) -> Result<(), Error> {
        if rows.is_empty() {
            return Ok(());
        }
        // id -> version -> moves, oldest first.
        let mut timeline: std::collections::HashMap<(String, i64), Vec<LifecycleTransition>> =
            std::collections::HashMap::new();
        for t in self.all_lifecycle_transitions()? {
            timeline
                .entry((t.id.clone(), t.version))
                .or_default()
                .push(t);
        }
        for row in rows.iter_mut() {
            let Some(moves) = timeline.get(&(row.id.clone(), row.version)) else {
                continue;
            };
            // The last move at or before the instant (`rfind` walks from
            // the back of the at-ordered timeline).
            let at_or_before = moves.iter().rfind(|t| t.at <= as_of);
            row.lifecycle = match at_or_before {
                Some(t) => t.to,
                // Every move is after `as_of`: the tier then is the one the
                // first move left behind.
                None => moves[0].from,
            };
        }
        Ok(())
    }

    /// The row in play at `as_of` for one id, exactly as
    /// [`Store::list_live_as_of`] would offer it: the newest version written
    /// by then, excluded only when that version was since dropped (a
    /// tombstoned maximum). `None` when nothing existed yet, or when the row
    /// in play is gone. Same rule as `list_live_as_of`, one id at a time — and
    /// the same `lifecycle_as_of` replay, so a caller that packs a row *out*
    /// of the candidate list (a neighbour, an alias-only row) carries the
    /// tier of the instant rather than the tier in force now (packet 4, #280).
    pub fn live_as_of(&self, id: &str, as_of: i64) -> Result<Option<Memory>, Error> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT m.id, m.body, m.facets, m.tags, m.provenance, m.version,
                    m.tombstone, m.valid_from, m.valid_to, m.origin, m.created_at, m.updated_at,
                    m.lifecycle
             FROM memories m
             WHERE m.id = ?1
               AND m.created_at <= ?2
               AND m.version = (SELECT MAX(version) FROM memories m2
                                WHERE m2.id = m.id AND m2.created_at <= ?2)
               AND (m.tombstone = 0
                    OR m.version < (SELECT MAX(version) FROM memories m3 WHERE m3.id = m.id))",
        )?;
        let rows = stmt.query_map(rusqlite::params![id, as_of], memory_from_row)?;
        let mut out = rows.collect::<SqliteResult<Vec<_>>>()?;
        if out.is_empty() {
            return Ok(None);
        }
        self.lifecycle_as_of(&mut out, as_of)?;
        Ok(out.pop())
    }

    /// The tail every ranked search path shares: the tier partition, then
    /// the same-harness within-tier prefer, then the page window. Reports
    /// whether each reorder actually moved rows — that is exactly what the
    /// `--explain` notes say (issue #258), so the flags are only folded
    /// into `notes` when the caller asked for the breakdown.
    fn finish_page(
        &self,
        all: Vec<(Memory, f64)>,
        prefer_harness: Option<&str>,
        limit: usize,
        offset: usize,
        want_detail: bool,
        detail: DetailContext,
    ) -> Result<RankedWindow, Error> {
        let total = all.len();
        let DetailContext { mut notes, fusion } = detail;
        let (hits, partitioned) = self.partition_by_trust(all)?;
        let (hits, preferred) = self.apply_harness_prefer(hits, prefer_harness)?;
        if want_detail {
            if partitioned {
                notes.push("trust-partition");
            }
            if preferred {
                notes.push("harness-preference");
            }
        }
        let hits: Vec<(Memory, f64)> = hits.into_iter().skip(offset).take(limit).collect();
        Ok(RankedWindow {
            total,
            hits,
            detail: DetailContext { notes, fusion },
        })
    }

    /// Package a window and the terms captured while ranking into the page
    /// plus its `--explain` detail (empty unless asked for).
    fn explained_page(
        &self,
        window: RankedWindow,
        map: &std::collections::HashMap<String, HitTerms>,
        want_detail: bool,
    ) -> ExplainedPage {
        let RankedWindow {
            total,
            hits,
            detail,
        } = window;
        let detail = if want_detail {
            detail_of(&hits, map, &detail.notes, detail.fusion.as_ref())
        } else {
            Vec::new()
        };
        ExplainedPage {
            page: SearchPage { hits, total },
            detail,
        }
    }

    /// Stable within-tier same-harness prefer shared by live and as-of
    /// search. Tiers never mix. The flag reports whether the prefer moved
    /// any row (the `--explain` note).
    fn apply_harness_prefer(
        &self,
        hits: Vec<(Memory, f64)>,
        prefer_harness: Option<&str>,
    ) -> Result<(Vec<(Memory, f64)>, bool), Error> {
        let Some(want) = prefer_harness.filter(|h| !h.trim().is_empty()) else {
            return Ok((hits, false));
        };
        let own = self.device_id()?;
        let mut promoted = std::collections::HashSet::new();
        {
            let mut stmt = self
                .conn
                .prepare_cached("SELECT id FROM trust_promotions")?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
            for id in rows {
                promoted.insert(id?);
            }
        }
        let tier_of = |m: &Memory| {
            if promoted.contains(&m.id) {
                TrustTier::User
            } else {
                derive_trust(m.provenance.as_deref(), &m.origin, &own)
            }
        };
        let mut out: Vec<(Memory, f64)> = Vec::with_capacity(hits.len());
        let mut idx = 0;
        while idx < hits.len() {
            let tier = tier_of(&hits[idx].0);
            let mut j = idx;
            while j < hits.len() && tier_of(&hits[j].0) == tier {
                j += 1;
            }
            let (matching, rest): (Vec<_>, Vec<_>) = hits[idx..j]
                .iter()
                .cloned()
                .partition(|(m, _)| provenance_harness(m.provenance.as_deref()) == Some(want));
            out.extend(matching);
            out.extend(rest);
            idx = j;
        }
        // A row moved only if it ended up somewhere else: a tier whose
        // matches already led is untouched, and the note must not appear for
        // a page identical to one without the preference.
        let moved = out
            .iter()
            .zip(&hits)
            .any(|(after, before)| after.0.id != before.0.id);
        Ok((out, moved))
    }

    /// Stable partition of BM25-ordered hits by effective trust tier
    /// (user, agent, imported, foreign). BM25 order is preserved within
    /// each tier; lower tiers are never hidden, only ranked below. The
    /// flag reports whether the partition moved any row (the `--explain`
    /// trust-partition note).
    fn partition_by_trust(
        &self,
        hits: Vec<(Memory, f64)>,
    ) -> Result<(Vec<(Memory, f64)>, bool), Error> {
        if hits.is_empty() {
            return Ok((hits, false));
        }
        let own = self.device_id()?;
        let mut promoted = std::collections::HashSet::new();
        {
            let mut stmt = self
                .conn
                .prepare_cached("SELECT id FROM trust_promotions")?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
            for id in rows {
                promoted.insert(id?);
            }
        }
        let mut ranked: Vec<(u8, usize)> = hits
            .iter()
            .enumerate()
            .map(|(i, (m, _))| {
                let tier = if promoted.contains(&m.id) {
                    TrustTier::User
                } else {
                    derive_trust(m.provenance.as_deref(), &m.origin, &own)
                };
                (tier.rank(), i)
            })
            .collect();
        ranked.sort();
        // A row moved unless the tiers were already in order.
        let moved = ranked
            .iter()
            .enumerate()
            .any(|(position, (_, source))| position != *source);
        // Move each row once instead of cloning the whole match set:
        // this partition runs on every search/context call, and search
        // now ranks the full match list before the window (P1e).
        let mut slots: Vec<Option<(Memory, f64)>> = hits.into_iter().map(Some).collect();
        let out = ranked
            .into_iter()
            .map(|(_, i)| slots[i].take().expect("ranked holds each index once"))
            .collect();
        Ok((out, moved))
    }

    /// All versions of a memory, oldest first (tombstoned rows included).
    pub fn history(&self, id: &str) -> Result<Vec<Memory>, Error> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, body, facets, tags, provenance, version, tombstone,
                    valid_from, valid_to, origin, created_at, updated_at, lifecycle
             FROM memories WHERE id = ?1 ORDER BY version ASC",
        )?;
        let rows = stmt.query_map([id], memory_from_row)?;
        let out = rows.collect::<SqliteResult<Vec<_>>>()?;
        if out.is_empty() {
            return Err(Error::NotFound(id.to_string()));
        }
        Ok(out)
    }

    /// Row census for `doctor`: total versions, live rows, conflicts by
    /// state, and applied sync events.
    pub fn row_counts(&self) -> Result<RowCounts, Error> {
        let one =
            |sql: &str| -> Result<i64, Error> { Ok(self.conn.query_row(sql, [], |r| r.get(0))?) };
        Ok(RowCounts {
            versions: one("SELECT COUNT(*) FROM memories")?,
            live: one("SELECT COUNT(*) FROM memories m
                 WHERE m.version = (SELECT MAX(version) FROM memories m2 WHERE m2.id = m.id)
                   AND m.tombstone = 0")?,
            conflicts_open: one("SELECT COUNT(*) FROM conflicts WHERE status = 'open'")?,
            conflicts_resolved: one("SELECT COUNT(*) FROM conflicts WHERE status = 'resolved'")?,
            sync_applied: one("SELECT COUNT(*) FROM sync_applied")?,
            fts_rows: one("SELECT COUNT(*) FROM memories_fts")?,
        })
    }

    /// Versions of a memory created at or before `as_of` (unix seconds),
    /// oldest first (tombstoned rows included, like [`Store::history`]).
    /// `NotFound` when nothing existed yet then.
    pub fn history_as_of(&self, id: &str, as_of: i64) -> Result<Vec<Memory>, Error> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, body, facets, tags, provenance, version, tombstone,
                    valid_from, valid_to, origin, created_at, updated_at, lifecycle
             FROM memories WHERE id = ?1 AND created_at <= ?2 ORDER BY version ASC",
        )?;
        let rows = stmt.query_map(rusqlite::params![id, as_of], memory_from_row)?;
        let mut out = rows.collect::<SqliteResult<Vec<_>>>()?;
        if out.is_empty() {
            return Err(Error::NotFound(id.to_string()));
        }
        self.lifecycle_as_of(&mut out, as_of)?;
        Ok(out)
    }

    /// Latest version of a memory as of `as_of` (unix seconds).
    pub fn get_as_of(&self, id: &str, as_of: i64) -> Result<Memory, Error> {
        let mut versions = self.history_as_of(id, as_of)?;
        versions
            .pop()
            .ok_or_else(|| Error::NotFound(id.to_string()))
    }

    /// Open (unresolved) conflicts for a memory, oldest first.
    pub fn open_conflicts(&self, memory_id: &str) -> Result<Vec<Conflict>, Error> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, memory_id, base_version, current_version, body, facets,
                    tags, provenance, created_at, status, resolved_version
             FROM conflicts WHERE memory_id = ?1 AND status = 'open'
             ORDER BY created_at ASC",
        )?;
        let rows = stmt.query_map([memory_id], conflict_from_row)?;
        Ok(rows.collect::<SqliteResult<Vec<_>>>()?)
    }

    /// Fetch one conflict by id.
    pub fn get_conflict(&self, id: &str) -> Result<Conflict, Error> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, memory_id, base_version, current_version, body, facets,
                    tags, provenance, created_at, status, resolved_version
             FROM conflicts WHERE id = ?1",
        )?;
        stmt.query_row([id], conflict_from_row)
            .map_err(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => Error::NotFound(id.to_string()),
                other => Error::Sqlite(other),
            })
    }

    /// Every open conflict in the store, oldest first (cross-memory, for
    /// review and maintain; [`Store::open_conflicts`] scopes to one id).
    pub fn all_open_conflicts(&self) -> Result<Vec<Conflict>, Error> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, memory_id, base_version, current_version, body,
                    facets, tags, provenance, created_at, status, resolved_version
             FROM conflicts WHERE status = 'open'
             ORDER BY created_at ASC",
        )?;
        let rows = stmt.query_map([], conflict_from_row)?;
        Ok(rows.collect::<SqliteResult<Vec<_>>>()?)
    }

    /// Current feedback for one memory (0 when none was recorded).
    pub fn feedback_of(&self, id: &str) -> Result<i64, Error> {
        let _ = self.get(id)?;
        Ok(self
            .conn
            .query_row(
                "SELECT score FROM feedback WHERE memory_id = ?1",
                [id],
                |r| r.get(0),
            )
            .unwrap_or(0))
    }

    /// Neighbors of one memory, both directions, ordered by creation.
    /// Does not resolve the neighbor rows (callers `get` what they show,
    /// so tombstoned neighbors stay visible as linked history).
    pub fn neighbors(&self, id: &str) -> Result<Vec<Neighbor>, Error> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT CASE WHEN from_id = ?1 THEN to_id ELSE from_id END AS other,
                    relation,
                    CASE WHEN from_id = ?1 THEN 'out' ELSE 'in' END AS dir
             FROM links WHERE from_id = ?1 OR to_id = ?1
             ORDER BY created_at ASC",
        )?;
        let rows = stmt.query_map([id], |row| {
            let relation: String = row.get(1)?;
            let dir: String = row.get(2)?;
            Ok(Neighbor {
                id: row.get(0)?,
                relation: LinkRelation::parse(&relation).unwrap_or(LinkRelation::Relates),
                direction: if dir == "out" {
                    LinkDirection::Out
                } else {
                    LinkDirection::In
                },
            })
        })?;
        Ok(rows.collect::<SqliteResult<Vec<_>>>()?)
    }
}
