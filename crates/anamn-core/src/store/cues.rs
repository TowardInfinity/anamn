//! Cue recall's store side (A7 of the active-memory plan): the live
//! memories that carry a `cue:` tag, and the per-session record of which
//! ones `hook cue` already served, so a cue fires once per memory per
//! session instead of on every matching tool call.
//!
//! The served record is local-only like the turn stash: never synced, never
//! exported, and pruned after [`CUE_SERVED_TTL_SECS`].

use super::*;

/// How long a served mark lasts. A session that outlives it may see the
/// cue once more, a day later.
pub const CUE_SERVED_TTL_SECS: i64 = 86_400;

impl Store {
    /// Live memories (latest version, not tombstoned) with at least one
    /// tag that starts with `cue:`, newest first. A narrowed read, so a
    /// hook on every tool call does not load the whole store.
    pub fn cued_live(&self) -> Result<Vec<Memory>, Error> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT m.id, m.body, m.facets, m.tags, m.provenance, m.version,
                    m.tombstone, m.valid_from, m.valid_to, m.origin, m.created_at, m.updated_at,
                    m.lifecycle
             FROM memories m
             WHERE m.tags LIKE '%\"cue:%'
               AND m.version = (SELECT MAX(version) FROM memories m2 WHERE m2.id = m.id)
               AND m.tombstone = 0
             ORDER BY m.updated_at DESC, m.id ASC",
        )?;
        let rows = stmt.query_map([], memory_from_row)?;
        rows.collect::<SqliteResult<Vec<_>>>().map_err(Error::from)
    }

    /// Mark up to `limit` of `ids` served to `session` at `now`, in order,
    /// and return the ones this call marked: an id already served within
    /// [`CUE_SERVED_TTL_SECS`] is skipped, and ids past the limit are left
    /// unmarked for a later call. One transaction of insert-or-ignore, so
    /// two tool calls racing in one session serve a memory once between
    /// them. Marks older than the TTL (or from a future clock) are pruned
    /// first.
    pub fn claim_cue_serves(
        &mut self,
        session: &str,
        ids: &[String],
        now: i64,
        limit: usize,
    ) -> Result<Vec<String>, Error> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "DELETE FROM cue_served WHERE served_at <= ?1 OR served_at > ?2",
            rusqlite::params![now - CUE_SERVED_TTL_SECS, now],
        )?;
        let mut claimed = Vec::new();
        {
            let mut stmt = tx.prepare(
                "INSERT INTO cue_served(session, memory_id, served_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(session, memory_id) DO NOTHING",
            )?;
            for id in ids {
                if claimed.len() >= limit {
                    break;
                }
                if stmt.execute(rusqlite::params![session, id, now])? == 1 {
                    claimed.push(id.clone());
                }
            }
        }
        tx.commit()?;
        Ok(claimed)
    }
}
