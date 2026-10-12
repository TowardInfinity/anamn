//! OS keystore key resolution (H2).
//!
//! Resolution order: `ANAMN_TEST_KEY` env → OS store → `MissingKey`.
//! The VM/headless path is unchanged (no store → env, same as before).
//! SQLCipher plumbing is untouched — this only decides where the key
//! string comes from.
//!
//! Resolution order: `ANAMN_TEST_KEY` env → OS store → `MissingKey`.
//! The VM/headless path is unchanged (no store → env, same as before).
//! SQLCipher plumbing is untouched — this only decides where the key
//! string comes from. Transport-level store failures degrade to
//! `Unavailable` (warn + absent-like); locked/denied stores are loud.
use super::store::{Error, key_from_env};

/// Keychain service name for all anamn entries.
pub const SERVICE: &str = "anamn";
/// Keychain account name for the single database key.
pub const ACCOUNT: &str = "default";

/// Sentinel account used only by [`SecretStore::probe_write`]; never a key.
#[cfg(feature = "os-keystore")]
const PROBE_ACCOUNT: &str = "write-probe";

/// Where the database key came from. Never printed with the key itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeySource {
    Env,
    Os,
}

impl KeySource {
    pub fn name(self) -> &'static str {
        match self {
            KeySource::Env => "env",
            KeySource::Os => "os-keystore",
        }
    }
}

/// How an OS-store lookup failed, split for the caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreFault {
    /// Nothing stored, or no usable store on this machine. Degrade.
    Absent,
    /// Transport-level failure (e.g. no D-Bus session). Degrade, but loud:
    /// the caller warns because a real store may exist behind the outage.
    Unavailable(String),
    /// A store exists and refused us (locked, denied, malformed). Loud.
    Denied(String),
}

/// Injectable secret-store backend. Production uses [`OsStore`]; tests
/// use a mock. Keeps headless/CI tests free of Keychain and D-Bus.
pub trait SecretStore {
    fn get_key(&self) -> Result<Option<String>, StoreFault>;
    fn set_key(&self, secret: &str) -> Result<(), StoreFault>;

    /// Prove a later `set_key` has a real chance, without disturbing the
    /// live entry. Used as a pre-flight before an irreversible rekey
    /// (P5c, #145). Backends that cannot fail a write may keep the no-op
    /// default.
    fn probe_write(&self) -> Result<(), StoreFault> {
        Ok(())
    }
}

/// The real OS keystore (Keychain / Secret Service / Credential Manager).
pub struct OsStore;

/// Env var that silences the OS keystore for hermetic CLI tests.
#[cfg(feature = "os-keystore")]
const TEST_KEYSTORE_ENV: &str = "ANAMN_TEST_KEYSTORE";

/// Test isolation gate: `ANAMN_TEST_KEYSTORE=off` makes [`OsStore`] perform no
/// keyring traffic at all (`get_key` reports absent, `set_key` refuses
/// loudly), so a real login-keychain entry can never leak into assertions.
/// Only the literal `off` matches, and only in a debug build: a release binary
/// ignores the flag, so no shipped anamn can have its keystore silenced by a
/// stray env var. With the flag absent, behavior is byte-identical.
#[cfg(feature = "os-keystore")]
fn test_keystore_off_from(debug_build: bool, value: Option<&str>) -> bool {
    debug_build && value == Some("off")
}

#[cfg(feature = "os-keystore")]
fn test_keystore_off() -> bool {
    test_keystore_off_from(
        cfg!(debug_assertions),
        std::env::var(TEST_KEYSTORE_ENV).ok().as_deref(),
    )
}

#[cfg(feature = "os-keystore")]
impl SecretStore for OsStore {
    fn get_key(&self) -> Result<Option<String>, StoreFault> {
        if test_keystore_off() {
            return Ok(None);
        }
        let entry = keyring::Entry::new(SERVICE, ACCOUNT).map_err(map_fault)?;
        match entry.get_password() {
            Ok(pw) => Ok(Some(pw)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(map_fault(e)),
        }
    }

    fn set_key(&self, secret: &str) -> Result<(), StoreFault> {
        if test_keystore_off() {
            return Err(StoreFault::Denied(
                "ANAMN_TEST_KEYSTORE=off: OS keystore disabled for tests".to_string(),
            ));
        }
        let entry = keyring::Entry::new(SERVICE, ACCOUNT).map_err(map_fault)?;
        entry.set_password(secret).map_err(map_fault)
    }

    fn probe_write(&self) -> Result<(), StoreFault> {
        if test_keystore_off() {
            return Err(StoreFault::Denied(
                "ANAMN_TEST_KEYSTORE=off: OS keystore disabled for tests".to_string(),
            ));
        }
        // A sentinel account, written and removed: proves the store accepts
        // writes (unlocked, permitted) without touching the real entry.
        let entry = keyring::Entry::new(SERVICE, PROBE_ACCOUNT).map_err(map_fault)?;
        entry.set_password("probe").map_err(map_fault)?;
        // Best-effort cleanup: a leftover probe entry is harmless but untidy.
        let _ = entry.delete_credential();
        Ok(())
    }
}

#[cfg(not(feature = "os-keystore"))]
impl SecretStore for OsStore {
    fn get_key(&self) -> Result<Option<String>, StoreFault> {
        Ok(None)
    }

    fn set_key(&self, _secret: &str) -> Result<(), StoreFault> {
        Err(StoreFault::Denied(
            "anamn built without os-keystore support".to_string(),
        ))
    }

    fn probe_write(&self) -> Result<(), StoreFault> {
        Err(StoreFault::Denied(
            "anamn built without os-keystore support".to_string(),
        ))
    }
}

#[cfg(feature = "os-keystore")]
fn map_fault(e: keyring::Error) -> StoreFault {
    use keyring::Error::*;
    match e {
        NoEntry => StoreFault::Absent,
        NoDefaultStore | NotSupportedByStore(_) => StoreFault::Absent,
        PlatformFailure(msg) => StoreFault::Unavailable(msg.to_string()),
        _ => StoreFault::Denied(e.to_string()),
    }
}

/// Resolve the database key: env first, then the given store.
/// Env shadows an existing OS key by design; callers that care
/// (`key status`) report both via [`os_key_state`].
pub fn resolve_db_key(store: &dyn SecretStore) -> Result<(String, KeySource), Error> {
    if let Some(v) = key_from_env() {
        return Ok((v, KeySource::Env));
    }
    match store.get_key() {
        Ok(Some(pw)) if !pw.is_empty() => Ok((pw, KeySource::Os)),
        Ok(_) => Err(Error::MissingKey),
        Err(StoreFault::Absent) => Err(Error::MissingKey),
        Err(StoreFault::Unavailable(msg)) => {
            eprintln!("anamn: warning: OS keystore unreachable ({msg}); continuing without it");
            Err(Error::MissingKey)
        }
        Err(StoreFault::Denied(msg)) => Err(Error::Keystore(msg)),
    }
}

/// OS-key presence: present, absent, or faulted (locked/transient).
/// Never fails; faults surface as data so `key status` can distinguish
/// "locked" from "missing".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OsKeyState {
    Present,
    Absent,
    Fault(String),
}

/// Best-effort OS-key presence probe. Never fails.
pub fn os_key_state(store: &dyn SecretStore) -> OsKeyState {
    match store.get_key() {
        Ok(Some(pw)) if !pw.is_empty() => OsKeyState::Present,
        Ok(_) => OsKeyState::Absent,
        Err(StoreFault::Absent) => OsKeyState::Absent,
        Err(StoreFault::Unavailable(msg)) | Err(StoreFault::Denied(msg)) => OsKeyState::Fault(msg),
    }
}

/// Best-effort boolean presence probe. Never fails.
pub fn os_key_present(store: &dyn SecretStore) -> bool {
    matches!(os_key_state(store), OsKeyState::Present)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{KEY_ENV, TEST_KEY_ENV};
    use std::cell::RefCell;

    struct Mock {
        get: RefCell<Result<Option<String>, StoreFault>>,
        set_log: RefCell<Vec<String>>,
    }

    impl Mock {
        fn with_get(r: Result<Option<String>, StoreFault>) -> Self {
            Mock {
                get: RefCell::new(r),
                set_log: RefCell::new(Vec::new()),
            }
        }
    }

    impl SecretStore for Mock {
        fn get_key(&self) -> Result<Option<String>, StoreFault> {
            self.get.borrow().clone()
        }

        fn set_key(&self, secret: &str) -> Result<(), StoreFault> {
            self.set_log.borrow_mut().push(secret.to_string());
            Ok(())
        }
    }

    /// The process environment is shared by every test in this binary, so
    /// env-touching tests serialize themselves rather than forcing the
    /// whole suite onto one thread (P5b, #204).
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Run `f` with the legacy name set and the preferred name cleared, so
    /// the resolution under test is the legacy one either way. Both names
    /// are saved and restored: a developer with ANAMN_KEY exported must not
    /// change what these tests observe (W5 review).
    fn with_env(key: &str, f: impl FnOnce()) {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let saved = std::env::var(TEST_KEY_ENV).ok();
        let saved_preferred = std::env::var(KEY_ENV).ok();
        unsafe {
            std::env::set_var(TEST_KEY_ENV, key);
            std::env::remove_var(KEY_ENV);
        }
        f();
        unsafe {
            match saved {
                Some(v) => std::env::set_var(TEST_KEY_ENV, v),
                None => std::env::remove_var(TEST_KEY_ENV),
            }
        };
        unsafe {
            match saved_preferred {
                Some(v) => std::env::set_var(KEY_ENV, v),
                None => std::env::remove_var(KEY_ENV),
            }
        };
    }

    /// Run `f` with no key in the environment at all (both names cleared),
    /// restoring whatever was there afterwards.
    fn without_env(f: impl FnOnce()) {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let saved = std::env::var(TEST_KEY_ENV).ok();
        let saved_preferred = std::env::var(KEY_ENV).ok();
        unsafe {
            std::env::remove_var(TEST_KEY_ENV);
            std::env::remove_var(KEY_ENV);
        }
        f();
        for (name, saved) in [(TEST_KEY_ENV, saved), (KEY_ENV, saved_preferred)] {
            unsafe {
                match saved {
                    Some(v) => std::env::set_var(name, v),
                    None => std::env::remove_var(name),
                }
            };
        }
    }

    #[test]
    fn env_wins_over_os_store() {
        with_env("env-key", || {
            let mock = Mock::with_get(Ok(Some("os-key".to_string())));
            let (key, src) = resolve_db_key(&mock).expect("resolve");
            assert_eq!((key.as_str(), src), ("env-key", KeySource::Env));
            assert!(os_key_present(&mock));
        });
    }

    #[test]
    fn os_store_used_when_env_absent() {
        without_env(|| {
            let mock = Mock::with_get(Ok(Some("os-key".to_string())));
            let (key, src) = resolve_db_key(&mock).expect("resolve");
            assert_eq!((key.as_str(), src), ("os-key", KeySource::Os));
        });
    }

    #[test]
    fn missing_everywhere_is_missing_key() {
        without_env(|| {
            let mock = Mock::with_get(Err(StoreFault::Absent));
            assert!(matches!(resolve_db_key(&mock), Err(Error::MissingKey)));
            let mock = Mock::with_get(Ok(None));
            assert!(matches!(resolve_db_key(&mock), Err(Error::MissingKey)));
            assert!(!os_key_present(&mock));
        });
    }

    #[test]
    fn denied_store_is_loud_not_missing() {
        without_env(|| {
            let mock = Mock::with_get(Err(StoreFault::Denied("locked".to_string())));
            match resolve_db_key(&mock) {
                Err(Error::Keystore(msg)) => assert!(msg.contains("locked")),
                other => panic!("expected Keystore error, got {other:?}"),
            }
            assert!(matches!(os_key_state(&mock), OsKeyState::Fault(_)));
        });
    }

    #[test]
    fn unavailable_store_degrades_with_warning() {
        without_env(|| {
            let mock = Mock::with_get(Err(StoreFault::Unavailable("no bus".to_string())));
            assert!(matches!(resolve_db_key(&mock), Err(Error::MissingKey)));
            assert!(matches!(os_key_state(&mock), OsKeyState::Fault(_)));
            assert!(!os_key_present(&mock));
        });
    }

    /// The gate is the literal `off` and exists only in debug builds: a
    /// release binary must not let a stray env var silence the keystore.
    #[cfg(feature = "os-keystore")]
    #[test]
    fn test_keystore_gate_is_literal_off_and_debug_only() {
        assert!(test_keystore_off_from(true, Some("off")));
        assert!(!test_keystore_off_from(false, Some("off")));
        for other in [
            None,
            Some(""),
            Some("OFF"),
            Some("Off"),
            Some("0"),
            Some("1"),
            Some("false"),
            Some("on"),
        ] {
            assert!(!test_keystore_off_from(true, other), "{other:?}");
        }
    }

    /// P5d (#203): the production name wins when both are set, and the
    /// legacy name keeps working so existing scripts and CI do not break.
    #[test]
    fn key_env_prefers_the_production_name_and_falls_back() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let saved_new = std::env::var(KEY_ENV).ok();
        let saved_old = std::env::var(TEST_KEY_ENV).ok();

        unsafe {
            std::env::set_var(KEY_ENV, "production-key");
            std::env::set_var(TEST_KEY_ENV, "legacy-key");
        }
        assert_eq!(key_from_env().as_deref(), Some("production-key"));

        unsafe { std::env::remove_var(KEY_ENV) };
        assert_eq!(key_from_env().as_deref(), Some("legacy-key"));

        unsafe { std::env::set_var(KEY_ENV, "") };
        assert_eq!(
            key_from_env().as_deref(),
            Some("legacy-key"),
            "an empty production value counts as unset"
        );

        for (name, saved) in [(KEY_ENV, saved_new), (TEST_KEY_ENV, saved_old)] {
            unsafe {
                match saved {
                    Some(v) => std::env::set_var(name, v),
                    None => std::env::remove_var(name),
                }
            }
        }
    }

    /// P5c (#145): a rekey pre-flight asks the store to prove it accepts a
    /// write before anything irreversible. The default is a no-op, so a
    /// backend that cannot fail a write (and every test mock) stays
    /// compatible.
    #[test]
    fn probe_write_default_is_a_no_op() {
        let mock = Mock::with_get(Ok(None));
        assert!(mock.probe_write().is_ok(), "the default must not fail");
    }

    #[cfg(feature = "os-keystore")]
    #[test]
    fn os_store_probe_write_refuses_when_disabled() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let saved = std::env::var(TEST_KEYSTORE_ENV).ok();
        unsafe { std::env::set_var(TEST_KEYSTORE_ENV, "off") };
        let err = OsStore
            .probe_write()
            .expect_err("a disabled store must refuse a write");
        assert!(matches!(err, StoreFault::Denied(_)), "{err:?}");
        unsafe {
            match saved {
                Some(v) => std::env::set_var(TEST_KEYSTORE_ENV, v),
                None => std::env::remove_var(TEST_KEYSTORE_ENV),
            }
        };
    }
}
