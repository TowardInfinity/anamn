//! Pending settle proposals (J3b, #353): the facts `hook settle` distils
//! from the turns captured since the last settle, held until the owner
//! applies them with `maintain --apply` or discards one with `review --drop`.
//! A model's answer cannot be recomputed the way the deterministic
//! maintenance proposals are, so it is kept here between the two.
//!
//! Beside them, the distil cursor: the last capture a model answered for,
//! so a settle sends only newer turns and an unreachable model leaves the
//! same turns for the next one.
//!
//! Local-only like the hook job log: never synced, never exported. A row
//! is a proposal, not a memory — nothing here is served.

use super::*;
use rusqlite::OptionalExtension;

/// The most proposals kept pending: past this a settle proposes nothing
/// new until the owner applies or discards some.
pub const PENDING_PROPOSALS_MAX: i64 = 50;

/// What applying a pending proposal does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PendingKind {
    /// Write the fact, link it to its sources with `derives`, and retire
    /// the sources.
    Distil,
    /// Replace the target's body with the fact, if the target is still at
    /// the version the proposal saw.
    Supersede,
}

impl PendingKind {
    fn name(self) -> &'static str {
        match self {
            PendingKind::Distil => "distil",
            PendingKind::Supersede => "supersede",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        match s {
            "distil" => Some(PendingKind::Distil),
            "supersede" => Some(PendingKind::Supersede),
            _ => None,
        }
    }
}

/// A proposal to keep.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewPendingProposal {
    pub kind: PendingKind,
    pub body: String,
    /// The captures the fact was distilled from.
    pub sources: Vec<String>,
    /// The memory a supersede replaces, and the version it saw.
    pub target: Option<(String, i64)>,
    /// The provenance the written fact carries (`extract:<provider>:<model>`).
    pub provenance: String,
}

/// A kept proposal.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct PendingProposal {
    pub id: String,
    pub kind: PendingKind,
    pub body: String,
    pub sources: Vec<String>,
    pub target: Option<String>,
    pub target_version: Option<i64>,
    pub provenance: String,
    pub created_at: i64,
}

/// The cursor key in `hook_runs`.
const DISTIL_CURSOR_JOB: &str = "settle-distil";

impl Store {
    /// Keep a proposal. `Ok(None)` when [`PENDING_PROPOSALS_MAX`] are
    /// already pending, or the same body is.
    pub fn add_pending_proposal(
        &mut self,
        p: &NewPendingProposal,
        at: i64,
    ) -> Result<Option<String>, Error> {
        let tx = self.conn.transaction()?;
        let (count, same): (i64, i64) = tx.query_row(
            "SELECT count(*), coalesce(sum(body = ?1), 0) FROM settle_proposals",
            [&p.body],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if count >= PENDING_PROPOSALS_MAX || same > 0 {
            return Ok(None);
        }
        let id = format!("sp_{}", new_ulid());
        let sources = serde_json::to_string(&p.sources)
            .map_err(|e| Error::Invalid(format!("proposal sources: {e}")))?;
        tx.execute(
            "INSERT INTO settle_proposals(id, kind, body, sources, target, target_version,
                                          provenance, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            rusqlite::params![
                id,
                p.kind.name(),
                p.body,
                sources,
                p.target.as_ref().map(|(t, _)| t),
                p.target.as_ref().map(|(_, v)| v),
                p.provenance,
                at
            ],
        )?;
        tx.commit()?;
        Ok(Some(id))
    }

    /// Every pending proposal, oldest first.
    pub fn pending_proposals(&self) -> Result<Vec<PendingProposal>, Error> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, kind, body, sources, target, target_version, provenance, created_at
             FROM settle_proposals ORDER BY created_at, id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, Option<i64>>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, i64>(7)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (id, kind, body, sources, target, target_version, provenance, created_at) = row?;
            // A kind this build does not know is left for the build that wrote it.
            let Some(kind) = PendingKind::parse(&kind) else {
                continue;
            };
            out.push(PendingProposal {
                id,
                kind,
                body,
                sources: serde_json::from_str(&sources).unwrap_or_default(),
                target,
                target_version,
                provenance,
                created_at,
            });
        }
        Ok(out)
    }

    /// Discard a pending proposal. `Ok(false)` when there is none by `id`.
    pub fn drop_pending_proposal(&mut self, id: &str) -> Result<bool, Error> {
        Ok(self
            .conn
            .execute("DELETE FROM settle_proposals WHERE id = ?1", [id])?
            == 1)
    }

    /// The last capture a model answered for: its `(created_at, id)`.
    pub fn distil_cursor(&self) -> Result<Option<(i64, String)>, Error> {
        Ok(self
            .conn
            .query_row(
                "SELECT last_at, detail FROM hook_runs WHERE job = ?1",
                [DISTIL_CURSOR_JOB],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?)),
            )
            .optional()?
            .map(|(at, id)| (at, id.unwrap_or_default())))
    }

    /// Move the distil cursor to the capture `(created_at, id)`.
    pub fn set_distil_cursor(&mut self, created_at: i64, id: &str) -> Result<(), Error> {
        self.conn.execute(
            "INSERT INTO hook_runs(job, last_at, detail) VALUES (?1, ?2, ?3)
             ON CONFLICT(job) DO UPDATE SET last_at = excluded.last_at, detail = excluded.detail",
            rusqlite::params![DISTIL_CURSOR_JOB, created_at, id],
        )?;
        Ok(())
    }
}
