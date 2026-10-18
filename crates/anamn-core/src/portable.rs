//! WP3 portability: age-encrypted export and import.
//!
//! - [`export_encrypted`] serializes the live set ([`Store::list_live`]) as
//!   the `{"schema": N, "memories": [...]}` envelope and encrypts it with age
//!   (scrypt passphrase). No external age binary is needed; the `age` crate
//!   does it in-process.
//! - [`export_plaintext`] returns the same envelope unencrypted. The CLI only
//!   writes it with `--plaintext --confirm`; without `--confirm` it refuses.
//! - [`import_bytes`] auto-detects age (`age-encryption.org` header) vs raw
//!   JSON and replays each entry through [`Store::remember`], so an id that
//!   already exists lands in the existing conflict rows — never last-write-
//!   wins. Both the current envelope and the legacy bare array import; a
//!   newer envelope schema is refused (`EXPORT_SCHEMA_VERSION`).
//!
//! Passphrase source: `ANAMN_EXPORT_PASSPHRASE` when set, else the DB key
//! environment (`ANAMN_KEY`, or the legacy `ANAMN_TEST_KEY`).

use std::io::{Read, Write};

use crate::scrub::{NoiseMode, ScrubMode, scrub, scrub_noise};
use crate::store::{Error, NewMemory, Store, WriteResult, body_hash};

/// age file header; also the plaintext-vs-encrypted detector.
const AGE_MAGIC: &[u8] = b"age-encryption.org";

/// Export envelope version (item 8, #201). The document is
/// `{"schema": N, "memories": [...]}`; a reader refuses `N` greater than
/// this value instead of misreading a future format as v1.
pub const EXPORT_SCHEMA_VERSION: u32 = 1;

/// One exported live memory.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ExportedMemory {
    pub id: String,
    pub body: String,
    pub facets: Vec<String>,
    pub tags: Vec<String>,
    pub provenance: Option<String>,
    pub valid_from: Option<i64>,
    pub valid_to: Option<i64>,
}

/// Import outcome.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ImportReport {
    pub imported: usize,
    pub conflicts: usize,
    /// Secret pattern labels redacted across the imported bodies
    /// (`--scrub=redact`).
    pub scrubbed: Vec<String>,
    /// Entry ids refused by `--scrub=block` or `--scrub-noise=block`; they
    /// are not written.
    pub blocked: Vec<String>,
    /// Noise pattern labels redacted across the imported bodies
    /// (`--scrub-noise=redact`, #201 item 3).
    pub noise: Vec<String>,
    /// Entry ids skipped because the body was nothing but noise, so there
    /// was no content worth storing.
    pub skipped_noise: Vec<String>,
    /// Entry ids skipped because a previous `context` pack had already
    /// served that body (#201 item 2).
    pub skipped_served: Vec<String>,
}

/// Opt-in scans an import applies to each body.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ImportScans {
    /// Secret shapes: redact them, or block the entry (#85).
    pub secrets: Option<ScrubMode>,
    /// Conversational noise: redact it, or block the entry (#201 item 3).
    pub noise: Option<NoiseMode>,
    /// Refuse an entry whose body a previous `context` pack served
    /// (#201 item 2). Checked on the raw body, before any scrub rewrites
    /// it: the serve log holds what was packed, not a scrubbed variant.
    pub skip_served: bool,
}

/// Dedicated export passphrase, separating backups from the store key
/// (P5d, #203). When set and non-empty it encrypts every export and
/// snapshot; unset keeps the legacy single-secret behaviour.
pub const EXPORT_PASSPHRASE_ENV: &str = "ANAMN_EXPORT_PASSPHRASE";

/// Every passphrase an import could legitimately have used, most specific
/// first: the dedicated export passphrase, then the DB key. Deduplicated,
/// so the common single-secret case is one attempt.
///
/// Key-domain note (P5d, #169): without the dedicated variable the export
/// passphrase *is* the DB key. The constructions differ (SQLCipher PBKDF2 vs
/// age scrypt), so the reuse is not a known exploit, but it means one secret
/// protects the store and every backup. Setting
/// [`EXPORT_PASSPHRASE_ENV`] separates the domains without breaking existing
/// files, because the DB key stays a candidate on read.
pub fn export_passphrase_candidates() -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if let Some(p) = std::env::var(EXPORT_PASSPHRASE_ENV)
        .ok()
        .filter(|p| !p.is_empty())
    {
        out.push(p);
    }
    // The key file too (#297): a headless machine's store key lives there,
    // and reading it prompts no one. One anamn will not trust is skipped
    // here; opening the store has already said why.
    let file_key = || crate::keystore::KeyFile::from_env().and_then(|f| f.read().ok().flatten());
    if let Some(k) = crate::store::key_from_env().or_else(file_key)
        && !out.contains(&k)
    {
        out.push(k);
    }
    out
}

/// The passphrase a *new* export uses: the dedicated one when configured,
/// else the DB key. Missing everywhere aborts.
pub fn export_passphrase() -> Result<String, Error> {
    export_passphrase_candidates()
        .into_iter()
        .next()
        .ok_or(Error::MissingKey)
}

/// Live memories as an export payload.
pub fn export_live(store: &Store) -> Result<Vec<ExportedMemory>, Error> {
    store.list_live().map(|all| {
        all.into_iter()
            .map(|m| ExportedMemory {
                id: m.id,
                body: m.body,
                facets: m.facets,
                tags: m.tags,
                provenance: m.provenance,
                valid_from: m.valid_from,
                valid_to: m.valid_to,
            })
            .collect()
    })
}

/// Deterministic `MEMORY.md` projection of the live set for agent
/// session starts: one section per memory, `ORDER BY id`, no secrets.
/// Bodies are embedded verbatim (they are the agent's own notes);
/// facets/tags/provenance ride as metadata lines. Linked neighbors
/// render as `linked:` lines so chains are visible without the CLI.
/// Regenerating over an unchanged store yields byte-identical output
/// except the header timestamp line.
pub fn export_markdown(store: &Store) -> Result<String, Error> {
    let live = store.list_live()?;
    let mut out = String::new();
    out.push_str(&format!(
        "# MEMORY.md — {} memories (anamn projection, read-only; edit via CLI)\n\n",
        live.len()
    ));
    for m in &live {
        let facets = if m.facets.is_empty() {
            "-".to_string()
        } else {
            m.facets.join(",")
        };
        let tags = if m.tags.is_empty() {
            "-".to_string()
        } else {
            m.tags.join(",")
        };
        out.push_str(&format!(
            "## {} (v{} · facets:{} · tags:{})\n",
            m.id, m.version, facets, tags
        ));
        out.push_str(&format!(
            "provenance:{} · origin:{} · updated:{}\n\n",
            m.provenance.as_deref().unwrap_or("-"),
            if m.origin.is_empty() { "-" } else { &m.origin },
            m.updated_at
        ));
        out.push_str(&m.body);
        if !m.body.ends_with('\n') {
            out.push('\n');
        }
        match store.neighbors(&m.id) {
            Ok(ns) if !ns.is_empty() => {
                let links = ns
                    .iter()
                    .map(|n| {
                        format!(
                            "{} [{}:{}]",
                            n.id,
                            n.relation.name(),
                            match n.direction {
                                crate::store::LinkDirection::Out => "out",
                                crate::store::LinkDirection::In => "in",
                            }
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                out.push_str(&format!("\nlinked: {links}\n"));
            }
            _ => {}
        }
    }
    out.push_str("\n---\n");
    Ok(out)
}
/// Unencrypted versioned export of the live set. The CLI gates this
/// behind `--plaintext --confirm`.
pub fn export_plaintext(store: &Store) -> Result<String, Error> {
    let live = export_live(store)?;
    let document = serde_json::json!({
        "schema": EXPORT_SCHEMA_VERSION,
        "memories": live,
    });
    serde_json::to_string_pretty(&document)
        .map_err(|e| Error::Invalid(format!("cannot encode export: {e}")))
}

/// Age-encrypted export of the live set (scrypt passphrase).
pub fn export_encrypted(store: &Store, passphrase: &str) -> Result<Vec<u8>, Error> {
    if passphrase.is_empty() {
        return Err(Error::EmptyKey);
    }
    let json = export_plaintext(store)?;
    // age's scrypt recipient calibrates its work factor at runtime: it times
    // log_n from 10 upward until the KDF takes about a second (falling back
    // to 18 when it cannot measure), with r=8, p=1 and a 32-byte key. So the
    // cost target is "roughly one second on this machine", not a fixed N —
    // worth knowing when a slow device or a fast one changes the cost
    // (P5d, #169).
    let recipient = age::scrypt::Recipient::new(passphrase.to_owned().into());
    let encryptor =
        age::Encryptor::with_recipients(std::iter::once(&recipient as &dyn age::Recipient))
            .map_err(|e| Error::Crypto(format!("cannot init age encryptor: {e}")))?;
    let mut out = Vec::new();
    let mut writer = encryptor
        .wrap_output(&mut out)
        .map_err(|e| Error::Crypto(format!("cannot start age encryption: {e}")))?;
    writer
        .write_all(json.as_bytes())
        .map_err(|e| Error::Crypto(format!("cannot encrypt export: {e}")))?;
    writer
        .finish()
        .map_err(|e| Error::Crypto(format!("cannot finish age encryption: {e}")))?;
    Ok(out)
}

/// Decrypt an age-encrypted export. Wrong passphrase (or non-age input)
/// errors; never yields partial plaintext.
pub fn decrypt_export(bytes: &[u8], passphrase: &str) -> Result<String, Error> {
    if passphrase.is_empty() {
        return Err(Error::EmptyKey);
    }
    let decryptor = age::Decryptor::new(bytes)
        .map_err(|e| Error::Crypto(format!("not an age file or corrupt: {e}")))?;
    let identity = age::scrypt::Identity::new(passphrase.to_owned().into());
    let mut reader = decryptor
        .decrypt(std::iter::once(&identity as &dyn age::Identity))
        .map_err(|e| Error::Crypto(format!("cannot decrypt export (wrong key?): {e}")))?;
    let mut plaintext = String::new();
    reader
        .read_to_string(&mut plaintext)
        .map_err(|e| Error::Crypto(format!("cannot read decrypted export: {e}")))?;
    Ok(plaintext)
}

/// Age-encrypt arbitrary bytes with a scrypt passphrase.
pub fn encrypt_blob(plaintext: &[u8], passphrase: &str) -> Result<Vec<u8>, Error> {
    if passphrase.is_empty() {
        return Err(Error::EmptyKey);
    }
    let recipient = age::scrypt::Recipient::new(passphrase.to_owned().into());
    let encryptor =
        age::Encryptor::with_recipients(std::iter::once(&recipient as &dyn age::Recipient))
            .map_err(|e| Error::Crypto(format!("cannot init age encryptor: {e}")))?;
    let mut out = Vec::new();
    let mut writer = encryptor
        .wrap_output(&mut out)
        .map_err(|e| Error::Crypto(format!("cannot start age encryption: {e}")))?;
    writer
        .write_all(plaintext)
        .map_err(|e| Error::Crypto(format!("cannot encrypt blob: {e}")))?;
    writer
        .finish()
        .map_err(|e| Error::Crypto(format!("cannot finish age encryption: {e}")))?;
    Ok(out)
}

/// Decrypt an age blob. Wrong passphrase errors; never partial plaintext.
pub fn decrypt_blob(bytes: &[u8], passphrase: &str) -> Result<Vec<u8>, Error> {
    if passphrase.is_empty() {
        return Err(Error::EmptyKey);
    }
    let decryptor = age::Decryptor::new(bytes)
        .map_err(|e| Error::Crypto(format!("not an age file or corrupt: {e}")))?;
    let identity = age::scrypt::Identity::new(passphrase.to_owned().into());
    let mut reader = decryptor
        .decrypt(std::iter::once(&identity as &dyn age::Identity))
        .map_err(|e| Error::Crypto(format!("cannot decrypt blob (wrong key?): {e}")))?;
    let mut plaintext = Vec::new();
    reader
        .read_to_end(&mut plaintext)
        .map_err(|e| Error::Crypto(format!("cannot read decrypted blob: {e}")))?;
    Ok(plaintext)
}

/// Import age-encrypted or raw-JSON export bytes. Entries replay through
/// `remember`, so existing ids become conflict rows, not overwrites.
pub fn import_bytes(
    store: &mut Store,
    bytes: &[u8],
    passphrase: &str,
) -> Result<ImportReport, Error> {
    import_bytes_with(store, bytes, &[passphrase.to_string()])
}

/// Like [`import_bytes`], but tries each candidate passphrase in order and
/// reports the last failure. This is what lets a backup written before the
/// export passphrase was separated still open afterwards (P5d, #203):
/// the caller passes [`export_passphrase_candidates`].
pub fn import_bytes_with(
    store: &mut Store,
    bytes: &[u8],
    passphrases: &[String],
) -> Result<ImportReport, Error> {
    if !bytes.starts_with(AGE_MAGIC) {
        let json = std::str::from_utf8(bytes)
            .map_err(|e| Error::Invalid(format!("export is not UTF-8 JSON: {e}")))?;
        return import_json(store, json);
    }
    let mut last: Option<Error> = None;
    for passphrase in passphrases {
        match decrypt_export(bytes, passphrase) {
            Ok(json) => return import_json(store, &json),
            Err(e) => last = Some(e),
        }
    }
    Err(last.unwrap_or_else(|| Error::MissingKey))
}

/// Like [`import_bytes_with`], but applies `scans` to every imported body.
/// The snapshot / `catch-up` path passes the default (nothing on), so a
/// backup still round-trips exactly (#85).
pub fn import_bytes_scrubbed(
    store: &mut Store,
    bytes: &[u8],
    passphrases: &[String],
    scans: ImportScans,
) -> Result<ImportReport, Error> {
    if !bytes.starts_with(AGE_MAGIC) {
        let json = std::str::from_utf8(bytes)
            .map_err(|e| Error::Invalid(format!("export is not UTF-8 JSON: {e}")))?;
        return import_json_scrubbed(store, json, scans);
    }
    let mut last: Option<Error> = None;
    for passphrase in passphrases {
        match decrypt_export(bytes, passphrase) {
            Ok(json) => return import_json_scrubbed(store, &json, scans),
            Err(e) => last = Some(e),
        }
    }
    Err(last.unwrap_or_else(|| Error::MissingKey))
}

/// Parse an export document: the current `{schema, memories}` envelope, or
/// the legacy bare array written before the envelope (item 8, #201). A
/// schema newer than [`EXPORT_SCHEMA_VERSION`] is refused, so a future
/// format is never silently misread as v1.
fn parse_export(json: &str) -> Result<Vec<ExportedMemory>, Error> {
    let value: serde_json::Value = serde_json::from_str(json)
        .map_err(|e| Error::Invalid(format!("cannot parse export JSON: {e}")))?;
    if value.is_array() {
        return serde_json::from_value(value)
            .map_err(|e| Error::Invalid(format!("cannot parse export JSON: {e}")));
    }
    let Some(schema) = value.get("schema").and_then(|s| s.as_u64()) else {
        return Err(Error::Invalid(
            "export JSON is neither an array nor a {schema, memories} envelope".to_string(),
        ));
    };
    if schema > EXPORT_SCHEMA_VERSION as u64 {
        return Err(Error::Invalid(format!(
            "export schema {schema} is newer than this anamn (v{EXPORT_SCHEMA_VERSION}); upgrade anamn before importing"
        )));
    }
    let memories = value
        .get("memories")
        .cloned()
        .ok_or_else(|| Error::Invalid("export envelope has no memories array".to_string()))?;
    serde_json::from_value(memories)
        .map_err(|e| Error::Invalid(format!("cannot parse export JSON: {e}")))
}

/// Import a plaintext JSON export array, with no scans on.
pub fn import_json(store: &mut Store, json: &str) -> Result<ImportReport, Error> {
    import_json_scrubbed(store, json, ImportScans::default())
}

/// Like [`import_json`], but applies `scans` to each body before it is
/// written: secrets (#85), then noise (#201 item 3), and a served-content
/// refusal (#201 item 2). `Redact` rewrites matched shapes and records the
/// labels; `Block` skips the entry and records its id; a body that is
/// nothing but noise is skipped whichever mode is chosen, because storing
/// `[noise:...]` would still be junk.
pub fn import_json_scrubbed(
    store: &mut Store,
    json: &str,
    scans: ImportScans,
) -> Result<ImportReport, Error> {
    let entries = parse_export(json)?;
    let mut report = ImportReport {
        imported: 0,
        conflicts: 0,
        scrubbed: Vec::new(),
        blocked: Vec::new(),
        noise: Vec::new(),
        skipped_noise: Vec::new(),
        skipped_served: Vec::new(),
    };
    // One query for the whole import, not one per entry.
    let served = if scans.skip_served {
        Some(store.served_hashes()?)
    } else {
        None
    };
    let mut labels: std::collections::BTreeSet<&'static str> = std::collections::BTreeSet::new();
    let mut noise_labels: std::collections::BTreeSet<&'static str> =
        std::collections::BTreeSet::new();
    for e in entries {
        let mut body = e.body;
        // Before any rewrite: the serve log records the packed body, not a
        // scrubbed variant.
        if let Some(served) = &served
            && served.contains(&body_hash(&body))
        {
            report.skipped_served.push(e.id);
            continue;
        }
        // Secrets first, then noise: either class can redact or block the
        // entry, and the order keeps `[redacted:..]` markers out of the
        // noise scan's way.
        if let Some(mode) = scans.secrets {
            let s = scrub(&body, mode);
            match mode {
                ScrubMode::Redact => {
                    labels.extend(s.labels.iter().copied());
                    body = s.text;
                }
                ScrubMode::Block => {
                    if s.secret_hits() > 0 {
                        report.blocked.push(e.id);
                        continue;
                    }
                }
            }
        }
        if let Some(mode) = scans.noise {
            let s = scrub_noise(&body, mode);
            if s.noise_only {
                // A body that is nothing but keep-alive chatter is the
                // junk class this exists to keep out of the store, so it
                // is skipped rather than stored as a marker.
                report.skipped_noise.push(e.id);
                continue;
            }
            match mode {
                NoiseMode::Redact => {
                    noise_labels.extend(s.noise.iter().copied());
                    body = s.text;
                }
                NoiseMode::Block => {
                    if s.noise_hits() > 0 {
                        report.blocked.push(e.id);
                        continue;
                    }
                }
            }
        }
        match store.remember(NewMemory {
            id: Some(e.id),
            body,
            facets: e.facets,
            tags: e.tags,
            provenance: e.provenance,
            valid_from: e.valid_from,
            valid_to: e.valid_to,
        })? {
            WriteResult::Created(_) => report.imported += 1,
            WriteResult::Conflict(_) => report.conflicts += 1,
        }
    }
    report.scrubbed = labels.into_iter().map(str::to_string).collect();
    report.noise = noise_labels.into_iter().map(str::to_string).collect();
    Ok(report)
}
