//! OS keystore key resolution (H2).
//!
//! Resolution order: `ANAMN_KEY` / `ANAMN_TEST_KEY` env → OS store → key
//! file (#297) → `MissingKey`. A headless machine with no OS store keeps
//! its key in a `0600` file instead of the environment of every process.
//! SQLCipher plumbing is untouched — this only decides where the key
//! string comes from. Transport-level store failures degrade to
//! `Unavailable` (warn + absent-like); locked/denied stores are loud, and
//! so is a key file anamn will not trust.
use std::path::{Path, PathBuf};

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
    /// A `0600` file of the user's own (#297).
    File,
}

impl KeySource {
    pub fn name(self) -> &'static str {
        match self {
            KeySource::Env => "env",
            KeySource::Os => "os-keystore",
            KeySource::File => "key-file",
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

/// Env var that silences the OS keystore (and the default key file) for
/// hermetic CLI tests.
const TEST_KEYSTORE_ENV: &str = "ANAMN_TEST_KEYSTORE";

/// Test isolation gate: `ANAMN_TEST_KEYSTORE=off` makes [`OsStore`] perform no
/// keyring traffic at all (`get_key` reports absent, `set_key` refuses
/// loudly), so a real login-keychain entry can never leak into assertions.
/// Only the literal `off` matches, and only in a debug build: a release binary
/// ignores the flag, so no shipped anamn can have its keystore silenced by a
/// stray env var. With the flag absent, behavior is byte-identical.
fn test_keystore_off_from(debug_build: bool, value: Option<&str>) -> bool {
    debug_build && value == Some("off")
}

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

/// Env var naming the key file explicitly (#297). When it is set, the file
/// must be there; the default path is only looked at.
pub const KEY_FILE_ENV: &str = "ANAMN_KEY_FILE";

/// The store key in a file (#297): for a machine with no OS store, where
/// the environment would hand the key to every child process. anamn reads
/// it only when it is a regular file of the user's own that no one else
/// can read or write, and a file it will not trust is an error, never a
/// fall-through to "missing".
/// A key is a short line; anything larger is not one.
const KEY_FILE_MAX: u64 = 4096;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyFile {
    path: PathBuf,
    /// Named by [`KEY_FILE_ENV`], so its absence is an error.
    explicit: bool,
}

impl KeyFile {
    pub fn at(path: impl Into<PathBuf>, explicit: bool) -> Self {
        KeyFile {
            path: path.into(),
            explicit,
        }
    }

    /// [`KEY_FILE_ENV`], else `$XDG_CONFIG_HOME/anamn/key` (`~/.config`).
    /// Hermetic tests (`ANAMN_TEST_KEYSTORE=off`) never see the default
    /// path, so a real key file cannot leak into them; an explicit one
    /// still counts.
    pub fn from_env() -> Option<Self> {
        if let Some(path) = std::env::var_os(KEY_FILE_ENV).filter(|p| !p.is_empty()) {
            return Some(KeyFile::at(path, true));
        }
        if test_keystore_off() {
            return None;
        }
        let config = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .filter(|p| !p.is_empty())
                    .map(|h| PathBuf::from(h).join(".config"))
            })?;
        Some(KeyFile::at(config.join("anamn").join("key"), false))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn fault(&self, why: &str) -> Error {
        Error::Keystore(format!("key file {}: {why}", self.path.display()))
    }

    /// The key, `None` when the default path holds no file. One trailing
    /// newline is dropped (an editor's), nothing else.
    pub fn read(&self) -> Result<Option<String>, Error> {
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        // A FIFO at the path would block `open` before the regular-file
        // check runs; non-blocking open returns at once, and the flag is
        // inert for the regular file read below.
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NONBLOCK);
        let mut file = match options.open(&self.path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && !self.explicit => {
                return Ok(None);
            }
            Err(e) => return Err(self.fault(&e.to_string())),
        };
        // The handle's own metadata: the inode read is the inode judged.
        let meta = file.metadata().map_err(|e| self.fault(&e.to_string()))?;
        self.trusted(&meta)?;
        if meta.len() > KEY_FILE_MAX {
            return Err(self.fault(&format!("is over {KEY_FILE_MAX} bytes; it is not a key")));
        }
        let mut text = String::new();
        std::io::Read::read_to_string(&mut std::io::Read::take(&mut file, KEY_FILE_MAX), &mut text)
            .map_err(|e| self.fault(&format!("not readable as UTF-8 text ({e})")))?;
        let key = text
            .strip_suffix("\r\n")
            .or_else(|| text.strip_suffix('\n'))
            .unwrap_or(&text);
        if key.is_empty() {
            return Err(self.fault("is empty"));
        }
        Ok(Some(key.to_string()))
    }

    #[cfg(unix)]
    fn trusted(&self, meta: &std::fs::Metadata) -> Result<(), Error> {
        use std::os::unix::fs::MetadataExt as _;
        if !meta.is_file() {
            return Err(self.fault("is not a regular file"));
        }
        // SAFETY: geteuid has no preconditions and cannot fail.
        let me = unsafe { libc::geteuid() };
        if meta.uid() != me {
            return Err(self.fault(&format!(
                "is owned by uid {}, not this user ({me}); anamn reads only a key file of your own",
                meta.uid()
            )));
        }
        let mode = meta.mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(self.fault(&format!(
                "is open to others (mode {mode:03o}); run `chmod 600 {}`",
                self.path.display()
            )));
        }
        Ok(())
    }

    /// No mode or owner to judge off unix: the file is refused, so a key
    /// never sits behind permissions anamn cannot see.
    #[cfg(not(unix))]
    fn trusted(&self, _meta: &std::fs::Metadata) -> Result<(), Error> {
        Err(self.fault("key files are supported on unix only; use the OS keystore"))
    }

    /// Whether `key` survives a write and a read unchanged: [`KeyFile::read`]
    /// drops a trailing newline, so a key ending in one would lock the
    /// store out once written. Checked before an irreversible rekey.
    pub fn holds(&self, key: &str) -> Result<(), Error> {
        if key.is_empty() || key.ends_with('\n') || key.ends_with('\r') {
            return Err(self.fault("refusing a new key that is empty or ends in a newline"));
        }
        if key.len() as u64 > KEY_FILE_MAX {
            return Err(self.fault(&format!("refusing a new key over {KEY_FILE_MAX} bytes")));
        }
        Ok(())
    }

    /// Prove a later [`KeyFile::write`] can land, before an irreversible
    /// rekey: a sentinel beside the file, created and removed.
    pub fn probe_write(&self) -> Result<(), Error> {
        let probe = self.sibling(".anamn-key-probe");
        write_private(&probe, "probe").map_err(|e| self.fault(&e.to_string()))?;
        let _ = std::fs::remove_file(&probe);
        Ok(())
    }

    /// Replace the key: written `0600` beside the file, then renamed over
    /// it, so a reader sees the old key or the new one, never half of one.
    pub fn write(&self, key: &str) -> Result<(), Error> {
        let tmp = self.sibling(".anamn-key-new");
        write_private(&tmp, key).map_err(|e| self.fault(&e.to_string()))?;
        std::fs::rename(&tmp, &self.path).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            self.fault(&e.to_string())
        })
    }

    fn sibling(&self, name: &str) -> PathBuf {
        self.path.with_file_name(name)
    }
}

/// A new file only the user can read. A leftover from an interrupted run is
/// removed first; `create_new` then refuses anything raced in after.
fn write_private(path: &Path, body: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(path)?;
    file.write_all(body.as_bytes())?;
    file.sync_all()
}

/// Whether to warn that the key came from `ANAMN_TEST_KEY`: in a release
/// build, with no `ANAMN_KEY` ahead of it. The variable names a test key
/// and hands the real one to every child process; a debug build is a test.
fn test_key_warning_from(debug_build: bool, key_set: bool, test_key_set: bool) -> bool {
    !debug_build && !key_set && test_key_set
}

/// `doctor`'s nudge off `ANAMN_TEST_KEY` (#297), `None` when it does not
/// apply. Never names the key, only where it came from.
pub fn test_key_warning() -> Option<String> {
    use super::store::{KEY_ENV, TEST_KEY_ENV};
    let set = |name| std::env::var(name).is_ok_and(|v| !v.is_empty());
    test_key_warning_from(cfg!(debug_assertions), set(KEY_ENV), set(TEST_KEY_ENV)).then(|| {
        format!(
            "the key comes from {TEST_KEY_ENV}, a test variable every child process inherits; move it to a key file (mkdir -p ~/.config/anamn; (umask 077; printf '%s' \"${TEST_KEY_ENV}\" > ~/.config/anamn/key)) and unset {TEST_KEY_ENV}"
        )
    })
}

/// Resolve the database key: env first, then the given store, then the key
/// file. Env shadows an existing OS key by design; callers that care
/// (`key status`) report both via [`os_key_state`].
pub fn resolve_db_key(
    store: &dyn SecretStore,
    file: Option<&KeyFile>,
) -> Result<(String, KeySource), Error> {
    if let Some(v) = key_from_env() {
        return Ok((v, KeySource::Env));
    }
    let unreachable = match store.get_key() {
        Ok(Some(pw)) if !pw.is_empty() => return Ok((pw, KeySource::Os)),
        Ok(_) | Err(StoreFault::Absent) => None,
        Err(StoreFault::Unavailable(msg)) => Some(msg),
        Err(StoreFault::Denied(msg)) => return Err(Error::Keystore(msg)),
    };
    if let Some(key) = file.map(KeyFile::read).transpose()?.flatten() {
        return Ok((key, KeySource::File));
    }
    // Only now: on a headless machine the store is unreachable on every
    // call, and the key file is the answer, not a reason to warn.
    if let Some(msg) = unreachable {
        eprintln!("anamn: warning: OS keystore unreachable ({msg}); continuing without it");
    }
    Err(Error::MissingKey)
}

/// OS-key presence: present, absent, or faulted (locked/transient).
/// Never fails; faults surface as data so `key status` can distinguish
/// "locked" from "missing".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OsKeyState {
    Present,
    Absent,
    /// Unreachable: resolution moves on to the key file.
    Fault(String),
    /// Locked or denied: resolution stops here, loudly (#297 review).
    Locked(String),
}

/// Best-effort OS-key presence probe. Never fails.
pub fn os_key_state(store: &dyn SecretStore) -> OsKeyState {
    match store.get_key() {
        Ok(Some(pw)) if !pw.is_empty() => OsKeyState::Present,
        Ok(_) => OsKeyState::Absent,
        Err(StoreFault::Absent) => OsKeyState::Absent,
        Err(StoreFault::Unavailable(msg)) => OsKeyState::Fault(msg),
        Err(StoreFault::Denied(msg)) => OsKeyState::Locked(msg),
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
            let (key, src) = resolve_db_key(&mock, None).expect("resolve");
            assert_eq!((key.as_str(), src), ("env-key", KeySource::Env));
            assert!(os_key_present(&mock));
        });
    }

    #[test]
    fn os_store_used_when_env_absent() {
        without_env(|| {
            let mock = Mock::with_get(Ok(Some("os-key".to_string())));
            let (key, src) = resolve_db_key(&mock, None).expect("resolve");
            assert_eq!((key.as_str(), src), ("os-key", KeySource::Os));
        });
    }

    #[test]
    fn missing_everywhere_is_missing_key() {
        without_env(|| {
            let mock = Mock::with_get(Err(StoreFault::Absent));
            assert!(matches!(
                resolve_db_key(&mock, None),
                Err(Error::MissingKey)
            ));
            let mock = Mock::with_get(Ok(None));
            assert!(matches!(
                resolve_db_key(&mock, None),
                Err(Error::MissingKey)
            ));
            assert!(!os_key_present(&mock));
        });
    }

    #[test]
    fn denied_store_is_loud_not_missing() {
        without_env(|| {
            let mock = Mock::with_get(Err(StoreFault::Denied("locked".to_string())));
            match resolve_db_key(&mock, None) {
                Err(Error::Keystore(msg)) => assert!(msg.contains("locked")),
                other => panic!("expected Keystore error, got {other:?}"),
            }
            assert!(matches!(os_key_state(&mock), OsKeyState::Locked(_)));
        });
    }

    #[test]
    fn unavailable_store_degrades_with_warning() {
        without_env(|| {
            let mock = Mock::with_get(Err(StoreFault::Unavailable("no bus".to_string())));
            assert!(matches!(
                resolve_db_key(&mock, None),
                Err(Error::MissingKey)
            ));
            assert!(matches!(os_key_state(&mock), OsKeyState::Fault(_)));
            assert!(!os_key_present(&mock));
        });
    }

    #[test]
    fn test_key_warning_is_release_only_and_shadowed_by_the_real_name() {
        assert!(test_key_warning_from(false, false, true));
        assert!(
            !test_key_warning_from(true, false, true),
            "debug builds are tests"
        );
        assert!(!test_key_warning_from(false, true, true), "ANAMN_KEY wins");
        assert!(!test_key_warning_from(false, false, false));
    }

    /// A fresh directory for one key-file test, removed by the caller.
    fn key_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "anamn-keyfile-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        dir
    }

    /// A key file of `body` with `mode` (unix), as `write_private` makes it
    /// and then widened or kept.
    fn key_file_with(dir: &Path, body: &str, mode: u32) -> KeyFile {
        let path = dir.join("key");
        write_private(&path, body).expect("write");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        }
        #[cfg(not(unix))]
        let _ = mode;
        KeyFile::at(path, false)
    }

    #[cfg(unix)]
    #[test]
    fn key_file_is_read_and_one_trailing_newline_dropped() {
        let dir = key_dir("read");
        for (body, want) in [
            ("k1", "k1"),
            ("k1\n", "k1"),
            ("k1\r\n", "k1"),
            ("k1\n\n", "k1\n"),
            (" k1 ", " k1 "),
        ] {
            let _ = std::fs::remove_file(dir.join("key"));
            let file = key_file_with(&dir, body, 0o600);
            assert_eq!(
                file.read().expect("read").as_deref(),
                Some(want),
                "{body:?}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn key_file_open_to_others_is_refused_by_name() {
        let dir = key_dir("mode");
        for mode in [0o644, 0o640, 0o604, 0o620, 0o602] {
            let _ = std::fs::remove_file(dir.join("key"));
            let file = key_file_with(&dir, "k1", mode);
            match file.read() {
                Err(Error::Keystore(msg)) => {
                    assert!(msg.contains("chmod 600"), "{msg}");
                    assert!(msg.contains(&dir.display().to_string()), "{msg}");
                    assert!(!msg.contains("k1"), "the key leaked: {msg}");
                }
                other => panic!("mode {mode:o}: expected a refusal, got {other:?}"),
            }
        }
        // Owner-only modes stricter than 600 are fine.
        let _ = std::fs::remove_file(dir.join("key"));
        let file = key_file_with(&dir, "k1", 0o400);
        assert_eq!(file.read().expect("0400").as_deref(), Some("k1"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn key_file_empty_or_not_a_file_is_refused() {
        let dir = key_dir("empty");
        for body in ["", "\n", "\r\n"] {
            let _ = std::fs::remove_file(dir.join("key"));
            let file = key_file_with(&dir, body, 0o600);
            assert!(matches!(file.read(), Err(Error::Keystore(m)) if m.contains("empty")));
        }
        let sub = dir.join("adir");
        std::fs::create_dir(&sub).unwrap();
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o700)).unwrap();
        let file = KeyFile::at(&sub, false);
        assert!(file.read().is_err(), "a directory is not a key file");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn key_file_fifo_or_oversize_is_refused_without_blocking() {
        let dir = key_dir("fifo");
        let fifo = dir.join("key");
        let c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        // SAFETY: a valid NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        assert!(matches!(
            KeyFile::at(&fifo, false).read(),
            Err(Error::Keystore(m)) if m.contains("not a regular file")
        ));
        std::fs::remove_file(&fifo).unwrap();
        let big = "k".repeat(KEY_FILE_MAX as usize + 1);
        let file = key_file_with(&dir, &big, 0o600);
        assert!(matches!(file.read(), Err(Error::Keystore(m)) if m.contains("bytes")));
        assert!(file.holds("ok").is_ok());
        for bad in ["", "k\n", "k\r", &big] {
            assert!(file.holds(bad).is_err(), "{bad:?}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_key_file_is_absent_by_default_and_an_error_when_named() {
        let dir = key_dir("missing");
        let path = dir.join("key");
        assert_eq!(KeyFile::at(&path, false).read().expect("default"), None);
        assert!(matches!(
            KeyFile::at(&path, true).read(),
            Err(Error::Keystore(m)) if m.contains(&path.display().to_string())
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn key_file_comes_after_env_and_os_store() {
        let dir = key_dir("order");
        let file = key_file_with(&dir, "file-key\n", 0o600);
        with_env("env-key", || {
            let mock = Mock::with_get(Ok(Some("os-key".to_string())));
            let (key, src) = resolve_db_key(&mock, Some(&file)).expect("env");
            assert_eq!((key.as_str(), src), ("env-key", KeySource::Env));
        });
        without_env(|| {
            let mock = Mock::with_get(Ok(Some("os-key".to_string())));
            let (key, src) = resolve_db_key(&mock, Some(&file)).expect("os");
            assert_eq!((key.as_str(), src), ("os-key", KeySource::Os));
            for fault in [
                Ok(None),
                Err(StoreFault::Absent),
                Err(StoreFault::Unavailable("no bus".to_string())),
            ] {
                let mock = Mock::with_get(fault);
                let (key, src) = resolve_db_key(&mock, Some(&file)).expect("file");
                assert_eq!((key.as_str(), src), ("file-key", KeySource::File));
            }
            // A locked store stays loud: the file does not paper over it.
            let mock = Mock::with_get(Err(StoreFault::Denied("locked".to_string())));
            assert!(matches!(
                resolve_db_key(&mock, Some(&file)),
                Err(Error::Keystore(m)) if m.contains("locked")
            ));
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn untrusted_key_file_is_loud_not_missing() {
        let dir = key_dir("loud");
        let file = key_file_with(&dir, "file-key", 0o644);
        without_env(|| {
            let mock = Mock::with_get(Err(StoreFault::Absent));
            assert!(matches!(
                resolve_db_key(&mock, Some(&file)),
                Err(Error::Keystore(m)) if m.contains("chmod 600")
            ));
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn key_file_write_replaces_it_private_and_whole() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = key_dir("write");
        let file = key_file_with(&dir, "old", 0o600);
        file.probe_write().expect("probe");
        file.write("new").expect("write");
        assert_eq!(file.read().expect("read").as_deref(), Some("new"));
        let mode = std::fs::metadata(file.path()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let left: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(
            left,
            vec![std::ffi::OsString::from("key")],
            "no temp or probe left behind"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `ANAMN_KEY_FILE` names the file outright; without it the default
    /// lives under the config dir, and the hermetic test switch hides it.
    #[test]
    fn key_file_path_from_env() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let names = [KEY_FILE_ENV, "XDG_CONFIG_HOME", TEST_KEYSTORE_ENV];
        let saved: Vec<_> = names.iter().map(std::env::var_os).collect();
        unsafe {
            std::env::set_var(KEY_FILE_ENV, "/x/named");
            std::env::set_var(TEST_KEYSTORE_ENV, "off");
        }
        assert_eq!(KeyFile::from_env(), Some(KeyFile::at("/x/named", true)));
        unsafe {
            std::env::remove_var(KEY_FILE_ENV);
        }
        assert_eq!(
            KeyFile::from_env(),
            None,
            "hermetic tests never see the default"
        );
        unsafe {
            std::env::remove_var(TEST_KEYSTORE_ENV);
            std::env::set_var("XDG_CONFIG_HOME", "/x/cfg");
        }
        assert_eq!(
            KeyFile::from_env(),
            Some(KeyFile::at("/x/cfg/anamn/key", false))
        );
        for (name, value) in names.iter().zip(saved) {
            unsafe {
                match value {
                    Some(v) => std::env::set_var(name, v),
                    None => std::env::remove_var(name),
                }
            }
        }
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
