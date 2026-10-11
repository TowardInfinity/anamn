//! Trust, alias and feedback writes for [`Store`] (issue #149): moved out of
//! `store.rs` as a pure move. `derive_trust` stays in the parent because the
//! read side and tests use it too.

use super::*;

impl Store {
    /// Add an explicit entity alias. The memory must exist. Idempotent.
    pub fn alias_add(&mut self, entity: &str, memory_id: &str) -> Result<(), Error> {
        let e = entity.trim();
        if e.is_empty() {
            return Err(Error::Invalid("entity name must not be empty".to_string()));
        }
        self.get(memory_id)?;
        self.conn.execute(
            "INSERT OR IGNORE INTO entity_aliases(entity, memory_id, created_at) VALUES (?1, ?2, ?3)",
            rusqlite::params![e, memory_id, now_secs()],
        )?;
        Ok(())
    }

    /// Remove an explicit entity alias. Returns true when a row was removed.
    pub fn alias_remove(&mut self, entity: &str, memory_id: &str) -> Result<bool, Error> {
        let n = self.conn.execute(
            "DELETE FROM entity_aliases WHERE entity = ?1 AND memory_id = ?2",
            rusqlite::params![entity.trim(), memory_id],
        )?;
        Ok(n > 0)
    }

    /// Promote a memory out of quarantine: its effective tier becomes
    /// [`TrustTier::User`]. Local-only (never synced): each device
    /// vouches for itself. Fails [`Error::NotFound`] for unknown ids.
    /// Idempotent.
    pub fn promote(&self, id: &str) -> Result<(), Error> {
        self.get(id)?;
        self.conn.execute(
            "INSERT INTO trust_promotions(id, promoted_at) VALUES (?1, ?2)
             ON CONFLICT(id) DO UPDATE SET promoted_at = excluded.promoted_at",
            rusqlite::params![id, now_secs()],
        )?;
        Ok(())
    }

    /// Drop a promotion. Idempotent; unknown ids are a no-op only when
    /// they were never promoted — use [`Store::get`] first if that matters.
    pub fn unpromote(&self, id: &str) -> Result<(), Error> {
        self.conn
            .execute("DELETE FROM trust_promotions WHERE id = ?1", [id])?;
        Ok(())
    }

    /// True when `id` carries a local promotion.
    /// Record local retrieval feedback for a memory (P3c, #170): a
    /// bounded signed integer, clamped to +/-[`FEEDBACK_MAX`]. Strictly
    /// local — it never queues a sync event, like entity aliases. Returns
    /// the stored value.
    pub fn feedback_set(&mut self, id: &str, score: i64) -> Result<i64, Error> {
        let _ = self.get(id)?;
        let score = score.clamp(-FEEDBACK_MAX, FEEDBACK_MAX);
        self.conn.execute(
            "INSERT INTO feedback(memory_id, score, updated_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(memory_id) DO UPDATE SET score = excluded.score, updated_at = excluded.updated_at",
            rusqlite::params![id, score, now_secs()],
        )?;
        Ok(score)
    }

    /// Drop a memory's feedback. Returns whether anything was removed;
    /// an unknown id is `NotFound`, never a silent success.
    pub fn feedback_clear(&mut self, id: &str) -> Result<bool, Error> {
        let _ = self.get(id)?;
        Ok(self
            .conn
            .execute("DELETE FROM feedback WHERE memory_id = ?1", [id])?
            > 0)
    }

    /// Effective trust tier: promotion beats derivation. Reads the
    /// promotion row plus this device's id; pure derivation lives in
    /// [`derive_trust`] (unit-testable without a database).
    pub fn trust_tier(&self, mem: &Memory) -> Result<TrustTier, Error> {
        if self.is_promoted(&mem.id)? {
            return Ok(TrustTier::User);
        }
        Ok(derive_trust(
            mem.provenance.as_deref(),
            &mem.origin,
            &self.device_id()?,
        ))
    }
}
