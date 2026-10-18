//! `anamn key ...` (P5a slice 2): store the DB key, report where it comes
//! from, and rekey the database. The bodies are moved verbatim from
//! `main.rs`; only the paths changed.

use anamn_core::keystore::{KeySource, SecretStore as _};
use anamn_core::store::{self, Store};

use crate::{Failure, chunk_recovery, emit, keystore_fault, prompt_key, verify_join_candidate};

/// `anamn key set`: prompt for the key twice and store it in the OS
/// keystore, refusing while an environment key would shadow it.
pub fn set(json: bool) -> Result<(), Failure> {
    use std::io::IsTerminal;
    if !std::io::stdin().is_terminal() {
        return Err(Failure {
            code: "invalid".to_string(),
            message: "invalid: refusing piped stdin for key set (type at a TTY)".to_string(),
        });
    }
    if store::key_from_env().is_some() {
        return Err(Failure {
            code: "invalid".to_string(),
            message: format!(
                "invalid: {} (or the legacy {}) is set and shadows the keystore; unset it first so key set means the new key is live",
                store::KEY_ENV,
                store::TEST_KEY_ENV
            ),
        });
    }
    let first = prompt_key("new anamn key: ")?;
    if first.is_empty() {
        return Err(Failure {
            code: "missing-key".to_string(),
            message: "refusing empty key".to_string(),
        });
    }
    let second = prompt_key("confirm anamn key: ")?;
    if first != second {
        return Err(Failure {
            code: "invalid".to_string(),
            message: "invalid: keys do not match".to_string(),
        });
    }
    // Join safety: when a store already exists, the pasted value must
    // open it before anything is stored. A wrong recovery value errors
    // here; the old (or absent) keystore entry is left untouched.
    let to_store = match Store::default_path() {
        Ok(p) if p.exists() => verify_join_candidate(&p, &first)?,
        _ => first,
    };
    anamn_core::keystore::OsStore
        .set_key(&to_store)
        .map_err(keystore_fault)?;
    let report = serde_json::json!({"stored": true, "store": "os-keystore"});
    emit(json, &report, |_| "key stored in OS keystore".to_string());
    Ok(())
}

/// `anamn key status`: where the key currently comes from (env, keystore,
/// locked, missing). Never prints key material.
pub fn status(json: bool) -> Result<(), Failure> {
    use anamn_core::keystore::OsKeyState;
    let env_present = store::key_from_env().is_some();
    let os_state = anamn_core::keystore::os_key_state(&anamn_core::keystore::OsStore);
    let (os_present, os_error) = match &os_state {
        OsKeyState::Present => (true, None),
        OsKeyState::Absent => (false, None),
        OsKeyState::Fault(msg) | OsKeyState::Locked(msg) => (false, Some(msg.clone())),
    };
    // The key file (#297) is read only to say whether it holds a key; a
    // file anamn will not trust is reported, not a reason to fail status.
    let file = anamn_core::keystore::KeyFile::from_env();
    let (file_present, file_error) = match file.as_ref().map(|f| f.read()) {
        None | Some(Ok(None)) => (false, None),
        Some(Ok(Some(_))) => (true, None),
        Some(Err(e)) => (false, Some(e.to_string())),
    };
    let source = match (env_present, &os_state) {
        (true, _) => "env",
        (false, OsKeyState::Present) => "os-keystore",
        // A locked store stops resolution before the file is read.
        (false, OsKeyState::Locked(_)) => "os-error",
        (false, _) if file_present => "key-file",
        (false, _) if file_error.is_some() => "key-file-error",
        (false, OsKeyState::Fault(_)) => "os-error",
        (false, OsKeyState::Absent) => "missing",
    };
    let report = serde_json::json!({
        "env_present": env_present,
        "os_present": os_present,
        "os_error": os_error,
        "file_path": file.as_ref().map(|f| f.path().display().to_string()),
        "file_present": file_present,
        "file_error": file_error,
        "source": source,
    });
    emit(json, &report, |r| {
        let mut s = format!(
            "key source: {} (env: {}, os-keystore: {})",
            r["source"].as_str().unwrap_or("?"),
            r["env_present"],
            r["os_present"]
        );
        if let Some(p) = r["file_path"].as_str() {
            s.push_str(&format!(" (key file {p}: {})", r["file_present"]));
        }
        if let Some(e) = r["os_error"].as_str() {
            s.push_str(&format!(" [os store fault: {e}]"));
        }
        if let Some(e) = r["file_error"].as_str() {
            s.push_str(&format!(" [{e}]"));
        }
        if r["source"] == "missing" {
            s.push_str("; run `anamn init` to create a store, or set a key env");
        }
        s
    });
    Ok(())
}

/// `anamn key rekey`: rewrite the database under `ANAMN_REKEY` after
/// pre-flighting the OS write-back, then route the new key to whatever
/// source the store was opened with.
pub fn rekey(store: &mut Store, key_source: KeySource, json: bool) -> Result<(), Failure> {
    let new_key = std::env::var(store::REKEY_ENV).map_err(|_| Failure {
        code: "missing-key".to_string(),
        message: format!("missing key: set {} (never printed)", store::REKEY_ENV),
    })?;
    if new_key.is_empty() {
        return Err(Failure {
            code: "missing-key".to_string(),
            message: "refusing empty key".to_string(),
        });
    }
    // Pre-flight the OS write-back: the rekey itself cannot be undone, so
    // prove the keystore accepts a write first. A failure here leaves the
    // store openable with the old key (P5c, #145).
    if matches!(key_source, KeySource::Os) {
        anamn_core::keystore::OsStore
            .probe_write()
            .map_err(keystore_fault)
            .map_err(|f: Failure| Failure {
                code: f.code,
                message: format!(
                    "{} (nothing rekeyed; the store still opens with the old key)",
                    f.message
                ),
            })?;
    }
    // The same for a key file: prove its directory takes a new file.
    let key_file = match key_source {
        KeySource::File => {
            let file = anamn_core::keystore::KeyFile::from_env().ok_or_else(|| Failure {
                code: "keystore-error".to_string(),
                message: "keystore error: the key came from a key file that is no longer named; nothing rekeyed".to_string(),
            })?;
            file.holds(&new_key)
                .and_then(|()| file.probe_write())
                .map_err(|e| Failure {
                    code: "keystore-error".to_string(),
                    message: format!(
                        "{e} (nothing rekeyed; the store still opens with the old key)"
                    ),
                })?;
            Some(file)
        }
        _ => None,
    };
    // Unconditional recovery hint, before anything irreversible: no later
    // failure can leave the user without the instruction.
    eprintln!(
        "anamn: rekeying; if the write-back fails, recover with `anamn key set` using {}",
        store::REKEY_ENV
    );
    store.rekey(&new_key).map_err(Failure::new)?;
    // The store was opened with the OLD key; route the NEW key to the
    // source in use. Env-owned keys need a manual rc-file edit.
    let stored_in = match key_source {
        KeySource::Os => {
            anamn_core::keystore::OsStore
                .set_key(&new_key)
                .map_err(keystore_fault)
                .map_err(|mut f: Failure| {
                    f.message
                        .push_str(" (DB already rekeyed; recover with `anamn key set`)");
                    f
                })?;
            "os-keystore"
        }
        KeySource::File => {
            let file = key_file.expect("probed above");
            file.write(&new_key).map_err(|e| Failure {
                code: "keystore-error".to_string(),
                message: format!(
                    "{e} (DB already rekeyed; write {} into {} yourself, mode 600)",
                    store::REKEY_ENV,
                    file.path().display()
                ),
            })?;
            "key-file"
        }
        KeySource::Env => {
            if anamn_core::keystore::os_key_present(&anamn_core::keystore::OsStore) {
                eprintln!(
                    "anamn: warning: OS keystore still holds the OLD key; update or remove it"
                );
            }
            "env-var (update it yourself)"
        }
    };
    // A key file behind the env or OS key still holds the old one (#297).
    if !matches!(key_source, KeySource::File)
        && let Some(file) = anamn_core::keystore::KeyFile::from_env()
        && let Ok(Some(old)) = file.read()
        && old != new_key
    {
        eprintln!(
            "anamn: warning: key file {} still holds the OLD key; update or remove it",
            file.path().display()
        );
    }
    let report = serde_json::json!({
        "rekeyed": true,
        "key_source": store::REKEY_ENV,
        "stored_in": stored_in,
    });
    emit(json, &report, |r| {
        format!(
            "rekeyed (new key {})",
            r["stored_in"].as_str().unwrap_or("?")
        )
    });
    Ok(())
}
/// `anamn key export-recovery`: print the store key to stderr so it can be
/// written down. Guarded twice - a TTY is required (no piping a secret out
/// of a script) and the caller must type `yes` - and it never touches
/// stdout (P5d, #203).
pub fn export_recovery(json: bool) -> Result<(), Failure> {
    use std::io::{IsTerminal, Write as _};
    if !std::io::stdin().is_terminal() {
        return Err(Failure {
            code: "invalid".to_string(),
            message: "invalid: refusing to print the key without a TTY confirmation; run it at a terminal"
                .to_string(),
        });
    }
    // The resolution `open` uses (#297), so this prints the key that opens
    // the store: env, else the OS store, else the key file.
    let file = anamn_core::keystore::KeyFile::from_env();
    let (key, _) =
        anamn_core::keystore::resolve_db_key(&anamn_core::keystore::OsStore, file.as_ref())
            .map_err(Failure::new)?;

    eprintln!(
        "This prints the store key to stderr. It is the only copy of the store and of\n\
         every backup made with it, and it will sit in this terminal's scrollback.\n\
         Write it down somewhere offline; anyone who reads it can open your memories."
    );
    eprint!("type yes to print it: ");
    let _ = std::io::stderr().flush();
    let mut line = String::new();
    std::io::stdin().read_line(&mut line).map_err(|e| Failure {
        code: "io-error".to_string(),
        message: format!("io error: {e}"),
    })?;
    if !line.trim().eq_ignore_ascii_case("yes") {
        return Err(Failure {
            code: "cancelled".to_string(),
            message: "cancelled: nothing printed".to_string(),
        });
    }
    eprintln!("{}", chunk_recovery(&key));
    let report = serde_json::json!({
        "printed": true,
        "channel": "stderr",
        "key": "redacted: see stderr",
    });
    emit(json, &report, |_| "key printed to stderr".to_string());
    Ok(())
}
