//! Automatic recall's store side (#431): which live memories each query
//! term matches, so the hook path can gate a pack on how much of the prompt
//! a row covers rather than on a BM25 sum that grows with prompt length,
//! and the per-session record of which memories a recall hook already
//! injected, so a turn does not repeat what the session already holds.
//!
//! The served record is local-only like the cue marks: never synced, never
//! exported, and pruned after [`RECALL_SERVED_TTL_SECS`].

use super::*;

/// How long a recall serve mark lasts. A session that outlives it may see
/// the memory once more, a day later.
pub const RECALL_SERVED_TTL_SECS: i64 = 86_400;

impl Store {
    /// The number of live memories (latest version, not tombstoned) and,
    /// per term in `terms`, the ids of the live memories the FTS index
    /// matches it in. Each term is matched as one quoted FTS phrase, so the
    /// index — not a parallel tokenizer — decides what a match is.
    pub fn term_postings(
        &self,
        terms: &[String],
    ) -> Result<(usize, Vec<std::collections::HashSet<String>>), Error> {
        let live: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM memories m
             WHERE m.version = (SELECT MAX(version) FROM memories m2 WHERE m2.id = m.id)
               AND m.tombstone = 0",
            [],
            |row| row.get(0),
        )?;
        let mut stmt = self.conn.prepare_cached(
            "SELECT DISTINCT m.id
             FROM memories m JOIN memories_fts f ON f.rowid = m.fts_rowid
             WHERE memories_fts MATCH ?1
               AND m.version = (SELECT MAX(version) FROM memories m2 WHERE m2.id = m.id)
               AND m.tombstone = 0",
        )?;
        let mut postings = Vec::with_capacity(terms.len());
        for term in terms {
            let phrase = format!("\"{}\"", term.replace('"', "\"\""));
            let ids = stmt
                .query_map([phrase], |row| row.get::<_, String>(0))?
                .collect::<SqliteResult<std::collections::HashSet<_>>>()?;
            postings.push(ids);
        }
        Ok((live.max(0) as usize, postings))
    }

    /// The memories a recall hook served to `session` within
    /// [`RECALL_SERVED_TTL_SECS`] of `now`.
    pub fn recall_served(
        &self,
        session: &str,
        now: i64,
    ) -> Result<std::collections::HashSet<String>, Error> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT memory_id FROM recall_served
             WHERE session = ?1 AND served_at > ?2 AND served_at <= ?3",
        )?;
        let ids = stmt
            .query_map(
                rusqlite::params![session, now - RECALL_SERVED_TTL_SECS, now],
                |row| row.get::<_, String>(0),
            )?
            .collect::<SqliteResult<std::collections::HashSet<_>>>()?;
        Ok(ids)
    }

    /// Mark `ids` served to `session` at `now`, in one transaction. Marks
    /// older than the TTL (or from a future clock) are pruned first; a
    /// mark already present is refreshed.
    pub fn mark_recall_served(
        &mut self,
        session: &str,
        ids: &[String],
        now: i64,
    ) -> Result<(), Error> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "DELETE FROM recall_served WHERE served_at <= ?1 OR served_at > ?2",
            rusqlite::params![now - RECALL_SERVED_TTL_SECS, now],
        )?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO recall_served(session, memory_id, served_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(session, memory_id) DO UPDATE SET served_at = excluded.served_at",
            )?;
            for id in ids {
                stmt.execute(rusqlite::params![session, id, now])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Forget what a recall hook served to `session`: a compaction drops
    /// the injected text from the conversation, so it may be served again.
    pub fn clear_recall_served(&mut self, session: &str) -> Result<(), Error> {
        self.conn
            .execute("DELETE FROM recall_served WHERE session = ?1", [session])?;
        Ok(())
    }
}
