//! OS keystore key resolution (H2).
//!
//! Resolution order: `ANAMN_TEST_KEY` env → OS store → `MissingKey`.
//! The VM/headless path is unchanged (no store → env, same as before).
//! SQLCipher plumbing is untouched — this only decides where the key
//! string comes from.
//!
//! Error mapping (grounded on headless Linux: with no D-Bus session the
//! store returns `NoDefaultStore`, so that variant — along with
//! `NotSupportedByStore` and transport-level `PlatformFailure` — degrades
//! to absent). `NoStorageAccess` (locked/denied) and malformed-store
//! variants are loud: they mean a store exists and refused us.

use super::store::{Error, TEST_KEY_ENV};

/// Keychain service name for all anamn entries.
pub const SERVICE: &str = "anamn";
/// Keychain account name for the single database key.
pub const ACCOUNT: &str = "default";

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
    /// A store exists and refused us (locked, denied, malformed). Loud.
    Denied(String),
}

/// Injectable secret-store backend. Production uses [`OsStore`]; tests
/// use a mock. Keeps headless/CI tests free of Keychain and D-Bus.
pub trait SecretStore {
    fn get_key(&self) -> Result<Option<String>, StoreFault>;
    fn set_key(&self, secret: &str) -> Result<(), StoreFault>;
    fn delete_key(&self) -> Result<(), StoreFault>;
}

/// The real OS keystore (Keychain / Secret Service / Credential Manager).
pub struct OsStore;

#[cfg(feature = "os-keystore")]
impl SecretStore for OsStore {
    fn get_key(&self) -> Result<Option<String>, StoreFault> {
        let entry = keyring::Entry::new(SERVICE, ACCOUNT).map_err(map_fault)?;
        match entry.get_password() {
            Ok(pw) => Ok(Some(pw)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(map_fault(e)),
        }
    }

    fn set_key(&self, secret: &str) -> Result<(), StoreFault> {
        let entry = keyring::Entry::new(SERVICE, ACCOUNT).map_err(map_fault)?;
        entry.set_password(secret).map_err(map_fault)
    }

    fn delete_key(&self) -> Result<(), StoreFault> {
        let entry = keyring::Entry::new(SERVICE, ACCOUNT).map_err(map_fault)?;
        match entry.delete_credential() {
            Ok(()) => Ok(()),
            Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(map_fault(e)),
        }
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

    fn delete_key(&self) -> Result<(), StoreFault> {
        Ok(())
    }
}

#[cfg(feature = "os-keystore")]
fn map_fault(e: keyring::Error) -> StoreFault {
    use keyring::Error::*;
    match e {
        NoEntry => StoreFault::Absent,
        NoDefaultStore | NotSupportedByStore(_) | PlatformFailure(_) => StoreFault::Absent,
        _ => StoreFault::Denied(e.to_string()),
    }
}

/// Resolve the database key: env first, then the given store.
/// Env shadows an existing OS key by design; callers that care
/// (`key status`) report both via [`os_key_present`].
pub fn resolve_db_key(store: &dyn SecretStore) -> Result<(String, KeySource), Error> {
    if let Ok(v) = std::env::var(TEST_KEY_ENV) {
        if !v.is_empty() {
            return Ok((v, KeySource::Env));
        }
    }
    match store.get_key() {
        Ok(Some(pw)) if !pw.is_empty() => Ok((pw, KeySource::Os)),
        Ok(_) => Err(Error::MissingKey),
        Err(StoreFault::Absent) => Err(Error::MissingKey),
        Err(StoreFault::Denied(msg)) => Err(Error::Keystore(msg)),
    }
}

/// Best-effort OS-key presence probe. Never fails: any fault means
/// "no usable OS key" for shadowing warnings.
pub fn os_key_present(store: &dyn SecretStore) -> bool {
    matches!(store.get_key(), Ok(Some(pw)) if !pw.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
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

        fn delete_key(&self) -> Result<(), StoreFault> {
            Ok(())
        }
    }

    fn with_env(key: &str, f: impl FnOnce()) {
        let saved = std::env::var(TEST_KEY_ENV).ok();
        unsafe { std::env::set_var(TEST_KEY_ENV, key) };
        f();
        unsafe {
            match saved {
                Some(v) => std::env::set_var(TEST_KEY_ENV, v),
                None => std::env::remove_var(TEST_KEY_ENV),
            }
        };
    }

    fn without_env(f: impl FnOnce()) {
        let saved = std::env::var(TEST_KEY_ENV).ok();
        unsafe { std::env::remove_var(TEST_KEY_ENV) };
        f();
        unsafe {
            if let Some(v) = saved {
                std::env::set_var(TEST_KEY_ENV, v);
            }
        };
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
            for fault in [StoreFault::Absent] {
                let mock = Mock::with_get(Err(fault));
                assert!(matches!(
                    resolve_db_key(&mock),
                    Err(Error::MissingKey)
                ));
            }
            let mock = Mock::with_get(Ok(None));
            assert!(matches!(
                resolve_db_key(&mock),
                Err(Error::MissingKey)
            ));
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
        });
    }
}
