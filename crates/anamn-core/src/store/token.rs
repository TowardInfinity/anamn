//! Scoped auth tokens and token audit log (issue #273).
//!
//! Scopes:
//! - `read`: read-only tools and commands.
//! - `write`: read + write tools and commands.
//! - `admin`: write + administrative commands (token, sync, maintain --apply, forget --hard).
//!
//! Tokens are stored hashed (SHA-256) inside the encrypted store. Plaintext is
//! never stored.

use super::*;
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};

/// Token privilege scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    Read,
    Write,
    Admin,
}

impl Scope {
    pub fn name(self) -> &'static str {
        match self {
            Scope::Read => "read",
            Scope::Write => "write",
            Scope::Admin => "admin",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_lowercase().as_str() {
            "read" => Some(Scope::Read),
            "write" => Some(Scope::Write),
            "admin" => Some(Scope::Admin),
            _ => None,
        }
    }

    pub fn can_read(self) -> bool {
        true
    }

    pub fn can_write(self) -> bool {
        matches!(self, Scope::Write | Scope::Admin)
    }

    pub fn can_admin(self) -> bool {
        matches!(self, Scope::Admin)
    }
}

impl std::fmt::Display for Scope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.name())
    }
}

/// A stored auth token metadata record. Plaintext and hash are excluded from
/// serialization by design.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthToken {
    pub id: String,
    pub name: String,
    pub scope: Scope,
    pub expires_at: Option<i64>,
    pub window: Option<String>,
    pub harness: Option<String>,
    pub created_at: i64,
    pub last_used_at: Option<i64>,
    pub revoked_at: Option<i64>,
}

impl AuthToken {
    pub fn is_revoked(&self) -> bool {
        self.revoked_at.is_some()
    }
}

/// An audit log entry for token operations (create, revoke).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenAuditLogEntry {
    pub id: i64,
    pub token_id: String,
    pub name: String,
    pub action: String,
    pub scope: String,
    pub timestamp: i64,
}

/// Compute the lowercase hex SHA-256 hash of a token string.
pub fn hash_token(token: &str) -> String {
    use sha2::Digest as _;
    let mut hasher = sha2::Sha256::new();
    hasher.update(token.as_bytes());
    let res = hasher.finalize();
    res.iter().map(|b| format!("{b:02x}")).collect()
}

/// Generate a new CSPRNG token with `tok_` prefix and base64url payload.
pub fn generate_token() -> Result<String, Error> {
    use base64::Engine as _;
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| {
        Error::Io(std::io::Error::other(format!(
            "cannot get randomness for token: {e}"
        )))
    })?;
    let enc = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
    Ok(format!("tok_{enc}"))
}

/// Check if a given unix timestamp falls within the daily window `HH:MM-HH:MM`
/// in UTC.
pub fn window_contains_utc(window: &str, timestamp: i64) -> Result<bool, Error> {
    let parts: Vec<&str> = window.split('-').collect();
    if parts.len() != 2 {
        return Err(Error::Invalid(format!(
            "invalid window format `{window}` (want HH:MM-HH:MM)"
        )));
    }
    let parse_hm = |s: &str| -> Result<i64, Error> {
        let hm: Vec<&str> = s.split(':').collect();
        if hm.len() != 2 {
            return Err(Error::Invalid(format!(
                "invalid time `{s}` in window `{window}` (want HH:MM)"
            )));
        }
        let h: i64 = hm[0]
            .parse()
            .map_err(|_| Error::Invalid(format!("invalid hour `{}` in window", hm[0])))?;
        let m: i64 = hm[1]
            .parse()
            .map_err(|_| Error::Invalid(format!("invalid minute `{}` in window", hm[1])))?;
        if !(0..=23).contains(&h) || !(0..=59).contains(&m) {
            return Err(Error::Invalid(format!(
                "time `{s}` out of bounds (HH: 00-23, MM: 00-59)"
            )));
        }
        Ok(h * 3600 + m * 60)
    };
    let start_secs = parse_hm(parts[0])?;
    let end_secs = parse_hm(parts[1])?;

    // UTC seconds of day:
    let sec_of_day = timestamp.rem_euclid(86400);

    let within = if start_secs <= end_secs {
        sec_of_day >= start_secs && sec_of_day < end_secs
    } else {
        // spans midnight (e.g. 22:00-04:00)
        sec_of_day >= start_secs || sec_of_day < end_secs
    };
    Ok(within)
}

/// How long a credential registered from a compatibility flag
/// (`dash --token <secret>`) stays valid. Bounded on purpose: the flag used
/// to mint a permanent, unexpiring admin credential for the whole CLI
/// (#273 finding 7).
pub const ALIAS_TTL_SECS: i64 = 24 * 3_600;

/// Map one `auth_tokens` row to its record. An unparseable stored scope is
/// read as `read`: a scope this build cannot parse must never be *elevated*
/// to admin (#273 review, hunt point 3).
fn row_to_token(r: &rusqlite::Row<'_>) -> rusqlite::Result<AuthToken> {
    let scope_str: String = r.get(2)?;
    Ok(AuthToken {
        id: r.get(0)?,
        name: r.get(1)?,
        scope: Scope::parse(&scope_str).unwrap_or(Scope::Read),
        expires_at: r.get(3)?,
        window: r.get(4)?,
        harness: r.get(5)?,
        created_at: r.get(6)?,
        last_used_at: r.get(7)?,
        revoked_at: r.get(8)?,
    })
}

/// Every `auth_tokens` column, in `row_to_token` order.
const TOKEN_COLUMNS: &str =
    "id, name, scope, expires_at, window, harness, created_at, last_used_at, revoked_at";

impl Store {
    /// Create a new scoped token. Returns the one-time plaintext token and
    /// the token metadata record. Writes an audit log entry.
    pub fn token_create(
        &mut self,
        name: &str,
        scope: Scope,
        expires_at: Option<i64>,
        window: Option<String>,
        harness: Option<String>,
    ) -> Result<(String, AuthToken), Error> {
        let name = name.trim();
        if name.is_empty() {
            return Err(Error::Invalid("token name must not be empty".to_string()));
        }
        if let Some(ref w) = window {
            let _ = window_contains_utc(w, now_secs())?;
        }
        let plaintext = generate_token()?;
        let token_hash = hash_token(&plaintext);
        let id = format!(
            "tok_{}",
            ulid::Generator::default()
                .generate()
                .map_err(|e| Error::Invalid(format!("ulid: {e}")))?
                .to_string()
                .to_lowercase()
        );
        let now = now_secs();

        // The row and its audit record are one transaction, like the rest of
        // this crate: a failure between them would leave a token that no
        // record accounts for (#273 finding 10).
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO auth_tokens(id, name, token_hash, scope, expires_at, window, harness, created_at, last_used_at, revoked_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL, NULL)",
            rusqlite::params![
                id,
                name,
                token_hash,
                scope.name(),
                expires_at,
                window,
                harness,
                now,
            ],
        )?;
        tx.execute(
            "INSERT INTO token_audit_log(token_id, name, action, scope, timestamp)
             VALUES (?1, ?2, 'create', ?3, ?4)",
            rusqlite::params![id, name, scope.name(), now],
        )?;
        tx.commit()?;

        let tok = AuthToken {
            id,
            name: name.to_string(),
            scope,
            expires_at,
            window,
            harness,
            created_at: now,
            last_used_at: None,
            revoked_at: None,
        };
        Ok((plaintext, tok))
    }

    /// Register a plaintext credential supplied through a compatibility flag
    /// (`dash --token <secret>`) so the listener can authenticate it. Only
    /// its hash is stored.
    ///
    /// The registration is bounded and labelled: it expires after
    /// `ttl_secs`, its name is a plain `dash-token[-N]` label that publishes
    /// nothing about the secret (#273 finding 8), and it is audited like any
    /// other creation. A secret that is already registered keeps its own row,
    /// so a real `tok_` token passed to `dash` is used as it is.
    ///
    /// An *expired* registration is refreshed — holding the secret is the
    /// credential, and the documented restart has to keep working — but a
    /// *revoked* one is refused loudly: re-registering it used to print a URL
    /// whose own credential then 401ed (#273 finding 9).
    pub fn token_register_alias(
        &mut self,
        token_plaintext: &str,
        scope: Scope,
        ttl_secs: i64,
    ) -> Result<AuthToken, Error> {
        let token_hash = hash_token(token_plaintext);
        let now = now_secs();
        if let Some(mut tok) = self.token_by_hash(&token_hash)? {
            if tok.is_revoked() {
                return Err(Error::Invalid(format!(
                    "token revoked: `{}` cannot be re-registered; start dash with a different --token, or mint one with `anamn token create`",
                    tok.name
                )));
            }
            if tok.expires_at.is_some_and(|exp| now >= exp) {
                let expires = now.saturating_add(ttl_secs);
                let tx = self.conn.transaction()?;
                tx.execute(
                    "UPDATE auth_tokens SET expires_at = ?1 WHERE id = ?2",
                    rusqlite::params![expires, tok.id],
                )?;
                tx.execute(
                    "INSERT INTO token_audit_log(token_id, name, action, scope, timestamp)
                     VALUES (?1, ?2, 'refresh', ?3, ?4)",
                    rusqlite::params![tok.id, tok.name, tok.scope.name(), now],
                )?;
                tx.commit()?;
                tok.expires_at = Some(expires);
            }
            return Ok(tok);
        }

        let id = format!(
            "tok_{}",
            ulid::Generator::default()
                .generate()
                .map_err(|e| Error::Invalid(format!("ulid: {e}")))?
                .to_string()
                .to_lowercase()
        );
        let name = self.next_alias_name()?;
        let expires_at = Some(now.saturating_add(ttl_secs));
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO auth_tokens(id, name, token_hash, scope, expires_at, window, harness, created_at, last_used_at, revoked_at)
             VALUES (?1, ?2, ?3, ?4, ?5, NULL, NULL, ?6, NULL, NULL)",
            rusqlite::params![id, name, token_hash, scope.name(), expires_at, now],
        )?;
        tx.execute(
            "INSERT INTO token_audit_log(token_id, name, action, scope, timestamp)
             VALUES (?1, ?2, 'create', ?3, ?4)",
            rusqlite::params![id, name, scope.name(), now],
        )?;
        tx.commit()?;

        Ok(AuthToken {
            id,
            name,
            scope,
            expires_at,
            window: None,
            harness: None,
            created_at: now,
            last_used_at: None,
            revoked_at: None,
        })
    }

    /// A label for the next flag-registered credential: `dash-token`, then
    /// `dash-token-2`, … Human-recognizable and derived from nothing about the
    /// secret. The first candidate that is actually *absent* wins: a count of
    /// the `dash-token*` rows would collide with the user's own rows
    /// (`dash-token-3`, say) and `name` is UNIQUE, so counting rows made
    /// `dash --token=<secret>` exit 1 and never serve (#273 round-2 review,
    /// finding 5).
    fn next_alias_name(&self) -> Result<String, Error> {
        let mut n: u64 = 1;
        loop {
            let candidate = if n == 1 {
                "dash-token".to_string()
            } else {
                format!("dash-token-{n}")
            };
            let taken: Option<i64> = self
                .conn
                .query_row(
                    "SELECT 1 FROM auth_tokens WHERE name = ?1",
                    [&candidate],
                    |r| r.get(0),
                )
                .optional()?;
            if taken.is_none() {
                return Ok(candidate);
            }
            n += 1;
        }
    }

    /// The row for a token hash, if any. No plaintext is involved: the
    /// lookup key is always a digest of the presented string.
    fn token_by_hash(&self, hash: &str) -> Result<Option<AuthToken>, Error> {
        Ok(self
            .conn
            .query_row(
                &format!("SELECT {TOKEN_COLUMNS} FROM auth_tokens WHERE token_hash = ?1"),
                rusqlite::params![hash],
                row_to_token,
            )
            .optional()?)
    }

    /// List all auth tokens without disclosing sensitive secret material.
    pub fn token_list(&self) -> Result<Vec<AuthToken>, Error> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {TOKEN_COLUMNS} FROM auth_tokens ORDER BY created_at ASC"
        ))?;
        let rows = stmt.query_map([], row_to_token)?;
        let mut list = Vec::new();
        for r in rows {
            list.push(r?);
        }
        Ok(list)
    }

    /// Revoke a token by name or id. Idempotent; records an audit log entry.
    pub fn token_revoke(&mut self, name_or_id: &str) -> Result<AuthToken, Error> {
        let row = self
            .conn
            .query_row(
                &format!("SELECT {TOKEN_COLUMNS} FROM auth_tokens WHERE name = ?1 OR id = ?1"),
                rusqlite::params![name_or_id],
                row_to_token,
            )
            .optional()?;

        let mut tok = match row {
            Some(t) => t,
            None => return Err(Error::NotFound(format!("token not found: {name_or_id}"))),
        };

        if tok.revoked_at.is_none() {
            // One transaction, so a revocation can never stand without its
            // audit record (#273 finding 10).
            let now = now_secs();
            let tx = self.conn.transaction()?;
            tx.execute(
                "UPDATE auth_tokens SET revoked_at = ?1 WHERE id = ?2",
                rusqlite::params![now, tok.id],
            )?;
            tx.execute(
                "INSERT INTO token_audit_log(token_id, name, action, scope, timestamp)
                 VALUES (?1, ?2, 'revoke', ?3, ?4)",
                rusqlite::params![tok.id, tok.name, tok.scope.name(), now],
            )?;
            tx.commit()?;
            tok.revoked_at = Some(now);
        }
        Ok(tok)
    }

    /// Retrieve the token audit log entries.
    pub fn token_log(&self) -> Result<Vec<TokenAuditLogEntry>, Error> {
        let mut stmt = self.conn.prepare(
            "SELECT id, token_id, name, action, scope, timestamp
             FROM token_audit_log ORDER BY id ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(TokenAuditLogEntry {
                id: r.get(0)?,
                token_id: r.get(1)?,
                name: r.get(2)?,
                action: r.get(3)?,
                scope: r.get(4)?,
                timestamp: r.get(5)?,
            })
        })?;
        let mut list = Vec::new();
        for r in rows {
            list.push(r?);
        }
        Ok(list)
    }

    /// Validate a token plaintext. Verifies existence, non-revocation, expiry,
    /// and UTC daily window. Updates `last_used_at` timestamp.
    pub fn token_validate(&mut self, token_plaintext: &str) -> Result<AuthToken, Error> {
        let hash = hash_token(token_plaintext);
        let mut tok = match self.token_by_hash(&hash)? {
            Some(t) => t,
            None => return Err(Error::Invalid("invalid token".to_string())),
        };

        if tok.revoked_at.is_some() {
            return Err(Error::Invalid("token revoked".to_string()));
        }

        let now = now_secs();
        if let Some(exp) = tok.expires_at
            && now >= exp
        {
            return Err(Error::Invalid("token expired".to_string()));
        }

        if let Some(ref w) = tok.window
            && !window_contains_utc(w, now)?
        {
            return Err(Error::Invalid(
                "token rejected: current time is outside allowed daily window (UTC)".to_string(),
            ));
        }

        let _ = self.conn.execute(
            "UPDATE auth_tokens SET last_used_at = ?1 WHERE id = ?2",
            rusqlite::params![now, tok.id],
        );
        tok.last_used_at = Some(now);
        Ok(tok)
    }

    /// Permanently remove a memory and all its associated links, feedback,
    /// promotions, sketches, and conflicts. Distinct from local tombstone.
    pub fn hard_delete(&mut self, id: &str) -> Result<bool, Error> {
        let tx = self.conn.transaction()?;
        // The serve log is keyed by body hash, not by memory id, so an
        // erased body would otherwise stay "already served" with no memory
        // behind it — `import --skip-served` could never take it back — and
        // a hash of the erased body would outlive the operation the docs
        // call permanent erasure (#273 finding 11).
        let bodies: Vec<String> = {
            let mut stmt = tx.prepare("SELECT body FROM memories WHERE id = ?1")?;
            let rows = stmt.query_map([id], |r| r.get::<_, String>(0))?;
            rows.collect::<SqliteResult<Vec<String>>>()?
        };
        tx.execute("DELETE FROM serve_log WHERE memory_id = ?1", [id])?;
        for body in &bodies {
            tx.execute(
                "DELETE FROM serve_log WHERE body_hash = ?1",
                [body_hash(body)],
            )?;
        }
        let n1 = tx.execute("DELETE FROM memories WHERE id = ?1", [id])?;
        let _ = tx.execute("DELETE FROM conflicts WHERE memory_id = ?1", [id]);
        let _ = tx.execute("DELETE FROM links WHERE from_id = ?1 OR to_id = ?1", [id]);
        let _ = tx.execute("DELETE FROM feedback WHERE memory_id = ?1", [id]);
        let _ = tx.execute("DELETE FROM trust_promotions WHERE id = ?1", [id]);
        let _ = tx.execute("DELETE FROM memory_sketches WHERE memory_id = ?1", [id]);
        tx.commit()?;
        let _ = self.rebuild_fts();
        Ok(n1 > 0)
    }
}
