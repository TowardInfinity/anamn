//! The hook job log (A4 of the active-memory plan): when each automatic
//! job last ran on this device, and its report. `hook settle` claims its
//! slot here before it runs, so sessions ending together settle once, and
//! `doctor` reads the same rows to show when each job last fired (A12).
//!
//! Beside it, `hook_fired` keeps when each hook (recall, capture, cue,
//! settle) last fired for each harness and how often, the matrix `doctor`
//! prints (A12).
//!
//! Local-only like the serve log and the turn stash: never synced, never
//! exported.

use super::*;
use rusqlite::OptionalExtension;

/// How long a claim with no report holds its window: past this the run is
/// taken to have died (a killed process, a stopped gateway) and the window
/// is free again, rather than held for the rest of `every`.
pub const UNFINISHED_CLAIM_SECS: i64 = 600;

/// Distinct harnesses the hook matrix keeps before it notes a new one as
/// `other`.
pub const HOOK_FIRED_MAX_HARNESSES: i64 = 16;

/// One row of the hook matrix: `job` fired for `harness` `count` times,
/// last at `last_at`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct HookFired {
    pub job: String,
    pub harness: String,
    pub last_at: i64,
    pub count: i64,
}

impl Store {
    /// Claim `job` at `now` unless it last ran within `every_secs`. One
    /// statement, so two processes racing for the same window cannot both
    /// win. A recorded run later than `now` (a clock stepped back, a
    /// restored file) does not hold the window, or it would hold it until
    /// the clock caught up, and neither does a run that never recorded its
    /// report within [`UNFINISHED_CLAIM_SECS`]. `Ok(None)` is a claim; `Ok(Some(last_at))` is
    /// the run that still holds the window.
    pub fn claim_hook_run(
        &mut self,
        job: &str,
        now: i64,
        every_secs: i64,
    ) -> Result<Option<i64>, Error> {
        let claimed = self.conn.execute(
            "INSERT INTO hook_runs(job, last_at, detail) VALUES (?1, ?2, NULL)
             ON CONFLICT(job) DO UPDATE SET last_at = excluded.last_at, detail = NULL
             WHERE hook_runs.last_at > excluded.last_at
                OR hook_runs.last_at <= excluded.last_at - ?3
                OR (hook_runs.detail IS NULL AND hook_runs.last_at <= excluded.last_at - ?4)",
            rusqlite::params![job, now, every_secs, UNFINISHED_CLAIM_SECS],
        )?;
        if claimed == 1 {
            return Ok(None);
        }
        Ok(self.hook_run(job)?.map(|(at, _)| at))
    }

    /// Record the report of the run that claimed `job`.
    pub fn finish_hook_run(&mut self, job: &str, detail: &str) -> Result<(), Error> {
        self.conn.execute(
            "UPDATE hook_runs SET detail = ?2 WHERE job = ?1",
            rusqlite::params![job, detail],
        )?;
        Ok(())
    }

    /// When `job` last ran on this device and its report, if it ever has.
    pub fn hook_run(&self, job: &str) -> Result<Option<(i64, Option<String>)>, Error> {
        Ok(self
            .conn
            .query_row(
                "SELECT last_at, detail FROM hook_runs WHERE job = ?1",
                [job],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    /// Note that `job` fired for `harness` at `at`, unless the same pair
    /// was noted less than `min_gap_secs` earlier: a per-turn hook then
    /// takes a write lock at most once a gap, and `count` counts notes, not
    /// calls. One row per (job, harness) however often hooks fire; past
    /// [`HOOK_FIRED_MAX_HARNESSES`] distinct harnesses a new one is noted
    /// as `other`, so a caller that names a fresh harness each run cannot
    /// grow the table. A time earlier than the recorded one (a clock
    /// stepped back) keeps the later time. Returns whether a row was
    /// written.
    pub fn note_hook_fired(
        &mut self,
        job: &str,
        harness: &str,
        at: i64,
        min_gap_secs: i64,
    ) -> Result<bool, Error> {
        let last: Option<i64> = self
            .conn
            .query_row(
                "SELECT last_at FROM hook_fired WHERE job = ?1 AND harness = ?2",
                rusqlite::params![job, harness],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(last) = last
            && at >= last
            && at - last < min_gap_secs
        {
            return Ok(false);
        }
        let known: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM hook_fired WHERE harness = ?1)",
            [harness],
            |r| r.get(0),
        )?;
        let harnesses: i64 =
            self.conn
                .query_row("SELECT COUNT(DISTINCT harness) FROM hook_fired", [], |r| {
                    r.get(0)
                })?;
        let harness = if known || harnesses < HOOK_FIRED_MAX_HARNESSES {
            harness
        } else {
            "other"
        };
        self.conn.execute(
            "INSERT INTO hook_fired(job, harness, last_at, count) VALUES (?1, ?2, ?3, 1)
             ON CONFLICT(job, harness) DO UPDATE SET
                 last_at = MAX(hook_fired.last_at, excluded.last_at),
                 count = hook_fired.count + 1",
            rusqlite::params![job, harness, at],
        )?;
        Ok(true)
    }

    /// The hook matrix, by job then harness.
    pub fn hook_fired(&self) -> Result<Vec<HookFired>, Error> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT job, harness, last_at, count FROM hook_fired ORDER BY job, harness",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(HookFired {
                job: r.get(0)?,
                harness: r.get(1)?,
                last_at: r.get(2)?,
                count: r.get(3)?,
            })
        })?;
        rows.collect::<SqliteResult<Vec<_>>>().map_err(Error::from)
    }
}
