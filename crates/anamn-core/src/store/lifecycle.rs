//! Lifecycle tiers (packet 4, #280): the deterministic rules, the recorded
//! timeline, and the gauge that `maintain`'s dry run, `profile` and `doctor`
//! all read.
//!
//! Everything a rule reads is a fact the store already holds — when a write
//! last touched the row, and whether anything ever *reused* it (a later pack
//! served it, the user rated it useful, it is linked, or it was curated as
//! an entity alias). No model, no network, no wall-clock jitter beyond the
//! `now` the caller passes: the same store and the same clock yield the same
//! tiers, and a test asserts it by repetition with phase offsets.
//!
//! Nothing here deletes, tombstones, hides, or re-ranks a memory. A tier
//! decides **how much of a memory a pack carries** (its body, its summary,
//! or — under budget pressure — neither); `search` membership, `history`,
//! and `--detail` bodies are untouched by a move, and `forget` remains the
//! only deletion path.

use std::collections::HashMap;

use super::*;

/// A `working` memory leaves the session that wrote it once nothing has
/// touched it for this long (`quiet-session`): the session is over, which is
/// what the store can prove from the write clock alone. Argued in review
/// (plan L2): one week is the shortest period that never calls a session
/// still in flight stale, and it is the period the seeded fixture pins.
pub const QUIET_AFTER_SECS: i64 = 7 * 86_400;

/// Reuse evidence counts while it is this fresh (`reuse-evidence`), and
/// decay (`reuse-stale`) needs the *absence* of such evidence — never a
/// clock tick alone. A memory a later pack served, that was rated useful,
/// related, or curated as an entity alias inside this window is
/// consolidated (`long-term`); once the last such reuse ages out with
/// nothing new, it returns to `episodic`. Argued in review (plan L2): 30
/// days is the window the store's own `maintain` stale default (90 days)
/// leaves room for reuse to be *recent* rather than the only thing known.
pub const REUSE_TTL_SECS: i64 = 30 * 86_400;

/// Which rule decided a tier. Recorded with every move, so a reader can see
/// why a memory sits where it does instead of guessing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum LifecycleRule {
    /// The session that wrote it is still open (its write is younger than
    /// [`QUIET_AFTER_SECS`]): the target for a fresh row, derived by the
    /// migration backfill and reported as a move for a row whose recorded
    /// tier is ahead of its facts — a fresh row can only be ahead of them if
    /// something recorded the tier by hand, and the pass says so instead of
    /// leaving the tier to disagree with the rules.
    SessionOpen,
    /// Nothing has touched it for [`QUIET_AFTER_SECS`] and nothing ever
    /// reused it.
    QuietSession,
    /// Reused inside [`REUSE_TTL_SECS`]: served by a later pack, rated
    /// useful, linked, or curated as an entity alias.
    ReuseEvidence,
    /// Decay: `long-term` whose last reuse is older than
    /// [`REUSE_TTL_SECS`], with no new evidence since.
    ReuseStale,
}

impl LifecycleRule {
    pub fn name(self) -> &'static str {
        match self {
            LifecycleRule::SessionOpen => "session-open",
            LifecycleRule::QuietSession => "quiet-session",
            LifecycleRule::ReuseEvidence => "reuse-evidence",
            LifecycleRule::ReuseStale => "reuse-stale",
        }
    }
}

/// One decided (or recorded) tier change.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct LifecycleMove {
    pub id: String,
    pub version: i64,
    pub from: Lifecycle,
    pub to: Lifecycle,
    /// The rule that decided it (`quiet-session`, `reuse-evidence`,
    /// `reuse-stale`).
    pub rule: &'static str,
}

/// One row of the recorded timeline: a move that *was* applied.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct LifecycleTransition {
    pub id: String,
    pub version: i64,
    /// Unix seconds the move was recorded (the `now` it was applied with).
    pub at: i64,
    pub from: Lifecycle,
    pub to: Lifecycle,
    pub rule: String,
}

/// Every fact the tier rules read, loaded once per pass. Four local-only
/// tables the store writes for its own reasons; here they are read as what
/// they are — evidence that something reused a memory, and when.
#[derive(Debug, Default)]
pub struct ReuseIndex {
    /// `serve_log.body_hash` → newest `packed_at`. Keyed by body hash
    /// because that is how the serve log recognizes a body it handed out.
    served: HashMap<String, i64>,
    /// memory id → newest `feedback.updated_at` with a positive score.
    rated: HashMap<String, i64>,
    /// memory id → newest `links.created_at` on either endpoint.
    linked: HashMap<String, i64>,
    /// memory id → newest `entity_aliases.created_at`.
    aliased: HashMap<String, i64>,
}

impl ReuseIndex {
    /// Load the four evidence tables. One query each, no per-row reads: the
    /// gauge and the pass both walk the whole live set.
    pub(crate) fn load(conn: &Connection) -> Result<Self, Error> {
        let mut idx = ReuseIndex::default();
        {
            let mut stmt =
                conn.prepare("SELECT body_hash, MAX(packed_at) FROM serve_log GROUP BY body_hash")?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
            for row in rows {
                let (hash, at) = row?;
                idx.served.insert(hash, at);
            }
        }
        {
            let mut stmt = conn.prepare(
                "SELECT memory_id, MAX(updated_at) FROM feedback WHERE score > 0 GROUP BY memory_id",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
            for row in rows {
                let (id, at) = row?;
                idx.rated.insert(id, at);
            }
        }
        {
            let mut stmt = conn.prepare("SELECT from_id, to_id, created_at FROM links")?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            })?;
            for row in rows {
                let (from, to, at) = row?;
                for id in [from, to] {
                    let slot = idx.linked.entry(id).or_insert(at);
                    *slot = (*slot).max(at);
                }
            }
        }
        {
            let mut stmt = conn.prepare(
                "SELECT memory_id, MAX(created_at) FROM entity_aliases GROUP BY memory_id",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
            for row in rows {
                let (id, at) = row?;
                idx.aliased.insert(id, at);
            }
        }
        Ok(idx)
    }

    /// The newest recorded reuse touching one row, or `None` when nothing
    /// ever reused it.
    pub fn last_reuse_at(&self, id: &str, body_hash: &str) -> Option<i64> {
        [
            self.served.get(body_hash).copied(),
            self.rated.get(id).copied(),
            self.linked.get(id).copied(),
            self.aliased.get(id).copied(),
        ]
        .into_iter()
        .flatten()
        .max()
    }
}

/// The tier a row belongs in, and the rule that put it there. Pure: the
/// same facts and the same `now` always give the same answer, so a pass is
/// idempotent and a gauge can never disagree with the pass that would run.
///
/// `written_at` is the row's own write time (a version is written once and
/// never updated in place, so it is also "when this row was last touched").
pub fn target_tier(reuse_at: Option<i64>, written_at: i64, now: i64) -> (Lifecycle, LifecycleRule) {
    // Age first: a memory still inside its session is `working` however much
    // it was reused — reuse *promotes out of* `episodic`, it does not skip
    // the session that wrote the row.
    if now.saturating_sub(written_at) < QUIET_AFTER_SECS {
        return (Lifecycle::Working, LifecycleRule::SessionOpen);
    }
    if let Some(at) = reuse_at
        && now.saturating_sub(at) <= REUSE_TTL_SECS
    {
        return (Lifecycle::LongTerm, LifecycleRule::ReuseEvidence);
    }
    let rule = if reuse_at.is_some() {
        LifecycleRule::ReuseStale
    } else {
        LifecycleRule::QuietSession
    };
    (Lifecycle::Episodic, rule)
}

/// The per-tier census plus every move the next pass would make, over the
/// live set. [`Store::lifecycle_moves`] is this, `maintain`'s lifecycle
/// proposals are this, and `profile`/`doctor` print this — one computation,
/// so the dry run and the gauge cannot drift.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct LifecycleGauge {
    pub working: usize,
    pub episodic: usize,
    pub long_term: usize,
    /// Deterministic order (id), one entry per memory that would move.
    pub moves: Vec<LifecycleMove>,
}

impl Store {
    /// The recorded tier timeline for one memory, oldest first.
    pub fn lifecycle_history(&self, id: &str) -> Result<Vec<LifecycleTransition>, Error> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, version, at, from_tier, to_tier, rule
             FROM lifecycle_transitions WHERE id = ?1
             ORDER BY at ASC, seq ASC",
        )?;
        let rows = stmt.query_map([id], transition_from_row)?;
        rows.collect::<SqliteResult<Vec<_>>>().map_err(Error::from)
    }

    /// Every recorded tier move, oldest first. The as-of readers replay
    /// this per memory; it is append-only and one row per move, so it stays
    /// small next to `memories` itself.
    pub fn all_lifecycle_transitions(&self) -> Result<Vec<LifecycleTransition>, Error> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, version, at, from_tier, to_tier, rule
             FROM lifecycle_transitions ORDER BY at ASC, seq ASC",
        )?;
        let rows = stmt.query_map([], transition_from_row)?;
        rows.collect::<SqliteResult<Vec<_>>>().map_err(Error::from)
    }

    /// When this store's tier column was derived by the additive migration
    /// (`None` when the store had the column from its first open, so every
    /// tier in it was recorded rather than derived).
    ///
    /// This is the boundary `docs/cli.md` states for `--as-of`: a tier in
    /// force at an instant *before* this one is the migration's derivation
    /// from the facts the row then carried, not a replay of a transition —
    /// because for the pre-packet bank no transition was ever recorded. Every
    /// instant at or after it replays exactly.
    pub fn lifecycle_backfilled_at(&self) -> Result<Option<i64>, Error> {
        let raw: Option<String> = match self.conn.query_row(
            "SELECT v FROM sync_meta WHERE k = 'lifecycle_backfilled_at'",
            [],
            |r| r.get(0),
        ) {
            Ok(v) => Some(v),
            Err(rusqlite::Error::QueryReturnedNoRows) => None,
            Err(e) => return Err(Error::Sqlite(e)),
        };
        let Some(raw) = raw else { return Ok(None) };
        raw.trim().parse::<i64>().map(Some).map_err(|_| {
            Error::Invalid(format!("bad lifecycle_backfilled_at in sync_meta: {raw:?}"))
        })
    }

    /// Record one move on the current version of a memory: the column holds
    /// the tier in force now, the timeline row is what lets `--as-of`
    /// answer the tier that was in force then. Refuses a no-op (the caller
    /// computed a move it already has), and never touches `tombstone`, the
    /// FTS index, or the version chain — a tier change is not a write of a
    /// new version and is not a deletion.
    pub fn set_lifecycle(
        &mut self,
        id: &str,
        to: Lifecycle,
        rule: LifecycleRule,
        now: i64,
    ) -> Result<LifecycleTransition, Error> {
        let tx = self.conn.transaction()?;
        let cur = current_version(&tx, id)?.ok_or_else(|| Error::NotFound(id.to_string()))?;
        let from = cur.memory.lifecycle;
        if from == to {
            return Err(Error::Invalid(format!(
                "lifecycle: {id} is already {} ({})",
                to.name(),
                rule.name()
            )));
        }
        tx.execute(
            "UPDATE memories SET lifecycle = ?1 WHERE id = ?2 AND version = ?3",
            rusqlite::params![to.name(), id, cur.memory.version],
        )?;
        tx.execute(
            "INSERT INTO lifecycle_transitions(id, version, at, from_tier, to_tier, rule)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            rusqlite::params![
                id,
                cur.memory.version,
                now,
                from.name(),
                to.name(),
                rule.name()
            ],
        )?;
        tx.commit()?;
        Ok(LifecycleTransition {
            id: id.to_string(),
            version: cur.memory.version,
            at: now,
            from,
            to,
            rule: rule.name().to_string(),
        })
    }

    /// Per-tier census and the moves the next pass would make at `now`.
    pub fn lifecycle_gauge(&self, now: i64) -> Result<LifecycleGauge, Error> {
        let live = self.list_live()?;
        let reuse = ReuseIndex::load(&self.conn)?;
        let mut gauge = LifecycleGauge {
            working: 0,
            episodic: 0,
            long_term: 0,
            moves: Vec::new(),
        };
        for m in &live {
            match m.lifecycle {
                Lifecycle::Working => gauge.working += 1,
                Lifecycle::Episodic => gauge.episodic += 1,
                Lifecycle::LongTerm => gauge.long_term += 1,
            }
        }
        // `list_live` is id-ordered, so the move list is deterministic
        // without a second sort.
        for m in &live {
            let (target, rule) = target_tier(
                reuse.last_reuse_at(&m.id, &body_hash(&m.body)),
                m.created_at,
                now,
            );
            if target != m.lifecycle {
                gauge.moves.push(LifecycleMove {
                    id: m.id.clone(),
                    version: m.version,
                    from: m.lifecycle,
                    to: target,
                    rule: rule.name(),
                });
            }
        }
        Ok(gauge)
    }

    /// Apply the moves a gauge reported, at the same `now` the gauge was
    /// computed with. Each one is recorded (column + timeline row); nothing
    /// is deleted, hidden, or re-versioned, so applying a pass twice is a
    /// no-op and `search` still answers the same ids afterwards. Returns the
    /// transitions recorded, in the order the moves were listed.
    pub fn apply_lifecycle_moves(
        &mut self,
        moves: &[LifecycleMove],
        now: i64,
    ) -> Result<Vec<LifecycleTransition>, Error> {
        let mut out = Vec::with_capacity(moves.len());
        for m in moves {
            let rule = match m.rule {
                "session-open" => LifecycleRule::SessionOpen,
                "quiet-session" => LifecycleRule::QuietSession,
                "reuse-evidence" => LifecycleRule::ReuseEvidence,
                "reuse-stale" => LifecycleRule::ReuseStale,
                other => {
                    return Err(Error::Invalid(format!(
                        "lifecycle: unknown rule {other:?} for {}",
                        m.id
                    )));
                }
            };
            out.push(self.set_lifecycle(&m.id, m.to, rule, now)?);
        }
        Ok(out)
    }
}

fn transition_from_row(row: &rusqlite::Row<'_>) -> SqliteResult<LifecycleTransition> {
    let from: String = row.get(3)?;
    let to: String = row.get(4)?;
    let bad = |what: &str, value: &str| {
        rusqlite::Error::FromSqlConversionFailure(
            0,
            rusqlite::types::Type::Text,
            Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("unknown lifecycle {what} {value:?}"),
            )),
        )
    };
    Ok(LifecycleTransition {
        id: row.get(0)?,
        version: row.get(1)?,
        at: row.get(2)?,
        from: Lifecycle::parse(&from).ok_or_else(|| bad("tier", &from))?,
        to: Lifecycle::parse(&to).ok_or_else(|| bad("tier", &to))?,
        rule: row.get(5)?,
    })
}
