//! WP3 portability: age-encrypted export and import.
//!
//! - [`export_encrypted`] serializes the live set ([`Store::list_live`]) as a
//!   JSON array and encrypts it with age (scrypt passphrase). No external age
//!   binary is needed; the `age` crate does it in-process.
//! - [`export_plaintext`] returns the same JSON array unencrypted. The CLI
//!   only writes it with `--plaintext --confirm`; without `--confirm` it
//!   refuses.
//! - [`import_bytes`] auto-detects age (`age-encryption.org` header) vs raw
//!   JSON and replays each entry through [`Store::remember`], so an id that
//!   already exists lands in the existing conflict rows — never last-write-
//!   wins.
//!
//! Passphrase source on this VM and in tests: `ANAMN_TEST_KEY`.

use std::io::{Read, Write};

use crate::store::{Error, NewMemory, Store, WriteResult, TEST_KEY_ENV};

/// age file header; also the plaintext-vs-encrypted detector.
const AGE_MAGIC: &[u8] = b"age-encryption.org";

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
}

/// Read the export passphrase from the DB key environment. Missing/empty
/// aborts.
///
/// Key-domain note (P5d, #169): this is the *same secret* that becomes the
/// SQLCipher key (`PRAGMA key`). The constructions differ (SQLCipher's PBKDF2
/// vs age's scrypt), so the reuse is not a known exploit, but it is a
/// deliberate v1 choice rather than an oversight: losing the one value loses
/// the store and every backup. If the domains are ever split, derive subkeys
/// with distinct context strings at a rekey opportunity so existing exports
/// stay readable.
pub fn export_passphrase() -> Result<String, Error> {
    let key = std::env::var(TEST_KEY_ENV).map_err(|_| Error::MissingKey)?;
    if key.is_empty() {
        return Err(Error::MissingKey);
    }
    Ok(key)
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
/// Unencrypted JSON array of the live set. The CLI gates this behind
/// `--plaintext --confirm`.
pub fn export_plaintext(store: &Store) -> Result<String, Error> {
    let live = export_live(store)?;
    serde_json::to_string_pretty(&live)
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
    let json = if bytes.starts_with(AGE_MAGIC) {
        decrypt_export(bytes, passphrase)?
    } else {
        std::str::from_utf8(bytes)
            .map_err(|e| Error::Invalid(format!("export is not UTF-8 JSON: {e}")))?
            .to_string()
    };
    import_json(store, &json)
}

/// Import a plaintext JSON export array.
pub fn import_json(store: &mut Store, json: &str) -> Result<ImportReport, Error> {
    let entries: Vec<ExportedMemory> = serde_json::from_str(json)
        .map_err(|e| Error::Invalid(format!("cannot parse export JSON: {e}")))?;
    let mut report = ImportReport {
        imported: 0,
        conflicts: 0,
    };
    for e in entries {
        match store.remember(NewMemory {
            id: Some(e.id),
            body: e.body,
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
    Ok(report)
}
