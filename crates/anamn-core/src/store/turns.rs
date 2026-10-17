//! The per-session turn stash (A2 of the active-memory plan): `hook recall`
//! keeps the latest prompt of a session, so `hook capture` can pair it with
//! the assistant's reply at the harness's turn-end event. Claude Code's
//! `Stop` payload, for one, carries `last_assistant_message` but never the
//! prompt, and reading its transcript format would be a guess.
//!
//! Local-only like the serve log: never synced, never exported. One row per
//! session, replaced each turn, taken (deleted) by the capture that reads it,
//! and pruned after [`STASH_TTL_SECS`], so an abandoned session leaves at
//! most one stale prompt for a day.

use super::*;
use rusqlite::OptionalExtension;

/// How long an untaken prompt survives.
pub const STASH_TTL_SECS: i64 = 86_400;

impl Store {
    /// Keep `prompt` as the latest turn of `session`, replacing any earlier
    /// one, and drop prompts older than [`STASH_TTL_SECS`].
    pub fn stash_prompt(&mut self, session: &str, prompt: &str, at: i64) -> Result<(), Error> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "DELETE FROM turn_prompts WHERE stashed_at < ?1",
            [at - STASH_TTL_SECS],
        )?;
        tx.execute(
            "INSERT INTO turn_prompts(session, prompt, stashed_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(session) DO UPDATE SET
                 prompt = excluded.prompt,
                 stashed_at = excluded.stashed_at",
            rusqlite::params![session, prompt, at],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Take the stashed prompt of `session`, if one is fresh: it is removed,
    /// so a turn is captured once.
    pub fn take_prompt(&mut self, session: &str, now: i64) -> Result<Option<String>, Error> {
        let tx = self.conn.transaction()?;
        let prompt: Option<String> = tx
            .query_row(
                "SELECT prompt FROM turn_prompts WHERE session = ?1 AND stashed_at >= ?2",
                rusqlite::params![session, now - STASH_TTL_SECS],
                |r| r.get(0),
            )
            .optional()?;
        tx.execute("DELETE FROM turn_prompts WHERE session = ?1", [session])?;
        tx.commit()?;
        Ok(prompt)
    }
}
