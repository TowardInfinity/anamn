//! Sync methods for [`Store`] (issue #149): the outbox, mailbox metadata and
//! remote-apply side moved out of `store.rs` as a pure move.

use super::*;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};

impl Store {
    /// This device's per-device write secret: 32 CSPRNG bytes, base64url
    /// (43 chars), minted once and kept inside the encrypted store. It is
    /// registered with the mailbox Worker when this device enrolls, so the
    /// Worker can verify its signed writes and a revoke can actually eject
    /// it (#87/#107). Local-only: never synced, never logged, never sent
    /// anywhere but the mailbox it belongs to.
    pub fn device_secret(&self) -> Result<String, Error> {
        if let Some(s) = self.meta_get("device_secret")? {
            return Ok(s);
        }
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).expect("device secret needs OS randomness");
        let s = URL_SAFE_NO_PAD.encode(bytes);
        self.conn.execute(
            "INSERT INTO sync_meta(k, v) VALUES ('device_secret', ?1)
             ON CONFLICT(k) DO NOTHING",
            [&s],
        )?;
        // A concurrent first-open may have won the mint; converge on the row.
        Ok(self.meta_get("device_secret")?.unwrap_or(s))
    }

    /// This device's id, minting and persisting a ULID on first use.
    /// Stable across opens; distinct per database file.
    pub fn device_id(&self) -> Result<String, Error> {
        if let Some(id) = self.meta_get("device_id")? {
            return Ok(id);
        }
        let id = new_ulid();
        self.conn.execute(
            "INSERT INTO sync_meta(k, v) VALUES ('device_id', ?1)
             ON CONFLICT(k) DO NOTHING",
            [&id],
        )?;
        // A concurrent first-open may have won the mint; converge on the
        // stored row instead of failing with SQLITE_CONSTRAINT.
        Ok(self.meta_get("device_id")?.unwrap_or(id))
    }

    /// Stored sync mailbox URL (`file:///...`), if `sync on` ran.
    pub fn sync_url(&self) -> Result<Option<String>, Error> {
        self.meta_get("sync_url")
    }

    /// Store the sync mailbox URL (implies nothing about enabled; callers
    /// set that separately).
    pub fn set_sync_url(&self, url: &str) -> Result<(), Error> {
        self.conn.execute(
            "INSERT INTO sync_meta(k, v) VALUES ('sync_url', ?1)
             ON CONFLICT(k) DO UPDATE SET v = excluded.v",
            [url],
        )?;
        Ok(())
    }

    /// Whether `sync on` is in effect (`sync off` clears it).
    pub fn sync_enabled(&self) -> Result<bool, Error> {
        Ok(self.meta_get("sync_enabled")?.as_deref() == Some("1"))
    }

    /// Enable or disable sync. Disabling keeps the stored URL so
    /// `status` still shows where sync would go.
    pub fn set_sync_enabled(&self, on: bool) -> Result<(), Error> {
        self.conn.execute(
            "INSERT INTO sync_meta(k, v) VALUES ('sync_enabled', ?1)
             ON CONFLICT(k) DO UPDATE SET v = excluded.v",
            [if on { "1" } else { "0" }],
        )?;
        Ok(())
    }

    /// Bearer token the Worker checks. Stored inside the encrypted DB.
    pub fn mailbox_token(&self) -> Result<Option<String>, Error> {
        self.meta_get("mailbox_token")
    }

    /// Payload encryption key. Worker never sees this.
    pub fn mailbox_key(&self) -> Result<Option<String>, Error> {
        self.meta_get("mailbox_key")
    }

    pub fn set_mailbox_creds(&self, token: &str, key: &str) -> Result<(), Error> {
        if token.is_empty() || key.is_empty() {
            return Err(Error::Invalid(
                "mailbox token/key must not be empty".to_string(),
            ));
        }
        self.conn.execute(
            "INSERT INTO sync_meta(k, v) VALUES ('mailbox_token', ?1)
             ON CONFLICT(k) DO UPDATE SET v = excluded.v",
            [token],
        )?;
        self.conn.execute(
            "INSERT INTO sync_meta(k, v) VALUES ('mailbox_key', ?1)
             ON CONFLICT(k) DO UPDATE SET v = excluded.v",
            [key],
        )?;
        Ok(())
    }

    /// Store only the mailbox key. A `file://` mailbox has no token but may
    /// still encrypt its events (#115).
    pub fn set_mailbox_key(&self, key: &str) -> Result<(), Error> {
        if key.is_empty() {
            return Err(Error::Invalid("mailbox key must not be empty".to_string()));
        }
        self.conn.execute(
            "INSERT INTO sync_meta(k, v) VALUES ('mailbox_key', ?1)
             ON CONFLICT(k) DO UPDATE SET v = excluded.v",
            [key],
        )?;
        Ok(())
    }

    /// Last pulled Worker sequence (0 if never pulled). A present but
    /// unparsable value is corruption: fail loudly instead of rewinding
    /// to a full re-pull.
    pub fn pull_seq(&self) -> Result<i64, Error> {
        match self.meta_get("pull_seq")? {
            None => Ok(0),
            Some(s) => s
                .parse()
                .map_err(|_| Error::Invalid(format!("bad pull_seq in sync_meta: {s:?}"))),
        }
    }

    /// Record the highest applied Worker sequence.
    pub fn set_pull_seq(&self, seq: i64) -> Result<(), Error> {
        self.conn.execute(
            "INSERT INTO sync_meta(k, v) VALUES ('pull_seq', ?1)
             ON CONFLICT(k) DO UPDATE SET v = excluded.v",
            [seq.to_string()],
        )?;
        Ok(())
    }

    fn meta_get(&self, k: &str) -> Result<Option<String>, Error> {
        match self
            .conn
            .query_row("SELECT v FROM sync_meta WHERE k = ?1", [k], |r| {
                r.get::<_, String>(0)
            }) {
            Ok(v) => Ok(Some(v)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(Error::Sqlite(e)),
        }
    }

    /// Origin-device events not yet pushed, oldest first. Only local
    /// writes land here; applied replicas never do.
    pub fn outbox_pending(&self) -> Result<Vec<SyncEvent>, Error> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT event_id, memory_id, body, facets, tags, provenance,
                    valid_from, valid_to, origin, created_at, op,
                    link_to, link_relation
             FROM sync_outbox ORDER BY seq ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            let facets_json: String = row.get(3)?;
            let tags_json: String = row.get(4)?;
            Ok(SyncEvent {
                event_id: row.get(0)?,
                memory_id: row.get(1)?,
                body: row.get(2)?,
                facets: parse_json_col(&facets_json)?,
                tags: parse_json_col(&tags_json)?,
                provenance: row.get(5)?,
                valid_from: row.get(6)?,
                valid_to: row.get(7)?,
                origin: row.get(8)?,
                created_at: row.get(9)?,
                op: row.get(10)?,
                link_to: row.get(11)?,
                link_relation: row.get(12)?,
            })
        })?;
        Ok(rows.collect::<SqliteResult<Vec<_>>>()?)
    }

    /// Delete only the named outbox rows after a successful push.
    /// Concurrent local writes with other event ids stay queued.
    pub fn ack_outbox(&mut self, event_ids: &[String]) -> Result<usize, Error> {
        let tx = self.conn.transaction()?;
        let mut n = 0usize;
        for id in event_ids {
            n += tx.execute("DELETE FROM sync_outbox WHERE event_id = ?1", [id])?;
        }
        tx.commit()?;
        Ok(n)
    }

    /// Apply one remote event. Returns `true` when it added a version or
    /// a conflict, `false` when already seen, identical, or our own echo.
    ///
    /// Never writes to the outbox: replicas apply, never re-upload.
    /// An event for an unknown id inserts version 1 with the origin
    /// preserved; an event for a known id with different content records
    /// a conflict (never a silent overwrite), like [`Store::remember`].
    pub fn apply_remote_event(&mut self, ev: &SyncEvent) -> Result<bool, Error> {
        if ev.event_id.trim().is_empty() || ev.memory_id.trim().is_empty() {
            return Err(Error::Invalid(
                "sync event needs event_id and memory_id".to_string(),
            ));
        }
        // Ids reach HTML attributes, JS and file names on every surface; a
        // peer must not be able to plant markup through one (#381).
        for id in [Some(&ev.event_id), Some(&ev.memory_id), ev.link_to.as_ref()]
            .into_iter()
            .flatten()
        {
            if !super::plain_sync_id(id) {
                return Err(Error::Invalid(
                    "sync event id is not a plain token".to_string(),
                ));
            }
        }
        // Edge ops carry no body (empty by construction, so old readers
        // skip them as poison instead of misapplying a memory conflict).
        // Truly unknown ops are poison, never a silent create.
        match ev.op.as_str() {
            "link" | "unlink" => return self.apply_remote_edge(ev),
            "create" | "supersede" => {}
            other => {
                return Err(Error::Invalid(format!("unknown sync op: {other}")));
            }
        }
        if ev.body.trim().is_empty() {
            return Err(Error::Invalid(
                "sync event body must not be empty".to_string(),
            ));
        }
        let tx = self.conn.transaction()?;
        let seen: bool = tx
            .query_row(
                "SELECT 1 FROM sync_applied WHERE event_id = ?1",
                [&ev.event_id],
                |_| Ok(()),
            )
            .is_ok();
        if seen {
            return Ok(false);
        }
        let own = device_id_tx(&tx)?;
        if ev.origin == own {
            // Our own push echoed back from a shared mailbox. Record it so
            // event-id cursors never re-process it, then skip.
            let now = now_secs();
            tx.execute(
                "INSERT OR IGNORE INTO sync_applied(event_id, applied_at) VALUES (?1, ?2)",
                rusqlite::params![ev.event_id, now],
            )?;
            tx.commit()?;
            return Ok(false);
        }
        let now = now_secs();
        let changed = match current_version(&tx, &ev.memory_id)? {
            None => {
                insert_version(
                    &tx,
                    &ev.memory_id,
                    1,
                    &ev.body,
                    &ev.facets,
                    &ev.tags,
                    ev.provenance.as_deref(),
                    ev.valid_from,
                    ev.valid_to,
                    &ev.origin,
                    now,
                )?;
                true
            }
            Some(cur) => {
                if ev.op == "supersede" {
                    tx.execute(
                        "UPDATE memories SET tombstone = 1 WHERE id = ?1 AND version = ?2",
                        rusqlite::params![ev.memory_id, cur.memory.version],
                    )?;
                    insert_version(
                        &tx,
                        &ev.memory_id,
                        cur.memory.version + 1,
                        &ev.body,
                        &ev.facets,
                        &ev.tags,
                        ev.provenance.as_deref(),
                        ev.valid_from,
                        ev.valid_to,
                        &ev.origin,
                        now,
                    )?;
                    if let Some(fts) = cur.fts_rowid {
                        tx.execute("DELETE FROM memories_fts WHERE rowid = ?1", [fts])?;
                    }
                    true
                } else if cur.memory.body == ev.body
                    && cur.memory.facets == ev.facets
                    && cur.memory.tags == ev.tags
                {
                    false
                } else {
                    insert_conflict(
                        &tx,
                        &ev.memory_id,
                        None,
                        cur.memory.version,
                        &ev.body,
                        &ev.facets,
                        &ev.tags,
                        ev.provenance.as_deref(),
                        now,
                    )?;
                    true
                }
            }
        };
        tx.execute(
            "INSERT OR IGNORE INTO sync_applied(event_id, applied_at) VALUES (?1, ?2)",
            rusqlite::params![ev.event_id, now],
        )?;
        tx.commit()?;
        Ok(changed)
    }

    /// Apply one remote edge event. Returns `true` when it changed an
    /// edge row, `false` when already seen, echoed, or skipped for a
    /// missing/tombstoned endpoint. Skips record nothing in
    /// `sync_applied` (deliberate: file transports re-read the mailbox
    /// every pull, so the edge heals once its endpoints land; the HTTP
    /// watermark advances past it and snapshot catch-up is the repair).
    /// Never writes to the outbox: replicas apply, never re-upload.
    fn apply_remote_edge(&mut self, ev: &SyncEvent) -> Result<bool, Error> {
        let from = ev.memory_id.trim();
        let to = ev.link_to.as_deref().map(str::trim).unwrap_or("");
        if to.is_empty() {
            return Err(Error::Invalid("sync edge event needs link_to".to_string()));
        }
        if from == to {
            return Err(Error::Invalid(
                "sync edge event must not self-link".to_string(),
            ));
        }
        // `unlink` with no relation clears all relations on the pair;
        // `link` always names one.
        let relation = match ev.link_relation.as_deref() {
            Some(r) => Some(
                LinkRelation::parse(r)
                    .ok_or_else(|| Error::Invalid(format!("unknown link relation: {r}")))?,
            ),
            None if ev.op == "link" => {
                return Err(Error::Invalid(
                    "sync link event needs link_relation".to_string(),
                ));
            }
            None => None,
        };
        let tx = self.conn.transaction()?;
        let seen: bool = tx
            .query_row(
                "SELECT 1 FROM sync_applied WHERE event_id = ?1",
                [&ev.event_id],
                |_| Ok(()),
            )
            .is_ok();
        if seen {
            return Ok(false);
        }
        let own = device_id_tx(&tx)?;
        if ev.origin == own {
            let now = now_secs();
            tx.execute(
                "INSERT OR IGNORE INTO sync_applied(event_id, applied_at) VALUES (?1, ?2)",
                rusqlite::params![ev.event_id, now],
            )?;
            tx.commit()?;
            return Ok(false);
        }
        let now = now_secs();
        let changed = if ev.op == "unlink" {
            // Point-in-time delete, never a ban: a later `link` event
            // re-inserts the row. No endpoint precondition — converging
            // on "no edge" is correct whatever order creates arrive in.
            let n = match relation {
                Some(r) => tx.execute(
                    "DELETE FROM links WHERE ((from_id = ?1 AND to_id = ?2) OR (from_id = ?2 AND to_id = ?1)) AND relation = ?3",
                    rusqlite::params![from, to, r.name()],
                )?,
                None => tx.execute(
                    "DELETE FROM links WHERE (from_id = ?1 AND to_id = ?2) OR (from_id = ?2 AND to_id = ?1)",
                    rusqlite::params![from, to],
                )?,
            };
            n > 0
        } else {
            // Both endpoints must be live here: a missing or tombstoned
            // endpoint skips (unrecorded, retried by file transports)
            // rather than inventing edges to dead ids.
            for id in [from, to] {
                match current_version(&tx, id)? {
                    Some(cur) if !cur.memory.tombstone => {}
                    _ => return Ok(false),
                }
            }
            let r = relation.expect("link always names a relation");
            tx.execute(
                "INSERT INTO links(from_id, to_id, relation, created_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(from_id, to_id, relation) DO UPDATE SET created_at = excluded.created_at",
                rusqlite::params![from, to, r.name(), now],
            )?;
            true
        };
        tx.execute(
            "INSERT OR IGNORE INTO sync_applied(event_id, applied_at) VALUES (?1, ?2)",
            rusqlite::params![ev.event_id, now],
        )?;
        tx.commit()?;
        Ok(changed)
    }
}
