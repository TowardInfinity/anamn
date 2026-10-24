//! WP1 domain store: encrypted memories (SQLCipher) with FTS5.
//!
//! Model (boring on purpose):
//!
//! - Every memory has a string id (ULID), a body, a **set** of facets, optional
//!   tags and provenance, an integer version, a tombstone flag, and nullable
//!   `valid_from` / `valid_to`.
//! - Rows are insert-only. The current version of an id is the row with the
//!   highest version. [`Store::supersede`] appends a new version and marks the
//!   old current row tombstoned (replaced), never deletes.
//! - Two writers on the same id never silently overwrite: a write for an id
//!   that already exists records a row in `conflicts` and leaves the current
//!   version untouched. [`Store::resolve`] promotes or dismisses it.
//!
//! Plumbing:
//!
//! - [`Store::open`] takes a path and a key, sets the key via `PRAGMA key`,
//!   enables WAL + busy timeout, creates the schema, and verifies the key
//!   before returning. One `Connection` per `Store`, no per-query reopen.
//! - Key material for tests and this VM comes from `ANAMN_TEST_KEY` only
//!   (see [`Store::open_with_env_key`]). No passphrase file is written.
//! - Hot statements use `prepare_cached`; multi-statement writes run in one
//!   transaction.

use std::path::Path;

#[cfg(unix)]
use crate::fs::write_private_file;
use rusqlite::{Connection, Result as SqliteResult, Transaction};

mod cues;
pub use cues::CUE_SERVED_TTL_SECS;
mod hook_runs;
pub use hook_runs::{HOOK_FIRED_MAX_HARNESSES, HookFired, UNFINISHED_CLAIM_SECS};
pub mod lifecycle;
mod proposals;
pub use proposals::{NewPendingProposal, PENDING_PROPOSALS_MAX, PendingKind, PendingProposal};
mod query;
mod recall;
pub use recall::RECALL_SERVED_TTL_SECS;
mod sync;
pub mod token;
mod trust;
mod turns;

pub use token::{AuthToken, Scope, TokenAuditLogEntry};

/// SQLCipher key for tests and this VM. Never a default, never a file.
pub const TEST_KEY_ENV: &str = "ANAMN_TEST_KEY";

/// Production headless key variable, preferred over [`TEST_KEY_ENV`]. The
/// older name reads as test-only while being the real headless path, and CI
/// exports under it with a known constant (P5d, #203).
pub const KEY_ENV: &str = "ANAMN_KEY";

/// The DB key from the environment: [`KEY_ENV`] first, then the legacy
/// [`TEST_KEY_ENV`]. Empty values count as unset.
pub fn key_from_env() -> Option<String> {
    [KEY_ENV, TEST_KEY_ENV]
        .iter()
        .find_map(|name| std::env::var(name).ok().filter(|v| !v.is_empty()))
}

/// New SQLCipher key for [`Store::rekey`]. Never printed.
pub const REKEY_ENV: &str = "ANAMN_REKEY";

/// JSON envelope schema version (mirrors the CLI `--json` contract).
pub const SCHEMA_VERSION: u32 = 1;

/// On-disk schema version, stored in SQLite's `PRAGMA user_version`.
/// Bump this whenever `SCHEMA` changes and add the matching step in
/// `bring_to_current`; version 0 means "created before versioning".
pub const DB_SCHEMA_VERSION: u32 = 7;

/// Absolute cap on a memory's local feedback score. Small on purpose: the
/// ranking weight is a nudge, never a second source of truth for trust.
pub const FEEDBACK_MAX: i64 = 3;

/// Which side of a conflict [`Store::resolve`] keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolvePreference {
    /// The conflicting attempt becomes the new current version.
    Promote,
    /// The version already current stays; the attempt is dismissed.
    KeepCurrent,
}

/// Retention policy for [`Store::prune`] (P2e, #195). Nothing is ever
/// deleted without an explicit call, and both windows are reported back.
#[derive(Debug, Clone, Copy)]
pub struct PruneOptions {
    /// Keep at most this many versions per memory id, newest first. The
    /// current version is never removed.
    pub keep_versions: usize,
    /// Only remove rows older than this many seconds.
    pub older_than_secs: i64,
    /// Count what would go, then roll back without deleting.
    pub dry_run: bool,
}

/// What [`Store::prune`] removed (or would remove, under `dry_run`).
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct PruneReport {
    pub dry_run: bool,
    pub keep_versions: usize,
    pub older_than_secs: i64,
    pub versions: usize,
    pub conflicts: usize,
    pub sync_applied: usize,
    pub fts_rows: usize,
}

/// Cheap row census for `doctor`: where a long-lived store's bytes live.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct RowCounts {
    pub versions: i64,
    pub live: i64,
    pub conflicts_open: i64,
    pub conflicts_resolved: i64,
    pub sync_applied: i64,
    /// Rows in the full-text index; drift against `live` means the index
    /// needs `doctor --rebuild-fts` (#174).
    pub fts_rows: i64,
}

/// Errors from opening or using the encrypted store.
#[derive(Debug)]
pub enum Error {
    /// `ANAMN_TEST_KEY` is missing or empty.
    MissingKey,
    /// Supplied key is empty.
    EmptyKey,
    /// OS keystore refused us (locked, denied, malformed). Never the key.
    Keystore(String),
    /// Requested id / conflict does not exist.
    NotFound(String),
    /// Invalid payload or operation (empty body, resolved twice, bad prefer).
    Invalid(String),
    /// SQLite/SQLCipher failure (includes wrong-key opens, which surface
    /// as `file is not a database` on first read).
    Sqlite(rusqlite::Error),
    /// Export encryption / decryption failure (age).
    Crypto(String),
    /// Filesystem failure (permissions, temp paths, ...).
    Io(std::io::Error),
    /// Sync has no mailbox URL stored (`sync on` / `sync accept` first).
    SyncNotOn(String),
    /// Sync is configured but disabled (`sync off` state).
    SyncOff(String),
    /// HTTP mailbox credential missing (bearer token, payload key) or
    /// half-set on `sync on`. Re-accept the invite to fix.
    SyncCredentials(String),
    /// Mailbox URL unusable for this operation: cleartext HTTP to a
    /// non-loopback host, or a non-HTTP(S) URL where the device
    /// registry (invite/accept/enroll/devices/revoke) is required.
    SyncBadUrl(String),
    /// Mailbox answered HTTP 401: bad bearer token. Re-accept.
    SyncUnauthorized(String),
    /// Mailbox answered HTTP 403: device not enrolled or revoked.
    /// Owner runs `sync enroll`; list with `sync devices`.
    SyncForbidden(String),
    /// Mailbox over quota (HTTP 429). Retry later; the outbox is kept.
    SyncQuota(String),
    /// Network/transport failure reaching the mailbox (timeout,
    /// refused, DNS). Retry later; the outbox is kept.
    SyncNetwork(String),
    /// Mailbox answered with an unexpected failure (non-2xx other than
    /// 401/403/429, undecodable JSON). Outbox kept.
    SyncFailed(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::MissingKey => {
                // Name the preferred variable (the legacy name still works)
                // and the way out of a first run, not just the failure
                // (P6g, #205).
                write!(
                    f,
                    "missing key: nothing in {} / {}, the OS keystore, or a key file ({}, else ~/.config/anamn/key); run `anamn init` to create a store, or `anamn key set` to store its key",
                    KEY_ENV,
                    TEST_KEY_ENV,
                    crate::keystore::KEY_FILE_ENV
                )
            }
            Error::EmptyKey => write!(f, "refusing empty key"),
            Error::Keystore(msg) => write!(f, "keystore error: {msg}"),
            Error::NotFound(id) => write!(f, "not found: {id}"),
            Error::Invalid(msg) => write!(f, "invalid: {msg}"),
            Error::Crypto(msg) => write!(f, "crypto error: {msg}"),
            Error::Sqlite(e) => write!(f, "sqlite error: {e}"),
            Error::Io(e) => write!(f, "io error: {e}"),
            // Sync variants carry the full human detail already (the
            // `--json` envelope reports the code separately), so the
            // human line `anamn: error [<code>]: <message>` reads once.
            Error::SyncNotOn(msg)
            | Error::SyncOff(msg)
            | Error::SyncCredentials(msg)
            | Error::SyncBadUrl(msg)
            | Error::SyncUnauthorized(msg)
            | Error::SyncForbidden(msg)
            | Error::SyncQuota(msg)
            | Error::SyncNetwork(msg)
            | Error::SyncFailed(msg) => write!(f, "{msg}"),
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

/// Machine-readable error code for the CLI `--json` envelope.
pub fn error_code(e: &Error) -> &'static str {
    match e {
        Error::MissingKey | Error::EmptyKey => "missing-key",
        Error::Keystore(_) => "keystore-error",
        Error::NotFound(_) => "not-found",
        Error::Invalid(_) => "invalid",
        Error::Crypto(_) => "crypto-error",
        Error::Sqlite(_) => "storage-error",
        Error::Io(_) => "io-error",
        Error::SyncNotOn(_) => "sync-not-on",
        Error::SyncOff(_) => "sync-off",
        Error::SyncCredentials(_) => "sync-credentials",
        Error::SyncBadUrl(_) => "sync-bad-url",
        Error::SyncUnauthorized(_) => "sync-unauthorized",
        Error::SyncForbidden(_) => "sync-forbidden",
        Error::SyncQuota(_) => "sync-quota",
        Error::SyncNetwork(_) => "sync-network",
        Error::SyncFailed(_) => "sync-failed",
    }
}

#[cfg(test)]
mod error_code_docs {
    use super::*;

    /// Every code `error_code` can return must appear in the documented
    /// "Error codes:" line of `docs/cli.md` (the JSON-envelope section).
    /// Pins the emitted set as a subset of the documented set, so a new
    /// `Error` variant cannot ship undocumented (#156, #126).
    #[test]
    fn every_error_code_is_documented() {
        let docs = include_str!("../../../docs/cli.md");
        let line = docs
            .lines()
            .find(|l| l.starts_with("Error codes:"))
            .expect("docs/cli.md documents an Error codes line");
        let documented: Vec<&str> = line.split('`').skip(1).step_by(2).collect();
        assert!(
            documented.contains(&"sync-failed"),
            "sanity: parsed the documented set: {line}"
        );
        let all = [
            Error::MissingKey,
            Error::EmptyKey,
            Error::Keystore("x".to_string()),
            Error::NotFound("x".to_string()),
            Error::Invalid("x".to_string()),
            Error::Sqlite(rusqlite::Error::QueryReturnedNoRows),
            Error::Crypto("x".to_string()),
            Error::Io(std::io::Error::from(std::io::ErrorKind::Other)),
            Error::SyncNotOn("x".to_string()),
            Error::SyncOff("x".to_string()),
            Error::SyncCredentials("x".to_string()),
            Error::SyncBadUrl("x".to_string()),
            Error::SyncUnauthorized("x".to_string()),
            Error::SyncForbidden("x".to_string()),
            Error::SyncQuota("x".to_string()),
            Error::SyncNetwork("x".to_string()),
            Error::SyncFailed("x".to_string()),
        ];
        for e in &all {
            let code = error_code(e);
            assert!(
                documented.contains(&code),
                "emitted code `{code}` is missing from docs/cli.md: {line}"
            );
        }
    }
}

/// True for the "the key did not open this file" class: SQLCipher
/// reports a wrong key as `file is not a database` on the first read.
fn is_not_a_database(e: &Error) -> bool {
    matches!(e, Error::Sqlite(_)) && e.to_string().contains("not a database")
}

/// First `n` bytes of `path`, if readable.
fn first_bytes(path: &Path, n: usize) -> Option<Vec<u8>> {
    use std::io::Read as _;
    let mut file = std::fs::File::open(path).ok()?;
    let mut buf = vec![0u8; n];
    let read = file.read(&mut buf).ok()?;
    buf.truncate(read);
    Some(buf)
}

/// Translate a failed open into an actionable story, naming the recovery
/// path. A wrong key and a file that is not an anamn store both surface
/// as `file is not a database`; the file's shape tells them apart where
/// it can (a plaintext SQLite header, or a file too small to be an
/// SQLCipher store) and both branches name the same recovery commands.
fn explain_open_failure(path: &Path, e: Error) -> Error {
    if !is_not_a_database(&e) {
        return e;
    }
    let hint = "run `anamn key status` to see which key source is in use, set ANAMN_TEST_KEY to that store's key, or re-store the recovery value with `anamn key set`";
    let shown = path.display();
    let header = first_bytes(path, 16);
    if header.as_deref() == Some(&b"SQLite format 3\0"[..]) {
        return Error::Crypto(format!(
            "{shown} is a plaintext SQLite database, not an anamn store: {hint} will not help here, this file was never an SQLCipher store"
        ));
    }
    // An SQLCipher database is at least a page (>= 512 B) with a random
    // salt header; a tiny or zero-filled file is something else entirely.
    let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let plausible = size >= 512
        && header
            .as_ref()
            .map(|h| h.iter().any(|b| *b != 0))
            .unwrap_or(false);
    if !plausible {
        return Error::Crypto(format!(
            "{shown} is not a usable anamn store (empty, truncated, or not an SQLCipher database): re-copy it from a device that opens it, or point ANAMN_DB at the right file ({hint})"
        ));
    }
    Error::Crypto(format!(
        "wrong key for {shown}, or the file is damaged: this SQLCipher store does not open with the key in use; {hint}"
    ))
}

/// Trust tier for ranking: who vouches for a memory. Derived at read
/// time from provenance + origin (never stored on the row), with an
/// explicit local promotion overriding everything. Display only for
/// provenance (self-asserted); quarantine itself keys off origin and
/// import markers, which cannot be faked across devices.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum TrustTier {
    /// Direct user write on this device.
    User,
    /// Same-device agent/harness write, or LLM-distilled extract.
    Agent,
    /// Vault import (`import:` provenance) awaiting promotion.
    Imported,
    /// Written on another device (`origin` differs).
    Foreign,
}

impl TrustTier {
    /// Sort key: lower ranks first. Deriving `Ord` keeps this total.
    pub fn rank(self) -> u8 {
        match self {
            TrustTier::User => 0,
            TrustTier::Agent => 1,
            TrustTier::Imported => 2,
            TrustTier::Foreign => 3,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            TrustTier::User => "user",
            TrustTier::Agent => "agent",
            TrustTier::Imported => "imported",
            TrustTier::Foreign => "foreign",
        }
    }
}

/// Lifecycle tier for packing detail: how much of a memory a pack carries,
/// never whether the memory exists. Distinct from [`TrustTier`] (who
/// vouches for a row): this one is *age-shaped importance*, decided by the
/// deterministic rules in [`store::lifecycle`] over facts the store already
/// records, and **recorded per version** (`memories.lifecycle`) so
/// `--as-of` answers the tier that was in force then.
///
/// The vocabulary is fixed by anamn#257 §1.2 — `working`, `episodic`,
/// `long-term` — and matches the field-adoption plan for packet 4.
/// Nothing here deletes, tombstones, or hides a memory: `forget` remains
/// the only deletion path, and a `long-term` memory is still found by
/// `search`, still listed by `history`, and still returns its body under
/// `--detail`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Lifecycle {
    /// Written in a session that is still open, or too fresh to leave it.
    /// Packs its body.
    Working,
    /// The session that wrote it is over (nothing has touched it for
    /// [`store::lifecycle::QUIET_AFTER_SECS`]). Packs its body while the
    /// budget allows, its summary once it does not.
    Episodic,
    /// Evidence of reuse (a later pack served it, it was rated useful, it
    /// is linked, or it was curated as an entity alias). Packs its summary.
    LongTerm,
}

impl Lifecycle {
    /// The stored/documented spelling (kebab-case, as #257 wrote it).
    pub fn name(self) -> &'static str {
        match self {
            Lifecycle::Working => "working",
            Lifecycle::Episodic => "episodic",
            Lifecycle::LongTerm => "long-term",
        }
    }

    /// Closed vocabulary: unknown strings are refused, never guessed.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "working" => Some(Lifecycle::Working),
            "episodic" => Some(Lifecycle::Episodic),
            "long-term" => Some(Lifecycle::LongTerm),
            _ => None,
        }
    }
}

/// Derive the tier for one row. Pure function (no DB): `own_device` is
/// this store's [`Store::device_id`]. Empty origins are legacy rows and
/// read as local. Promotion overrides are applied by
/// [`Store::trust_tier`], not here.
/// Stable 64-bit FNV-1a hash of a body, lowercase hex. The serve log and
/// the import skip must agree on it, so it lives beside the store rather
/// than in a caller (#201 item 2).
pub fn body_hash(body: &str) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in body.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}

pub fn derive_trust(provenance: Option<&str>, origin: &str, own_device: &str) -> TrustTier {
    if !origin.is_empty() && origin != own_device {
        return TrustTier::Foreign;
    }
    let mut tier = TrustTier::User;
    // `capture:explicit` is the user's own instruction a hook stored
    // verbatim (#341): the harness only carried it, so its `harness:` token
    // does not lower it. Any other `capture:` row carries model text (a
    // correction keeps the reply's start), so agent tier. `import:` still
    // quarantines.
    let own_words =
        provenance.is_some_and(|p| p.split_whitespace().any(|t| t == "capture:explicit"));
    if let Some(prov) = provenance {
        for token in prov.split_whitespace() {
            if token.starts_with("import:") {
                tier = tier.max(TrustTier::Imported);
            } else if token.starts_with("extract:")
                || (token.starts_with("capture:") && token != "capture:explicit")
                || (token.starts_with("harness:") && !own_words)
            {
                tier = tier.max(TrustTier::Agent);
            }
        }
    }
    tier
}

/// Harness name from a provenance string (`harness:<name>` token), if any.
/// Precedence matching is exact; `harness:claude` never matches `claude-code`.
pub fn provenance_harness(provenance: Option<&str>) -> Option<&str> {
    provenance?
        .split_whitespace()
        .find_map(|token| token.strip_prefix("harness:"))
}

/// Link relation vocabulary (closed: unknown strings are rejected at
/// the CLI, and [`LinkRelation::parse`] falls back to `Relates` when
/// reading).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkRelation {
    /// Temporal chain (`liked A, later liked B`).
    Follows,
    /// Topical association.
    Relates,
    /// User-declared duplicates (feeds maintain proposals).
    Duplicates,
    /// A newer belief that builds on an older one (#201).
    Extends,
    /// A belief derived from another (#201).
    Derives,
}

impl LinkRelation {
    pub fn name(self) -> &'static str {
        match self {
            LinkRelation::Follows => "follows",
            LinkRelation::Relates => "relates",
            LinkRelation::Duplicates => "duplicates",
            LinkRelation::Extends => "extends",
            LinkRelation::Derives => "derives",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "follows" => Some(LinkRelation::Follows),
            "relates" => Some(LinkRelation::Relates),
            "duplicates" => Some(LinkRelation::Duplicates),
            "extends" => Some(LinkRelation::Extends),
            "derives" => Some(LinkRelation::Derives),
            _ => None,
        }
    }
}

/// Edge direction relative to the queried memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkDirection {
    Out,
    In,
}

/// A device this store has seen write, from the memory versions it holds.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct DeviceSeen {
    pub device_id: String,
    /// Distinct memories with a version from this device.
    pub memories: i64,
    /// Creation time of its newest version here.
    pub last_write_at: i64,
}

/// One linked neighbor: who, how, which way.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Neighbor {
    pub id: String,
    pub relation: LinkRelation,
    pub direction: LinkDirection,
}

/// Payload for creating a memory. `id: None` mints a fresh ULID.
#[derive(Debug, Clone, Default)]
pub struct NewMemory {
    pub id: Option<String>,
    pub body: String,
    pub facets: Vec<String>,
    pub tags: Vec<String>,
    pub provenance: Option<String>,
    pub valid_from: Option<i64>,
    pub valid_to: Option<i64>,
}

/// A stored memory version.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Memory {
    pub id: String,
    pub body: String,
    pub facets: Vec<String>,
    pub tags: Vec<String>,
    pub provenance: Option<String>,
    pub version: i64,
    pub tombstone: bool,
    pub valid_from: Option<i64>,
    pub valid_to: Option<i64>,
    pub origin: String,
    pub created_at: i64,
    pub updated_at: i64,
    /// Recorded lifecycle tier of this version (packet 4): what the store
    /// knew at write time, moved only by a recorded [`Store::set_lifecycle`]
    /// transition, never derived again on read. `--as-of` readers answer the
    /// tier that was in force then from the transition timeline.
    pub lifecycle: Lifecycle,
}

/// A recorded write conflict: a write for an existing id that was kept out
/// of the version chain until resolved.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Conflict {
    pub id: String,
    pub memory_id: String,
    /// Version the writer based on, if it stated one (`None` = no precondition).
    pub base_version: Option<i64>,
    pub current_version: i64,
    pub body: String,
    pub facets: Vec<String>,
    pub tags: Vec<String>,
    pub provenance: Option<String>,
    pub created_at: i64,
    pub status: String,
    pub resolved_version: Option<i64>,
}

/// One step of a memory's journey (P2d, #172): a stored version, or a
/// conflicting attempt that was dismissed, with the reason it happened.
#[derive(Debug, Clone, serde::Serialize)]
pub struct JourneyStep {
    /// Version number for a stored version; `None` for a dismissed attempt.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<i64>,
    pub body: String,
    /// `current`, `superseded`, `conflict-won`, or `conflict-lost`.
    pub reason: &'static str,
    /// Trigger id: the resolved conflict, when one produced this step.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    /// Unix seconds the step entered the record (order key).
    pub at: i64,
}

/// Outcome of [`Store::remember`]: a fresh version, or a recorded conflict.
#[derive(Debug)]
pub enum WriteResult {
    Created(Memory),
    Conflict(Conflict),
}

/// One origin-device sync event (WP5 filesystem transport).
///
/// Events are created only by local writes ([`Store::remember`],
/// [`Store::supersede`], promote-[`Store::resolve`]). Applying a remote
/// event never creates another event: replicas apply, never re-upload.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SyncEvent {
    pub event_id: String,
    pub memory_id: String,
    pub body: String,
    pub facets: Vec<String>,
    pub tags: Vec<String>,
    pub provenance: Option<String>,
    pub valid_from: Option<i64>,
    pub valid_to: Option<i64>,
    /// Device that originated the write ([`Store::device_id`]).
    pub origin: String,
    pub created_at: i64,
    /// `create` (default), `supersede`, `link`, or `unlink`.
    /// Missing in old mailbox files.
    #[serde(default = "default_sync_op")]
    pub op: String,
    /// Edge target for `link`/`unlink` ops: the other endpoint ULID
    /// (`memory_id` carries `from`). `None` in old mailbox files.
    #[serde(default)]
    pub link_to: Option<String>,
    /// Edge relation name for `link`, or the scoped relation for
    /// `unlink`; `None` on `unlink` means all relations on the pair.
    #[serde(default)]
    pub link_relation: Option<String>,
}

fn default_sync_op() -> String {
    "create".to_string()
}

/// Optional ranking adjustments for `search`. The default is today's
/// pure-BM25 ordering, byte-identical; every knob is explicit and
/// deterministic (P3d, #178).
/// True when `memory` carries every listed facet and tag; empty lists
/// constrain nothing. Tokens are trimmed (a comma-separated list leaves
/// spaces) and compared with the same Unicode lowercasing the writer
/// applies, so an accented facet matches either way. Shared by search's
/// filters and by `context` packing (P6g, #205).
pub fn matches_filter(memory: &Memory, facets: &[String], tags: &[String]) -> bool {
    let has = |wanted: &[String], present: &[String]| {
        wanted
            .iter()
            .map(|w| w.trim().to_lowercase())
            .filter(|w| !w.is_empty())
            .all(|w| present.iter().any(|p| p.to_lowercase() == w))
    };
    has(facets, &memory.facets) && has(tags, &memory.tags)
}

#[derive(Debug, Clone, Default)]
pub struct RankingOptions {
    /// Recency half-life in days; `None` or `<= 0` disables the blend.
    /// When set, rows are ordered by BM25 normalized to the best match
    /// minus `0.25 * 0.5^(age_days / half_life)`, ties by id.
    pub recency_half_life_days: Option<f64>,
    /// Only rows carrying **all** of these facets (P6g, #205). Empty means
    /// no facet filter, so the default is byte-identical.
    pub require_facets: Vec<String>,
    /// Only rows carrying **all** of these tags.
    pub require_tags: Vec<String>,
    /// The named fusion the caller asked for (issue #261). `None` is the
    /// default: no fusion in play, the pre-fusion ordering, byte-identical.
    /// `Some` names the mode and weights the ranking applies, and `--explain`
    /// reports them.
    pub fusion: Option<crate::recommend::FusionChoice>,
    /// Only rows whose current version was written at or after this unix
    /// second (`updated_at`; J4, #342). `None` is no bound.
    pub since: Option<i64>,
    /// Only rows whose current version was written at or before this unix
    /// second.
    pub until: Option<i64>,
    /// Order newest first (`updated_at` descending, ties by id descending)
    /// instead of by relevance. Skips the trust partition: the request is
    /// a timeline, not a ranking.
    pub newest_first: bool,
}

impl RankingOptions {
    /// True when a time bound or the newest-first order is in play, which
    /// also lets an empty query list the live set instead of erroring.
    pub fn is_timeline(&self) -> bool {
        self.since.is_some() || self.until.is_some() || self.newest_first
    }

    /// True when the row's `updated_at` is inside the requested bounds.
    fn in_range(&self, memory: &Memory) -> bool {
        self.since.is_none_or(|t| memory.updated_at >= t)
            && self.until.is_none_or(|t| memory.updated_at <= t)
    }

    /// True when the row satisfies every requested facet and tag.
    fn admits(&self, memory: &Memory) -> bool {
        matches_filter(memory, &self.require_facets, &self.require_tags)
    }
}

/// Weight of the recency term relative to the normalized BM25 range: a row
/// a quarter of the range worse can be beaten by a fresh one.
const RECENCY_WEIGHT: f64 = 0.25;

/// Reorder BM25 rows by decayed score for [`RankingOptions`]. Normalizing
/// by the best (most negative) BM25 keeps the blend independent of corpus
/// scale, which varies wildly between stores. `now` is passed in so the
/// caller can report the same decayed term under `--explain` (issue #258)
/// instead of a second reading of the clock.
fn blend_recency(hits: Vec<(Memory, f64)>, half_life_days: f64, now: i64) -> Vec<(Memory, f64)> {
    let scale = hits
        .iter()
        .map(|(_, s)| s.abs())
        .fold(0.0f64, f64::max)
        .max(f64::EPSILON);
    let mut out: Vec<(Memory, f64, f64)> = hits
        .into_iter()
        .map(|(m, score)| {
            let age_days = (now - m.updated_at).max(0) as f64 / 86_400.0;
            let decay = 0.5f64.powf(age_days / half_life_days);
            (m, score, score / scale - RECENCY_WEIGHT * decay)
        })
        .collect();
    out.sort_by(|a, b| a.2.total_cmp(&b.2).then_with(|| a.0.id.cmp(&b.0.id)));
    out.into_iter().map(|(m, score, _)| (m, score)).collect()
}

/// Like [`blend_recency`], with the named fusion's weights (issue #261): the
/// lexical signal is weighted by `bm25` and the recency signal by `recency`.
/// The default weights are `1.0`, and multiplying by one is exact, so with
/// them this key is bit-identical to [`blend_recency`]'s.
///
/// With no half-life the recency arm is off and the only weighted signal is
/// `bm25`, a positive scalar on a score the hits are already ordered by — so
/// the input order *is* the ranking, ties included, and it is returned
/// untouched. That is not an optimization but the equality the default path
/// needs: the general path below tie-breaks by id, which would reorder a tied
/// pair the default (no fusion) path leaves alone. A `bm25` weight of zero is
/// the one no-half-life case that is not order-preserving (every score lands
/// in one tie group), so it takes the general path and orders by id.
///
/// `now` is only read when a half-life armed the recency arm, so a fusion
/// without one pays for no clock, exactly like the default path.
fn blend_weighted(
    hits: Vec<(Memory, f64)>,
    half_life_days: Option<f64>,
    now: Option<i64>,
    weights: &crate::recommend::Weights,
) -> Vec<(Memory, f64)> {
    let lexical_weight = weights.get("bm25");
    let recency_weight = weights.get("recency");
    if half_life_days.is_none() && lexical_weight > 0.0 {
        return hits;
    }
    match (half_life_days, now) {
        (Some(half_life), Some(now)) => {
            let scale = hits
                .iter()
                .map(|(_, s)| s.abs())
                .fold(0.0f64, f64::max)
                .max(f64::EPSILON);
            let mut out: Vec<(Memory, f64, f64)> = hits
                .into_iter()
                .map(|(m, score)| {
                    let age_days = (now - m.updated_at).max(0) as f64 / 86_400.0;
                    let decay = 0.5f64.powf(age_days / half_life);
                    let key =
                        lexical_weight * (score / scale) - recency_weight * RECENCY_WEIGHT * decay;
                    (m, score, key)
                })
                .collect();
            out.sort_by(|a, b| a.2.total_cmp(&b.2).then_with(|| a.0.id.cmp(&b.0.id)));
            out.into_iter().map(|(m, score, _)| (m, score)).collect()
        }
        _ => {
            // A zero lexical weight: every score is in one tie group, so the
            // id tie-break is the whole order. `0.0 * score` would be `-0.0`
            // for the negative BM25 ranks and `total_cmp` orders that below
            // `0.0`, so the key is normalized instead of multiplied.
            let key = |score: f64| {
                if lexical_weight == 0.0 {
                    0.0
                } else {
                    lexical_weight * score
                }
            };
            let mut out: Vec<(Memory, f64, f64)> = hits
                .into_iter()
                .map(|(m, score)| (m, score, key(score)))
                .collect();
            out.sort_by(|a, b| a.2.total_cmp(&b.2).then_with(|| a.0.id.cmp(&b.0.id)));
            out.into_iter().map(|(m, score, _)| (m, score)).collect()
        }
    }
}

/// The search arms for RRF (issue #261): `(name, value per hit)`. The
/// lexical arm ranks by BM25 relevance; the recency arm exists only when a
/// half-life armed it. `hits` is in hit order.
fn search_arms(
    hits: &[(Memory, f64)],
    half_life_days: Option<f64>,
    now: Option<i64>,
) -> Vec<(&'static str, Vec<f64>)> {
    let mut arms: Vec<(&'static str, Vec<f64>)> =
        vec![("bm25", hits.iter().map(|(_, score)| -score).collect())];
    if let (Some(half_life), Some(now)) = (half_life_days, now) {
        arms.push((
            "recency",
            hits.iter()
                .map(|(m, _)| {
                    let age_days = (now - m.updated_at).max(0) as f64 / 86_400.0;
                    0.5f64.powf(age_days / half_life)
                })
                .collect(),
        ));
    }
    arms
}

/// Encrypted memory store. Owns a single [`Connection`].
pub struct Store {
    conn: Connection,
}

/// One page of ranked search results plus the full match count, so a
/// caller can tell "50 matches" from "50 of 72" (issue #65). `hits` is
/// the `offset..offset+limit` slice, trust-partitioned like live search.
#[derive(Debug, Clone)]
pub struct SearchPage {
    /// The page's hits (already trust-partitioned / harness-preferred).
    pub hits: Vec<(Memory, f64)>,
    /// Total matches before `limit`/`offset` were applied.
    pub total: usize,
}

impl SearchPage {
    /// True when rows exist beyond `offset + hits.len()`.
    pub fn truncated(&self, offset: usize) -> bool {
        offset + self.hits.len() < self.total
    }
}

/// A synced id is 1..=128 ASCII alphanumerics or `-_.:`: ULIDs, UUIDs and
/// prefixed import ids fit; quotes, markup and whitespace never do. Ids reach
/// HTML attributes, JS and file names on every surface (#381).
pub(crate) fn plain_sync_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

/// Fresh ULID. ulid 3 generates through `Generator` (`Ulid::new()` is
/// gone). A fresh generator per call matches the old behaviour: ulid 1's
/// `Ulid::new()` was `from_datetime(now)`, i.e. random per call and not
/// monotonic within a millisecond either. The overflow path needs 2^80
/// ids in one millisecond and is unreachable here.
fn new_ulid() -> String {
    ulid::Generator::default()
        .generate()
        .expect("ulid generator overflow")
        .to_string()
}

/// Finishes SQLite's process-wide initialisation, SQLCipher's part included,
/// on one thread before any store is keyed. `sqlite3_initialize` marks SQLite
/// initialised *before* it runs SQLCipher's extra init (which seeds OpenSSL's
/// RNG on Linux), so a second thread opening at the same moment returned
/// early and failed `PRAGMA key` with "sqlcipher not initialized".
fn sqlcipher_ready() {
    static READY: std::sync::Once = std::sync::Once::new();
    READY.call_once(|| {
        // Keying an in-memory connection succeeds only once SQLCipher's init
        // has finished, so it confirms readiness even if another caller had
        // already started the initialisation. Bounded: on a persistent
        // failure the real open below reports the error as before.
        for _ in 0..1000 {
            let keyed =
                Connection::open_in_memory().and_then(|c| c.pragma_update(None, "key", "ready"));
            if keyed.is_ok() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    });
}

impl Store {
    /// Open (creating if needed) the encrypted store at `path` with `key`.
    ///
    /// Applies `PRAGMA key`, WAL journal mode, and a busy timeout, ensures
    /// the file is mode 0600, creates the schema (migrating the WP1a spike
    /// shape if found), and verifies the key with a probe read so a wrong
    /// key fails here, not later.
    pub fn open(path: &Path, key: &str) -> Result<Self, Error> {
        if key.is_empty() {
            return Err(Error::EmptyKey);
        }
        // Pre-create owner-only: `Connection::open` follows the process
        // umask (typically 0644), which left a world-readable window
        // before the late chmod. `restrict_file_mode` below stays as
        // belt-and-braces for pre-existing files.
        #[cfg(unix)]
        if !path.exists() {
            write_private_file(path, &[])?;
        }
        // SQLite creates the WAL/SHM sidecars lazily — during the setup
        // below or on a later write — so no chmod after open can cover
        // them. Own the process umask instead: the process that owns a
        // store creates its files 0600 from the first write onward
        // (P5c, #142).
        #[cfg(unix)]
        set_owner_only_umask();
        sqlcipher_ready();
        let conn = Connection::open(path)?;
        // Key must be set before any other database use.
        conn.pragma_update(None, "key", key)?;
        // Every statement from here on can be the file's first real read
        // (the journal-mode pragma is), so run the setup as one step and
        // translate its failure once (P1f, #192).
        let setup = || -> Result<(), Error> {
            conn.pragma_update(None, "journal_mode", "WAL")?;
            conn.busy_timeout(std::time::Duration::from_millis(5_000))?;
            // Version-gated migration, then the (idempotent) schema.
            let from: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
            bring_to_current(&conn, u32::try_from(from.max(0)).unwrap_or(u32::MAX))?;
            // Probe read: proves the key is correct (wrong key -> error here).
            let _: i64 = conn.query_row("SELECT count(*) FROM memories", [], |r| r.get(0))?;
            Ok(())
        };
        if let Err(e) = setup() {
            return Err(explain_open_failure(path, e));
        }
        restrict_file_mode(path)?;
        Ok(Store { conn })
    }

    /// SQLCipher build string (e.g. `4.6.0 community`). Exposed for
    /// `doctor` and for the smoke test that must fail loudly if a
    /// dependency bump weakens at-rest crypto (P5d, #141).
    pub fn cipher_version(&self) -> Result<String, Error> {
        Ok(self
            .conn
            .query_row("PRAGMA cipher_version", [], |r| r.get(0))?)
    }

    /// The KDF/format parameters actually in force: `(kdf_iter,
    /// cipher_page_size)`. The store sets neither, so these are the
    /// provider defaults — pinned by a test so they cannot drift silently
    /// (P5d, #141).
    pub fn cipher_settings(&self) -> Result<(i64, i64), Error> {
        // SQLCipher reports these pragmas as text, not integers.
        let iter: String = self.conn.query_row("PRAGMA kdf_iter", [], |r| r.get(0))?;
        let page: String = self
            .conn
            .query_row("PRAGMA cipher_page_size", [], |r| r.get(0))?;
        let parse = |raw: String| {
            raw.trim()
                .parse::<i64>()
                .map_err(|_| Error::Invalid(format!("cipher pragma returned {raw:?}")))
        };
        Ok((parse(iter)?, parse(page)?))
    }

    /// Rebuild the full-text index from the stored rows and report how
    /// many rows it now holds. Repair path for `doctor --rebuild-fts`.
    pub fn rebuild_fts(&self) -> Result<usize, Error> {
        rebuild_fts(&self.conn)
    }

    /// Open using the `ANAMN_TEST_KEY` env var. Errors when it is missing
    /// or empty. This is the only key source on this VM and in tests.
    pub fn open_with_env_key(path: &Path) -> Result<Self, Error> {
        let key = key_from_env().ok_or(Error::MissingKey)?;
        Store::open(path, &key)
    }

    /// Open using env → OS keystore resolution. Returns the store and
    /// where its key came from (for shadowing warnings and rekey routing).
    pub fn open_with_resolved_key(
        path: &Path,
    ) -> Result<(Self, crate::keystore::KeySource), Error> {
        let file = crate::keystore::KeyFile::from_env();
        let (key, source) =
            crate::keystore::resolve_db_key(&crate::keystore::OsStore, file.as_ref())?;
        Ok((Store::open(path, &key)?, source))
    }

    /// Rewrite the SQLCipher file under `new_key`. Verify with a probe
    /// read before returning. The old key must fail to open afterwards.
    pub fn rekey(&mut self, new_key: &str) -> Result<(), Error> {
        if new_key.is_empty() {
            return Err(Error::EmptyKey);
        }
        self.conn
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
        self.conn.pragma_update(None, "rekey", new_key)?;
        let _: i64 = self
            .conn
            .query_row("SELECT count(*) FROM memories", [], |r| r.get(0))?;
        Ok(())
    }

    /// Default database path: `$ANAMN_DB`, else XDG data `anamn/memory.db`.
    pub fn default_path() -> Result<std::path::PathBuf, Error> {
        if let Ok(p) = std::env::var("ANAMN_DB")
            && !p.is_empty()
        {
            return Ok(std::path::PathBuf::from(p));
        }
        let base = std::env::var("XDG_DATA_HOME")
            .ok()
            .map(std::path::PathBuf::from);
        let base = base.or_else(|| {
            std::env::var("HOME")
                .ok()
                .map(|h| std::path::PathBuf::from(h).join(".local/share"))
        });
        let base = base.ok_or_else(|| Error::Invalid("no home directory".to_string()))?;
        Ok(base.join("anamn/memory.db"))
    }

    /// Remember a memory.
    ///
    /// - Fresh id (or minted ULID): inserts version 1, returns `Created`.
    /// - Existing id: records a `Conflict` and leaves the current version
    ///   untouched. Never silently overwrites.
    pub fn remember(&mut self, m: NewMemory) -> Result<WriteResult, Error> {
        if m.body.trim().is_empty() {
            return Err(Error::Invalid("body must not be empty".to_string()));
        }
        let facets = normalize_facets(&m.facets);
        let tags = normalize_tags(&m.tags);
        let now = now_secs();
        let tx = self.conn.transaction()?;
        let origin = device_id_tx(&tx)?;
        let id = match m.id {
            // A caller-supplied id (import) must be one every peer accepts,
            // or it is stored here and dropped by every replica (#381).
            Some(id) if !plain_sync_id(&id) => {
                return Err(Error::Invalid(format!(
                    "memory id {id:?} is not a plain token (1-128 of A-Z a-z 0-9 - _ . :)"
                )));
            }
            Some(id) => id,
            None => new_ulid(),
        };
        let current = current_version(&tx, &id)?;
        match current {
            None => {
                let mem = insert_version(
                    &tx,
                    &id,
                    1,
                    &m.body,
                    &facets,
                    &tags,
                    m.provenance.as_deref(),
                    m.valid_from,
                    m.valid_to,
                    &origin,
                    now,
                )?;
                insert_outbox(
                    &tx,
                    &id,
                    &m.body,
                    &facets,
                    &tags,
                    m.provenance.as_deref(),
                    m.valid_from,
                    m.valid_to,
                    &origin,
                    now,
                    "create",
                    None,
                    None,
                )?;
                tx.commit()?;
                Ok(WriteResult::Created(mem))
            }
            Some(cur) => {
                let conflict = insert_conflict(
                    &tx,
                    &id,
                    None,
                    cur.memory.version,
                    &m.body,
                    &facets,
                    &tags,
                    m.provenance.as_deref(),
                    now,
                )?;
                tx.commit()?;
                Ok(WriteResult::Conflict(conflict))
            }
        }
    }

    /// Current journal mode (expected `wal`). Cheap probe for `doctor`.
    pub fn journal_mode(&self) -> Result<String, Error> {
        self.conn
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .map_err(Error::from)
    }

    /// Ordered journey of a memory (P2d, #172): every stored version plus
    /// each conflicting attempt that was dismissed, with the reason and,
    /// for conflict steps, the conflict id that caused them. Derived from
    /// the version chain and the conflict rows — no body duplication.
    pub fn journey(&self, id: &str) -> Result<Vec<JourneyStep>, Error> {
        let versions = self.history(id)?;
        // Conflicts resolved with 'promoted' produced a stored version;
        // 'kept' ones are dismissed attempts that are still part of the
        // story.
        let mut won_by: std::collections::HashMap<i64, String> = std::collections::HashMap::new();
        let mut steps: Vec<JourneyStep> = Vec::new();
        {
            let mut stmt = self.conn.prepare_cached(
                "SELECT id, body, resolved_version, resolution, created_at, resolved_at
                 FROM conflicts WHERE memory_id = ?1 AND status = 'resolved'",
            )?;
            let rows = stmt.query_map([id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, Option<i64>>(5)?,
                ))
            })?;
            for row in rows {
                let (cid, body, resolved_version, resolution, created_at, resolved_at) = row?;
                // Order by when it was resolved, not when it was raised.
                let at = resolved_at.unwrap_or(created_at);
                match (resolution.as_deref(), resolved_version) {
                    (Some("promoted"), Some(v)) => {
                        won_by.insert(v, cid);
                    }
                    (Some("kept"), _) => steps.push(JourneyStep {
                        version: None,
                        body,
                        reason: "conflict-lost",
                        by: Some(cid),
                        at,
                    }),
                    // Resolved before the resolution column existed: the
                    // outcome is unknowable, so the step is omitted rather
                    // than guessed.
                    _ => {}
                }
            }
        }
        let last = versions.len().saturating_sub(1);
        for (i, m) in versions.into_iter().enumerate() {
            let won = won_by.get(&m.version);
            // The head is always `current` (or `dropped` when it was
            // tombstoned without a replacement) so a reader can find it;
            // `by` still carries the conflict that produced it. Earlier
            // versions say whether a conflict or a plain supersede moved
            // them on.
            let (reason, by) = if i == last {
                if m.tombstone {
                    ("dropped", None)
                } else {
                    ("current", won.cloned())
                }
            } else if let Some(cid) = won {
                ("conflict-won", Some(cid.clone()))
            } else {
                ("superseded", None)
            };
            steps.push(JourneyStep {
                version: Some(m.version),
                body: m.body,
                reason,
                by,
                at: m.created_at,
            });
        }
        // Same-second ties are common (and universal in tests): a stored
        // version sorts before a dismissed attempt stamped in the same
        // second, and versions keep their numeric order.
        steps.sort_by_key(|s| {
            (
                s.at,
                u8::from(s.version.is_none()),
                s.version.unwrap_or(i64::MAX),
            )
        });
        Ok(steps)
    }

    /// Remove old rows under an explicit policy (P2e, #195): keep the
    /// newest `keep_versions` versions per id, drop resolved conflicts and
    /// `sync_applied` rows older than the window. Live and current rows,
    /// open conflicts and pending outbox events are never touched. A dry
    /// run executes the deletes and rolls the transaction back, so the
    /// counts are exact.
    pub fn prune(&mut self, opts: PruneOptions) -> Result<PruneReport, Error> {
        if opts.keep_versions == 0 {
            return Err(Error::Invalid(
                "prune: keep-versions must be at least 1".to_string(),
            ));
        }
        let cutoff = now_secs() - opts.older_than_secs.max(0);
        let tx = self.conn.transaction()?;
        // Superseded versions beyond the keep window. ROW_NUMBER orders
        // newest first, so the current version (rn = 1) is never eligible.
        let doomed: Vec<(String, i64, Option<i64>)> = {
            let mut stmt = tx.prepare(
                "SELECT id, version, fts_rowid FROM (
                     SELECT id, version, fts_rowid, created_at,
                            ROW_NUMBER() OVER (PARTITION BY id ORDER BY version DESC) AS rn
                     FROM memories)
                 WHERE rn > ?1 AND created_at <= ?2",
            )?;
            let rows = stmt
                .query_map(rusqlite::params![opts.keep_versions as i64, cutoff], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })?;
            rows.collect::<SqliteResult<Vec<_>>>()?
        };
        let mut fts_rows = 0usize;
        for (id, version, fts) in &doomed {
            tx.execute(
                "DELETE FROM memories WHERE id = ?1 AND version = ?2",
                rusqlite::params![id, version],
            )?;
            if let Some(rowid) = fts {
                fts_rows += tx.execute("DELETE FROM memories_fts WHERE rowid = ?1", [rowid])?;
            }
        }
        let conflicts = tx.execute(
            "DELETE FROM conflicts WHERE status = 'resolved'
               AND COALESCE(resolved_at, created_at) <= ?1",
            [cutoff],
        )?;
        let sync_applied =
            tx.execute("DELETE FROM sync_applied WHERE applied_at <= ?1", [cutoff])?;
        let report = PruneReport {
            dry_run: opts.dry_run,
            keep_versions: opts.keep_versions,
            older_than_secs: opts.older_than_secs,
            versions: doomed.len(),
            conflicts,
            sync_applied,
            fts_rows,
        };
        if opts.dry_run {
            tx.rollback()?;
        } else {
            tx.commit()?;
        }
        Ok(report)
    }

    /// Replace a memory's body with a new version.
    ///
    /// The old current row is kept and marked tombstoned (replaced); facets,
    /// tags and provenance carry over. A validity window passed here
    /// replaces the old one; an omitted end of the window is carried over,
    /// so a supersede can extend or shorten a memory's life (#161).
    pub fn supersede(
        &mut self,
        id: &str,
        body: &str,
        valid_from: Option<i64>,
        valid_to: Option<i64>,
    ) -> Result<Memory, Error> {
        self.supersede_adding_tags(id, body, valid_from, valid_to, &[])
    }

    /// [`Store::supersede`] that also adds `add_tags` to the carried-over
    /// tags (`supersede --cue`, A7). The new version and its outbox event
    /// carry the merged set, so the tags sync with the memory.
    pub fn supersede_adding_tags(
        &mut self,
        id: &str,
        body: &str,
        valid_from: Option<i64>,
        valid_to: Option<i64>,
        add_tags: &[String],
    ) -> Result<Memory, Error> {
        if body.trim().is_empty() {
            return Err(Error::Invalid("body must not be empty".to_string()));
        }
        let tx = self.conn.transaction()?;
        let cur = current_version(&tx, id)?.ok_or_else(|| Error::NotFound(id.to_string()))?;
        let valid_from = valid_from.or(cur.memory.valid_from);
        let valid_to = valid_to.or(cur.memory.valid_to);
        if matches!((valid_from, valid_to), (Some(from), Some(to)) if from > to) {
            return Err(Error::Invalid(
                "valid-from is after valid-until".to_string(),
            ));
        }
        let tags = normalize_tags(&[cur.memory.tags.clone(), add_tags.to_vec()].concat());
        let now = now_secs();
        let origin = device_id_tx(&tx)?;
        tx.execute(
            "UPDATE memories SET tombstone = 1 WHERE id = ?1 AND version = ?2",
            rusqlite::params![id, cur.memory.version],
        )?;
        let mem = insert_version(
            &tx,
            id,
            cur.memory.version + 1,
            body,
            &cur.memory.facets,
            &tags,
            cur.memory.provenance.as_deref(),
            valid_from,
            valid_to,
            &origin,
            now,
        )?;
        insert_outbox(
            &tx,
            id,
            body,
            &cur.memory.facets,
            &tags,
            cur.memory.provenance.as_deref(),
            valid_from,
            valid_to,
            &origin,
            now,
            "supersede",
            None,
            None,
        )?;
        // Old FTS row belongs to the replaced version: drop it.
        if let Some(fts) = cur.fts_rowid {
            tx.execute("DELETE FROM memories_fts WHERE rowid = ?1", [fts])?;
        }
        tx.commit()?;
        Ok(mem)
    }

    /// Resolve a conflict.
    ///
    /// [`ResolvePreference::Promote`] makes the attempted body the new
    /// current version (keeping the current version's validity window);
    /// [`ResolvePreference::KeepCurrent`] dismisses the attempt. Returns
    /// the version that won.
    pub fn resolve(
        &mut self,
        conflict_id: &str,
        preference: ResolvePreference,
    ) -> Result<Memory, Error> {
        let tx = self.conn.transaction()?;
        let conflict: Conflict = tx
            .query_row(
                "SELECT id, memory_id, base_version, current_version, body, facets,
                        tags, provenance, created_at, status, resolved_version
                 FROM conflicts WHERE id = ?1",
                [conflict_id],
                conflict_from_row,
            )
            .map_err(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => Error::NotFound(conflict_id.to_string()),
                other => Error::Sqlite(other),
            })?;
        if conflict.status != "open" {
            return Err(Error::Invalid(format!(
                "conflict {conflict_id} is already resolved"
            )));
        }
        let now = now_secs();
        let origin = device_id_tx(&tx)?;
        let won = match preference {
            ResolvePreference::Promote => {
                let cur = current_version(&tx, &conflict.memory_id)?
                    .ok_or_else(|| Error::NotFound(conflict.memory_id.clone()))?;
                tx.execute(
                    "UPDATE memories SET tombstone = 1 WHERE id = ?1 AND version = ?2",
                    rusqlite::params![conflict.memory_id, cur.memory.version],
                )?;
                let mem = insert_version(
                    &tx,
                    &conflict.memory_id,
                    cur.memory.version + 1,
                    &conflict.body,
                    &conflict.facets,
                    &conflict.tags,
                    conflict.provenance.as_deref(),
                    cur.memory.valid_from,
                    cur.memory.valid_to,
                    &origin,
                    now,
                )?;
                insert_outbox(
                    &tx,
                    &conflict.memory_id,
                    &conflict.body,
                    &conflict.facets,
                    &conflict.tags,
                    conflict.provenance.as_deref(),
                    cur.memory.valid_from,
                    cur.memory.valid_to,
                    &origin,
                    now,
                    "supersede",
                    None,
                    None,
                )?;
                if let Some(fts) = cur.fts_rowid {
                    tx.execute("DELETE FROM memories_fts WHERE rowid = ?1", [fts])?;
                }
                tx.execute(
                    "UPDATE conflicts SET status = 'resolved', resolved_version = ?1, resolution = 'promoted',
                            resolved_at = ?2
                 WHERE id = ?3",
                    rusqlite::params![mem.version, now, conflict.id],
                )?;
                mem
            }
            ResolvePreference::KeepCurrent => {
                let cur = current_version(&tx, &conflict.memory_id)?
                    .ok_or_else(|| Error::NotFound(conflict.memory_id.clone()))?;
                let mem = cur.memory;
                tx.execute(
                    "UPDATE conflicts SET status = 'resolved', resolved_version = ?1, resolution = 'kept',
                            resolved_at = ?2
                 WHERE id = ?3",
                    rusqlite::params![mem.version, now, conflict.id],
                )?;
                mem
            }
        };
        tx.commit()?;
        Ok(won)
    }

    /// Tombstone the current version of a memory without replacement.
    /// The row stays in history (recoverable via [`Store::supersede`]
    /// with the old body); the id leaves the live set, search, and
    /// context immediately.
    ///
    /// Local-only (never synced, like promotions): no outbox event is
    /// recorded, so remote replicas still show the id live until they
    /// drop it themselves. Fails [`Error::NotFound`] for unknown ids;
    /// already-tombstoned currents are a no-op success.
    pub fn tombstone(&mut self, id: &str) -> Result<(), Error> {
        let cur = self.get(id)?;
        if cur.tombstone {
            return Ok(());
        }
        self.conn.execute(
            "UPDATE memories SET tombstone = 1 WHERE id = ?1 AND version = ?2",
            rusqlite::params![id, cur.version],
        )?;
        Ok(())
    }

    /// All recorded feedback, for the packing weights. One query.
    pub fn feedback_scores(&self) -> Result<std::collections::HashMap<String, i64>, Error> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT memory_id, score FROM feedback")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        Ok(rows.collect::<SqliteResult<std::collections::HashMap<_, _>>>()?)
    }

    /// Record the bodies a `context` pack served (#201 item 2), so a
    /// later import can refuse to re-ingest them. One row per distinct
    /// body: re-serving refreshes the id and timestamp instead of growing
    /// the table without bound. Local-only, like feedback and promotions:
    /// no outbox event, never synced.
    pub fn record_served(&mut self, packed: &[(String, String)], at: i64) -> Result<usize, Error> {
        let tx = self.conn.transaction()?;
        let mut n = 0usize;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO serve_log(body_hash, memory_id, packed_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(body_hash) DO UPDATE SET
                     memory_id = excluded.memory_id,
                     packed_at = excluded.packed_at",
            )?;
            for (id, body) in packed {
                stmt.execute(rusqlite::params![body_hash(body), id, at])?;
                n += 1;
            }
        }
        tx.commit()?;
        Ok(n)
    }

    /// Shorten (or lengthen) how long a write waits on another writer's
    /// lock before failing with `SQLITE_BUSY`. The open sets 5 s; a caller
    /// on a live turn's path (`hook recall`, #310) cannot afford that.
    pub fn set_busy_timeout(&self, wait: std::time::Duration) -> Result<(), Error> {
        self.conn.busy_timeout(wait)?;
        Ok(())
    }

    /// The body hashes a previous `context` pack served.
    pub fn served_hashes(&self) -> Result<std::collections::HashSet<String>, Error> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT body_hash FROM serve_log")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        Ok(rows.collect::<SqliteResult<std::collections::HashSet<_>>>()?)
    }

    /// Every stored sketch, by memory id (#201 item 10). A blob that is not
    /// exactly one sketch wide is skipped rather than guessed at.
    pub fn all_sketches(
        &self,
    ) -> Result<std::collections::HashMap<String, [u8; crate::sketch::SKETCH_BYTES]>, Error> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT memory_id, sketch FROM memory_sketches")?;
        let rows = stmt.query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?))
        })?;
        let mut out = std::collections::HashMap::new();
        for row in rows {
            let (id, bytes) = row?;
            if bytes.len() == crate::sketch::SKETCH_BYTES {
                let mut sk = [0u8; crate::sketch::SKETCH_BYTES];
                sk.copy_from_slice(&bytes);
                out.insert(id, sk);
            }
        }
        Ok(out)
    }

    /// Recompute and store the sketch of every live memory; returns how many
    /// rows were written. The backfill for rows created before v6 (#201 item
    /// 10), exposed as `doctor --rebuild-sketches`.
    pub fn rebuild_sketches(&self) -> Result<usize, Error> {
        let now = now_secs();
        let tx = self.conn.unchecked_transaction()?;
        let mut n = 0usize;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO memory_sketches(memory_id, sketch, updated_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(memory_id) DO UPDATE SET
                     sketch = excluded.sketch,
                     updated_at = excluded.updated_at",
            )?;
            for m in self.list_live()? {
                let sk = crate::sketch::sketch(&m.body);
                stmt.execute(rusqlite::params![m.id, &sk[..], now])?;
                n += 1;
            }
        }
        tx.commit()?;
        Ok(n)
    }

    /// True when `id` carries a local promotion.
    pub fn is_promoted(&self, id: &str) -> Result<bool, Error> {
        let n: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM trust_promotions WHERE id = ?1",
            [id],
            |r| r.get(0),
        )?;
        Ok(n > 0)
    }

    /// Record a typed edge. Both ids must exist (`NotFound` otherwise);
    /// self-links are `Invalid`. Idempotent (re-link refreshes the
    /// timestamp). Origin-device links queue a `link` outbox event so
    /// replicas converge; remote application never re-queues.
    pub fn link(&mut self, from: &str, to: &str, relation: LinkRelation) -> Result<(), Error> {
        if from == to {
            return Err(Error::Invalid(
                "link: cannot link a memory to itself".to_string(),
            ));
        }
        self.get(from)?;
        self.get(to)?;
        let tx = self.conn.transaction()?;
        let now = now_secs();
        tx.execute(
            "INSERT INTO links(from_id, to_id, relation, created_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(from_id, to_id, relation) DO UPDATE SET created_at = excluded.created_at",
            rusqlite::params![from, to, relation.name(), now],
        )?;
        let origin = device_id_tx(&tx)?;
        insert_outbox(
            &tx,
            from,
            "",
            &[],
            &[],
            None,
            None,
            None,
            &origin,
            now,
            "link",
            Some(to),
            Some(relation.name()),
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Remove edges between two memories (both directions). With
    /// `relation`, only that relation. Idempotent: missing edges are
    /// a no-op success. Queues an `unlink` event only when it removed
    /// something (nothing to converge otherwise); `None` relation
    /// broadcasts all-relations, mirroring the local delete.
    pub fn unlink(
        &mut self,
        from: &str,
        to: &str,
        relation: Option<LinkRelation>,
    ) -> Result<usize, Error> {
        let tx = self.conn.transaction()?;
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
        if n > 0 {
            let now = now_secs();
            let origin = device_id_tx(&tx)?;
            insert_outbox(
                &tx,
                from,
                "",
                &[],
                &[],
                None,
                None,
                None,
                &origin,
                now,
                "unlink",
                Some(to),
                relation.map(|r| r.name()),
            )?;
        }
        tx.commit()?;
        Ok(n)
    }

    /// Ids carrying an explicit `duplicates` edge (either direction).
    /// Feeds maintain proposals for pairs the similarity rule misses.
    pub fn duplicate_links(&self) -> Result<Vec<(String, String)>, Error> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT from_id, to_id FROM links WHERE relation = 'duplicates'")?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        Ok(rows.collect::<SqliteResult<Vec<_>>>()?)
    }

    /// Number of `relates` edges from `id` — a belief's proof count, the
    /// supporting sources it was derived from (#201 item 1). One query.
    pub fn relates_count(&self, id: &str) -> Result<usize, Error> {
        let n: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM links WHERE from_id = ?1 AND relation = 'relates'",
            [id],
            |r| r.get(0),
        )?;
        Ok(n as usize)
    }

    /// Every id carrying any link edge (either direction). One query;
    /// feeds the ranking boost.
    pub fn linked_id_set(&self) -> Result<std::collections::HashSet<String>, Error> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT from_id FROM links UNION SELECT to_id FROM links")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut out = std::collections::HashSet::new();
        for id in rows {
            out.insert(id?);
        }
        Ok(out)
    }

    /// Number of unresolved conflicts across every memory (any age).
    pub fn open_conflict_count(&self) -> Result<usize, Error> {
        let n: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM conflicts WHERE status = 'open'",
            [],
            |r| r.get(0),
        )?;
        Ok(n as usize)
    }

    /// Unix seconds of the most recently applied remote event, if any.
    /// Push acks delete the outbox row, so the apply log is the only
    /// durable timestamp a purely local `sync status` can report (#176).
    pub fn last_applied_at(&self) -> Result<Option<i64>, Error> {
        Ok(self
            .conn
            .query_row("SELECT MAX(applied_at) FROM sync_applied", [], |r| r.get(0))?)
    }

    /// Every device that wrote a memory version this store holds, with how
    /// many memories it touched and its newest version's time, newest first.
    /// Local only: what this replica has seen, not the mailbox roster (#382).
    pub fn devices_seen(&self) -> Result<Vec<DeviceSeen>, Error> {
        let mut stmt = self.conn.prepare(
            "SELECT origin, COUNT(DISTINCT id), MAX(created_at) FROM memories
             WHERE origin != '' GROUP BY origin ORDER BY 3 DESC, 1",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(DeviceSeen {
                device_id: r.get(0)?,
                memories: r.get(1)?,
                last_write_at: r.get(2)?,
            })
        })?;
        Ok(rows.collect::<SqliteResult<Vec<_>>>()?)
    }

    /// Local-only state another replica cannot learn: trust promotions,
    /// explicit entity aliases, and memories whose newest version is
    /// tombstoned (a drop). None of the three sync (#81, #98, #155), so a
    /// nonzero count is the honest "this device may have diverged" signal
    /// for `sync status` (#176).
    pub fn local_only_change_count(&self) -> Result<usize, Error> {
        let promotions: i64 =
            self.conn
                .query_row("SELECT COUNT(*) FROM trust_promotions", [], |r| r.get(0))?;
        let aliases: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM entity_aliases", [], |r| r.get(0))?;
        let drops: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM memories m
             WHERE m.tombstone = 1
               AND m.version = (SELECT MAX(version) FROM memories WHERE id = m.id)",
            [],
            |r| r.get(0),
        )?;
        Ok((promotions + aliases + drops) as usize)
    }
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS memories(
    id TEXT NOT NULL,
    version INTEGER NOT NULL,
    body TEXT NOT NULL,
    facets TEXT NOT NULL DEFAULT '[]',
    tags TEXT NOT NULL DEFAULT '[]',
    provenance TEXT,
    tombstone INTEGER NOT NULL DEFAULT 0,
    valid_from INTEGER,
    valid_to INTEGER,
    origin TEXT NOT NULL DEFAULT '',
    fts_rowid INTEGER,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    lifecycle TEXT NOT NULL DEFAULT 'working',
    PRIMARY KEY (id, version)
);
CREATE VIRTUAL TABLE IF NOT EXISTS memories_fts USING fts5(body, tags, facets);
CREATE TABLE IF NOT EXISTS conflicts(
    id TEXT PRIMARY KEY,
    memory_id TEXT NOT NULL,
    base_version INTEGER,
    current_version INTEGER NOT NULL,
    body TEXT NOT NULL,
    facets TEXT NOT NULL DEFAULT '[]',
    tags TEXT NOT NULL DEFAULT '[]',
    provenance TEXT,
    created_at INTEGER NOT NULL,
    status TEXT NOT NULL DEFAULT 'open',
    resolved_version INTEGER,
    -- how it was resolved: 'promoted' (attempt won) or 'kept' (current
    -- version kept). NULL for rows resolved before this column existed.
    resolution TEXT,
    -- when it was resolved (prune and journey order use this, not the
    -- creation time); NULL for rows resolved before this column existed.
    resolved_at INTEGER
);
CREATE INDEX IF NOT EXISTS conflicts_memory ON conflicts(memory_id, status);
CREATE TABLE IF NOT EXISTS sync_meta(
    k TEXT PRIMARY KEY,
    v TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS sync_outbox(
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    event_id TEXT UNIQUE NOT NULL,
    memory_id TEXT NOT NULL,
    body TEXT NOT NULL,
    facets TEXT NOT NULL DEFAULT '[]',
    tags TEXT NOT NULL DEFAULT '[]',
    provenance TEXT,
    valid_from INTEGER,
    valid_to INTEGER,
    origin TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    op TEXT NOT NULL DEFAULT 'create',
    link_to TEXT,
    link_relation TEXT
);
CREATE TABLE IF NOT EXISTS sync_applied(
    event_id TEXT PRIMARY KEY,
    applied_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS feedback(
    memory_id TEXT PRIMARY KEY,
    score INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS trust_promotions(
    id TEXT PRIMARY KEY,
    promoted_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS links(
    from_id TEXT NOT NULL,
    to_id TEXT NOT NULL,
    relation TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (from_id, to_id, relation)
);
CREATE TABLE IF NOT EXISTS entity_aliases(
    entity TEXT NOT NULL,
    memory_id TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (entity, memory_id)
);
-- Local-only turn stash (A2, active memory): the latest prompt of each
-- session, taken by `hook capture`. Additive and created on every open, so
-- it needs no `user_version` step and an older binary still opens the file.
CREATE TABLE IF NOT EXISTS turn_prompts(
    session TEXT PRIMARY KEY,
    prompt TEXT NOT NULL,
    stashed_at INTEGER NOT NULL
);
-- Local-only hook job log (A4, active memory): when each automatic job
-- (`hook settle`, …) last ran on this device and what it found. Claimed
-- atomically, so a rate-limited job runs once per window. Never synced.
CREATE TABLE IF NOT EXISTS hook_runs(
    job TEXT PRIMARY KEY,
    last_at INTEGER NOT NULL,
    detail TEXT
);
-- Local-only pending settle proposals (J3b, #353): facts `hook settle`
-- distilled with the configured LLM, held until `maintain --apply` applies
-- or `review --drop` discards them. Additive like the turn stash: no
-- `user_version` step. Never synced, never exported, never served.
CREATE TABLE IF NOT EXISTS settle_proposals(
    id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    body TEXT NOT NULL,
    sources TEXT NOT NULL,
    target TEXT,
    target_version INTEGER,
    provenance TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
-- Local-only hook matrix (A12, active memory): when each hook last fired
-- for each harness, and how often, for `doctor`. Never synced.
CREATE TABLE IF NOT EXISTS hook_fired(
    job TEXT NOT NULL,
    harness TEXT NOT NULL,
    last_at INTEGER NOT NULL,
    count INTEGER NOT NULL,
    PRIMARY KEY (job, harness)
);
-- Local-only cue serve marks (A7, active memory): which cued memory
-- `hook cue` served to which session, so a cue fires once per session.
-- Additive like turn_prompts; pruned after a day. Never synced.
CREATE TABLE IF NOT EXISTS cue_served(
    session TEXT NOT NULL,
    memory_id TEXT NOT NULL,
    served_at INTEGER NOT NULL,
    PRIMARY KEY (session, memory_id)
);
-- Local-only recall serve marks (#431): which memory a recall hook
-- injected into which session, so a later turn of that session does not
-- inject it again. Additive like cue_served; pruned after a day; cleared
-- for a session when it compacts. Never synced.
CREATE TABLE IF NOT EXISTS recall_served(
    session TEXT NOT NULL,
    memory_id TEXT NOT NULL,
    served_at INTEGER NOT NULL,
    PRIMARY KEY (session, memory_id)
);
-- Local-only serve log (#201 item 2): the body hashes a context pack
-- served, so a later import can refuse to re-ingest them. One row per
-- distinct body; never synced.
CREATE TABLE IF NOT EXISTS serve_log(
    body_hash TEXT PRIMARY KEY,
    memory_id TEXT NOT NULL,
    packed_at INTEGER NOT NULL
);
-- Local-only binary embedding sketches (#201 item 10): a 256-bit SimHash
-- per current memory, for the opt-in offline `search --sketch` arm.
CREATE TABLE IF NOT EXISTS memory_sketches(
    memory_id TEXT PRIMARY KEY,
    sketch BLOB NOT NULL,
    updated_at INTEGER NOT NULL
);
-- Scoped auth tokens (#273): only token_hash is stored.
CREATE TABLE IF NOT EXISTS auth_tokens(
    id TEXT PRIMARY KEY,
    name TEXT UNIQUE NOT NULL,
    token_hash TEXT UNIQUE NOT NULL,
    scope TEXT NOT NULL,
    expires_at INTEGER,
    window TEXT,
    harness TEXT,
    created_at INTEGER NOT NULL,
    last_used_at INTEGER,
    revoked_at INTEGER
);
-- Local token audit log (#273): create and revoke records.
CREATE TABLE IF NOT EXISTS token_audit_log(
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    token_id TEXT NOT NULL,
    name TEXT NOT NULL,
    action TEXT NOT NULL,
    scope TEXT NOT NULL,
    timestamp INTEGER NOT NULL
);
-- Lifecycle transitions (packet 4, #280): the tier timeline, one row per
-- recorded move. Append-only and local-only (never synced, like trust
-- promotions): the tier is age-shaped importance on *this* device's clock.
-- `memories.lifecycle` holds the tier in force now; this table is what makes
-- `--as-of` answer the tier that was in force then. A row here records a
-- move; it never deletes, hides or tombstones the memory itself.
CREATE TABLE IF NOT EXISTS lifecycle_transitions(
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    id TEXT NOT NULL,
    version INTEGER NOT NULL,
    at INTEGER NOT NULL,
    from_tier TEXT NOT NULL,
    to_tier TEXT NOT NULL,
    rule TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS lifecycle_transitions_memory
    ON lifecycle_transitions(id, version, at);
";

/// Add `sync_outbox.op` to pre-WP6b databases.
fn ensure_outbox_op_column(conn: &Connection) -> Result<(), Error> {
    let mut stmt = conn.prepare("PRAGMA table_info(sync_outbox)")?;
    let cols = stmt.query_map([], |r| r.get::<_, String>(1))?;
    for col in cols {
        if col? == "op" {
            return Ok(());
        }
    }
    conn.execute(
        "ALTER TABLE sync_outbox ADD COLUMN op TEXT NOT NULL DEFAULT 'create'",
        [],
    )?;
    Ok(())
}

/// Add `sync_outbox.link_to/link_relation` to pre-link-sync databases.
fn ensure_outbox_edge_columns(conn: &Connection) -> Result<(), Error> {
    let mut stmt = conn.prepare("PRAGMA table_info(sync_outbox)")?;
    let cols: Vec<String> = stmt
        .query_map([], |r| r.get(1))?
        .collect::<Result<_, _>>()?;
    for col in ["link_to", "link_relation"] {
        if !cols.iter().any(|c| c == col) {
            conn.execute(
                &format!("ALTER TABLE sync_outbox ADD COLUMN {col} TEXT"),
                [],
            )?;
        }
    }
    Ok(())
}

/// Add `memories.origin` to pre-WP5 databases (`CREATE TABLE IF NOT
/// EXISTS` never alters an existing table). New tables already have it.
fn ensure_memories_origin_column(conn: &Connection) -> Result<(), Error> {
    let mut stmt = conn.prepare("PRAGMA table_info(memories)")?;
    let cols = stmt.query_map([], |r| r.get::<_, String>(1))?;
    for col in cols {
        if col? == "origin" {
            return Ok(());
        }
    }
    conn.execute(
        "ALTER TABLE memories ADD COLUMN origin TEXT NOT NULL DEFAULT ''",
        [],
    )?;
    Ok(())
}

/// Add `memories.lifecycle` to stores written before packet 4 (#280), and
/// report whether this open is the one that added it.
///
/// Deliberately **not** a `user_version` step: the column is additive with a
/// derived default, so a store carrying it still opens under an older binary
/// (every reader names its columns, and the old ones never name this one),
/// and rollback needs no schema downgrade. The one-time backfill that turns
/// the default into a derived tier rides on the same signal: this function
/// returns true only on the open that performed the `ALTER`.
fn ensure_memories_lifecycle_column(conn: &Connection) -> Result<bool, Error> {
    let mut stmt = conn.prepare("PRAGMA table_info(memories)")?;
    let cols = stmt.query_map([], |r| r.get::<_, String>(1))?;
    for col in cols {
        if col? == "lifecycle" {
            return Ok(false);
        }
    }
    conn.execute(
        "ALTER TABLE memories ADD COLUMN lifecycle TEXT NOT NULL DEFAULT 'working'",
        [],
    )?;
    Ok(true)
}

/// Backfill the lifecycle tier of every row of a store that had no column,
/// from the facts that row already carries (see [`lifecycle::target_tier`]).
/// One transaction, one pass, the same rule the `maintain` pass and the
/// gauge use — so a migrated store and a store that was tiered from the
/// start agree on where every row stands today.
fn backfill_lifecycle(conn: &Connection) -> Result<usize, Error> {
    let now = now_secs();
    let reuse = lifecycle::ReuseIndex::load(conn)?;
    let rows: Vec<(String, i64, String, i64)> = {
        let mut stmt = conn.prepare("SELECT id, version, body, created_at FROM memories")?;
        let rows = stmt.query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get::<_, String>(2)?, r.get(3)?))
        })?;
        rows.collect::<SqliteResult<Vec<_>>>()?
    };
    let tx = conn.unchecked_transaction()?;
    let mut n = 0usize;
    for (id, version, body, created_at) in rows {
        let tier =
            lifecycle::target_tier(reuse.last_reuse_at(&id, &body_hash(&body)), created_at, now).0;
        n += tx.execute(
            "UPDATE memories SET lifecycle = ?1 WHERE id = ?2 AND version = ?3",
            rusqlite::params![tier.name(), id, version],
        )?;
    }
    // Record the instant the tier was derived, in the same transaction as
    // the derivations. The pre-packet bank has no *recorded transitions*, so
    // a tier reported for an instant before this one is this derivation, not
    // a replay: `doctor` prints it and `docs/cli.md` states the boundary
    // rather than pretending to a timeline that was never written. First
    // instant wins (the migration runs on exactly one open).
    tx.execute(
        "INSERT INTO sync_meta(k, v) VALUES ('lifecycle_backfilled_at', ?1)
         ON CONFLICT(k) DO NOTHING",
        [now.to_string()],
    )?;
    tx.commit()?;
    Ok(n)
}

/// Bring a file to `DB_SCHEMA_VERSION`, in one recorded place.
///
/// Version 0 is every store created before versioning existed (and every
/// fresh file). Step 0 -> 1 is exactly what the old ad-hoc probes did --
/// drop the WP1a spike shape, create the schema idempotently, then add
/// the columns that `CREATE TABLE IF NOT EXISTS` cannot add to an
/// existing table -- but it now runs once, under a version, instead of
/// guessing on every open. An unknown *newer* version is refused rather
/// than opened.
fn bring_to_current(conn: &Connection, from: u32) -> Result<(), Error> {
    if from > DB_SCHEMA_VERSION {
        return Err(Error::Invalid(format!(
            "store schema v{from} is newer than this anamn (v{DB_SCHEMA_VERSION}); upgrade anamn before opening it"
        )));
    }
    if from < 1 {
        // The spike shape must go before the schema is created over it.
        migrate_spike_schema(conn)?;
    }
    conn.execute_batch(SCHEMA)?;
    // Packet 4 (#280): the lifecycle tier is additive with a derived
    // default, so it is *not* a `user_version` step — an older binary still
    // opens the store. The first open that finds the column missing adds it
    // and backfills every row from facts the row already carries.
    if ensure_memories_lifecycle_column(conn)? {
        backfill_lifecycle(conn)?;
    }
    if from < 1 {
        ensure_memories_origin_column(conn)?;
        ensure_outbox_op_column(conn)?;
        ensure_outbox_edge_columns(conn)?;
    }
    if from < 2 {
        // v2 indexes tags/facets/provenance beside the body (issue #166).
        rebuild_fts(conn)?;
    }
    if from < 3 {
        // v3 records how a conflict was resolved (issue #172).
        ensure_conflicts_resolution_column(conn)?;
    }
    if from < 4 {
        // v4 adds the local-only retrieval-feedback table (issue #170);
        // SCHEMA creates it, so nothing else to migrate.
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS feedback(
                 memory_id TEXT PRIMARY KEY,
                 score INTEGER NOT NULL,
                 updated_at INTEGER NOT NULL);",
        )?;
    }
    if from < 5 {
        // v5 adds the local-only serve log (#201 item 2). SCHEMA creates
        // it for fresh files; an existing file needs the same statement.
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS serve_log(
                 body_hash TEXT PRIMARY KEY,
                 memory_id TEXT NOT NULL,
                 packed_at INTEGER NOT NULL);",
        )?;
    }
    if from < 6 {
        // v6 adds the local-only embedding sketches (#201 item 10). Rows
        // written before it are backfilled with `doctor --rebuild-sketches`.
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS memory_sketches(
                 memory_id TEXT PRIMARY KEY,
                 sketch BLOB NOT NULL,
                 updated_at INTEGER NOT NULL);",
        )?;
    }
    if from < 7 {
        // v7 adds scoped auth tokens and token audit log (#273).
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS auth_tokens(
                 id TEXT PRIMARY KEY,
                 name TEXT UNIQUE NOT NULL,
                 token_hash TEXT UNIQUE NOT NULL,
                 scope TEXT NOT NULL,
                 expires_at INTEGER,
                 window TEXT,
                 harness TEXT,
                 created_at INTEGER NOT NULL,
                 last_used_at INTEGER,
                 revoked_at INTEGER);
             CREATE TABLE IF NOT EXISTS token_audit_log(
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 token_id TEXT NOT NULL,
                 name TEXT NOT NULL,
                 action TEXT NOT NULL,
                 scope TEXT NOT NULL,
                 timestamp INTEGER NOT NULL);",
        )?;
    }
    if from != DB_SCHEMA_VERSION {
        conn.pragma_update(None, "user_version", DB_SCHEMA_VERSION as i64)?;
    }
    Ok(())
}

/// Add `conflicts.resolution` to pre-P2d databases.
fn ensure_conflicts_resolution_column(conn: &Connection) -> Result<(), Error> {
    let mut stmt = conn.prepare("PRAGMA table_info(conflicts)")?;
    let cols: Vec<String> = stmt
        .query_map([], |r| r.get(1))?
        .collect::<Result<_, _>>()?;
    for col in ["resolution", "resolved_at"] {
        if !cols.iter().any(|c| c == col) {
            let ty = if col == "resolution" {
                "TEXT"
            } else {
                "INTEGER"
            };
            conn.execute(&format!("ALTER TABLE conflicts ADD COLUMN {col} {ty}"), [])?;
        }
    }
    Ok(())
}

/// Rebuild the full-text index (body, tags, facets) from the **live
/// current** rows, reusing each row's `fts_rowid` so links survive. A
/// superseded version's index row was deleted when it was replaced, so
/// re-indexing it would skew BM25 corpus statistics and make the index
/// disagree with what `search` joins on; a live row that has no index
/// row yet gets one. Runs in one transaction: an interruption must not
/// leave the store without its index. Also the repair path behind
/// `doctor --rebuild-fts`.
fn rebuild_fts(conn: &Connection) -> Result<usize, Error> {
    let tx = conn.unchecked_transaction()?;
    let live: Vec<(String, i64, Option<i64>, String, String, String)> = {
        let mut stmt = tx.prepare(
            "SELECT id, version, fts_rowid, body, tags, facets FROM memories m
             WHERE m.tombstone = 0
               AND m.version = (SELECT MAX(version) FROM memories m2 WHERE m2.id = m.id)",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
        })?;
        rows.collect::<SqliteResult<Vec<_>>>()?
    };
    tx.execute_batch(
        "DROP TABLE IF EXISTS memories_fts;
         CREATE VIRTUAL TABLE memories_fts USING fts5(body, tags, facets);",
    )?;
    let mut n = 0usize;
    for (id, version, fts_rowid, body, tags, facets) in live {
        match fts_rowid {
            Some(rowid) => {
                tx.execute(
                    "INSERT INTO memories_fts(rowid, body, tags, facets) VALUES (?1, ?2, ?3, ?4)",
                    rusqlite::params![rowid, body, tags, facets],
                )?;
            }
            None => {
                tx.execute(
                    "INSERT INTO memories_fts(body, tags, facets) VALUES (?1, ?2, ?3)",
                    rusqlite::params![body, tags, facets],
                )?;
                let rowid = tx.last_insert_rowid();
                tx.execute(
                    "UPDATE memories SET fts_rowid = ?1 WHERE id = ?2 AND version = ?3",
                    rusqlite::params![rowid, id, version],
                )?;
            }
        };
        n += 1;
    }
    tx.commit()?;
    Ok(n)
}

/// Drop the WP1a spike shape (`memories(id INTEGER PK, ...)` + content-sync
/// FTS + triggers) when found; real WP1 tables use `(id TEXT, version)`.
fn migrate_spike_schema(conn: &Connection) -> Result<(), Error> {
    let sql: Option<String> = match conn.query_row(
        "SELECT sql FROM sqlite_master WHERE name = 'memories'",
        [],
        |r| r.get(0),
    ) {
        Ok(sql) => Some(sql),
        Err(rusqlite::Error::QueryReturnedNoRows) => None,
        Err(e) => return Err(Error::Sqlite(e)),
    };
    if let Some(sql) = sql
        && sql.contains("INTEGER PRIMARY KEY")
    {
        conn.execute_batch(
            "DROP TRIGGER IF EXISTS memories_ai;
                 DROP TRIGGER IF EXISTS memories_ad;
                 DROP TABLE IF EXISTS memories_fts;
                 DROP TABLE IF EXISTS memories;",
        )?;
    }
    Ok(())
}

struct Current {
    memory: Memory,
    fts_rowid: Option<i64>,
}

fn current_version(tx: &Transaction<'_>, id: &str) -> Result<Option<Current>, Error> {
    let mut stmt = tx.prepare_cached(
        "SELECT body, facets, tags, provenance, version, tombstone,
                valid_from, valid_to, origin, fts_rowid, created_at, updated_at,
                lifecycle
         FROM memories WHERE id = ?1 ORDER BY version DESC LIMIT 1",
    )?;
    let mut rows = stmt.query([id])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let facets: Vec<String> = serde_json::from_str(&row.get::<_, String>(1)?)
        .map_err(|e| Error::Invalid(format!("bad facets json: {e}")))?;
    let tags: Vec<String> = serde_json::from_str(&row.get::<_, String>(2)?)
        .map_err(|e| Error::Invalid(format!("bad tags json: {e}")))?;
    let lifecycle: String = row.get(12)?;
    Ok(Some(Current {
        memory: Memory {
            id: id.to_string(),
            body: row.get(0)?,
            facets,
            tags,
            provenance: row.get(3)?,
            version: row.get(4)?,
            tombstone: row.get::<_, i64>(5)? != 0,
            valid_from: row.get(6)?,
            valid_to: row.get(7)?,
            origin: row.get::<_, Option<String>>(8)?.unwrap_or_default(),
            created_at: row.get(10)?,
            updated_at: row.get(11)?,
            lifecycle: Lifecycle::parse(&lifecycle)
                .ok_or_else(|| Error::Invalid(format!("unknown lifecycle tier {lifecycle:?}")))?,
        },
        fts_rowid: row.get(9)?,
    }))
}

/// Serialize a string-list column. `serde_json` cannot fail on
/// `Vec<String>` in practice, but library code must not panic on it:
/// route the impossible to `Invalid` like every other encode error.
fn encode_json_col(values: &[String], what: &str) -> Result<String, Error> {
    serde_json::to_string(values).map_err(|e| Error::Invalid(format!("cannot encode {what}: {e}")))
}

#[allow(clippy::too_many_arguments)]
fn insert_version(
    tx: &Transaction<'_>,
    id: &str,
    version: i64,
    body: &str,
    facets: &[String],
    tags: &[String],
    provenance: Option<&str>,
    valid_from: Option<i64>,
    valid_to: Option<i64>,
    origin: &str,
    now: i64,
) -> Result<Memory, Error> {
    let facets_json = encode_json_col(facets, "facets")?;
    let tags_json = encode_json_col(tags, "tags")?;
    tx.execute(
        "INSERT INTO memories(id, version, body, facets, tags, provenance,
                              tombstone, valid_from, valid_to, origin, created_at, updated_at,
                              lifecycle)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, ?7, ?8, ?9, ?10, ?10, ?11)",
        rusqlite::params![
            id,
            version,
            body,
            facets_json,
            tags_json,
            provenance,
            valid_from,
            valid_to,
            origin,
            now,
            Lifecycle::Working.name(),
        ],
    )?;
    tx.execute(
        "INSERT INTO memories_fts(body, tags, facets) VALUES (?1, ?2, ?3)",
        rusqlite::params![body, tags_json, facets_json],
    )?;
    let fts_rowid = tx.last_insert_rowid();
    tx.execute(
        "UPDATE memories SET fts_rowid = ?1 WHERE id = ?2 AND version = ?3",
        rusqlite::params![fts_rowid, id, version],
    )?;
    // The sketch follows the current body (#201 item 10). It is local-only
    // like the serve log: never queued for sync.
    let sk = crate::sketch::sketch(body);
    tx.execute(
        "INSERT INTO memory_sketches(memory_id, sketch, updated_at) VALUES (?1, ?2, ?3)
         ON CONFLICT(memory_id) DO UPDATE SET
             sketch = excluded.sketch,
             updated_at = excluded.updated_at",
        rusqlite::params![id, &sk[..], now],
    )?;
    Ok(Memory {
        id: id.to_string(),
        body: body.to_string(),
        facets: facets.to_vec(),
        tags: tags.to_vec(),
        provenance: provenance.map(str::to_string),
        version,
        tombstone: false,
        valid_from,
        valid_to,
        origin: origin.to_string(),
        created_at: now,
        updated_at: now,
        // A written version starts in the session that wrote it (plan L1).
        lifecycle: Lifecycle::Working,
    })
}

/// Record one origin-device event in the outbox. Called only for local
/// writes; [`Store::apply_remote_event`] never calls this, so replicas
/// apply without ever re-uploading.
#[allow(clippy::too_many_arguments)]
fn insert_outbox(
    tx: &Transaction<'_>,
    memory_id: &str,
    body: &str,
    facets: &[String],
    tags: &[String],
    provenance: Option<&str>,
    valid_from: Option<i64>,
    valid_to: Option<i64>,
    origin: &str,
    now: i64,
    op: &str,
    link_to: Option<&str>,
    link_relation: Option<&str>,
) -> Result<(), Error> {
    let event_id = new_ulid();
    let facets_json = encode_json_col(facets, "facets")?;
    let tags_json = encode_json_col(tags, "tags")?;
    tx.execute(
        "INSERT INTO sync_outbox(event_id, memory_id, body, facets, tags,
                                 provenance, valid_from, valid_to, origin, created_at, op,
                                 link_to, link_relation)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
        rusqlite::params![
            event_id,
            memory_id,
            body,
            facets_json,
            tags_json,
            provenance,
            valid_from,
            valid_to,
            origin,
            now,
            op,
            link_to,
            link_relation,
        ],
    )?;
    Ok(())
}

/// This device's id, minting and persisting a ULID on first use.
/// Stable across opens; distinct per database file.
fn device_id_tx(tx: &Transaction<'_>) -> Result<String, Error> {
    if let Some(id) = meta_get_tx(tx, "device_id")? {
        return Ok(id);
    }
    let id = new_ulid();
    tx.execute(
        "INSERT INTO sync_meta(k, v) VALUES ('device_id', ?1)
         ON CONFLICT(k) DO NOTHING",
        [&id],
    )?;
    // A concurrent first-open may have won the mint; converge on the row.
    Ok(meta_get_tx(tx, "device_id")?.unwrap_or(id))
}

fn meta_get_tx(tx: &Transaction<'_>, k: &str) -> Result<Option<String>, Error> {
    match tx.query_row("SELECT v FROM sync_meta WHERE k = ?1", [k], |r| {
        r.get::<_, String>(0)
    }) {
        Ok(v) => Ok(Some(v)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(Error::Sqlite(e)),
    }
}

#[allow(clippy::too_many_arguments)]
fn insert_conflict(
    tx: &Transaction<'_>,
    memory_id: &str,
    base_version: Option<i64>,
    current_version: i64,
    body: &str,
    facets: &[String],
    tags: &[String],
    provenance: Option<&str>,
    now: i64,
) -> Result<Conflict, Error> {
    let id = new_ulid();
    let facets_json = encode_json_col(facets, "facets")?;
    let tags_json = encode_json_col(tags, "tags")?;
    tx.execute(
        "INSERT INTO conflicts(id, memory_id, base_version, current_version, body,
                               facets, tags, provenance, created_at, status)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'open')",
        rusqlite::params![
            id,
            memory_id,
            base_version,
            current_version,
            body,
            facets_json,
            tags_json,
            provenance,
            now,
        ],
    )?;
    Ok(Conflict {
        id,
        memory_id: memory_id.to_string(),
        base_version,
        current_version,
        body: body.to_string(),
        facets: facets.to_vec(),
        tags: tags.to_vec(),
        provenance: provenance.map(str::to_string),
        created_at: now,
        status: "open".to_string(),
        resolved_version: None,
    })
}

/// Parse a JSON string-list column inside a row mapper. Row mappers return
/// [`SqliteResult`], so on-disk corruption surfaces as a conversion failure
/// (envelope `storage-error`), never a silent empty default.
fn parse_json_col(s: &str) -> SqliteResult<Vec<String>> {
    serde_json::from_str(s).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
    })
}

fn memory_from_row(row: &rusqlite::Row<'_>) -> SqliteResult<Memory> {
    let facets_json: String = row.get(2)?;
    let tags_json: String = row.get(3)?;
    let lifecycle: String = row.get(12)?;
    Ok(Memory {
        id: row.get(0)?,
        body: row.get(1)?,
        facets: parse_json_col(&facets_json)?,
        tags: parse_json_col(&tags_json)?,
        provenance: row.get(4)?,
        version: row.get(5)?,
        tombstone: row.get::<_, i64>(6)? != 0,
        valid_from: row.get(7)?,
        valid_to: row.get(8)?,
        origin: row.get::<_, Option<String>>(9)?.unwrap_or_default(),
        created_at: row.get(10)?,
        updated_at: row.get(11)?,
        // A stored tier outside the closed vocabulary is on-disk
        // corruption, not a default: surface it as a conversion failure
        // (the envelope turns that into `storage-error`).
        lifecycle: Lifecycle::parse(&lifecycle).ok_or_else(|| {
            rusqlite::Error::FromSqlConversionFailure(
                12,
                rusqlite::types::Type::Text,
                Box::new(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("unknown lifecycle tier {lifecycle:?}"),
                )),
            )
        })?,
    })
}

fn conflict_from_row(row: &rusqlite::Row<'_>) -> SqliteResult<Conflict> {
    let facets_json: String = row.get(5)?;
    let tags_json: String = row.get(6)?;
    Ok(Conflict {
        id: row.get(0)?,
        memory_id: row.get(1)?,
        base_version: row.get(2)?,
        current_version: row.get(3)?,
        body: row.get(4)?,
        facets: parse_json_col(&facets_json)?,
        tags: parse_json_col(&tags_json)?,
        provenance: row.get(7)?,
        created_at: row.get(8)?,
        status: row.get(9)?,
        resolved_version: row.get(10)?,
    })
}

/// Facets are a set: lowercase, trimmed, deduped, sorted, empties dropped.
/// Any non-empty string is allowed (known ones plus custom).
fn normalize_facets(facets: &[String]) -> Vec<String> {
    let mut out: Vec<String> = facets
        .iter()
        .map(|f| f.trim().to_lowercase())
        .filter(|f| !f.is_empty())
        .collect();
    out.sort();
    out.dedup();
    out
}

/// Tags are trimmed, deduped, sorted, empties dropped (case preserved).
fn normalize_tags(tags: &[String]) -> Vec<String> {
    let mut out: Vec<String> = tags
        .iter()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .collect();
    out.sort();
    out.dedup();
    out
}

pub fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Set the process umask to 0o077 so SQLite's lazily created WAL and SHM
/// sidecars — which hold plaintext memory pages — are owner-only from the
/// moment they appear. Process-wide and not restored: the process that
/// owns a store writes only store-owned files (P5c, #142).
#[cfg(unix)]
fn set_owner_only_umask() {
    // SAFETY: `umask` is a libc call with no preconditions; the previous
    // mask it returns is deliberately discarded (the store owns the
    // process). The block is `unsafe extern` because a declaration that
    // does not match the C symbol is UB, and Rust 2024 requires the marker
    // (#211).
    unsafe extern "C" {
        fn umask(mask: u32) -> u32;
    }
    unsafe {
        umask(0o077);
    }
}

/// Best-effort 0600 on the database file (plus WAL/sidecar files when
/// present). Unix-only; elsewhere a no-op.
fn restrict_file_mode(_path: &Path) -> Result<(), Error> {
    #[cfg(unix)]
    {
        let path = _path;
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
