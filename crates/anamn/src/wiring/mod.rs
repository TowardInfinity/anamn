//! Harness wiring (#256): `anamn setup --install <harness>` puts anamn's
//! recall hook into a harness's own config, and `--uninstall <harness>` takes
//! exactly that back out.
//!
//! The set of harnesses is open — the owner's answer on anamn#256 is "Hermes,
//! pi, omp, opencode, first then grok, cursor agent, agy, dsh, codex, claude,
//! commandcode, etc and many more" — so a harness is a *descriptor*: where its
//! config lives, which entry wires anamn, the file anamn owns beside it, and
//! how to recognise an entry anamn did not write. Adding the next harness is a
//! descriptor in [`recipes`] plus its fixture pair: the installer below never
//! learns a harness's name.
//!
//! Four rules hold for every descriptor:
//!
//! * **Uninstall is exact.** What install inserted is written into anamn's own
//!   record (never into the harness's config), and uninstall removes that text
//!   and nothing else, so a config only anamn touched comes back
//!   byte-identical.
//! * **A foreign entry is never touched.** An anamn-named entry anamn did not
//!   write, a file at our companion path that is not ours, or a config we
//!   cannot read is reported and refused, never merged.
//! * **Nothing else is written.** No key, no account, no URL, no telemetry:
//!   the hook shells out to the local `anamn` binary.
//! * **`--dry-run` writes nothing** — it runs the same decision and prints the
//!   exact bytes it would write.
//!
//! Nothing here opens the store or touches the network: wiring is a config
//! patch, and it works on a machine that has never run anamn.

mod splice;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anamn_core::store::Error;

use crate::Failure;
use splice::{Entry, Insert};

/// The word that marks an entry as anamn's: an entry we did not write but that
/// names anamn is refused rather than merged.
const MARKER: &str = "anamn";

/// One harness's wiring, as data: adding the next harness is adding one of
/// these (plus its fixture pair), never a branch in the installer.
pub struct Harness {
    /// The name the user passes to `--install`/`--uninstall`.
    pub name: &'static str,
    /// Environment variable that moves the harness's root, if it has one.
    pub root_env: Option<&'static str>,
    /// The root directory under `$HOME` when that variable is unset.
    pub root: &'static str,
    /// The config file anamn splices, relative to the root.
    pub config: &'static str,
    /// The file anamn writes and owns, relative to the root.
    pub companion: &'static str,
    /// The config's format.
    pub format: Format,
    /// The entry that wires anamn.
    pub wiring: Wiring,
    /// What the entry names: the companion's absolute path, or just its file
    /// name when the harness resolves it relative to the config.
    pub names: Names,
    /// The companion's bytes. `{HARNESS}` is replaced with the harness name.
    pub companion_body: &'static str,
    /// The whole config, when there is none to splice. `{ITEM}` is replaced.
    pub fresh: &'static str,
    /// Whether the companion must be executable.
    pub executable: bool,
    /// What the harness still needs after install (consent, a restart).
    pub note: &'static str,
}

/// The companion's path shape inside the config entry.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Names {
    AbsPath,
    FileName,
}

/// How the config holds the entry.
#[derive(Clone, Copy)]
pub enum Wiring {
    /// A list of scalars under a top-level key.
    List(&'static str),
    /// A list of mappings under a nested key of a top-level mapping.
    Nested {
        key: &'static str,
        nested: &'static str,
        item_key: &'static str,
    },
}

impl Wiring {
    fn entry(&self) -> Entry<'_> {
        match self {
            Wiring::List(key) => Entry::ScalarList { key },
            Wiring::Nested { key, nested, .. } => Entry::NestedList { key, nested },
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Json,
    Jsonc,
    Yaml,
}

/// Every harness anamn can wire, in the owner's order.
pub static HARNESSES: &[&Harness] = &[
    &recipes::HERMES,
    &recipes::PI,
    &recipes::OMP,
    &recipes::OPENCODE,
];

/// The descriptor for `name`, if anamn can wire that harness.
pub fn find(name: &str) -> Option<&'static Harness> {
    HARNESSES.iter().copied().find(|h| h.name == name)
}

/// The known harness names, for help text and errors.
pub fn known() -> String {
    HARNESSES
        .iter()
        .map(|h| h.name)
        .collect::<Vec<_>>()
        .join(", ")
}

// ------------------------------------------------------------------- paths

fn home() -> Result<PathBuf, Error> {
    std::env::var("HOME")
        .ok()
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| Error::Invalid("no HOME directory".to_string()))
}

fn root(h: &Harness) -> Result<PathBuf, Error> {
    if let Some(name) = h.root_env
        && let Ok(dir) = std::env::var(name)
        && !dir.is_empty()
    {
        return Ok(PathBuf::from(dir));
    }
    Ok(home()?.join(h.root))
}

fn config_path(h: &Harness) -> Result<PathBuf, Error> {
    root(h).map(|r| r.join(h.config))
}

fn companion_path(h: &Harness) -> Result<PathBuf, Error> {
    root(h).map(|r| r.join(h.companion))
}

/// The text the config entry names for this harness's companion.
fn entry_value(h: &Harness, companion: &Path) -> String {
    match h.names {
        Names::AbsPath => companion.display().to_string(),
        Names::FileName => companion
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| companion.display().to_string()),
    }
}

/// The companion's bytes, with the descriptor's `{HARNESS}` filled in.
fn companion_bytes(h: &Harness) -> String {
    h.companion_body.replace("{HARNESS}", h.name)
}

/// The config entry's item text for this format. `None` when a descriptor
/// pairs a shape its format cannot hold — refused rather than guessed at, and
/// pinned by the descriptor unit test so a shipped harness cannot be one.
fn item_text(h: &Harness, value: &str) -> Option<String> {
    match (h.format, h.wiring) {
        (Format::Json | Format::Jsonc, Wiring::List(_)) => Some(json_string(value)),
        (Format::Yaml, Wiring::List(_)) => Some(format!("\"{}\"", yaml_escape(value))),
        (Format::Yaml, Wiring::Nested { item_key, .. }) => {
            Some(format!("{item_key}: \"{}\"", yaml_escape(value)))
        }
        (Format::Json | Format::Jsonc, Wiring::Nested { .. }) => None,
    }
}

fn json_string(value: &str) -> String {
    format!("\"{}\"", json_escape(value))
}

fn json_escape(value: &str) -> String {
    serde_json::Value::String(value.to_string())
        .to_string()
        .trim_matches('"')
        .to_string()
}

fn yaml_escape(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

/// The config a harness gets when it has none.
fn fresh_config(h: &Harness, value: &str) -> String {
    let item = match h.format {
        Format::Json | Format::Jsonc => json_escape(value),
        Format::Yaml => yaml_escape(value),
    };
    h.fresh.replace("{ITEM}", &item)
}

// ------------------------------------------------------------------ record

/// What anamn did, in anamn's own state: the contract `--uninstall` works
/// from. It never lives in the harness's config.
#[derive(serde::Serialize, serde::Deserialize, Default)]
struct Record {
    #[serde(default)]
    schema: u32,
    /// Whether anamn created the record file (so uninstall can remove it).
    #[serde(default)]
    created: bool,
    #[serde(default)]
    harnesses: BTreeMap<String, Installed>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Installed {
    installed_at: i64,
    binary: String,
    #[serde(default)]
    files: Vec<InstalledFile>,
    /// Directories anamn created for this harness, removed on uninstall when
    /// they are still empty.
    #[serde(default)]
    dirs: Vec<String>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct InstalledFile {
    path: String,
    kind: FileKind,
    /// The file did not exist before install, so uninstall removes it.
    created: bool,
    /// sha256 of the bytes before install (empty when `created`).
    #[serde(default)]
    before_sha: String,
    /// The exact text install inserted (config) — `""` for a whole file.
    #[serde(default)]
    added: String,
    /// sha256 of the bytes anamn left behind.
    sha: String,
}

#[derive(serde::Serialize, serde::Deserialize, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "lowercase")]
enum FileKind {
    Config,
    Companion,
}

impl Record {
    fn load() -> Result<Self, Error> {
        let path = record_path()?;
        match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).map_err(|e| {
                Error::Invalid(format!(
                    "wiring: the record {} is not readable ({e}); move it aside to start over",
                    path.display()
                ))
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Record::default()),
            Err(e) => Err(e.into()),
        }
    }

    fn save(&self) -> Result<(), Error> {
        let path = record_path()?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let body = format!(
            "{}\n",
            serde_json::to_string_pretty(self).map_err(|e| {
                Error::Invalid(format!("wiring: the record could not be written ({e})"))
            })?
        );
        std::fs::write(&path, body)?;
        Ok(())
    }

    /// Drop the record file once nothing is installed: uninstall leaves no
    /// trace of its own, so a HOME only anamn touched comes back as it was.
    fn discard(&self) -> Result<(), Error> {
        if !self.created {
            return Ok(());
        }
        let path = record_path()?;
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        Ok(())
    }
}

fn record_path() -> Result<PathBuf, Error> {
    Ok(crate::anamn_config_dir()?.join("wiring.json"))
}

// ------------------------------------------------------------------- plans

/// What an install would do.
enum Patch {
    Create {
        path: PathBuf,
        bytes: String,
    },
    Insert {
        path: PathBuf,
        before: String,
        insert: Insert,
    },
}

/// Decision: either the harness is already wired, or here is the patch.
enum Decision {
    Wired,
    Apply(Plan),
}

struct Plan {
    harness: &'static Harness,
    config: Patch,
    companion: Companion,
    /// Directories to create (recorded so uninstall can remove empty ones).
    dirs: Vec<PathBuf>,
}

struct Companion {
    path: PathBuf,
    bytes: String,
    /// false when an identical file is already there, which uninstall leaves.
    write: bool,
    /// The bytes were already on disk when we installed (so uninstall leaves
    /// them: they are not ours to delete).
    already_ours: bool,
}

fn plan_install(h: &'static Harness) -> Result<Decision, Failure> {
    let config = config_path(h).map_err(Failure::new)?;
    let companion = companion_path(h).map_err(Failure::new)?;
    let record = Record::load().map_err(Failure::new)?;

    if let Some(done) = record.harnesses.get(h.name) {
        return match drift(done)? {
            None => Ok(Decision::Wired),
            Some(why) => Err(refused(h, &why)),
        };
    }

    let bytes = companion_bytes(h);
    let already_ours = match std::fs::read(&companion) {
        Ok(existing) => {
            if existing == bytes.as_bytes() {
                true
            } else {
                return Err(refused(
                    h,
                    &format!(
                        "{} already exists and is not ours (anamn did not write it); \
                         move it aside if it is yours to keep",
                        companion.display()
                    ),
                ));
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(Failure::new(e.into())),
    };

    let value = entry_value(h, &companion);
    let item = item_text(h, &value).ok_or_else(|| {
        refused(
            h,
            "this descriptor's entry shape does not fit its config format",
        )
    })?;
    let existing_config = match std::fs::read_to_string(&config) {
        Ok(text) => Some(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            return Err(refused(
                h,
                &format!("{} cannot be read as UTF-8 text ({e})", config.display()),
            ));
        }
    };
    let patch = match &existing_config {
        None => Patch::Create {
            path: config.clone(),
            bytes: fresh_config(h, &value),
        },
        Some(text) => {
            let insert = splice(h, text, &item).map_err(|why| refused(h, &why))?;
            Patch::Insert {
                path: config.clone(),
                before: text.clone(),
                insert,
            }
        }
    };
    // Every directory that does not exist yet — the parents `create_dir_all`
    // will make as well as the leaves — so uninstall can take back the ones it
    // made and only those.
    let mut dirs: Vec<PathBuf> = Vec::new();
    for leaf in [config.parent(), companion.parent()]
        .into_iter()
        .flatten()
        .chain(record_path().map_err(Failure::new)?.parent())
    {
        for path in leaf.ancestors() {
            if path.exists() {
                break;
            }
            if !dirs.iter().any(|d| d == path) {
                dirs.push(path.to_path_buf());
            }
        }
    }
    // Deepest first, so a parent is only removed once its children are gone.
    dirs.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
    Ok(Decision::Apply(Plan {
        harness: h,
        config: patch,
        companion: Companion {
            path: companion,
            bytes,
            write: !already_ours,
            already_ours,
        },
        dirs,
    }))
}

/// The splice for this descriptor's format.
fn splice(h: &Harness, text: &str, item: &str) -> Result<Insert, splice::Refuse> {
    match h.format {
        Format::Json | Format::Jsonc => splice::json_insert(text, wiring_key(h), item, MARKER),
        Format::Yaml => splice::yaml_insert(text, h.wiring.entry(), item, MARKER),
    }
}

fn wiring_key(h: &Harness) -> &str {
    match h.wiring {
        Wiring::List(key) => key,
        Wiring::Nested { key, .. } => key,
    }
}

/// How a config stands against its record.
enum Recorded {
    /// Still exactly what install left.
    Ours,
    /// Our entry is there once, but the file's bytes are not the ones install
    /// left: it was edited elsewhere, or rewritten with our text in it.
    Edited,
    /// Present but not what we wrote — someone edited it.
    Changed,
    /// Our entry is in there more than once.
    Duplicated,
}

/// Whether the bytes at `path` still hold the entry the record describes. A
/// config anamn created has no inserted text to look for, so its whole file is
/// compared instead.
fn recorded_state(text: &str, file: &InstalledFile) -> Recorded {
    if file.created {
        return if sha256_hex(text.as_bytes()) == file.sha {
            Recorded::Ours
        } else {
            Recorded::Changed
        };
    }
    match occurrences(text, &file.added) {
        1 if sha256_hex(text.as_bytes()) == file.sha => Recorded::Ours,
        1 => Recorded::Edited,
        0 => Recorded::Changed,
        _ => Recorded::Duplicated,
    }
}

/// Why an installed harness is no longer exactly what the record says.
fn drift(done: &Installed) -> Result<Option<String>, Failure> {
    for file in &done.files {
        let path = Path::new(&file.path);
        let text = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Some(format!("{} is gone since install", path.display())));
            }
            Err(e) => return Err(Failure::new(e.into())),
        };
        match file.kind {
            FileKind::Companion => {
                if sha256_hex(&text) != file.sha {
                    return Ok(Some(format!(
                        "{} changed since install; unwire or restore it first",
                        path.display()
                    )));
                }
            }
            FileKind::Config => {
                let text = String::from_utf8_lossy(&text);
                if !matches!(
                    recorded_state(&text, file),
                    Recorded::Ours | Recorded::Edited
                ) {
                    return Ok(Some(format!(
                        "our entry in {} changed since install; unwire or restore it first",
                        path.display()
                    )));
                }
            }
        }
    }
    Ok(None)
}

/// The companion file's name and the first line of `text` that still names
/// it — by file name, so an entry rewritten in another spelling (`~/…`, other
/// quoting) still counts as pointing at it. Comment lines do not count: the
/// harness does not load them.
fn companion_line<'a>(text: &'a str, done: &Installed) -> Option<(String, &'a str)> {
    let names: Vec<String> = done
        .files
        .iter()
        .filter(|f| f.kind == FileKind::Companion)
        .filter_map(|f| Path::new(&f.path).file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .collect();
    text.lines()
        .map(str::trim)
        .filter(|line| !line.starts_with('#') && !line.starts_with("//"))
        .find_map(|line| {
            names
                .iter()
                .find(|name| line.contains(name.as_str()))
                .map(|name| (name.clone(), line))
        })
}

fn occurrences(text: &str, needle: &str) -> usize {
    if needle.is_empty() {
        return 0;
    }
    text.match_indices(needle).count()
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest as _;
    sha2::Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn refused(h: &Harness, why: &str) -> Failure {
    Failure {
        code: "wiring-refused".to_string(),
        message: format!("wiring: refusing to touch {}: {why}", h.name),
    }
}

// ----------------------------------------------------------------- install

/// `anamn setup --install <harness>`.
pub fn install(h: &'static Harness, dry_run: bool, json: bool) -> Result<(), Failure> {
    let plan = match plan_install(h)? {
        Decision::Wired => {
            let report = serde_json::json!({
                "harness": h.name,
                "installed": false,
                "dry_run": dry_run,
                "reason": "already wired",
                "config": config_path(h).map_err(Failure::new)?.display().to_string(),
                "companion": companion_path(h).map_err(Failure::new)?.display().to_string(),
            });
            crate::emit(json, &report, |r| {
                format!("{}: already wired", r["harness"].as_str().unwrap_or("?"))
            });
            return Ok(());
        }
        Decision::Apply(plan) => plan,
    };

    let companion = &plan.companion;
    let (config_action, added) = match &plan.config {
        Patch::Create { bytes, .. } => ("create", bytes.clone()),
        Patch::Insert { insert, .. } => ("insert", insert.text.clone()),
    };
    if dry_run {
        let report = serde_json::json!({
            "harness": h.name,
            "installed": false,
            "dry_run": true,
            "config": {
                "path": plan.config.path().display().to_string(),
                "action": config_action,
                "added": added,
            },
            "companion": {
                "path": companion.path.display().to_string(),
                "action": if companion.write { "write" } else { "present" },
                "bytes": companion.bytes.len(),
            },
            "note": h.note,
        });
        crate::emit(json, &report, |r| {
            let mut out = format!(
                "{}: dry run, wrote nothing\nwould {} {}",
                h.name,
                if config_action == "create" {
                    "create"
                } else {
                    "add to"
                },
                r["config"]["path"].as_str().unwrap_or("?")
            );
            if config_action == "insert" {
                out.push_str(&format!(":\n{}", indent(&added)));
            }
            if companion.write {
                out.push_str(&format!(
                    "\nwould write {} ({} bytes)",
                    r["companion"]["path"].as_str().unwrap_or("?"),
                    r["companion"]["bytes"].as_u64().unwrap_or(0)
                ));
            }
            out.push_str(&format!("\n{}", h.note));
            out
        });
        return Ok(());
    }

    apply(&plan).map_err(Failure::new)?;
    let mut record = Record::load().map_err(Failure::new)?;
    let record_existed = record_path().map_err(Failure::new)?.exists();
    record.schema = RECORD_SCHEMA;
    if !record_existed {
        record.created = true;
    }
    let binary = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "anamn".to_string());
    let mut files = Vec::new();
    match &plan.config {
        Patch::Create { path, bytes } => files.push(InstalledFile {
            path: path.display().to_string(),
            kind: FileKind::Config,
            created: true,
            before_sha: String::new(),
            added: String::new(),
            sha: sha256_hex(bytes.as_bytes()),
        }),
        Patch::Insert {
            path,
            before,
            insert,
        } => files.push(InstalledFile {
            path: path.display().to_string(),
            kind: FileKind::Config,
            created: false,
            before_sha: sha256_hex(before.as_bytes()),
            added: insert.text.clone(),
            sha: sha256_hex(insert.apply(before).as_bytes()),
        }),
    }
    files.push(InstalledFile {
        path: companion.path.display().to_string(),
        kind: FileKind::Companion,
        created: !companion.already_ours,
        before_sha: String::new(),
        added: String::new(),
        sha: sha256_hex(companion.bytes.as_bytes()),
    });
    let dirs: Vec<String> = plan.dirs.iter().map(|d| d.display().to_string()).collect();
    record.harnesses.insert(
        h.name.to_string(),
        Installed {
            installed_at: anamn_core::store::now_secs(),
            binary,
            files,
            dirs,
        },
    );
    record.save().map_err(Failure::new)?;

    let report = serde_json::json!({
        "harness": h.name,
        "installed": true,
        "dry_run": false,
        "binary": std::env::current_exe().ok().map(|p| p.display().to_string()),
        "config": {
            "path": plan.config.path().display().to_string(),
            "action": config_action,
            "added_bytes": added.len(),
        },
        "companion": {
            "path": companion.path.display().to_string(),
            "action": if companion.write { "create" } else { "present" },
        },
        "note": h.note,
    });
    crate::emit(json, &report, |r| {
        let mut out = if config_action == "create" {
            format!(
                "wired {}: created {}",
                r["harness"].as_str().unwrap_or("?"),
                r["config"]["path"].as_str().unwrap_or("?")
            )
        } else {
            format!(
                "wired {}: added {} bytes to {}",
                r["harness"].as_str().unwrap_or("?"),
                r["config"]["added_bytes"].as_u64().unwrap_or(0),
                r["config"]["path"].as_str().unwrap_or("?")
            )
        };
        if r["companion"]["action"] == "create" {
            out.push_str(&format!(
                "\nwrote {}",
                r["companion"]["path"].as_str().unwrap_or("?")
            ));
        }
        out.push_str(&format!("\n{}", h.note));
        out
    });
    Ok(())
}

impl Patch {
    fn path(&self) -> &Path {
        match self {
            Patch::Create { path, .. } | Patch::Insert { path, .. } => path,
        }
    }
}

fn indent(text: &str) -> String {
    text.lines()
        .map(|l| format!("  | {l}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Write the plan: companion first (a config entry naming a file that is not
/// there is the worse half-state), then the config.
fn apply(plan: &Plan) -> Result<(), Error> {
    for dir in &plan.dirs {
        std::fs::create_dir_all(dir)?;
    }
    if plan.companion.write {
        std::fs::write(&plan.companion.path, &plan.companion.bytes)?;
        if plan.harness.executable {
            make_executable(&plan.companion.path)?;
        }
    }
    match &plan.config {
        Patch::Create { path, bytes } => {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::write(path, bytes)?;
        }
        Patch::Insert {
            path,
            before,
            insert,
        } => {
            if std::fs::write(path, insert.apply(before)).is_err() {
                // Do not leave a companion file that nothing points at.
                if plan.companion.write {
                    let _ = std::fs::remove_file(&plan.companion.path);
                }
                return Err(Error::Invalid(format!(
                    "wiring: could not write {}; nothing was changed",
                    path.display()
                )));
            }
        }
    }
    Ok(())
}

#[cfg(unix)]
fn make_executable(path: &Path) -> Result<(), Error> {
    use std::os::unix::fs::PermissionsExt;
    let mut perms = std::fs::metadata(path)?.permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(path, perms)?;
    Ok(())
}

#[cfg(not(unix))]
fn make_executable(_path: &Path) -> Result<(), Error> {
    Ok(())
}

// --------------------------------------------------------------- uninstall

/// One thing an uninstall will do.
enum Undo {
    RemoveFile(PathBuf),
    Rewrite {
        path: PathBuf,
        before: String,
        added: String,
    },
}

/// `anamn setup --uninstall <harness>`.
pub fn uninstall(h: &'static Harness, dry_run: bool, json: bool) -> Result<(), Failure> {
    let record = Record::load().map_err(Failure::new)?;
    let Some(done) = record.harnesses.get(h.name) else {
        let report = serde_json::json!({
            "harness": h.name,
            "uninstalled": false,
            "reason": "not wired",
        });
        crate::emit(json, &report, |r| {
            format!(
                "{}: not wired, nothing to remove",
                r["harness"].as_str().unwrap_or("?")
            )
        });
        return Ok(());
    };

    let mut undos = Vec::new();
    let mut left = Vec::new();
    for file in &done.files {
        let path = PathBuf::from(&file.path);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => Some(text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(Failure::new(e.into())),
        };
        match file.kind {
            FileKind::Companion => match &text {
                None => {}
                Some(text) => {
                    if !file.created {
                        // It was there before we installed: it is not ours to
                        // remove.
                        left.push(format!(
                            "{} (it was already there when we installed)",
                            path.display()
                        ));
                    } else if sha256_hex(text.as_bytes()) != file.sha {
                        return Err(refused(
                            h,
                            &format!(
                                "{} changed since install; anamn will not delete a file it \
                                 cannot recognise",
                                path.display()
                            ),
                        ));
                    } else {
                        undos.push(Undo::RemoveFile(path));
                    }
                }
            },
            FileKind::Config => match &text {
                None => {}
                Some(text) => {
                    if file.created && sha256_hex(text.as_bytes()) == file.sha {
                        undos.push(Undo::RemoveFile(path));
                    } else {
                        match recorded_state(text, file) {
                            // The record, not a text match, decides: only the
                            // bytes install left are rewritten.
                            Recorded::Ours => undos.push(Undo::Rewrite {
                                path,
                                before: text.clone(),
                                added: file.added.clone(),
                            }),
                            Recorded::Edited => {
                                return Err(refused(
                                    h,
                                    &format!(
                                        "{} changed since install; anamn will not rewrite a \
                                         file it did not leave. Remove `{}` from it by hand, \
                                         then run --uninstall again",
                                        path.display(),
                                        file.added.trim()
                                    ),
                                ));
                            }
                            Recorded::Changed => {
                                if let Some((name, line)) = companion_line(text, done) {
                                    // Our text is gone but the config still
                                    // names our file: an edited entry the
                                    // harness still loads, so removing that
                                    // file would break it.
                                    return Err(refused(
                                        h,
                                        &format!(
                                            "{} changed since install and still names anamn's \
                                             file; anamn will not rewrite it. Remove the reference \
                                             to `{name}` (in `{line}`) by hand, then run \
                                             --uninstall again",
                                            path.display()
                                        ),
                                    ));
                                }
                                // Nothing in the file is ours any more (removed
                                // or renamed by hand, or a file anamn created
                                // that is now someone else's), so there is
                                // nothing to take back, and the file is not
                                // touched.
                                left.push(format!(
                                    "{} (our entry was already removed)",
                                    path.display()
                                ));
                            }
                            Recorded::Duplicated => {
                                return Err(refused(
                                    h,
                                    &format!(
                                        "our entry appears {} times in {}; remove the extras \
                                         by hand",
                                        occurrences(text, &file.added),
                                        path.display()
                                    ),
                                ));
                            }
                        }
                    }
                }
            },
        }
    }

    let removed: Vec<String> = undos
        .iter()
        .map(|u| match u {
            Undo::RemoveFile(p) => p.display().to_string(),
            Undo::Rewrite { path, .. } => path.display().to_string(),
        })
        .collect();
    if dry_run {
        let report = serde_json::json!({
            "harness": h.name,
            "uninstalled": false,
            "dry_run": true,
            "would_remove": removed,
            "left": left,
        });
        crate::emit(json, &report, |_r| {
            let mut out = format!("{}: dry run, wrote nothing", h.name);
            for p in &removed {
                out.push_str(&format!("\nwould remove {p}"));
            }
            for l in &left {
                out.push_str(&format!("\nleaving {}", l));
            }
            out
        });
        return Ok(());
    }

    for undo in &undos {
        match undo {
            Undo::RemoveFile(path) => {
                std::fs::remove_file(path).map_err(|e| Failure::new(e.into()))?
            }
            Undo::Rewrite {
                path,
                before,
                added,
                ..
            } => {
                // Exact: the text install inserted, and nothing else.
                let after = before.replacen(added, "", 1);
                std::fs::write(path, after).map_err(|e| Failure::new(e.into()))?;
            }
        }
    }

    let mut record = Record::load().map_err(Failure::new)?;
    record.harnesses.remove(h.name);
    if record.harnesses.is_empty() {
        record.discard().map_err(Failure::new)?;
        remove_empty_dirs(&done.dirs);
    } else {
        // A directory this harness made can still hold another harness's
        // files (or the record itself); it is handed to a harness that is
        // still wired, so the last uninstall takes it back once it is empty.
        let kept = remove_empty_dirs(&done.dirs);
        if let Some(next) = record.harnesses.values_mut().next() {
            for dir in kept {
                if !next.dirs.contains(&dir) {
                    next.dirs.push(dir);
                }
            }
        }
        record.save().map_err(Failure::new)?;
    }
    let report = serde_json::json!({
        "harness": h.name,
        "uninstalled": true,
        "dry_run": false,
        "removed": removed,
        "left": left,
    });
    crate::emit(json, &report, |r| {
        let mut out = format!("unwired {}", h.name);
        for p in r["removed"].as_array().into_iter().flatten() {
            out.push_str(&format!("\nremoved {}", p.as_str().unwrap_or("?")));
        }
        for l in r["left"].as_array().into_iter().flatten() {
            out.push_str(&format!("\nleft {}", l.as_str().unwrap_or("?")));
        }
        out
    });
    Ok(())
}

/// Remove each directory that is empty, deepest first so a parent is only
/// tried once its children are gone. Only an empty directory anamn created
/// goes; anything of the user's keeps it. Returns the ones still there.
fn remove_empty_dirs(dirs: &[String]) -> Vec<String> {
    let mut made: Vec<&String> = dirs.iter().collect();
    made.sort_by_key(|d| std::cmp::Reverse(Path::new(d).components().count()));
    for dir in &made {
        let _ = std::fs::remove_dir(dir);
    }
    made.into_iter()
        .filter(|d| Path::new(d).exists())
        .cloned()
        .collect()
}

// ------------------------------------------------------------ doctor report

const RECORD_SCHEMA: u32 = 1;

/// What `doctor` says about wiring: read-only, and never a failure.
pub fn report() -> serde_json::Value {
    let record = Record::load();
    let empty = Record::default();
    let (record_path, record_ok, installed) = match &record {
        Ok(r) => (
            record_path()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            true,
            r,
        ),
        Err(_) => (String::new(), false, &empty),
    };
    let harnesses: Vec<serde_json::Value> = HARNESSES
        .iter()
        .map(|h| {
            let done = installed.harnesses.get(h.name);
            let config = config_path(h).ok();
            let companion = companion_path(h).ok();
            let config_state = config
                .as_deref()
                .map(|path| config_state(h, done, path))
                .unwrap_or_else(|| "unknown".to_string());
            let companion_state = companion
                .as_deref()
                .map(|path| companion_state(done, path, &companion_bytes(h)))
                .unwrap_or_else(|| "unknown".to_string());
            serde_json::json!({
                "name": h.name,
                "wired": done.is_some() && config_state == "wired",
                "recorded": done.is_some(),
                "config": config.map(|p| p.display().to_string()),
                "config_state": config_state,
                "companion": companion.map(|p| p.display().to_string()),
                "companion_state": companion_state,
            })
        })
        .collect();
    serde_json::json!({
        "record": record_path,
        "record_readable": record_ok,
        "harnesses": harnesses,
    })
}

fn config_state(h: &Harness, done: Option<&Installed>, path: &Path) -> String {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return "absent".to_string(),
        Err(_) => return "unreadable".to_string(),
    };
    if let Some(done) = done
        && let Some(file) = done
            .files
            .iter()
            .find(|f| f.kind == FileKind::Config && f.path == path.display().to_string())
    {
        return match recorded_state(&text, file) {
            Recorded::Ours => "wired".to_string(),
            Recorded::Edited => "wired-edited".to_string(),
            Recorded::Changed => "changed".to_string(),
            Recorded::Duplicated => "duplicated".to_string(),
        };
    }
    if text.to_lowercase().contains(MARKER) {
        return "foreign".to_string();
    }
    let _ = h;
    "not-wired".to_string()
}

fn companion_state(done: Option<&Installed>, path: &Path, ours: &str) -> String {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return "absent".to_string(),
        Err(_) => return "unreadable".to_string(),
    };
    match done {
        Some(done) => {
            let recorded = done
                .files
                .iter()
                .find(|f| f.kind == FileKind::Companion && f.path == path.display().to_string());
            match recorded {
                Some(file) if sha256_hex(&bytes) == file.sha => "ours".to_string(),
                Some(_) => "changed".to_string(),
                None => "not-ours".to_string(),
            }
        }
        None => {
            if bytes == ours.as_bytes() {
                "ours-unrecorded".to_string()
            } else {
                "foreign".to_string()
            }
        }
    }
}

mod recipes;

#[cfg(test)]
mod tests {
    use super::*;

    /// The stem every companion path and every config entry carries, which is
    /// what the foreign check and a human reading `$HOME` both key on.
    const COMPANION_STEM: &str = "anamn-recall";

    #[test]
    fn descriptors_are_unique_and_well_formed() {
        let mut names: Vec<&str> = Vec::new();
        for h in HARNESSES {
            assert!(!names.contains(&h.name), "duplicate harness {}", h.name);
            names.push(h.name);
            assert_eq!(
                h.companion
                    .split('/')
                    .next_back()
                    .map(|f| f.contains(COMPANION_STEM)),
                Some(true),
                "{}: the companion path must carry the maker's mark",
                h.name
            );
            // Wiring never writes a URL or a credential into a host config.
            for forbidden in ["http://", "https://", "api_key", "ANAMN_API_KEY", "token="] {
                assert!(
                    !h.companion_body.contains(forbidden),
                    "{}: the companion must not write {forbidden}",
                    h.name
                );
            }
            assert!(
                h.fresh.contains("{ITEM}"),
                "{}: a fresh config must place the item",
                h.name
            );
            assert!(
                !h.note.is_empty(),
                "{}: a note says what is left to do",
                h.name
            );
        }
        assert_eq!(known(), "hermes, pi, omp, opencode");
    }

    #[test]
    fn json_and_yaml_items_are_quoted_for_their_format() {
        for h in HARNESSES {
            assert!(
                item_text(h, "/tmp/a-recall-file").is_some(),
                "{}: the entry shape must fit the config format",
                h.name
            );
        }
        let pi = find("pi").unwrap();
        assert_eq!(item_text(pi, "/tmp/a.ts").as_deref(), Some("\"/tmp/a.ts\""));
        let hermes = find("hermes").unwrap();
        assert_eq!(
            item_text(hermes, "/tmp/a.py").as_deref(),
            Some("command: \"/tmp/a.py\"")
        );
    }

    /// omp hands `before_agent_start` its system prompt as `string[]` and pi
    /// as a string (#287): interpolating it would join omp's blocks with
    /// commas, so the extension appends a block to an array and text to a
    /// string.
    #[test]
    fn the_extension_keeps_omp_prompt_blocks_apart() {
        for name in ["pi", "omp"] {
            let body = find(name).unwrap().companion_body;
            assert!(
                !body.contains("${event.systemPrompt}"),
                "{name}: the prompt must not be interpolated into a string"
            );
            assert!(
                body.contains("Array.isArray(systemPrompt)")
                    && body.contains("[...systemPrompt, block]"),
                "{name}: an array prompt gets one more block"
            );
        }
    }

    #[test]
    fn the_marker_is_what_a_foreign_check_looks_for() {
        assert_eq!(MARKER, "anamn");
    }
}
