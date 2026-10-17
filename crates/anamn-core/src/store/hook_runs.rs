//! The hook job log (A4 of the active-memory plan): when each automatic
//! job last ran on this device, and its report. `hook settle` claims its
//! slot here before it runs, so sessions ending together settle once, and
//! `doctor` reads the same rows to show when each job last fired (A12).
//!
//! Local-only like the serve log and the turn stash: never synced, never
//! exported.

use super::*;
use rusqlite::OptionalExtension;

/// How long a claim with no report holds its window: past this the run is
/// taken to have died (a killed process, a stopped gateway) and the window
/// is free again, rather than held for the rest of `every`.
pub const UNFINISHED_CLAIM_SECS: i64 = 600;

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
}
