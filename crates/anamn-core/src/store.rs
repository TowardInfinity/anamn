//! WP1a spike: encrypted store (SQLCipher) with FTS5.
//!
//! Minimal API, boring on purpose:
//!
//! - [`Store::open`] takes a path and a key, sets the key via
//!   `PRAGMA key`, enables WAL + busy timeout, creates the minimum schema,
//!   and verifies the key before returning.
//! - Key material for tests and this VM comes from `ANAMN_TEST_KEY` only
//!   (see [`Store::open_with_env_key`]). No passphrase file is written.
//! - One `Connection` per `Store`. No per-query reopen.
//!
//! Schema minimum (enough to prove encrypted FTS):
//! `memories(id, body, created_at)` + FTS5 index over `body`.

use std::path::Path;

use rusqlite::{Connection, Result as SqliteResult};

/// SQLCipher key for tests and this VM. Never a default, never a file.
pub const TEST_KEY_ENV: &str = "ANAMN_TEST_KEY";

/// Errors from opening or using the encrypted store.
#[derive(Debug)]
pub enum Error {
    /// `ANAMN_TEST_KEY` is missing or empty.
    MissingKey,
    /// Supplied key is empty.
    EmptyKey,
    /// SQLite/SQLCipher failure (includes wrong-key opens, which surface
    /// as `file is not a database` on first read).
    Sqlite(rusqlite::Error),
    /// Filesystem failure (permissions, temp paths, ...).
    Io(std::io::Error),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::MissingKey => {
                write!(f, "missing key: set {} (test key only)", TEST_KEY_ENV)
            }
            Error::EmptyKey => write!(f, "refusing empty key"),
            Error::Sqlite(e) => write!(f, "sqlite error: {e}"),
            Error::Io(e) => write!(f, "io error: {e}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Self {
        Error::Sqlite(e)
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

/// Encrypted memory store. Owns a single [`Connection`].
pub struct Store {
    conn: Connection,
}

impl Store {
    /// Open (creating if needed) the encrypted store at `path` with `key`.
    ///
    /// Applies `PRAGMA key`, WAL journal mode, and a busy timeout, ensures
    /// the file is mode 0600, creates the minimum schema, and verifies the
    /// key with a probe read so a wrong key fails here, not later.
    pub fn open(path: &Path, key: &str) -> Result<Self, Error> {
        if key.is_empty() {
            return Err(Error::EmptyKey);
        }
        let conn = Connection::open(path)?;
        // Key must be set before any other database use.
        conn.pragma_update(None, "key", key)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.busy_timeout(std::time::Duration::from_millis(5_000))?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS memories(
                 id INTEGER PRIMARY KEY,
                 body TEXT NOT NULL,
                 created_at INTEGER NOT NULL
             );
             CREATE VIRTUAL TABLE IF NOT EXISTS memories_fts
                 USING fts5(body, content='memories', content_rowid='id');
             CREATE TRIGGER IF NOT EXISTS memories_ai AFTER INSERT ON memories BEGIN
                 INSERT INTO memories_fts(rowid, body) VALUES (new.id, new.body);
             END;
             CREATE TRIGGER IF NOT EXISTS memories_ad AFTER DELETE ON memories BEGIN
                 INSERT INTO memories_fts(memories_fts, rowid, body)
                     VALUES ('delete', old.id, old.body);
             END;",
        )?;
        // Probe read: proves the key is correct (wrong key -> error here).
        let _: i64 = conn.query_row("SELECT count(*) FROM memories", [], |r| r.get(0))?;
        restrict_file_mode(path)?;
        Ok(Store { conn })
    }

    /// Open using the `ANAMN_TEST_KEY` env var. Errors when it is missing
    /// or empty. This is the only key source on this VM and in tests.
    pub fn open_with_env_key(path: &Path) -> Result<Self, Error> {
        let key = std::env::var(TEST_KEY_ENV).map_err(|_| Error::MissingKey)?;
        if key.is_empty() {
            return Err(Error::MissingKey);
        }
        Store::open(path, &key)
    }

    /// Insert one memory body. Returns the row id.
    pub fn insert(&self, body: &str, created_at: i64) -> Result<i64, Error> {
        self.conn.execute(
            "INSERT INTO memories(body, created_at) VALUES (?1, ?2)",
            rusqlite::params![body, created_at],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Full-text search over memory bodies. Returns `(id, body)` pairs.
    pub fn search(&self, query: &str) -> Result<Vec<(i64, String)>, Error> {
        let mut stmt = self.conn.prepare(
            "SELECT m.id, m.body FROM memories_fts f
             JOIN memories m ON m.id = f.rowid
             WHERE memories_fts MATCH ?1",
        )?;
        let rows = stmt.query_map([query], |row| Ok((row.get(0)?, row.get(1)?)))?;
        rows.collect::<SqliteResult<Vec<_>>>().map_err(Error::from)
    }
}

/// Best-effort 0600 on the database file (plus WAL/sidecar files when
/// present). Unix-only; elsewhere a no-op.
fn restrict_file_mode(path: &Path) -> Result<(), Error> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perms = std::fs::Permissions::from_mode(0o600);
        std::fs::set_permissions(path, perms)?;
        for suffix in ["-wal", "-shm", "-journal"] {
            let mut sidecar = path.as_os_str().to_owned();
            sidecar.push(suffix);
            let sidecar = std::path::PathBuf::from(sidecar);
            if sidecar.exists() {
                std::fs::set_permissions(&sidecar, std::fs::Permissions::from_mode(0o600))?;
            }
        }
    }
    Ok(())
}
