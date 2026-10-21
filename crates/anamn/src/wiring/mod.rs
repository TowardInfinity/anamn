//! Harness wiring (#256): `anamn setup --install <harness>` puts anamn's
//! recall hook (and, where the harness reads one, its MCP server) into a
//! harness's own config, and `--uninstall <harness>` takes exactly that back
//! out.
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
//!
//! A [`CliEntry`] is the one exception to splicing: Claude Code rewrites its
//! config while it runs, so anamn asks the harness's own CLI to add and remove
//! the server, records the value rather than the file's bytes, and leaves the
//! file (which is not byte-identical afterwards) to the harness.

mod consent;
mod splice;
mod splice_toml;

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
    /// How the skill's `anamn` commands run without a prompt (#425). Every
    /// harness chooses, so a future one cannot forget.
    #[cfg_attr(not(test), allow(dead_code))]
    pub allow: Allow,
    /// What install does, every path relative to the root. Files are written
    /// before the config entries that name them, whatever their order here.
    pub steps: &'static [Step],
    /// What the harness still needs after install (consent, a restart).
    pub note: &'static str,
}

/// How the harness lets the skill's `anamn` commands run without a prompt (#425).
/// Chosen by every descriptor and read by the descriptor test, which pins each
/// choice to what the steps do.
#[cfg_attr(not(test), allow(dead_code))]
pub enum Allow {
    /// An entry of ours adds this rule to the harness's allow list.
    Rule(&'static str),
    /// The harness does not prompt before anamn's commands; why.
    Exempt(&'static str),
    /// Not done yet; the issue that tracks it.
    Pending(&'static str),
}

/// Where a config entry's file lives.
#[derive(Clone, Copy)]
pub enum Dir {
    /// Relative to the harness root.
    Root,
    /// The first of `vars` that is set and non-empty, joined with its suffix;
    /// else `$HOME/home`.
    Env {
        vars: &'static [(&'static str, &'static str)],
        home: &'static str,
    },
}

/// One thing install does for a harness.
pub enum Step {
    /// A file anamn writes and owns.
    File(OwnedFile),
    /// An entry anamn splices into a config the harness owns.
    Entry(ConfigEntry),
    /// An MCP server the harness's own CLI adds and removes.
    Cli(CliEntry),
    /// A command of the harness's own CLI that loads files anamn wrote (J6,
    /// #345: `claude plugin install`), run after every file is in place and
    /// undone, last first, before they are removed.
    Plugin(PluginCmd),
}

/// One command that loads (and one that unloads) a plugin.
pub struct PluginCmd {
    /// The program, found on `PATH`.
    pub program: &'static str,
    /// The argv after `program` that loads it: `{DIR}` is the directory
    /// anamn generated the marketplace in.
    pub add: &'static [&'static str],
    /// The argv after `program` that unloads it.
    pub remove: &'static [&'static str],
}

pub struct OwnedFile {
    pub path: &'static str,
    /// The path instead, when the harness's `root_env` is set and moves its
    /// root somewhere the default layout does not hold (Claude Code keeps
    /// `.claude.json` in `$HOME` but its skills in `~/.claude`; under
    /// `CLAUDE_CONFIG_DIR` both are in that one directory).
    pub env_path: Option<&'static str>,
    /// The file's bytes. `{HARNESS}` is replaced with the harness name.
    pub body: &'static str,
    pub executable: bool,
    /// How the harness comes to read it.
    pub loaded: Loaded,
}

/// How a harness comes to read a file anamn writes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Loaded {
    /// A config entry of ours names it.
    Named,
    /// The harness loads every file in this file's directory, so no entry
    /// names it — and another anamn file there would load beside it, which
    /// install refuses.
    Dir,
    /// A skill (#306): the harness loads every `<name>/SKILL.md` under its
    /// skills directory, and these too, every path relative to `$HOME`. A
    /// skill of the same name there that anamn did not write would collide
    /// with ours, which install refuses.
    Skill { beside: &'static [&'static str] },
    /// Nothing loads it until the owner does (the settle timers, #330).
    Owner,
    /// A file of the plugin the harness's CLI loads from anamn's data
    /// directory (`$XDG_DATA_HOME/…`, J6, #345): its path is under that
    /// directory whatever the harness's root, and a [`Step::Plugin`] loads it.
    Plugin,
    /// A file of a plugin directory the harness discovers itself (agy,
    /// #401): every directory under its plugins root loads, so the
    /// directory, named `anamn`, carries the mark — and another anamn
    /// directory there would load beside it, which install refuses.
    Bundle,
    /// A file of a package a config entry of ours lists by its directory's
    /// name, `anamn` (dsh's `dsh.profile.bundles`, #401): only listed
    /// packages load, so nothing beside it collides.
    Listed,
}

/// One entry in one config. Entries that share a config are spliced, and
/// taken back, in step order.
pub struct ConfigEntry {
    pub config: &'static str,
    /// Where `config` lives; [`config_path`] resolves it.
    pub dir: Dir,
    pub format: Format,
    pub wiring: Wiring,
    /// What the entry holds.
    pub value: Value,
    /// The whole config, when there is none to splice. `{ITEM}` is replaced.
    pub fresh: &'static str,
    /// Configs the harness reads beside this one, every path relative to the
    /// root. A member of ours there would load twice, so install refuses an
    /// anamn server it finds in one.
    pub beside: &'static [&'static str],
    /// The entry is the `anamn mcp` server, which install adds only with
    /// `--mcp` (#306): the usage skill and the CLI are the default surface.
    pub mcp: bool,
    /// The harness rewrites the whole config while it runs (Claude Desktop,
    /// #378), so the record keeps the member's value and uninstall finds it
    /// by that once the text install inserted is reflowed.
    pub host_rewrites: bool,
}

/// An MCP server put in place by the harness's own CLI, for a config the
/// harness rewrites while it runs (Claude Code's `~/.claude.json`): anamn never
/// splices that file. It runs `add` once and `remove` once, and reads the
/// config only to compare the member against the value it added — parsed,
/// never by its bytes, which the harness changes every turn.
pub struct CliEntry {
    /// The program, found on `PATH`.
    pub program: &'static str,
    /// The config the program writes, relative to the root.
    pub config: &'static str,
    /// The object that holds the server, named [`MARKER`].
    pub path: &'static [&'static str],
    /// A key whose every member holds servers at `path` as well (Claude
    /// Code's `projects`), which the foreign check covers too.
    pub per_key: Option<&'static str>,
    /// The server's JSON value, `{HARNESS}` replaced.
    pub value: &'static str,
    /// The argv after `program` that adds it: `{NAME}` and `{VALUE}` replaced.
    pub add: &'static [&'static str],
    /// The argv after `program` that removes it: `{NAME}` replaced.
    pub remove: &'static [&'static str],
}

impl Step {
    /// The `anamn mcp` server: a CLI step always is one.
    fn is_mcp(&self) -> bool {
        match self {
            Step::Entry(e) => e.mcp,
            Step::Cli(_) => true,
            Step::File(_) | Step::Plugin(_) => false,
        }
    }
}

impl Harness {
    /// Whether any step is the MCP server, so `--mcp` means something here.
    pub fn has_mcp(&self) -> bool {
        self.steps.iter().any(Step::is_mcp)
    }

    /// Whether the server is all there is (Claude Desktop, #378: no shell for
    /// the CLI or a skill), so install adds it without `--mcp`.
    pub fn server_only(&self) -> bool {
        self.has_mcp() && self.steps.iter().all(Step::is_mcp)
    }

    /// The entries an install with or without `--mcp` splices.
    fn entries_with(&self, mcp: bool) -> impl Iterator<Item = &ConfigEntry> {
        self.entries().filter(move |e| mcp || !e.mcp)
    }

    /// The CLI steps an install with or without `--mcp` runs.
    fn clis_with(&self, mcp: bool) -> impl Iterator<Item = &CliEntry> {
        self.clis().filter(move |_| mcp)
    }

    fn files(&self) -> impl Iterator<Item = &OwnedFile> {
        self.steps.iter().filter_map(|s| match s {
            Step::File(f) => Some(f),
            Step::Entry(_) | Step::Cli(_) | Step::Plugin(_) => None,
        })
    }

    fn entries(&self) -> impl Iterator<Item = &ConfigEntry> {
        self.steps.iter().filter_map(|s| match s {
            Step::Entry(e) => Some(e),
            Step::File(_) | Step::Cli(_) | Step::Plugin(_) => None,
        })
    }

    fn clis(&self) -> impl Iterator<Item = &CliEntry> {
        self.steps.iter().filter_map(|s| match s {
            Step::Cli(c) => Some(c),
            Step::File(_) | Step::Entry(_) | Step::Plugin(_) => None,
        })
    }

    fn plugins(&self) -> impl Iterator<Item = &PluginCmd> {
        self.steps.iter().filter_map(|s| match s {
            Step::Plugin(p) => Some(p),
            Step::File(_) | Step::Entry(_) | Step::Cli(_) => None,
        })
    }
}

/// What a config entry holds.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Value {
    /// The absolute path of one of the harness's [`OwnedFile`]s (its `path`).
    AbsPath(&'static str),
    /// A JSON value written as it stands, `{HARNESS}` replaced: what an MCP
    /// server entry holds, since it runs the `anamn` binary, not a file of
    /// ours.
    Json(&'static str),
    /// A YAML mapping's body written as it stands, `{HARNESS}` replaced, lines
    /// joined by `\n`: an MCP server in a YAML config. YAML, not JSON rendered
    /// to YAML, so its keys keep the order the harness's own writer uses.
    Block(&'static str),
}

/// How the config holds the entry.
#[derive(Clone, Copy)]
pub enum Wiring {
    /// A list of mappings under a nested key of a top-level mapping.
    Nested {
        key: &'static str,
        nested: &'static str,
        item_key: &'static str,
    },
    /// A member named [`MARKER`] of the object at a key path: an MCP server
    /// in `mcpServers`, or in `mcp.servers`. In YAML the path is one
    /// top-level key (Hermes' `mcp_servers`).
    Member(&'static [&'static str]),
    /// A JSON list of plain values at a key path, holding the entry's value
    /// itself: dsh's `dsh.profile.bundles` names the `anamn` bundle (#401).
    Listed(&'static [&'static str]),
}

impl Wiring {
    /// The YAML splice's shape. A member deeper than one key has none.
    fn entry(&self) -> Option<Entry<'_>> {
        match self {
            Wiring::Nested { key, nested, .. } => Some(Entry::NestedList { key, nested }),
            Wiring::Member([key]) => Some(Entry::Member { key }),
            Wiring::Member(_) | Wiring::Listed(_) => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Json,
    Jsonc,
    Yaml,
    /// TOML, spliced in one shape only: a string in an array of strings under
    /// a table (`Wiring::Listed`, grok's allow rule, #426).
    Toml,
}

/// Every harness anamn can wire, in the owner's order.
pub static HARNESSES: &[&Harness] = &[
    &recipes::HERMES,
    &recipes::PI,
    &recipes::OMP,
    &recipes::OPENCODE,
    &recipes::CLAUDE,
    &recipes::CLAUDE_PLUGIN,
    // The app's config path is macOS's; elsewhere the target does not exist
    // (#378).
    #[cfg(target_os = "macos")]
    &recipes::CLAUDE_DESKTOP,
    &recipes::GROK,
    &recipes::CURSOR,
    &recipes::AGY,
    &recipes::DSH,
    &recipes::LAUNCHD,
    &recipes::SYSTEMD,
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

/// anamn's data directory root: `$XDG_DATA_HOME`, else `~/.local/share`.
fn data_dir() -> Result<PathBuf, Error> {
    if let Ok(dir) = std::env::var("XDG_DATA_HOME")
        && !dir.is_empty()
    {
        return Ok(PathBuf::from(dir));
    }
    Ok(home()?.join(".local/share"))
}

/// The directory anamn generates the Claude Code marketplace in.
fn marketplace_dir() -> Result<PathBuf, Error> {
    data_dir().map(|d| d.join("anamn/claude-plugin-marketplace"))
}

/// A step's path: `rel` under the harness's root.
fn path_in(h: &Harness, rel: &str) -> Result<PathBuf, Error> {
    root(h).map(|r| r.join(rel))
}

/// A config entry's path: under the harness root, or where its [`Dir`] says.
/// The one lookup for every place that reads or writes the entry's config
/// (`beside` stays root-relative).
fn config_path(h: &Harness, e: &ConfigEntry) -> Result<PathBuf, Error> {
    match e.dir {
        Dir::Root => path_in(h, e.config),
        Dir::Env { vars, home: under } => {
            for (name, suffix) in vars {
                if let Ok(dir) = std::env::var(name)
                    && !dir.is_empty()
                {
                    let dir = PathBuf::from(dir);
                    let dir = if suffix.is_empty() {
                        dir
                    } else {
                        dir.join(suffix)
                    };
                    return Ok(dir.join(e.config));
                }
            }
            Ok(home()?.join(under).join(e.config))
        }
    }
}

/// A file step's path: its `env_path` while `root_env` moves the root,
/// else its `path`.
fn file_path(h: &Harness, f: &OwnedFile) -> Result<PathBuf, Error> {
    if f.loaded == Loaded::Plugin {
        return data_dir().map(|d| d.join(f.path));
    }
    let moved = h
        .root_env
        .and_then(|name| std::env::var(name).ok())
        .is_some_and(|dir| !dir.is_empty());
    match f.env_path {
        Some(rel) if moved => path_in(h, rel),
        _ => path_in(h, f.path),
    }
}

/// The text a config entry holds: the path or name of the file it points
/// at, or its JSON value.
fn entry_value(h: &Harness, e: &ConfigEntry) -> Result<String, Error> {
    Ok(match e.value {
        Value::AbsPath(file) => path_in(h, file)?.display().to_string(),
        Value::Json(value) | Value::Block(value) => value.replace("{HARNESS}", h.name),
    })
}

/// A file step's bytes, with the descriptor's `{HARNESS}` filled in.
fn file_bytes(h: &Harness, f: &OwnedFile) -> String {
    if f.loaded == Loaded::Plugin && f.path.ends_with("hooks/hooks.json") {
        return recipes::plugin_hooks(foreign_skip(&foreign_hooks()));
    }
    f.body.replace("{HARNESS}", h.name)
}

/// Which automatic jobs a harness's recipe wires (J10, #348), read from the
/// bytes install writes rather than listed by hand, so a recipe that gains
/// or loses a hook changes `doctor` with it. Each pair is the job and
/// whether a hook run notes it in the `hook_fired` matrix (`compact` is
/// noted only where the hook itself says it is a compaction: Claude's
/// `SessionStart` matcher; opencode's compaction hook reuses the turn's
/// recall, which runs no process of its own). Comment lines and the usage
/// skill are skipped: they document these commands without running them.
/// `skip` names what the owner's own `settings.json` already runs, which the
/// plugin leaves out.
fn recipe_jobs(h: &Harness, skip: recipes::Skip) -> Vec<(&'static str, bool)> {
    let mut jobs: Vec<(&'static str, bool)> = Vec::new();
    let mut add = |job: &'static str, tracked: bool| match jobs.iter_mut().find(|(j, _)| *j == job)
    {
        Some(row) => row.1 |= tracked,
        None => jobs.push((job, tracked)),
    };
    for f in h.files() {
        if matches!(f.loaded, Loaded::Skill { .. }) || f.body == recipes::SKILL_MD {
            continue;
        }
        // The plugin's hook file is structured data: read the commands and
        // the compact matcher from it, not from its pretty-printed text.
        if f.loaded == Loaded::Plugin && f.path.ends_with("hooks/hooks.json") {
            for (job, tracked) in plugin_hook_jobs(&file_bytes(h, f)) {
                add(job, tracked);
            }
            continue;
        }
        let raw: String = file_bytes(h, f)
            .lines()
            .filter(|l| {
                let t = l.trim_start();
                !(t.starts_with("//") || (t.starts_with('#') && !t.starts_with("#!")))
            })
            .collect::<Vec<_>>()
            .join("\n");
        // The scripts spell argv as a list (`"hook", "recall"`), the plugin
        // as a command line: one spacing for both.
        let text = raw
            .replace(['"', '\'', ',', '[', ']'], " ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        for job in ["recall", "capture", "cue", "settle"] {
            if text.contains(&format!("hook {job}")) {
                add(job, true);
            }
        }
        if raw.contains("hook(\"compaction\"") {
            add("compact", false);
        }
    }
    if h.plugins().next().is_some() {
        if skip.recall {
            add("recall", true);
        }
        if skip.capture {
            add("capture", true);
        }
    }
    jobs
}

/// The jobs a plugin `hooks.json` runs, read from its structure.
fn plugin_hook_jobs(text: &str) -> Vec<(&'static str, bool)> {
    let doc: serde_json::Value = serde_json::from_str(text).unwrap_or_default();
    let mut jobs = Vec::new();
    for entry in doc["hooks"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.values())
        .filter_map(|v| v.as_array())
        .flatten()
    {
        let compact = entry["matcher"] == "compact";
        for cmd in entry["hooks"].as_array().into_iter().flatten() {
            let cmd = cmd["command"].as_str().unwrap_or("");
            for job in ["recall", "capture", "cue", "settle"] {
                if cmd.contains(&format!("anamn hook {job}")) {
                    // A compact matcher's recall is the compact job.
                    let job = if compact && job == "recall" {
                        "compact"
                    } else {
                        job
                    };
                    jobs.push((job, true));
                }
            }
        }
    }
    jobs
}

/// A hook of the owner's own that already runs an anamn command.
#[derive(Clone, PartialEq, Eq)]
struct ForeignHook {
    event: String,
    command: String,
    /// `recall` (`anamn hook recall`, `anamn context`) or `capture`.
    kind: &'static str,
}

impl ForeignHook {
    fn shown(&self) -> String {
        format!("{}: {}", self.event, self.command)
    }
}

/// Where Claude Code keeps `settings.json`: `$CLAUDE_CONFIG_DIR`, else
/// `~/.claude`.
fn claude_settings() -> Result<PathBuf, Error> {
    if let Ok(dir) = std::env::var("CLAUDE_CONFIG_DIR")
        && !dir.is_empty()
    {
        return Ok(PathBuf::from(dir).join("settings.json"));
    }
    Ok(home()?.join(".claude/settings.json"))
}

/// The hooks in the owner's `settings.json` whose command runs `anamn hook
/// recall`, `anamn context` or `anamn hook capture` (J6, #345). Read-only: a
/// file that is absent or does not parse yields none, and anamn never edits
/// it.
fn foreign_hooks() -> Vec<ForeignHook> {
    claude_settings().map_or_else(|_| Vec::new(), |path| foreign_hooks_in(&path))
}

fn foreign_hooks_in(path: &Path) -> Vec<ForeignHook> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    let Some(events) = value.get("hooks").and_then(|h| h.as_object()) else {
        return found;
    };
    for (event, groups) in events {
        for group in groups.as_array().into_iter().flatten() {
            for hook in group
                .get("hooks")
                .and_then(|h| h.as_array())
                .into_iter()
                .flatten()
            {
                let Some(command) = hook.get("command").and_then(|c| c.as_str()) else {
                    continue;
                };
                let kind =
                    if command.contains("anamn hook recall") || command.contains("anamn context") {
                        "recall"
                    } else if command.contains("anamn hook capture") {
                        "capture"
                    } else {
                        continue;
                    };
                found.push(ForeignHook {
                    event: event.clone(),
                    command: command.to_string(),
                    kind,
                });
            }
        }
    }
    found
}

/// The plugin hooks the owner's own hooks make redundant.
fn foreign_skip(foreign: &[ForeignHook]) -> recipes::Skip {
    recipes::Skip {
        recall: foreign.iter().any(|f| f.kind == "recall"),
        capture: foreign.iter().any(|f| f.kind == "capture"),
    }
}

/// The config entry's item text for this format. `None` when a descriptor
/// pairs a shape its format cannot hold — refused rather than guessed at, and
/// pinned by the descriptor unit test so a shipped harness cannot be one.
fn item_text(e: &ConfigEntry, value: &str) -> Option<String> {
    match (e.format, e.wiring, e.value) {
        (Format::Yaml, Wiring::Nested { item_key, .. }, Value::AbsPath(_)) => {
            Some(format!("{item_key}: \"{}\"", yaml_escape(value)))
        }
        (Format::Json | Format::Jsonc, Wiring::Nested { item_key, .. }, Value::AbsPath(_)) => Some(
            format!("{{{}: {}}}", json_string(item_key), json_string(value)),
        ),
        (Format::Json | Format::Jsonc, Wiring::Member(_), Value::Json(_)) => {
            Some(format!("{}: {value}", json_string(MARKER)))
        }
        // A JSON string is also a TOML basic string, for the ASCII rules
        // the descriptors carry.
        (Format::Json | Format::Jsonc | Format::Toml, Wiring::Listed(_), Value::Json(_)) => {
            Some(value.to_string())
        }
        (Format::Yaml, Wiring::Member([_]), Value::Block(_)) => {
            let body: Vec<String> = value.split('\n').map(|l| format!("  {l}")).collect();
            Some(format!("{MARKER}:\n{}", body.join("\n")))
        }
        _ => None,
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

/// A CLI step's server value, `{HARNESS}` filled in.
fn cli_value(h: &Harness, c: &CliEntry) -> String {
    c.value.replace("{HARNESS}", h.name)
}

/// A CLI step's argv after its program, its placeholders filled in.
fn cli_argv(template: &[&str], value: &str) -> Vec<String> {
    template
        .iter()
        .map(|arg| arg.replace("{NAME}", MARKER).replace("{VALUE}", value))
        .collect()
}

/// `program` as `PATH` finds it.
fn on_path(program: &str) -> Option<PathBuf> {
    let dirs = std::env::var_os("PATH")?;
    std::env::split_paths(&dirs)
        .map(|dir| dir.join(program))
        .find(|path| is_executable(path))
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    path.is_file()
}

/// The member named [`MARKER`] at `path` in the JSON config at `config`:
/// `None` when the file or the member is absent, an error when the file
/// cannot be read or parsed.
fn held_member(config: &Path, path: &[String]) -> Result<Option<serde_json::Value>, String> {
    let text = match std::fs::read_to_string(config) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{} cannot be read ({e})", config.display())),
    };
    let value: serde_json::Value = serde_json::from_str(&text)
        .map_err(|e| format!("{} does not parse as JSON ({e})", config.display()))?;
    Ok(path
        .iter()
        .try_fold(&value, |v, key| v.get(key))
        .and_then(|servers| servers.get(MARKER))
        .cloned())
}

/// Whether a CLI step's server is still the value install added.
fn cli_member_is(file: &InstalledFile) -> Result<Option<bool>, String> {
    let added: serde_json::Value = serde_json::from_str(&file.added)
        .map_err(|e| format!("the record's server value does not parse ({e})"))?;
    Ok(held_member(Path::new(&file.path), &file.member)?.map(|held| held == added))
}

/// Run `program` with `argv`; its own words when it fails.
fn run(program: &Path, argv: &[String]) -> Result<(), Error> {
    let out = std::process::Command::new(program)
        .args(argv)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| {
            Error::Invalid(format!("wiring: could not run {} ({e})", program.display()))
        })?;
    if out.status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(&out.stderr);
    let said = if said.trim().is_empty() {
        String::from_utf8_lossy(&out.stdout)
    } else {
        said
    };
    Err(Error::Invalid(format!(
        "wiring: `{} {}` failed: {}",
        program.display(),
        argv.iter().take(2).cloned().collect::<Vec<_>>().join(" "),
        said.trim()
    )))
}

/// The config a harness gets when it has none.
fn fresh_config(e: &ConfigEntry, value: &str) -> String {
    let item = match (e.value, e.format) {
        // The whole member block, laid out by the splice itself.
        // The descriptor unit test pins both steps for every shipped entry.
        (Value::Block(_), _) => item_text(e, value)
            .and_then(|item| splice(e, "", &item).ok())
            .map(|insert| insert.text)
            .expect("a YAML member's block always splices into an empty file"),
        (Value::Json(_), _) => value.to_string(),
        // TOML basic strings escape as JSON strings do.
        (_, Format::Json | Format::Jsonc | Format::Toml) => json_escape(value),
        (_, Format::Yaml) => yaml_escape(value),
    };
    e.fresh.replace("{ITEM}", &item)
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
    /// Whether install added the MCP server (`--mcp`, #306). A record from
    /// before has none, and every install then added it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mcp: Option<bool>,
}

impl Installed {
    fn has_mcp(&self) -> bool {
        self.mcp.unwrap_or(true)
    }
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
    /// sha256 of the bytes anamn left behind (empty for a CLI step's config,
    /// which the harness rewrites).
    sha: String,
    /// A CLI step's server, or a config the harness rewrites: the key path of
    /// the object holding it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    member: Vec<String>,
    /// A config the harness rewrites (#378): the member's JSON value, which
    /// still identifies it once the inserted text is reflowed.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    value: String,
    /// A CLI step's server: the program and argv that remove it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    remove: Vec<String>,
    /// The config already held the entry when install ran (#425): the owner's
    /// own copy, kept by `member` and `value`, never inserted, so never taken
    /// out. `added` is empty.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    present: bool,
}

#[derive(serde::Serialize, serde::Deserialize, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "lowercase")]
enum FileKind {
    Config,
    Companion,
    /// A config the harness's own CLI wrote a server into.
    Cli,
    /// A command of the harness's own CLI that loaded our plugin; the record
    /// holds the command that unloads it (J6, #345).
    Plugin,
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

/// A list entry in a config the owner and the host share: the key path of the
/// list and the item (JSON text).
type Listed = (&'static [&'static str], String);

/// What an install would do.
enum Patch {
    Create {
        path: PathBuf,
        bytes: String,
        /// The list and item this writes when it is a rule in a shared
        /// config (#425): a rollback takes back that item by value if
        /// anyone else has written to the file since.
        listed: Option<Listed>,
    },
    Insert {
        path: PathBuf,
        before: String,
        insert: Insert,
        listed: Option<Listed>,
    },
    /// The config already holds the owner's own copy of the entry (#425):
    /// nothing is written, and the record keeps the entry by value without
    /// claiming it.
    Present { path: PathBuf, text: String },
}

/// Decision: either the harness is already wired, or here is the patch.
enum Decision {
    Wired,
    Apply(Plan),
}

struct Plan {
    /// The harness is wired already and this adds the files a newer recipe
    /// has (the usage skill, #306) to its record, leaving the rest as it is.
    extends: bool,
    /// Whether the record says install added the MCP server.
    mcp: bool,
    /// One patch per config entry, in step order.
    configs: Vec<Patch>,
    /// One per file step, in step order.
    companions: Vec<Companion>,
    /// Directories to create (recorded so uninstall can remove empty ones).
    dirs: Vec<PathBuf>,
    /// One per CLI step, run after every file and config is written.
    clis: Vec<CliPlan>,
    /// One per plugin command, run after those.
    plugins: Vec<PluginPlan>,
    /// The plugin commands to run by hand, because their program is not on
    /// `PATH`.
    by_hand: Vec<String>,
    /// Hooks of the owner's own that already run anamn (never edited).
    foreign: Vec<ForeignHook>,
}

struct PluginPlan {
    program: &'static str,
    found: PathBuf,
    /// The marketplace directory, which the record names.
    dir: PathBuf,
    add: Vec<String>,
    remove: Vec<String>,
}

/// `program argv…` as a shell would read it.
fn shown_command(program: &str, argv: &[String]) -> String {
    let quoted: Vec<String> = argv
        .iter()
        .map(|a| {
            if a.contains(['"', ' ', '{']) {
                format!("'{a}'")
            } else {
                a.clone()
            }
        })
        .collect();
    format!("{program} {}", quoted.join(" "))
}

impl PluginPlan {
    fn shown(&self, argv: &[String]) -> String {
        shown_command(self.program, argv)
    }
}

/// The plugin commands install runs — or, with the program off `PATH`, the
/// ones the owner runs by hand.
fn plan_plugins(h: &Harness) -> Result<(Vec<PluginPlan>, Vec<String>), Failure> {
    let dir = marketplace_dir().map_err(Failure::new)?;
    let fill = |template: &[&str]| -> Vec<String> {
        template
            .iter()
            .map(|a| a.replace("{DIR}", &dir.display().to_string()))
            .collect()
    };
    let mut plugins = Vec::new();
    let mut by_hand = Vec::new();
    for p in h.plugins() {
        let add = fill(p.add);
        let remove = fill(p.remove);
        match on_path(p.program) {
            Some(found) => plugins.push(PluginPlan {
                program: p.program,
                found,
                dir: dir.clone(),
                add,
                remove,
            }),
            None => by_hand.push(shown_command(p.program, &add)),
        }
    }
    Ok((plugins, by_hand))
}

struct CliPlan {
    program: &'static str,
    /// Where `PATH` found it.
    found: PathBuf,
    config: PathBuf,
    path: &'static [&'static str],
    value: String,
    add: Vec<String>,
    remove: Vec<String>,
}

impl CliPlan {
    fn shown(&self, argv: &[String]) -> String {
        shown_command(self.program, argv)
    }
}

struct Companion {
    path: PathBuf,
    bytes: String,
    executable: bool,
    /// false when an identical file is already there, which uninstall leaves.
    write: bool,
    /// The bytes were already on disk when we installed (so uninstall leaves
    /// them: they are not ours to delete).
    already_ours: bool,
    /// The file is in the record already and its bytes are rendered anew
    /// (the plugin's hooks, once the owner's own hooks changed): the record's
    /// row takes the new hash, and uninstall still removes it.
    rewrite: bool,
}

fn plan_install(h: &'static Harness, mcp: bool) -> Result<Decision, Failure> {
    let record = Record::load().map_err(Failure::new)?;

    if let Some(done) = record.harnesses.get(h.name) {
        if let Some(old) = older_file(h, done).map_err(Failure::new)? {
            return Err(refused(
                h,
                &format!(
                    "{old} was wired by an older anamn (or under another root), and \
                     {name} is wired differently now; run --uninstall {name}, then \
                     --install {name}{mcp} again",
                    name = h.name,
                    mcp = if done.has_mcp() && !h.server_only() {
                        " --mcp"
                    } else {
                        ""
                    }
                ),
            ));
        }
        if let Some(why) = drift(done)? {
            return Err(refused(h, &why));
        }
        // Splicing the server into a config whose bytes the record already
        // holds would leave no exact way back, so it waits for a fresh
        // install.
        if mcp && !done.has_mcp() {
            return Err(refused(
                h,
                &format!(
                    "{name} was wired without the MCP server; run --uninstall {name}, \
                     then --install {name} --mcp",
                    name = h.name
                ),
            ));
        }
        // A config entry a newer recipe adds would be spliced into bytes the
        // record already holds, so, like the server above, it waits for a
        // fresh install (#336).
        if outdated(h, done).map_err(Failure::new)? {
            let mcp = if done.has_mcp() && !h.server_only() {
                " --mcp"
            } else {
                ""
            };
            return Err(refused(
                h,
                &format!(
                    "{name} was wired by an older anamn, without entries it wires \
                     now; run --uninstall {name}, then --install {name}{mcp}",
                    name = h.name
                ),
            ));
        }
        // A file a newer recipe adds (the usage skill, #306) is written now;
        // everything the record holds stays, the MCP server too.
        let mut missing = Vec::new();
        for f in h.files() {
            let path = file_path(h, f).map_err(Failure::new)?.display().to_string();
            if !done
                .files
                .iter()
                .any(|r| r.kind == FileKind::Companion && r.path == path)
            {
                missing.push(f);
            }
        }
        // A plugin whose program was off `PATH` at install is registered
        // now, if it is on `PATH` now.
        let (plugins, by_hand) = if done.files.iter().any(|f| f.kind == FileKind::Plugin) {
            (Vec::new(), Vec::new())
        } else {
            plan_plugins(h)?
        };
        // The plugin's hooks follow the owner's own: when those changed since
        // install, the file is rendered again. The record's hash held (drift
        // above), so the bytes on disk are ours to replace.
        let mut rewrites = Vec::new();
        for f in h.files().filter(|f| f.loaded == Loaded::Plugin) {
            let path = file_path(h, f).map_err(Failure::new)?;
            let bytes = file_bytes(h, f);
            let on_disk = std::fs::read(&path).map_err(|e| Failure::new(e.into()))?;
            if on_disk != bytes.as_bytes() {
                rewrites.push(Companion {
                    path,
                    bytes,
                    executable: f.executable,
                    write: true,
                    already_ours: false,
                    rewrite: true,
                });
            }
        }
        if missing.is_empty() && plugins.is_empty() && rewrites.is_empty() {
            return Ok(Decision::Wired);
        }
        let mut companions = plan_companions(h, missing, &record)?;
        companions.extend(rewrites);
        let dirs = new_dirs(
            companions
                .iter()
                .filter(|c| !c.rewrite)
                .map(|c| c.path.as_path()),
        )?;
        return Ok(Decision::Apply(Plan {
            extends: true,
            mcp: done.has_mcp(),
            configs: Vec::new(),
            companions,
            dirs,
            clis: Vec::new(),
            plugins,
            by_hand,
            foreign: foreign_hooks(),
        }));
    }

    for (a, b) in recipes::EXCLUSIVE {
        let other = if h.name == *a {
            b
        } else if h.name == *b {
            a
        } else {
            continue;
        };
        if record.harnesses.contains_key(*other) {
            return Err(refused(
                h,
                &format!(
                    "{other} is wired and carries the same anamn-memory skill; run \
                     --uninstall {other} first, then --install {name}",
                    name = h.name
                ),
            ));
        }
    }
    let companions = plan_companions(h, h.files().collect(), &record)?;
    let configs = plan_configs(h, mcp)?;
    let clis = plan_clis(h, mcp)?;
    let (plugins, by_hand) = plan_plugins(h)?;
    let dirs = new_dirs(
        configs
            .iter()
            .map(Patch::path)
            .chain(companions.iter().map(|c| c.path.as_path())),
    )?;
    Ok(Decision::Apply(Plan {
        extends: false,
        mcp,
        configs,
        companions,
        dirs,
        clis,
        plugins,
        by_hand,
        foreign: if h.plugins().next().is_some() {
            foreign_hooks()
        } else {
            Vec::new()
        },
    }))
}

/// One companion per file step, refused when a file there is not ours.
/// The bytes at `path`, `None` when nothing is there — or, as a refusal
/// reason, why what is there cannot be a file of ours: a link to nothing
/// (the file or its directory), a directory, or a path through a file.
fn existing(path: &Path) -> Result<Option<Vec<u8>>, Result<String, Error>> {
    for p in [Some(path), path.parent()].into_iter().flatten() {
        if std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink())
            && std::fs::metadata(p).is_err()
        {
            return Err(Ok(format!(
                "{} is a link to nothing; remove it, then run --install again",
                p.display()
            )));
        }
    }
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::IsADirectory | std::io::ErrorKind::NotADirectory
            ) =>
        {
            Err(Ok(format!(
                "{} is in the way ({e}); move it aside, then run --install again",
                path.display()
            )))
        }
        Err(e) => Err(Err(e.into())),
    }
}

fn plan_companions(
    h: &Harness,
    files: Vec<&OwnedFile>,
    record: &Record,
) -> Result<Vec<Companion>, Failure> {
    let read = |path: &Path| {
        existing(path).map_err(|why| match why {
            Ok(why) => refused(h, &why),
            Err(e) => Failure::new(e),
        })
    };
    // A skill an older anamn wrote for another harness is still ours, though
    // the recipe's bytes have moved on since.
    let recorded: Vec<&str> = record
        .harnesses
        .values()
        .flat_map(|done| &done.files)
        .filter(|r| r.kind == FileKind::Companion)
        .map(|r| r.sha.as_str())
        .collect();
    let mut companions = Vec::new();
    for f in files {
        let path = file_path(h, f).map_err(Failure::new)?;
        let bytes = file_bytes(h, f);
        let already_ours = match read(&path)? {
            Some(existing) => {
                if existing == bytes.as_bytes() {
                    true
                } else {
                    return Err(refused(
                        h,
                        &format!(
                            "{} already exists and is not ours (anamn did not write it); \
                             move it aside if it is yours to keep",
                            path.display()
                        ),
                    ));
                }
            }
            None => false,
        };
        if let Loaded::Skill { beside } = f.loaded {
            let home = home().map_err(Failure::new)?;
            for rel in beside {
                let other = home.join(rel);
                match read(&other)? {
                    Some(existing)
                        if existing == bytes.as_bytes()
                            || recorded.contains(&sha256_hex(&existing).as_str()) => {}
                    Some(_) => {
                        return Err(refused(
                            h,
                            &format!(
                                "{} is a skill of the same name that anamn did not write, \
                                 and {} loads it beside {}, so the two would collide; \
                                 remove it (or the link to it), then run --install again",
                                other.display(),
                                h.name,
                                path.display()
                            ),
                        ));
                    }
                    None => {}
                }
            }
        }
        // opencode 2.0.26 loads `plugin/` and `plugins/` alike (both ran in a
        // throwaway config), so an anamn file in the sibling counts too.
        let sibling = (h.name == "opencode")
            .then(|| {
                path.parent()?
                    .parent()
                    .map(|c| c.join("plugins").join("anamn.js"))
            })
            .flatten();
        if f.loaded == Loaded::Dir
            && let Some(other) = other_anamn_file(&path)
                .and_then(|o| match (o, &sibling) {
                    (None, Some(s)) => other_anamn_file(s),
                    (o, _) => Ok(o),
                })
                .map_err(Failure::new)?
        {
            return Err(refused(
                h,
                &format!(
                    "{} is an anamn file anamn did not write, and {} loads every file in \
                     that directory, so recall would run twice; remove it, then run \
                     --install again",
                    other.display(),
                    h.name
                ),
            ));
        }
        if f.loaded == Loaded::Bundle
            && let Some(bundle) = path
                .ancestors()
                .find(|a| a.file_name() == Some(MARKER.as_ref()))
            && let Some(other) = other_anamn_file(bundle).map_err(Failure::new)?
        {
            return Err(refused(
                h,
                &format!(
                    "{} is an anamn plugin anamn did not write, and {} loads every plugin \
                     beside {}, so recall would run twice; remove it, then run --install \
                     again",
                    other.display(),
                    h.name,
                    bundle.display()
                ),
            ));
        }
        companions.push(Companion {
            path,
            bytes,
            executable: f.executable,
            write: !already_ours,
            already_ours,
            rewrite: false,
        });
    }
    Ok(companions)
}

/// One patch per config entry install splices, in step order.
fn plan_configs(h: &Harness, mcp: bool) -> Result<Vec<Patch>, Failure> {
    // Entries that share a config splice in turn: each one into the text the
    // one before it leaves.
    let mut configs = Vec::new();
    let mut planned: Vec<(PathBuf, String)> = Vec::new();
    for e in h.entries_with(mcp) {
        let config = config_path(h, e).map_err(Failure::new)?;
        let value = entry_value(h, e).map_err(Failure::new)?;
        let item = item_text(e, &value).ok_or_else(|| {
            refused(
                h,
                "this descriptor's entry shape does not fit its config format",
            )
        })?;
        for other in e.beside {
            let other = path_in(h, other).map_err(Failure::new)?;
            let text = match std::fs::read_to_string(&other) {
                Ok(text) => text,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                Err(err) => {
                    return Err(refused(
                        h,
                        &format!("{} cannot be read as UTF-8 text ({err})", other.display()),
                    ));
                }
            };
            if let Wiring::Member(path) = e.wiring {
                splice::json_member_foreign(&text, path, MARKER).map_err(|why| {
                    refused(
                        h,
                        &format!(
                            "{}: {why}; {} reads it beside {}, so the server would load twice",
                            other.display(),
                            h.name,
                            config.display()
                        ),
                    )
                })?;
            }
        }
        let earlier = planned.iter().rev().find(|(p, _)| *p == config);
        let existing_config = match earlier.map_or_else(
            || std::fs::read_to_string(&config),
            |(_, text)| Ok(text.clone()),
        ) {
            Ok(text) => Some(text),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
            Err(err) => {
                return Err(refused(
                    h,
                    &format!("{} cannot be read as UTF-8 text ({err})", config.display()),
                ));
            }
        };
        let patch = match existing_config {
            // A config only the harness makes (dsh's profile): anamn wires
            // one that is there and never invents it.
            None if e.fresh.is_empty() => {
                return Err(refused(
                    h,
                    &format!(
                        "{} does not exist, and only {} makes it; run {} once, then install again",
                        config.display(),
                        h.name,
                        h.name
                    ),
                ));
            }
            None => Patch::Create {
                path: config.clone(),
                bytes: fresh_config(e, &value),
                listed: listed_of(e, &item),
            },
            // A file with nothing in it (a 0-byte settings.json, or blank
            // lines) holds no config to respect: it is made as a fresh one.
            Some(text) if text.trim().is_empty() && !e.fresh.is_empty() => Patch::Create {
                path: config.clone(),
                bytes: fresh_config(e, &value),
                listed: listed_of(e, &item),
            },
            // The owner's own copy of a rule (cursor writes one when the user
            // picks "allow always", #425) already does what ours would: it is
            // counted satisfied, left untouched and not claimed.
            Some(text)
                if matches!(e.wiring, Wiring::Listed(path)
                    if list_holds(e.format == Format::Toml, &text, path, &item)) =>
            {
                Patch::Present {
                    path: config.clone(),
                    text,
                }
            }
            Some(text) => {
                let insert = splice(e, &text, &item).map_err(|why| {
                    if is_rule(e) {
                        refused(
                            h,
                            &format!(
                                "{}: {why}; anamn needs to add its allow rule ({item}) to this \
                                 file, so fix it or move it aside, then install again",
                                config.display()
                            ),
                        )
                    } else {
                        refused(h, &why)
                    }
                })?;
                Patch::Insert {
                    path: config.clone(),
                    before: text,
                    insert,
                    listed: listed_of(e, &item),
                }
            }
        };
        planned.push((config, patch.after()));
        configs.push(patch);
    }
    Ok(configs)
}

/// One plan per CLI step install runs.
fn plan_clis(h: &Harness, mcp: bool) -> Result<Vec<CliPlan>, Failure> {
    let mut clis = Vec::new();
    for c in h.clis_with(mcp) {
        let config = path_in(h, c.config).map_err(Failure::new)?;
        let found = on_path(c.program).ok_or_else(|| {
            refused(
                h,
                &format!(
                    "`{}` is not on PATH, and anamn adds {}'s server through it",
                    c.program, h.name
                ),
            )
        })?;
        cli_foreign(h, c, &config)?;
        let value = cli_value(h, c);
        clis.push(CliPlan {
            program: c.program,
            found,
            path: c.path,
            add: cli_argv(c.add, &value),
            remove: cli_argv(c.remove, &value),
            config,
            value,
        });
    }
    Ok(clis)
}

/// Every directory that does not exist yet — the parents `create_dir_all`
/// will make as well as the leaves — so uninstall can take back the ones it
/// made and only those.
fn new_dirs<'a>(written: impl Iterator<Item = &'a Path>) -> Result<Vec<PathBuf>, Failure> {
    let mut leaves: Vec<PathBuf> = written.map(Path::to_path_buf).collect();
    leaves.push(record_path().map_err(Failure::new)?);
    let mut dirs: Vec<PathBuf> = Vec::new();
    for leaf in leaves.iter().filter_map(|p| p.parent()) {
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
    Ok(dirs)
}

/// Refuse a CLI step's config that already holds anamn's server — at `path`,
/// or at `path` under any member of `per_key` (each of Claude Code's projects)
/// — or that anamn cannot parse, so cannot check.
fn cli_foreign(h: &Harness, c: &CliEntry, config: &Path) -> Result<(), Failure> {
    let text = match std::fs::read_to_string(config) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => {
            return Err(refused(
                h,
                &format!("{} cannot be read as UTF-8 text ({e})", config.display()),
            ));
        }
    };
    let value: serde_json::Value = serde_json::from_str(&text).map_err(|e| {
        refused(
            h,
            &format!(
                "{} does not parse as JSON ({e}), so anamn cannot tell whether it holds a \
                 server of ours",
                config.display()
            ),
        )
    })?;
    let found = |why: String| refused(h, &format!("{}: {why}", config.display()));
    splice::json_member_foreign(&text, c.path, MARKER).map_err(found)?;
    if let Some((key, scopes)) = c
        .per_key
        .and_then(|key| Some((key, value.get(key)?.as_object()?)))
    {
        for (scope, held) in scopes {
            let servers = c.path.iter().try_fold(held, |v, k| v.get(*k));
            if let Some(serde_json::Value::Object(servers)) = servers {
                let label = format!("{key}.{scope}.{}", c.path.join("."));
                splice::foreign_member(servers, None, &label, MARKER).map_err(found)?;
            }
        }
    }
    Ok(())
}

/// A file the record holds that no step of `h` names any more: the harness
/// was wired by a descriptor that has since changed (#300 moved opencode to
/// `opencode.jsonc`), so its install is not this one's.
fn older_file(h: &Harness, done: &Installed) -> Result<Option<String>, Error> {
    let mut current: Vec<(FileKind, String)> = Vec::new();
    for e in h.entries() {
        current.push((FileKind::Config, config_path(h, e)?.display().to_string()));
    }
    for f in h.files() {
        current.push((FileKind::Companion, file_path(h, f)?.display().to_string()));
    }
    for c in h.clis() {
        current.push((FileKind::Cli, path_in(h, c.config)?.display().to_string()));
    }
    for _ in h.plugins() {
        current.push((FileKind::Plugin, marketplace_dir()?.display().to_string()));
    }
    Ok(done
        .files
        .iter()
        .find(|f| {
            !current
                .iter()
                .any(|(kind, path)| *kind == f.kind && *path == f.path)
        })
        .map(|f| f.path.clone()))
}

/// A config or CLI step the recipe now wires that the record holds no step
/// for (#336): hermes wired before A3 has `pre_llm_call` but neither
/// `post_llm_call` nor `on_session_finalize`. Steps are counted per file,
/// for the install's own `--mcp` choice.
fn outdated(h: &Harness, done: &Installed) -> Result<bool, Error> {
    lacks_entries(h, done, false)
}

/// [`outdated`], optionally leaving out the allow rule: an install from before
/// #425 works without it, so doctor calls it wired and suggests a refresh.
fn lacks_entries(h: &Harness, done: &Installed, skip_rules: bool) -> Result<bool, Error> {
    let mcp = done.has_mcp();
    let mut want: Vec<(FileKind, String)> = Vec::new();
    for e in h.entries_with(mcp).filter(|e| !(skip_rules && is_rule(e))) {
        want.push((FileKind::Config, config_path(h, e)?.display().to_string()));
    }
    for c in h.clis_with(mcp) {
        want.push((FileKind::Cli, path_in(h, c.config)?.display().to_string()));
    }
    Ok(want.iter().any(|(kind, path)| {
        let wanted = want.iter().filter(|(k, p)| k == kind && p == path).count();
        let held = done
            .files
            .iter()
            .filter(|f| f.kind == *kind && f.path == *path)
            .count();
        held < wanted
    }))
}

/// Another file beside `ours` whose name carries [`MARKER`] — a file, a
/// directory or a dangling link, since the harness may follow any of them.
fn other_anamn_file(ours: &Path) -> Result<Option<PathBuf>, Error> {
    let Some(dir) = ours.parent() else {
        return Ok(None);
    };
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let mut found: Vec<PathBuf> = Vec::new();
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if path != ours
            && entry
                .file_name()
                .to_string_lossy()
                .to_lowercase()
                .contains(MARKER)
        {
            found.push(path);
        }
    }
    found.sort();
    Ok(found.into_iter().next())
}

/// Whether this entry is the allow rule that lets a harness run anamn's
/// commands (#425).
fn is_rule(e: &ConfigEntry) -> bool {
    matches!(e.wiring, Wiring::Listed(path) if path.last() == Some(&"allow"))
}

/// The list and item a patch writes, for an entry kept as a list item.
fn listed_of(e: &ConfigEntry, item: &str) -> Option<Listed> {
    match e.wiring {
        Wiring::Listed(path) => Some((path, item.to_string())),
        _ => None,
    }
}

/// The splice for this entry's format.
fn splice(e: &ConfigEntry, text: &str, item: &str) -> Result<Insert, splice::Refuse> {
    match (e.format, e.wiring) {
        (Format::Json | Format::Jsonc, Wiring::Member(path)) => {
            splice::json_member_insert(text, path, item, MARKER)
        }
        (Format::Json | Format::Jsonc, Wiring::Nested { key, nested, .. }) => {
            splice::json_list_insert(text, key, nested, item, MARKER)
        }
        (Format::Json | Format::Jsonc, Wiring::Listed(path)) => {
            splice::json_value_list_insert(text, path, item)
        }
        (Format::Yaml, wiring) => match wiring.entry() {
            Some(entry) => splice::yaml_insert(text, entry, item, MARKER),
            None => Err("anamn cannot add a member to a YAML config yet".to_string()),
        },
        (Format::Toml, Wiring::Listed(path)) => {
            splice_toml::toml_value_list_insert(text, path, item)
        }
        // No recipe pairs these; the descriptor test pins that.
        (Format::Toml, _) => Err("anamn adds only an allow list to a TOML config".to_string()),
    }
}

/// Whether the list at `path` already holds `item`, in a TOML or JSON config.
fn list_holds(toml: bool, text: &str, path: &[&str], item: &str) -> bool {
    if toml {
        splice_toml::toml_list_holds(text, path, item)
    } else {
        splice::json_list_holds(text, path, item)
    }
}

/// The config at `path` as JSON: TOML for a `.toml` file, else JSON or JSONC.
/// The record keeps no format, and a file's name says it.
fn config_value(path: &str, text: &str) -> Option<serde_json::Value> {
    if path.ends_with(".toml") {
        toml::from_str(text).ok()
    } else {
        serde_json::from_str(&splice::strip_jsonc(text)).ok()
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
    /// The harness rewrote the file (#378): the text install inserted is
    /// gone, but the member is still ours by value.
    Rewritten,
}

/// Whether the bytes at `path` still hold the entry the record describes. A
/// config anamn created has no inserted text to look for, so its whole file is
/// compared instead.
fn recorded_state(text: &str, file: &InstalledFile) -> Recorded {
    // The owner's own entry (#425): judged by its value, never by bytes, which
    // are the owner's (and the host's) to change.
    if file.present {
        return if member_by_value(text, file) {
            Recorded::Ours
        } else {
            Recorded::Changed
        };
    }
    let state = if file.created {
        if sha256_hex(text.as_bytes()) == file.sha {
            Recorded::Ours
        } else {
            Recorded::Changed
        }
    } else {
        match occurrences(text, &file.added) {
            1 if sha256_hex(text.as_bytes()) == file.sha => Recorded::Ours,
            1 => Recorded::Edited,
            0 => Recorded::Changed,
            _ => Recorded::Duplicated,
        }
    };
    match state {
        Recorded::Edited | Recorded::Changed if member_by_value(text, file) => Recorded::Rewritten,
        // The owner added the same rule again beside ours (#425): one copy is
        // ours to take back, so this is not a duplicate entry.
        Recorded::Duplicated if holds_in_list(text, file) => Recorded::Rewritten,
        state => state,
    }
}

/// Whether the member `file` records is a list holding our value.
fn holds_in_list(text: &str, file: &InstalledFile) -> bool {
    let (Some(config), Ok(ours)) = (
        config_value(&file.path, text),
        serde_json::from_str::<serde_json::Value>(&file.value),
    ) else {
        return false;
    };
    file.member
        .iter()
        .try_fold(&config, |v, key| v.get(key))
        .and_then(serde_json::Value::as_array)
        .is_some_and(|items| items.contains(&ours))
}

/// Whether a config the harness rewrites still holds our member with the
/// value install gave it, whatever its bytes (#378).
fn member_by_value(text: &str, file: &InstalledFile) -> bool {
    if file.value.is_empty() {
        return false;
    }
    let (Some(config), Ok(ours)) = (
        config_value(&file.path, text),
        serde_json::from_str::<serde_json::Value>(&file.value),
    ) else {
        return false;
    };
    match file.member.iter().try_fold(&config, |v, key| v.get(key)) {
        // A list item (#401): ours once or more, by value. The owner may add
        // the same rule again (cursor does on "allow always", #425), and
        // either copy does the work.
        Some(serde_json::Value::Array(items)) => items.contains(&ours),
        Some(holder) => holder.get(MARKER) == Some(&ours),
        None => false,
    }
}

/// `text` without our member, found by value (#378), and without the object
/// that held it when install made that object and nothing else is in it now.
fn without_member(text: &str, file: &InstalledFile) -> Result<String, splice::Refuse> {
    let keys: Vec<&str> = file.member.iter().map(String::as_str).collect();
    let list = config_value(&file.path, text)
        .and_then(|v| keys.iter().try_fold(v, |v, key| v.get(*key).cloned()))
        .is_some_and(|v| v.is_array());
    if list {
        return without_item(text, file, &keys);
    }
    if file.path.ends_with(".toml") {
        return Err("anamn takes only a list item out of a TOML config".to_string());
    }
    let out = splice::json_member_remove(text, &keys, MARKER)?;
    let Some((holder, parents)) = keys.split_last() else {
        return Ok(out);
    };
    let made = file.created || file.added.contains(&format!("{}:", json_string(holder)));
    let empty = serde_json::from_str::<serde_json::Value>(&splice::strip_jsonc(&out))
        .ok()
        .and_then(|v| keys.iter().try_fold(v, |v, key| v.get(*key).cloned()))
        .is_some_and(|v| v.as_object().is_some_and(serde_json::Map::is_empty));
    if made && empty {
        return splice::json_member_remove(&out, parents, holder);
    }
    Ok(out)
}

/// `text` without our list item, found by value (#401), and without the
/// list that held it when install made that list and it is empty now.
fn without_item(text: &str, file: &InstalledFile, keys: &[&str]) -> Result<String, splice::Refuse> {
    let ours = serde_json::from_str::<serde_json::Value>(&file.value)
        .map_err(|e| format!("the record's entry is not JSON ({e})"))?;
    // Exactly one copy goes: for a record that spliced the rule, the owner's
    // later copy of it stays theirs (#425).
    let toml = file.path.ends_with(".toml");
    let out = if toml {
        splice_toml::toml_list_remove(text, keys, &ours)?
    } else {
        splice::json_list_remove(text, keys, &ours)?
    };
    let Some((holder, parents)) = keys.split_last() else {
        return Ok(out);
    };
    // A list install made, now empty, goes with its key, as in JSON; the
    // table around it stays.
    let made = file.created
        || file.added.contains(&if toml {
            format!("{holder} = ")
        } else {
            format!("{}:", json_string(holder))
        });
    let empty = config_value(&file.path, &out)
        .and_then(|v| keys.iter().try_fold(v, |v, key| v.get(*key).cloned()))
        .is_some_and(|v| v.as_array().is_some_and(Vec::is_empty));
    if made && empty {
        return if toml {
            splice_toml::toml_key_remove(&out, keys)
        } else {
            splice::json_member_remove(&out, parents, holder)
        };
    }
    Ok(out)
}

/// How a config stands against every step that wrote it, in step order: the
/// last one decides, and each earlier one only has to still be there once (a
/// created file's step has no text of its own). `None` when no step did.
fn steps_state(text: &str, steps: &[&InstalledFile]) -> Option<Recorded> {
    let (last, earlier) = steps.split_last()?;
    // A step kept by value (#378, #401) is intact once its value is there.
    let intact = earlier
        .iter()
        .all(|f| f.created || occurrences(text, &f.added) == 1 || member_by_value(text, f));
    Some(match recorded_state(text, last) {
        Recorded::Ours | Recorded::Edited | Recorded::Rewritten if !intact => Recorded::Changed,
        state => state,
    })
}

/// Why an installed harness is no longer exactly what the record says.
fn drift(done: &Installed) -> Result<Option<String>, Failure> {
    for file in &done.files {
        let path = Path::new(&file.path);
        // Claude Code keeps what it loaded in its own state; the record
        // holds the command that unloads it.
        if file.kind == FileKind::Plugin {
            continue;
        }
        if file.kind == FileKind::Cli {
            match cli_member_is(file) {
                Ok(Some(true)) => continue,
                Ok(_) => {
                    return Ok(Some(format!(
                        "our server in {} changed since install; unwire or restore it first",
                        path.display()
                    )));
                }
                Err(why) => return Ok(Some(why)),
            }
        }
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
            FileKind::Cli | FileKind::Plugin => {}
            FileKind::Config => {
                let text = String::from_utf8_lossy(&text);
                let steps: Vec<&InstalledFile> = done
                    .files
                    .iter()
                    .filter(|f| f.kind == FileKind::Config && f.path == file.path)
                    .collect();
                if !matches!(
                    steps_state(&text, &steps),
                    Some(Recorded::Ours | Recorded::Edited | Recorded::Rewritten)
                ) {
                    if let Some(rule) = steps.iter().find(|f| f.present) {
                        return Ok(Some(format!(
                            "{} no longer holds {}, which was already there at install; \
                             add it back, or run --uninstall and then --install",
                            path.display(),
                            rule.value
                        )));
                    }
                    return Ok(Some(format!(
                        "our entry in {} changed since install; unwire or restore it first \
                         (put the entry back, or run --uninstall and then --install)",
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

/// Whether a JSON config still holds a member named [`MARKER`] one level
/// down, or in an object along `path` — an MCP server entry of ours that was
/// edited rather than removed.
fn names_our_server(text: &str, path: &[&str]) -> bool {
    let Ok(mut value) = serde_json::from_str::<serde_json::Value>(&splice::strip_jsonc(text))
    else {
        return false;
    };
    // One level down anywhere, too: a server moved under a sibling key may
    // still be loaded.
    if let Some(root) = value.as_object()
        && root
            .values()
            .filter_map(|v| v.as_object())
            .any(|members| members.contains_key(MARKER))
    {
        return true;
    }
    for key in path {
        match value.get_mut(*key).map(serde_json::Value::take) {
            Some(serde_json::Value::Object(members)) if members.contains_key(MARKER) => {
                return true;
            }
            Some(next @ serde_json::Value::Object(_)) => value = next,
            _ => return false,
        }
    }
    false
}

/// Whether a JSON config holds a member named [`MARKER`] in any object up to
/// three levels down — where an older descriptor's server may sit when no
/// step says along which path.
fn holds_our_member(text: &str) -> bool {
    fn within(value: &serde_json::Value, depth: usize) -> bool {
        match value.as_object() {
            Some(members) if depth > 0 => {
                members.contains_key(MARKER) || members.values().any(|v| within(v, depth - 1))
            }
            _ => false,
        }
    }
    serde_json::from_str::<serde_json::Value>(&splice::strip_jsonc(text)).is_ok_and(|value| {
        value
            .as_object()
            .is_some_and(|root| root.values().any(|v| within(v, 3)))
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
pub fn install(h: &'static Harness, mcp: bool, dry_run: bool, json: bool) -> Result<(), Failure> {
    let mcp = mcp || h.server_only();
    let plan = match plan_install(h, mcp)? {
        Decision::Wired => {
            let shown = |rel: &str| -> Result<String, Failure> {
                Ok(path_in(h, rel).map_err(Failure::new)?.display().to_string())
            };
            let configs = h
                .entries()
                .map(|e| {
                    Ok(config_path(h, e)
                        .map_err(Failure::new)?
                        .display()
                        .to_string())
                })
                .chain(h.clis().map(|c| shown(c.config)))
                .collect::<Result<Vec<_>, _>>()?;
            let companions = h
                .files()
                .map(|f| Ok(file_path(h, f).map_err(Failure::new)?.display().to_string()))
                .collect::<Result<Vec<_>, Failure>>()?;
            // An install from before consent was recorded (#374) is wired
            // but skipped by a gateway: this is the run that fixes it.
            let consent = if dry_run {
                None
            } else {
                Some(consent::grant(h))
            };
            let report = serde_json::json!({
                "harness": h.name,
                "installed": false,
                "dry_run": dry_run,
                "reason": "already wired",
                "config": configs.first(),
                "companion": companions.first(),
                "files": configs.iter().chain(&companions).collect::<Vec<_>>(),
                "consent": consent.as_ref().map_or_else(|| consent::would(h), |c| consent::shown(h, c)),
            });
            say(json, &report, |r| {
                let mut out = format!("{}: already wired", r["harness"].as_str().unwrap_or("?"));
                if let Some(line) = consent.as_ref().and_then(consent::granted_line) {
                    out.push_str(&format!("\n{line}"));
                }
                out
            });
            return Ok(());
        }
        Decision::Apply(plan) => plan,
    };

    if dry_run {
        let configs: Vec<serde_json::Value> = plan
            .configs
            .iter()
            .map(|p| {
                serde_json::json!({
                    "path": p.path().display().to_string(),
                    "action": p.action(),
                    "added": p.added(),
                })
            })
            .chain(plan.clis.iter().map(|c| {
                serde_json::json!({
                    "path": c.config.display().to_string(),
                    "action": "run",
                    "added": format!("{}: {}", json_string(MARKER), c.value),
                    "run": c.shown(&c.add),
                })
            }))
            .collect();
        let companions: Vec<serde_json::Value> = plan
            .companions
            .iter()
            .map(|c| {
                serde_json::json!({
                    "path": c.path.display().to_string(),
                    "action": if c.rewrite { "update" } else if c.write { "write" } else { "present" },
                    "bytes": c.bytes.len(),
                })
            })
            .collect();
        let report = serde_json::json!({
            "harness": h.name,
            "installed": false,
            "dry_run": true,
            "config": configs.first(),
            "companion": companions.first(),
            "files": file_rows(&configs, &companions),
            "plugin_commands": plan.plugins.iter().map(|p| p.shown(&p.add)).collect::<Vec<_>>(),
            "run_by_hand": plan.by_hand,
            "foreign_hooks": plan.foreign.iter().map(ForeignHook::shown).collect::<Vec<_>>(),
            "consent": consent::would(h),
            "note": h.note,
        });
        say(json, &report, |_r| {
            let mut out = format!("{}: dry run, wrote nothing", h.name);
            let consent = consent::would(h);
            if consent["state"].as_str().is_some_and(|s| s != "consented")
                && let Some(path) = consent["allowlist"].as_str()
            {
                out.push_str(&format!("\nwould record hook consent in {path}"));
            }
            for p in &plan.configs {
                match p {
                    Patch::Create { path, .. } => {
                        out.push_str(&format!("\nwould create {}", path.display()))
                    }
                    Patch::Insert { path, insert, .. } => out.push_str(&format!(
                        "\nwould add to {}:\n{}",
                        path.display(),
                        indent(&insert.text)
                    )),
                    Patch::Present { path, .. } => out.push_str(&format!(
                        "\n{} already holds our entry; it would be left as it is",
                        path.display()
                    )),
                }
            }
            for c in &plan.clis {
                out.push_str(&format!(
                    "\nwould run {}\nwhich adds to {}:\n{}",
                    c.shown(&c.add),
                    c.config.display(),
                    indent(&format!("{}: {}", json_string(MARKER), c.value))
                ));
            }
            for c in plan.companions.iter().filter(|c| c.write) {
                out.push_str(&format!(
                    "\nwould {} {} ({} bytes)",
                    if c.rewrite { "update" } else { "write" },
                    c.path.display(),
                    c.bytes.len()
                ));
            }
            for p in &plan.plugins {
                out.push_str(&format!("\nwould run {}", p.shown(&p.add)));
            }
            plugin_lines(&mut out, &plan);
            out.push_str(&format!("\n{}", h.note));
            out
        });
        return Ok(());
    }

    apply(&plan).map_err(Failure::new)?;
    // Past this point a CLI step's server is in place: a record that cannot
    // be written takes it back, since no uninstall could.
    let unrun = |e: Error| {
        for p in plan.plugins.iter().rev() {
            let _ = run(&p.found, &p.remove);
        }
        for c in plan.clis.iter().rev() {
            let _ = run(&c.found, &c.remove);
        }
        Failure::new(e)
    };
    let mut record = Record::load().map_err(unrun)?;
    let record_existed = record_path().map_err(unrun)?.exists();
    record.schema = RECORD_SCHEMA;
    if !record_existed {
        record.created = true;
    }
    let binary = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "anamn".to_string());
    let mut files = Vec::new();
    // One patch per entry, in step order (`plan_configs`).
    for (patch, e) in plan.configs.iter().zip(h.entries_with(plan.mcp)) {
        // A config the harness rewrites keeps the member by value too (#378),
        // and so does a list item in a config another tool rewrites (#401).
        let (member, value) = match e {
            ConfigEntry {
                host_rewrites: true,
                wiring: Wiring::Member(keys),
                ..
            } => (
                keys.iter().map(|k| k.to_string()).collect(),
                entry_value(h, e).map_err(unrun)?,
            ),
            ConfigEntry {
                host_rewrites: true,
                wiring: Wiring::Nested { key, nested, .. },
                ..
            } => {
                let value = entry_value(h, e).map_err(unrun)?;
                let item = item_text(e, &value)
                    .ok_or_else(|| unrun(Error::Invalid("a list item's shape".to_string())))?;
                (vec![key.to_string(), nested.to_string()], item)
            }
            ConfigEntry {
                host_rewrites: true,
                wiring: Wiring::Listed(keys),
                ..
            } => (
                keys.iter().map(|k| k.to_string()).collect(),
                entry_value(h, e).map_err(unrun)?,
            ),
            _ => (Vec::new(), String::new()),
        };
        // An entry the owner already had is kept by value whoever rewrites the
        // file, since there is no text of ours to find.
        let (member, value) = match (patch, e.wiring) {
            (Patch::Present { .. }, Wiring::Listed(keys)) if member.is_empty() => (
                keys.iter().map(|k| k.to_string()).collect(),
                entry_value(h, e).map_err(unrun)?,
            ),
            _ => (member, value),
        };
        files.push(match patch {
            Patch::Create { path, bytes, .. } => InstalledFile {
                path: path.display().to_string(),
                kind: FileKind::Config,
                created: true,
                before_sha: String::new(),
                added: String::new(),
                sha: sha256_hex(bytes.as_bytes()),
                member,
                value,
                remove: Vec::new(),
                present: false,
            },
            Patch::Present { path, text } => InstalledFile {
                path: path.display().to_string(),
                kind: FileKind::Config,
                created: false,
                before_sha: sha256_hex(text.as_bytes()),
                added: String::new(),
                sha: sha256_hex(text.as_bytes()),
                member,
                value,
                remove: Vec::new(),
                present: true,
            },
            Patch::Insert {
                path,
                before,
                insert,
                ..
            } => InstalledFile {
                path: path.display().to_string(),
                kind: FileKind::Config,
                created: false,
                before_sha: sha256_hex(before.as_bytes()),
                added: insert.text.clone(),
                sha: sha256_hex(insert.apply(before).as_bytes()),
                member,
                value,
                remove: Vec::new(),
                present: false,
            },
        });
    }
    for companion in plan.companions.iter().filter(|c| c.rewrite) {
        let path = companion.path.display().to_string();
        if let Some(row) = record.harnesses.get_mut(h.name).and_then(|d| {
            d.files
                .iter_mut()
                .find(|f| f.kind == FileKind::Companion && f.path == path)
        }) {
            row.sha = sha256_hex(companion.bytes.as_bytes());
        }
    }
    for companion in plan.companions.iter().filter(|c| !c.rewrite) {
        files.push(InstalledFile {
            path: companion.path.display().to_string(),
            kind: FileKind::Companion,
            created: !companion.already_ours,
            before_sha: String::new(),
            added: String::new(),
            sha: sha256_hex(companion.bytes.as_bytes()),
            member: Vec::new(),
            value: String::new(),
            remove: Vec::new(),
            present: false,
        });
    }
    for c in &plan.clis {
        files.push(InstalledFile {
            path: c.config.display().to_string(),
            kind: FileKind::Cli,
            created: false,
            before_sha: String::new(),
            added: c.value.clone(),
            sha: String::new(),
            member: c.path.iter().map(|k| k.to_string()).collect(),
            value: String::new(),
            remove: std::iter::once(c.program.to_string())
                .chain(c.remove.iter().cloned())
                .collect(),
            present: false,
        });
    }
    for p in &plan.plugins {
        files.push(InstalledFile {
            path: p.dir.display().to_string(),
            kind: FileKind::Plugin,
            created: false,
            before_sha: String::new(),
            added: p.shown(&p.add),
            sha: String::new(),
            member: Vec::new(),
            value: String::new(),
            remove: std::iter::once(p.program.to_string())
                .chain(p.remove.iter().cloned())
                .collect(),
            present: false,
        });
    }
    let dirs: Vec<String> = plan.dirs.iter().map(|d| d.display().to_string()).collect();
    match record.harnesses.get_mut(h.name) {
        // A newer recipe's files join what the record already holds; the
        // dirs stay deepest first so uninstall empties children first.
        Some(done) if plan.extends => {
            done.files.extend(files);
            for dir in dirs {
                if !done.dirs.contains(&dir) {
                    done.dirs.push(dir);
                }
            }
            done.dirs
                .sort_by_key(|d| std::cmp::Reverse(Path::new(d).components().count()));
            done.mcp = Some(done.has_mcp());
        }
        _ => {
            record.harnesses.insert(
                h.name.to_string(),
                Installed {
                    installed_at: anamn_core::store::now_secs(),
                    binary,
                    files,
                    dirs,
                    mcp: Some(plan.mcp),
                },
            );
        }
    }
    record.save().map_err(unrun)?;
    let consent = consent::grant(h);

    let configs: Vec<serde_json::Value> = plan
        .configs
        .iter()
        .map(|p| {
            serde_json::json!({
                "path": p.path().display().to_string(),
                "action": p.action(),
                "added_bytes": p.added().len(),
            })
        })
        .chain(plan.clis.iter().map(|c| {
            serde_json::json!({
                "path": c.config.display().to_string(),
                "action": "run",
                "run": c.shown(&c.add),
            })
        }))
        .collect();
    let companions: Vec<serde_json::Value> = plan
        .companions
        .iter()
        .map(|c| {
            serde_json::json!({
                "path": c.path.display().to_string(),
                "action": if c.rewrite { "update" } else if c.write { "create" } else { "present" },
            })
        })
        .collect();
    let report = serde_json::json!({
        "harness": h.name,
        "installed": true,
        "updated": plan.companions.iter().filter(|c| c.rewrite).map(|c| c.path.display().to_string()).collect::<Vec<_>>(),
        "dry_run": false,
        "binary": std::env::current_exe().ok().map(|p| p.display().to_string()),
        "config": configs.first(),
        "companion": companions.first(),
        "files": file_rows(&configs, &companions),
        "plugin_commands": plan.plugins.iter().map(|p| p.shown(&p.add)).collect::<Vec<_>>(),
        "run_by_hand": plan.by_hand,
        "foreign_hooks": plan.foreign.iter().map(ForeignHook::shown).collect::<Vec<_>>(),
        "consent": consent::shown(h, &consent),
        "note": h.note,
    });
    say(json, &report, |_r| {
        let only_updates = plan.extends
            && plan.plugins.is_empty()
            && !plan.companions.is_empty()
            && plan.companions.iter().all(|c| c.rewrite);
        let mut out = format!(
            "{} {}",
            if only_updates { "updated" } else { "wired" },
            h.name
        );
        for (i, p) in plan.configs.iter().enumerate() {
            let what = match p {
                Patch::Create { path, .. } => format!("created {}", path.display()),
                Patch::Insert { path, insert, .. } => {
                    format!("added {} bytes to {}", insert.text.len(), path.display())
                }
                Patch::Present { path, .. } => {
                    format!(
                        "{} already holds our entry (the owner's own, left as it is)",
                        path.display()
                    )
                }
            };
            out.push_str(if i == 0 { ": " } else { "\n" });
            out.push_str(&what);
        }
        for (i, c) in plan.clis.iter().enumerate() {
            out.push_str(if i == 0 && plan.configs.is_empty() {
                ": "
            } else {
                "\n"
            });
            out.push_str(&format!(
                "ran {} (the server is in {})",
                c.shown(&c.add),
                c.config.display()
            ));
        }
        for c in plan.companions.iter().filter(|c| c.write) {
            out.push_str(&format!(
                "\n{} {}",
                if c.rewrite { "updated" } else { "wrote" },
                c.path.display()
            ));
        }
        for p in &plan.plugins {
            out.push_str(&format!("\nran {}", p.shown(&p.add)));
        }
        if let Some(line) = consent::granted_line(&consent) {
            out.push_str(&format!("\n{line}"));
        }
        plugin_lines(&mut out, &plan);
        out.push_str(&format!("\n{}", h.note));
        out
    });
    Ok(())
}

/// What the plugin step could not do, and what it left to the owner.
fn plugin_lines(out: &mut String, plan: &Plan) {
    if !plan.by_hand.is_empty() {
        out.push_str(
            "\n`claude` is not on PATH, so the plugin is written but not loaded. Run, \
             where it is:",
        );
        for cmd in &plan.by_hand {
            out.push_str(&format!("\n  {cmd}"));
        }
        out.push_str("\nthen run --install claude again to record it.");
    }
    if !plan.foreign.is_empty() {
        out.push_str(
            "\nyour settings.json already runs anamn from hooks, so the plugin leaves those \
             events out (anamn never edits your settings.json):",
        );
        for f in &plan.foreign {
            out.push_str(&format!("\n  {}", f.shown()));
        }
    }
}

/// The report's `files`: every step's row, tagged with its kind.
fn file_rows(
    configs: &[serde_json::Value],
    companions: &[serde_json::Value],
) -> Vec<serde_json::Value> {
    let tagged = |rows: &[serde_json::Value], kind: &str| -> Vec<serde_json::Value> {
        rows.iter()
            .map(|row| {
                let mut row = row.clone();
                row["kind"] = serde_json::Value::from(kind);
                row
            })
            .collect()
    };
    let mut rows = tagged(configs, "config");
    rows.extend(tagged(companions, "companion"));
    rows
}

impl Patch {
    fn path(&self) -> &Path {
        match self {
            Patch::Create { path, .. }
            | Patch::Insert { path, .. }
            | Patch::Present { path, .. } => path,
        }
    }

    fn action(&self) -> &'static str {
        match self {
            Patch::Create { .. } => "create",
            Patch::Insert { .. } => "insert",
            Patch::Present { .. } => "present",
        }
    }

    /// The config's text once this patch is written.
    fn after(&self) -> String {
        match self {
            Patch::Create { bytes, .. } => bytes.clone(),
            Patch::Insert { before, insert, .. } => insert.apply(before),
            Patch::Present { text, .. } => text.clone(),
        }
    }

    /// The bytes install adds: the whole file it creates, or the spliced text.
    fn added(&self) -> &str {
        match self {
            Patch::Create { bytes, .. } => bytes,
            Patch::Insert { insert, .. } => &insert.text,
            Patch::Present { .. } => "",
        }
    }
}

fn indent(text: &str) -> String {
    text.lines()
        .map(|l| format!("  | {l}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Write the plan: files first (a config entry naming a file that is not
/// there is the worse half-state), then the configs. A write that fails
/// takes back the files and configs written before it; the directories made
/// for them stay, and the failing write itself may have left its file
/// partly written.
fn apply(plan: &Plan) -> Result<(), Error> {
    for dir in &plan.dirs {
        std::fs::create_dir_all(dir)?;
    }
    let mut written: Vec<&Path> = Vec::new();
    for companion in plan.companions.iter().filter(|c| c.write && !c.rewrite) {
        let wrote = std::fs::write(&companion.path, &companion.bytes).map_err(Error::from);
        let wrote = wrote.and_then(|()| {
            if companion.executable {
                make_executable(&companion.path)
            } else {
                Ok(())
            }
        });
        if let Err(e) = wrote {
            let _ = std::fs::remove_file(&companion.path);
            take_back(&written, &[]);
            return Err(e);
        }
        written.push(&companion.path);
    }
    let mut patched: Vec<&Patch> = Vec::new();
    for patch in &plan.configs {
        let wrote = match patch {
            // The owner's rule is already there: nothing to write.
            Patch::Present { .. } => continue,
            Patch::Create { path, bytes, .. } => path
                .parent()
                .map_or(Ok(()), std::fs::create_dir_all)
                .and_then(|()| std::fs::write(path, bytes))
                .map_err(Error::from),
            Patch::Insert {
                path,
                before,
                insert,
                ..
            } => std::fs::write(path, insert.apply(before)).map_err(|_| {
                Error::Invalid(format!(
                    "wiring: could not write {}; nothing was changed",
                    path.display()
                ))
            }),
        };
        if let Err(e) = wrote {
            // Do not leave a file that nothing points at, nor half a wiring.
            take_back(&written, &patched);
            return Err(e);
        }
        patched.push(patch);
    }
    for (i, c) in plan.clis.iter().enumerate() {
        if let Err(e) = run(&c.found, &c.add) {
            for done in plan.clis[..i].iter().rev() {
                let _ = run(&done.found, &done.remove);
            }
            take_back(&written, &patched);
            return Err(e);
        }
    }
    for (i, p) in plan.plugins.iter().enumerate() {
        if let Err(e) = run(&p.found, &p.add) {
            for done in plan.plugins[..i].iter().rev() {
                let _ = run(&done.found, &done.remove);
            }
            for done in plan.clis.iter().rev() {
                let _ = run(&done.found, &done.remove);
            }
            take_back(&written, &patched);
            return Err(e);
        }
    }
    // Rendered anew last, so nothing after it can fail and leave the old
    // hooks promised to a plugin that was not registered.
    for c in plan.companions.iter().filter(|c| c.rewrite) {
        std::fs::write(&c.path, &c.bytes)?;
    }
    Ok(())
}

/// Undo a partial [`apply`]: restore each config it patched and remove each
/// file it wrote. Best effort — it runs only on the way out of a failure.
fn take_back(written: &[&Path], patched: &[&Patch]) {
    for patch in patched.iter().rev() {
        let _ = match patch {
            Patch::Create {
                path,
                bytes,
                listed,
            } => match std::fs::read_to_string(path) {
                // Exactly what install wrote: nobody else has used the file.
                Ok(now) if now == *bytes => std::fs::remove_file(path),
                // Someone has written to it since (`claude plugin install`
                // keeps its state in the same file, #425): only our item goes.
                Ok(now) => take_back_item(path, &now, listed),
                Err(_) => Ok(()),
            },
            Patch::Insert {
                path,
                before,
                insert,
                listed,
            } => match std::fs::read_to_string(path) {
                Ok(now) if now != insert.apply(before) && listed.is_some() => {
                    take_back_item(path, &now, listed)
                }
                _ => std::fs::write(path, before),
            },
            Patch::Present { .. } => Ok(()),
        };
    }
    for path in written {
        let _ = std::fs::remove_file(path);
    }
}

/// Take our one item out of the list in `now` by value and leave the rest of
/// what is in the file. A file that no longer holds it is left as it is.
fn take_back_item(path: &Path, now: &str, listed: &Option<Listed>) -> std::io::Result<()> {
    let Some((keys, item)) = listed else {
        return Ok(());
    };
    let Ok(ours) = serde_json::from_str::<serde_json::Value>(item) else {
        return Ok(());
    };
    let out = if path.extension().is_some_and(|e| e == "toml") {
        splice_toml::toml_list_remove(now, keys, &ours)
    } else {
        splice::json_list_remove(now, keys, &ours)
    };
    match out {
        Ok(out) => std::fs::write(path, out),
        Err(_) => Ok(()),
    }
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
    /// Ask the harness's CLI (`found` on `PATH`) to remove our server from
    /// `config`.
    Run {
        config: PathBuf,
        found: PathBuf,
        argv: Vec<String>,
    },
    /// Ask the harness's CLI to unload our plugin. The owner may have done
    /// so already, so a failure is reported, not fatal.
    Plugin {
        shown: String,
        found: PathBuf,
        argv: Vec<String>,
    },
    /// The config with every entry of ours taken out.
    Rewrite {
        path: PathBuf,
        after: String,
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
        say(json, &report, |r| {
            format!(
                "{}: not wired, nothing to remove",
                r["harness"].as_str().unwrap_or("?")
            )
        });
        return Ok(());
    };

    let mut undos = Vec::new();
    let mut left = Vec::new();
    // A config can hold several of our entries, one per step that names it,
    // recorded in step order: take them back last first, each from the text
    // the one after it left, and write the file once.
    // Each record is paired with the step for the same config, in order: a
    // record from an older recipe whose config no step names any more (pi's
    // settings.json) pairs with none, rather than with whichever step now
    // sits at its index.
    let records: Vec<&InstalledFile> = done
        .files
        .iter()
        .filter(|f| f.kind == FileKind::Config)
        .collect();
    let configs: Vec<(Option<&ConfigEntry>, &InstalledFile)> = records
        .iter()
        .enumerate()
        .map(|(i, f)| {
            let nth = records[..i].iter().filter(|r| r.path == f.path).count();
            let entry = h
                .entries_with(done.has_mcp())
                .filter(|e| config_path(h, e).is_ok_and(|p| p.display().to_string() == f.path))
                .nth(nth);
            (entry, *f)
        })
        .collect();
    let mut paths: Vec<&str> = Vec::new();
    for (_, file) in &configs {
        if !paths.contains(&file.path.as_str()) {
            paths.push(&file.path);
        }
    }
    for config in paths {
        let path = PathBuf::from(config);
        let mut text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(Failure::new(e.into())),
        };
        let mut rewritten = false;
        let mut remove = false;
        // Every entry of ours the owner has to take out by hand, so a config
        // holding two of them (Hermes' hook and server) names both at once
        // rather than one per run.
        let mut by_hand: Vec<String> = Vec::new();
        let steps = configs.iter().filter(|(_, f)| f.path == config).rev();
        for (entry, file) in steps {
            // The rule was the owner's before install: it stays, whatever the
            // file holds now.
            if file.present {
                let kept = format!(
                    "{} (the entry was already there when we installed)",
                    path.display()
                );
                if !left.contains(&kept) {
                    left.push(kept);
                }
                continue;
            }
            match recorded_state(&text, file) {
                // A config anamn created goes as a whole once the steps after
                // it are taken back and it is exactly what install left.
                Recorded::Ours if file.created => remove = true,
                // The record, not a text match, decides: only the bytes
                // install left are rewritten.
                Recorded::Ours => {
                    // Exact: the text install inserted, and nothing else.
                    text = text.replacen(&file.added, "", 1);
                    rewritten = true;
                }
                // The harness rewrote the file: only our member goes, found by
                // its value (#378).
                Recorded::Rewritten => match without_member(&text, file) {
                    Ok(out) => {
                        text = out;
                        rewritten = true;
                    }
                    Err(why) => by_hand.push(format!(
                        "{} was rewritten since install and anamn cannot take its entry \
                         out ({why}). Remove anamn's entry by hand, then run \
                         --uninstall again",
                        path.display()
                    )),
                },
                Recorded::Edited => {
                    by_hand.push(format!(
                        "{} changed since install; anamn will not rewrite a file it did \
                         not leave. Remove `{}` from it by hand, then run --uninstall again",
                        path.display(),
                        file.added.trim()
                    ));
                }
                Recorded::Changed => {
                    let server = match entry.map(|e| (e.format, e.wiring)) {
                        Some((format, Wiring::Member(members))) => Some(Some((format, members))),
                        // An older descriptor's server, which no step names
                        // now: its record still says it added a member.
                        None if file.added.contains(&format!("{}:", json_string(MARKER))) => {
                            Some(None)
                        }
                        _ => None,
                    };
                    if let Some(members) = server {
                        let held = match members {
                            Some((Format::Yaml, [key])) => {
                                match splice::yaml_member_named(&text, key, MARKER) {
                                    Ok(held) => held,
                                    Err(why) => {
                                        by_hand.push(format!(
                                            "{} changed since install and anamn cannot read it \
                                             ({why}), so it cannot tell whether a server named \
                                             {MARKER:?} is still there. Remove it by hand if so, \
                                             fix the file, then run --uninstall again",
                                            path.display()
                                        ));
                                        continue;
                                    }
                                }
                            }
                            Some((_, members)) => names_our_server(&text, members),
                            None => holds_our_member(&text),
                        };
                        if held {
                            // Our MCP server entry was edited, not removed:
                            // the harness still loads it.
                            by_hand.push(format!(
                                "{} changed since install and still holds a server named \
                                 {MARKER:?}; anamn will not rewrite it. Remove that entry \
                                 by hand, then run --uninstall again",
                                path.display()
                            ));
                            continue;
                        }
                    } else if let Some((name, line)) = companion_line(&text, done) {
                        // Our text is gone but the config still names our
                        // file: an edited entry the harness still loads, so
                        // removing that file would break it.
                        by_hand.push(format!(
                            "{} changed since install and still names anamn's file; anamn \
                             will not rewrite it. Remove the reference to `{name}` (in \
                             `{line}`) by hand, then run --uninstall again",
                            path.display()
                        ));
                        continue;
                    }
                    // Nothing of this step is in the file any more (removed or
                    // renamed by hand, or a file anamn created that is now
                    // someone else's), so there is nothing to take back, and
                    // the file is not touched for it.
                    let gone = format!("{} (our entry was already removed)", path.display());
                    if !left.contains(&gone) {
                        left.push(gone);
                    }
                }
                Recorded::Duplicated => {
                    return Err(refused(
                        h,
                        &format!(
                            "our entry appears {} times in {}; remove the extras by hand",
                            occurrences(&text, &file.added),
                            path.display()
                        ),
                    ));
                }
            }
        }
        if !by_hand.is_empty() {
            return Err(refused(h, &by_hand.join("; ")));
        }
        if remove {
            // The whole file goes, so no step of it is "left".
            left.retain(|l| !l.starts_with(&format!("{} (", path.display())));
            undos.push(Undo::RemoveFile(path));
        } else if rewritten {
            undos.push(Undo::Rewrite { path, after: text });
        }
    }
    for file in done.files.iter().filter(|f| f.kind == FileKind::Cli) {
        let path = PathBuf::from(&file.path);
        // The CLI writes wherever the environment points it now, so it may
        // only remove the server while that is still the recorded config.
        let mut current = Vec::new();
        for c in h.clis() {
            current.push(path_in(h, c.config).map_err(Failure::new)?);
        }
        if !current.contains(&path) {
            return Err(refused(
                h,
                &format!(
                    "the server was added to {}, but {} now writes {}; set {} (or HOME) back \
                     the way it was at install, then run --uninstall again",
                    path.display(),
                    h.name,
                    current
                        .iter()
                        .map(|p| p.display().to_string())
                        .collect::<Vec<_>>()
                        .join(", "),
                    h.root_env.unwrap_or("HOME")
                ),
            ));
        }
        match cli_member_is(file) {
            Ok(Some(true)) => {
                let Some((program, argv)) = file.remove.split_first() else {
                    return Err(refused(
                        h,
                        "the record names no command to remove the server",
                    ));
                };
                let found = on_path(program).ok_or_else(|| {
                    refused(
                        h,
                        &format!("`{program}` is not on PATH, so anamn cannot remove its server"),
                    )
                })?;
                undos.push(Undo::Run {
                    config: path,
                    found,
                    argv: argv.to_vec(),
                });
            }
            Ok(None) => left.push(format!(
                "{} (our server was already removed)",
                path.display()
            )),
            Ok(Some(false)) => {
                return Err(refused(
                    h,
                    &format!(
                        "{} holds a server named {MARKER:?} that is not the one anamn added \
                         (it changed since install); anamn will not remove it. Remove it with \
                         `{}` by hand, then run --uninstall again",
                        path.display(),
                        file.remove.join(" ")
                    ),
                ));
            }
            Err(why) => return Err(refused(h, &why)),
        }
    }
    let plugin_rows: Vec<&InstalledFile> = done
        .files
        .iter()
        .filter(|f| f.kind == FileKind::Plugin)
        .collect();
    // Last loaded, first unloaded.
    for file in plugin_rows.iter().rev() {
        let Some((program, argv)) = file.remove.split_first() else {
            continue;
        };
        let shown = shown_command(program, argv);
        match on_path(program) {
            Some(found) => undos.push(Undo::Plugin {
                shown,
                found,
                argv: argv.to_vec(),
            }),
            None => left.push(format!(
                "the plugin is still loaded (`{program}` is not on PATH); run `{shown}` by hand"
            )),
        }
    }
    // Only an install that wrote the marketplace could have loaded it; a 0.8.0
    // `claude` record holds none of it.
    let has_marketplace = marketplace_dir().is_ok_and(|dir| {
        done.files
            .iter()
            .any(|f| f.kind == FileKind::Companion && Path::new(&f.path).starts_with(&dir))
    });
    if plugin_rows.is_empty() && has_marketplace && h.plugins().next().is_some() {
        let mut cmds = Vec::new();
        for p in h.plugins() {
            let remove: Vec<String> = p.remove.iter().map(|a| a.to_string()).collect();
            cmds.push(shown_command(p.program, &remove));
        }
        cmds.reverse();
        left.push(format!(
            "anamn did not load the plugin (`claude` was not on PATH at install); if you did, \
             run {} first",
            cmds.iter()
                .map(|c| format!("`{c}`"))
                .collect::<Vec<_>>()
                .join(" then ")
        ));
    }
    for file in done.files.iter().filter(|f| f.kind == FileKind::Companion) {
        let path = PathBuf::from(&file.path);
        let text = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(Failure::new(e.into())),
        };
        if !file.created {
            // It was there before we installed: it is not ours to remove.
            left.push(format!(
                "{} (it was already there when we installed)",
                path.display()
            ));
        } else if sha256_hex(&text) != file.sha {
            return Err(refused(
                h,
                &format!(
                    "{} changed since install; anamn will not delete a file it cannot \
                     recognise",
                    path.display()
                ),
            ));
        } else {
            undos.push(Undo::RemoveFile(path));
        }
    }

    let removed: Vec<String> = undos
        .iter()
        .filter_map(|u| match u {
            Undo::RemoveFile(p) => Some(p.display().to_string()),
            Undo::Rewrite { path, .. } | Undo::Run { config: path, .. } => {
                Some(path.display().to_string())
            }
            Undo::Plugin { .. } => None,
        })
        .collect();
    let to_run: Vec<String> = undos
        .iter()
        .filter_map(|u| match u {
            Undo::Plugin { shown, .. } => Some(shown.clone()),
            _ => None,
        })
        .collect();
    if dry_run {
        let report = serde_json::json!({
            "harness": h.name,
            "uninstalled": false,
            "dry_run": true,
            "would_remove": removed,
            "would_run": to_run,
            "left": left,
            "consent": consent::would(h),
        });
        say(json, &report, |_r| {
            let mut out = format!("{}: dry run, wrote nothing", h.name);
            for c in &to_run {
                out.push_str(&format!("\nwould run {c}"));
            }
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
            Undo::Rewrite { path, after } => {
                std::fs::write(path, after).map_err(|e| Failure::new(e.into()))?
            }
            Undo::Run { found, argv, .. } => run(found, argv).map_err(Failure::new)?,
            Undo::Plugin { shown, found, argv } => {
                if let Err(e) = run(found, argv) {
                    left.push(format!(
                        "`{shown}` did not succeed ({e}); the plugin may already be gone"
                    ));
                }
            }
        }
    }

    // The consent install recorded goes with the hooks it was for.
    let consent = consent::revoke(h);
    if let Err(why) = &consent {
        left.push(format!("the hook consent install recorded ({why})"));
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
        "ran": to_run,
        "left": left,
        "consent": consent::shown(h, &consent),
    });
    say(json, &report, |r| {
        let mut out = format!("unwired {}", h.name);
        if let Ok(Some(path)) = &consent {
            out.push_str(&format!("\nremoved hook consent from {path}"));
        }
        for c in r["ran"].as_array().into_iter().flatten() {
            out.push_str(&format!("\nran {}", c.as_str().unwrap_or("?")));
        }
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

// ----------------------------------------------------------------- refresh

thread_local! {
    /// While set, `say` keeps the report instead of printing it, so refresh
    /// can run install and uninstall and print one report of its own.
    static CAPTURE: std::cell::RefCell<Option<serde_json::Value>> =
        const { std::cell::RefCell::new(None) };
    static CAPTURING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// `crate::emit`, unless refresh is running the step: then the report is kept.
fn say<T: serde::Serialize>(json: bool, data: &T, human: impl FnOnce(&T) -> String) {
    if CAPTURING.with(std::cell::Cell::get) {
        CAPTURE.with(|c| *c.borrow_mut() = serde_json::to_value(data).ok());
    } else {
        crate::emit(json, data, human);
    }
}

/// Run `f` with its report kept rather than printed.
fn captured<T>(f: impl FnOnce() -> Result<T, Failure>) -> Result<serde_json::Value, Failure> {
    CAPTURING.with(|c| c.set(true));
    CAPTURE.with(|c| *c.borrow_mut() = None);
    let result = f();
    CAPTURING.with(|c| c.set(false));
    let report = CAPTURE.with(|c| c.borrow_mut().take());
    result.map(|_| report.unwrap_or(serde_json::Value::Null))
}

/// Why a recorded harness is not what this anamn would wire now (`None`:
/// current). Judged from the record against the recipe, never from the
/// files on disk, so an edited file is [`drift`]'s to refuse, not this.
fn stale(h: &Harness, done: &Installed) -> Result<Option<String>, Error> {
    if let Some(old) = older_file(h, done)? {
        return Ok(Some(format!("{old} was wired by an older anamn")));
    }
    if outdated(h, done)? {
        return Ok(Some("it lacks entries this anamn wires".to_string()));
    }
    let mcp = done.has_mcp();
    let rows: Vec<&InstalledFile> = done
        .files
        .iter()
        .filter(|f| f.kind == FileKind::Config)
        .collect();
    for (i, f) in rows.iter().enumerate() {
        let nth = rows[..i].iter().filter(|r| r.path == f.path).count();
        let mut matching = Vec::new();
        for e in h.entries_with(mcp) {
            if config_path(h, e)?.display().to_string() == f.path {
                matching.push(e);
            }
        }
        let Some(e) = matching.get(nth).copied() else {
            return Ok(Some(format!(
                "{} holds an entry the recipe no longer writes",
                f.path
            )));
        };
        let value = entry_value(h, e)?;
        let differs = if f.present {
            f.value != value
        } else if f.created {
            sha256_hex(fresh_config(e, &value).as_bytes()) != f.sha
        } else {
            item_text(e, &value).is_some_and(|item| !squeezed(&f.added).contains(&squeezed(&item)))
        };
        if differs {
            return Ok(Some(format!(
                "its entry in {} changed in the recipe",
                f.path
            )));
        }
    }
    let clis: Vec<&InstalledFile> = done
        .files
        .iter()
        .filter(|f| f.kind == FileKind::Cli)
        .collect();
    for (f, c) in clis.iter().zip(h.clis_with(mcp)) {
        let value = cli_value(h, c);
        let remove: Vec<String> = std::iter::once(c.program.to_string())
            .chain(cli_argv(c.remove, &value))
            .collect();
        let member: Vec<&str> = f.member.iter().map(String::as_str).collect();
        if f.added != value || f.remove != remove || member != c.path {
            return Ok(Some(format!(
                "its server in {} changed in the recipe",
                f.path
            )));
        }
    }
    for f in h.files() {
        let path = file_path(h, f)?.display().to_string();
        match done
            .files
            .iter()
            .find(|r| r.kind == FileKind::Companion && r.path == path)
        {
            None => return Ok(Some(format!("it lacks {path}"))),
            Some(r) if r.sha != sha256_hex(file_bytes(h, f).as_bytes()) => {
                return Ok(Some(format!("{path} changed in the recipe")));
            }
            Some(_) => {}
        }
    }
    let held: Vec<&InstalledFile> = done
        .files
        .iter()
        .filter(|f| f.kind == FileKind::Plugin)
        .collect();
    if !held.is_empty() {
        let dir = marketplace_dir()?;
        let fill = |template: &[&str]| -> Vec<String> {
            template
                .iter()
                .map(|a| a.replace("{DIR}", &dir.display().to_string()))
                .collect()
        };
        // A plugin whose program was off PATH at install has no row, and the
        // rows that exist are in step order.
        let want: Vec<(String, Vec<String>)> = h
            .plugins()
            .map(|p| {
                (
                    shown_command(p.program, &fill(p.add)),
                    std::iter::once(p.program.to_string())
                        .chain(fill(p.remove))
                        .collect(),
                )
            })
            .collect();
        let same = held.len() == want.len()
            && held
                .iter()
                .zip(&want)
                .all(|(f, (added, remove))| f.added == *added && f.remove == *remove);
        if !same {
            return Ok(Some(
                "its plugin commands changed in the recipe".to_string(),
            ));
        }
    }
    if h.plugins().next().is_some()
        && held.is_empty()
        && h.plugins().any(|p| on_path(p.program).is_some())
    {
        return Ok(Some(
            "its plugin was never loaded and can be now".to_string(),
        ));
    }
    Ok(None)
}

/// `text` without whitespace: a block spliced into a mapping is indented to
/// fit it, which is no change of recipe.
fn squeezed(text: &str) -> String {
    text.split_whitespace().collect()
}

/// Copy `from` to `<from>.anamn-bak-<unix seconds>`, numbered when that name
/// is taken. The name is claimed with `create_new`, so a copy is never
/// written over another file. Backups are never pruned.
fn back_up(from: &Path) -> std::io::Result<PathBuf> {
    use std::io::Write as _;
    let bytes = std::fs::read(from)?;
    let perms = std::fs::metadata(from)?.permissions();
    let stamp = anamn_core::store::now_secs();
    let mut n = 0;
    loop {
        let mut name = from.as_os_str().to_os_string();
        name.push(format!(".anamn-bak-{stamp}"));
        if n > 0 {
            name.push(format!("-{n}"));
        }
        let candidate = PathBuf::from(name);
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(mut file) => {
                let wrote = file.write_all(&bytes).and_then(|()| file.sync_all());
                if let Err(e) = wrote.and_then(|()| std::fs::set_permissions(&candidate, perms)) {
                    let _ = std::fs::remove_file(&candidate);
                    return Err(e);
                }
                return Ok(candidate);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => n += 1,
            Err(e) => return Err(e),
        }
    }
}

/// The configs a refresh of `done` rewrites: the harness's own, which hold
/// text of the owner's beside ours. The files anamn owns outright are not
/// copied (the record holds their hash and the recipe their bytes), and a
/// copy of one in a directory the harness loads whole would be loaded too.
fn touched_configs(done: &Installed) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = Vec::new();
    for f in done
        .files
        .iter()
        .filter(|f| matches!(f.kind, FileKind::Config | FileKind::Cli))
    {
        let p = PathBuf::from(&f.path);
        if p.is_file() && !paths.contains(&p) {
            paths.push(p);
        }
    }
    paths
}

/// One harness's part of the report.
fn row(
    name: &str,
    status: &str,
    reason: Option<String>,
    mcp: bool,
    extra: serde_json::Value,
) -> serde_json::Value {
    let mut r = serde_json::json!({
        "harness": name,
        "status": status,
        "reason": reason,
        "mcp": mcp,
    });
    if let (Some(r), Some(extra)) = (r.as_object_mut(), extra.as_object()) {
        for (k, v) in extra {
            r.insert(k.clone(), v.clone());
        }
    }
    r
}

/// Why a refresh could not finish, found before anything is removed: what
/// the uninstall and the install after it would meet.
fn refresh_refusal(h: &'static Harness, done: &Installed) -> Result<Option<String>, Failure> {
    if let Some(why) = drift(done)? {
        return Ok(Some(why));
    }
    // A file that was already there, identical, when anamn installed is left
    // by uninstall; the new bytes would then meet it as a stranger's.
    for f in h.files() {
        let path = file_path(h, f).map_err(Failure::new)?.display().to_string();
        if let Some(r) = done
            .files
            .iter()
            .find(|r| r.kind == FileKind::Companion && r.path == path)
            && !r.created
            && r.sha != sha256_hex(file_bytes(h, f).as_bytes())
        {
            return Ok(Some(format!(
                "{path} was there before anamn wired it, and the recipe's bytes have moved on; \
                 move it aside, then run --uninstall {name}, then --install {name}",
                name = h.name
            )));
        }
    }
    // What the install after the uninstall needs and cannot get back: a
    // program of the harness's own that must be on PATH, and the exclusive
    // pair. (Planning the install against the post-uninstall state is not
    // possible without doing the uninstall.)
    if done.has_mcp() {
        for c in h.clis() {
            if on_path(c.program).is_none() {
                return Ok(Some(format!(
                    "`{}` is not on PATH, and anamn adds {}'s server through it",
                    c.program, h.name
                )));
            }
        }
    }
    match captured(|| uninstall(h, true, true)) {
        Ok(_) => Ok(None),
        Err(Failure { message, .. }) => Ok(Some(message)),
    }
}

/// One recorded harness's refresh, as its report row.
fn refresh_one(name: &str, done: &Installed, dry_run: bool) -> Result<serde_json::Value, Failure> {
    let mcp = done.has_mcp();
    let none = serde_json::json!({});
    let Some(h) = find(name) else {
        let why = "anamn does not know this harness".to_string();
        return Ok(row(name, "skipped", Some(why), mcp, none));
    };
    if name == "claude-plugin" {
        let why = "deprecated: run --uninstall claude-plugin, then --install claude";
        return Ok(row(name, "skipped", Some(why.to_string()), mcp, none));
    }
    let Some(why) = stale(h, done).map_err(Failure::new)? else {
        return Ok(row(name, "current", None, mcp, none));
    };
    if let Some(refusal) = refresh_refusal(h, done)? {
        return Ok(row(name, "refused", Some(refusal), mcp, none));
    }
    let backups = touched_configs(done);
    if dry_run {
        let shown: Vec<String> = backups.iter().map(|p| p.display().to_string()).collect();
        let extra = serde_json::json!({ "would_back_up": shown });
        return Ok(row(name, "would-refresh", Some(why), mcp, extra));
    }
    let mut made: Vec<String> = Vec::new();
    for from in &backups {
        match back_up(from) {
            Ok(to) => made.push(to.display().to_string()),
            Err(e) => {
                let why = format!(
                    "could not back up {} ({e}); nothing was changed",
                    from.display()
                );
                let extra = serde_json::json!({ "backups": made });
                return Ok(row(name, "failed", Some(why), mcp, extra));
            }
        }
    }
    let retry = format!(
        "anamn setup --install {}{}",
        h.name,
        if mcp && h.has_mcp() && !h.server_only() {
            " --mcp"
        } else {
            ""
        }
    );
    let removed = match captured(|| uninstall(h, false, true)) {
        Ok(report) => report,
        Err(f) => {
            let extra = serde_json::json!({ "backups": made });
            let why = format!("uninstall: {}", f.message);
            return Ok(row(name, "failed", Some(why), mcp, extra));
        }
    };
    let installed = match captured(|| install(h, mcp, false, true)) {
        Ok(report) => report,
        Err(f) => {
            let why = format!(
                "{} is unwired now and install failed: {}; run `{retry}` once that is fixed. \
                 Your configs before the refresh are in the backups",
                h.name, f.message
            );
            let extra = serde_json::json!({
                "unwired": true,
                "retry": retry,
                "backups": made,
                "left": removed["left"],
            });
            return Ok(row(name, "failed", Some(why), mcp, extra));
        }
    };
    let by_hand = installed["run_by_hand"].clone();
    let status = if by_hand.as_array().is_some_and(|a| !a.is_empty()) {
        "refreshed-plugin-not-loaded"
    } else {
        "refreshed"
    };
    let extra = serde_json::json!({
        "backups": made,
        "left": removed["left"],
        "plugin_commands": installed["plugin_commands"],
        "run_by_hand": by_hand,
        "foreign_hooks": installed["foreign_hooks"],
        "note": installed["note"],
    });
    Ok(row(name, status, Some(why), mcp, extra))
}

// ------------------------------------------------------------------- adopt

/// `anamn setup --adopt <harness>` (#402): take a wired harness's config as
/// it stands now — edited by hand since install — as the record's baseline.
/// Every entry anamn still needs must be there once, as it wrote it, and every
/// file it owns unchanged; the MCP server alone may be gone, and then the
/// record forgets it. Only the record is written: the harness's files never.
pub fn adopt(h: &'static Harness, dry_run: bool, json: bool) -> Result<(), Failure> {
    let mut record = Record::load().map_err(Failure::new)?;
    let Some(done) = record.harnesses.get(h.name) else {
        return Err(refused(
            h,
            "not wired, so there is nothing to adopt; run --install",
        ));
    };
    for file in done.files.iter().filter(|f| f.kind == FileKind::Companion) {
        let path = Path::new(&file.path);
        let same = std::fs::read(path).is_ok_and(|bytes| sha256_hex(&bytes) == file.sha);
        if !same {
            return Err(refused(
                h,
                &format!(
                    "{} is not the file install wrote; anamn adopts edits to the harness's \
                     config, not to its own files. Remove it and run --uninstall then \
                     --install, or put it back",
                    path.display()
                ),
            ));
        }
    }

    // The config steps, each paired with the step that wrote it, as
    // uninstall pairs them.
    let records: Vec<usize> = (0..done.files.len())
        .filter(|&i| done.files[i].kind == FileKind::Config)
        .collect();
    let entry_of = |i: usize| -> Option<&ConfigEntry> {
        let f = &done.files[i];
        let nth = records
            .iter()
            .take_while(|&&r| r < i)
            .filter(|&&r| done.files[r].path == f.path)
            .count();
        h.entries_with(done.has_mcp())
            .filter(|e| config_path(h, e).is_ok_and(|p| p.display().to_string() == f.path))
            .nth(nth)
    };
    // What each kept step's record becomes: `(index, sha, before_sha)`.
    let mut rebased: Vec<(usize, String, String)> = Vec::new();
    let mut dropped: Vec<usize> = Vec::new();
    let mut paths: Vec<&str> = Vec::new();
    for &i in &records {
        if !paths.contains(&done.files[i].path.as_str()) {
            paths.push(&done.files[i].path);
        }
    }
    for config in paths {
        let path = Path::new(config);
        let mut text = std::fs::read_to_string(path).map_err(|e| {
            refused(
                h,
                &format!("{} cannot be read ({e}); run --uninstall", path.display()),
            )
        })?;
        // Last step first, each from the text the one after it leaves, the
        // way uninstall will take them back.
        for &i in records
            .iter()
            .rev()
            .filter(|&&i| done.files[i].path == config)
        {
            let file = &done.files[i];
            let entry = entry_of(i);
            let after = sha256_hex(text.as_bytes());
            if file.present {
                // The owner's own entry: judged by its value, and left in the
                // text for the steps before it.
                if !member_by_value(&text, file) {
                    return Err(refused(
                        h,
                        &format!(
                            "{} no longer holds {}, which was already there at install; put \
                             it back, or run --uninstall",
                            path.display(),
                            file.value
                        ),
                    ));
                }
                rebased.push((i, after.clone(), after));
                continue;
            }
            if file.created {
                // Uninstall deletes a config anamn created whole once it is
                // exactly what the record holds, so re-recording an edited one
                // would let it delete the owner's edits with it.
                if after != file.sha {
                    return Err(refused(
                        h,
                        &format!(
                            "anamn created {} and it has changed since; adopting it would                              let --uninstall delete your edits with the file. Move your                              entries out, or delete the file and run --install again",
                            path.display()
                        ),
                    ));
                }
                rebased.push((i, after, String::new()));
                continue;
            }
            if !file.value.is_empty() {
                // A config the harness rewrites is judged by its member's
                // value (#378), whatever the bytes.
                if !member_by_value(&text, file) {
                    return Err(refused(
                        h,
                        &format!(
                            "our server in {} is not the one install added; restore it, or \
                             run --uninstall",
                            path.display()
                        ),
                    ));
                }
                // Once the record holds this text's hash, uninstall takes the
                // inserted text out when it is still there once, else the
                // member by value: mirror whichever it will do.
                text = if occurrences(&text, &file.added) == 1 {
                    text.replacen(&file.added, "", 1)
                } else {
                    without_member(&text, file).map_err(|why| refused(h, &why))?
                };
                rebased.push((i, after, sha256_hex(text.as_bytes())));
                continue;
            }
            match occurrences(&text, &file.added) {
                1 => {
                    text = text.replacen(&file.added, "", 1);
                    rebased.push((i, after, sha256_hex(text.as_bytes())));
                }
                // A server: this recipe's opt-in one, or an older recipe's
                // that no step names now, whose record says it added one.
                0 if entry.map_or_else(
                    || file.added.contains(&format!("{}:", json_string(MARKER))),
                    |e| e.mcp,
                ) =>
                {
                    // The owner took the server out. One still named ours
                    // there is an edit the harness loads: not ours to adopt.
                    let held = match entry.map(|e| (e.format, e.wiring)) {
                        Some((Format::Yaml, Wiring::Member([key]))) => {
                            splice::yaml_member_named(&text, key, MARKER).unwrap_or(true)
                        }
                        Some((_, Wiring::Member(members))) => names_our_server(&text, members),
                        Some(_) => true,
                        None => holds_our_member(&text),
                    };
                    if held {
                        return Err(refused(
                            h,
                            &format!(
                                "{} still holds a server named {MARKER:?} that is not the one \
                                 install added; remove it or put ours back, then run --adopt \
                                 again",
                                path.display()
                            ),
                        ));
                    }
                    dropped.push(i);
                }
                0 if entry.is_none() => {
                    return Err(refused(
                        h,
                        &format!(
                            "{} no longer holds `{}`, an entry of an older recipe; run \
                             --uninstall then --install",
                            path.display(),
                            file.added.trim()
                        ),
                    ));
                }
                0 => {
                    return Err(refused(
                        h,
                        &format!(
                            "{} no longer holds `{}`, which {} needs; put it back, or run \
                             --uninstall then --install",
                            path.display(),
                            file.added.trim(),
                            h.name
                        ),
                    ));
                }
                n => {
                    return Err(refused(
                        h,
                        &format!(
                            "our entry appears {n} times in {}; remove the extras by hand",
                            path.display()
                        ),
                    ));
                }
            }
        }
        // Each step was found by its text alone, which an owner's own line
        // can hold too: what uninstall would leave must still parse, or that
        // cut lands in the owner's text.
        let format = records
            .iter()
            .find(|&&i| done.files[i].path == config)
            .and_then(|&i| entry_of(i))
            .map(|e| e.format);
        let parses = match format {
            Some(Format::Json | Format::Jsonc) => {
                text.trim().is_empty()
                    || serde_json::from_str::<serde_json::Value>(&splice::strip_jsonc(&text))
                        .is_ok()
            }
            Some(Format::Yaml) => splice::yaml_member_named(&text, "mcp_servers", MARKER).is_ok(),
            Some(Format::Toml) => text.trim().is_empty() || text.parse::<toml::Table>().is_ok(),
            None => true,
        };
        if !parses {
            return Err(refused(
                h,
                &format!(
                    "{} would not parse once anamn's entries came out, so one of them is \
                     not where install put it; fix the file by hand or run --uninstall",
                    path.display()
                ),
            ));
        }
    }
    // A server the harness's own CLI added, then removed by hand.
    for (i, file) in done.files.iter().enumerate() {
        if file.kind != FileKind::Cli {
            continue;
        }
        match cli_member_is(file) {
            Ok(Some(true)) => {}
            Ok(None) => dropped.push(i),
            Ok(Some(false)) => {
                return Err(refused(
                    h,
                    &format!(
                        "our server in {} changed since install; remove it or put it back, \
                         then run --adopt again",
                        file.path
                    ),
                ));
            }
            Err(why) => return Err(refused(h, &why)),
        }
    }

    let changed = !dropped.is_empty()
        || rebased.iter().any(|(i, sha, before)| {
            done.files[*i].sha != *sha
                || (!before.is_empty() && done.files[*i].before_sha != *before)
        });
    let shown: Vec<String> = dropped
        .iter()
        .map(|&i| {
            let f = &done.files[i];
            match f.kind {
                FileKind::Cli => format!("the MCP server in {}", f.path),
                _ => format!("`{}` in {}", f.added.trim(), f.path),
            }
        })
        .collect();
    let mut kept: Vec<&str> = rebased
        .iter()
        .map(|(i, ..)| done.files[*i].path.as_str())
        .collect();
    kept.dedup();
    let report = serde_json::json!({
        "harness": h.name,
        "adopted": changed && !dry_run,
        "dry_run": dry_run,
        "current": !changed,
        "configs": kept,
        "dropped": shown,
    });
    if changed && !dry_run {
        let done = record.harnesses.get_mut(h.name).expect("checked above");
        for (i, sha, before) in &rebased {
            done.files[*i].sha.clone_from(sha);
            if !before.is_empty() {
                done.files[*i].before_sha.clone_from(before);
            }
        }
        if !dropped.is_empty() {
            done.mcp = Some(false);
            let mut i = 0;
            done.files.retain(|_| {
                i += 1;
                !dropped.contains(&(i - 1))
            });
        }
        record.save().map_err(Failure::new)?;
    }
    say(json, &report, |r| {
        let name = r["harness"].as_str().unwrap_or("?");
        let mut lines = Vec::new();
        if r["current"] == true {
            lines.push(format!(
                "{name}: already matches the record, nothing to adopt"
            ));
        } else {
            let verb = if r["dry_run"] == true {
                "would adopt"
            } else {
                "adopted"
            };
            lines.push(format!("{name}: {verb} the config as it is now"));
            for d in r["dropped"].as_array().into_iter().flatten() {
                lines.push(format!("  forgets {}", d.as_str().unwrap_or("?")));
            }
            if r["dry_run"] == true {
                lines.push("dry run, wrote nothing".to_string());
            }
        }
        lines.join("\n")
    });
    Ok(())
}

/// `anamn setup --refresh`: re-install every recorded harness that is
/// outdated or whose recipe renders other bytes than the record holds, with
/// the flags it was installed with. Returns whether every harness is in
/// order: `false` (exit 1) when one was refused or failed, the rest done.
pub fn refresh(dry_run: bool, json: bool) -> Result<bool, Failure> {
    let record = Record::load().map_err(Failure::new)?;
    let mut rows: Vec<serde_json::Value> = Vec::new();
    for (name, done) in &record.harnesses {
        // One harness's I/O error is that harness's failed row; the rest go on.
        rows.push(refresh_one(name, done, dry_run).unwrap_or_else(|f| {
            row(
                name,
                "failed",
                Some(f.message),
                done.has_mcp(),
                serde_json::json!({}),
            )
        }));
    }
    let names = |statuses: &[&str]| -> Vec<serde_json::Value> {
        rows.iter()
            .filter(|r| statuses.contains(&r["status"].as_str().unwrap_or("")))
            .map(|r| r["harness"].clone())
            .collect()
    };
    let refused = names(&["refused", "failed"]);
    let report = serde_json::json!({
        "dry_run": dry_run,
        "refreshed": names(&["refreshed", "refreshed-plugin-not-loaded"]),
        "would_refresh": names(&["would-refresh"]),
        "current": names(&["current"]),
        "refused": refused,
        "plugin_not_loaded": names(&["refreshed-plugin-not-loaded"]),
        "harnesses": rows,
    });
    let human = |r: &serde_json::Value| {
        let rows = r["harnesses"].as_array().cloned().unwrap_or_default();
        if rows.is_empty() {
            return "no harness is wired, nothing to refresh".to_string();
        }
        let mut out = Vec::new();
        for row in &rows {
            let name = row["harness"].as_str().unwrap_or("?");
            let why = row["reason"].as_str().unwrap_or("");
            let mut line = match row["status"].as_str().unwrap_or("?") {
                "current" => format!("{name}: already current"),
                "refreshed" => format!("{name}: refreshed ({why})"),
                "refreshed-plugin-not-loaded" => {
                    format!("{name}: refreshed, plugin not loaded ({why})")
                }
                "would-refresh" => format!("{name}: would refresh ({why})"),
                "refused" => format!("{name}: refused: {why}"),
                "failed" => format!("{name}: failed: {why}"),
                _ => format!("{name}: skipped ({why})"),
            };
            for b in row["backups"].as_array().into_iter().flatten() {
                line.push_str(&format!("\n  backed up to {}", b.as_str().unwrap_or("?")));
            }
            for (key, label) in [
                ("left", "left"),
                ("plugin_commands", "ran"),
                ("foreign_hooks", "foreign hook"),
            ] {
                for v in row[key].as_array().into_iter().flatten() {
                    line.push_str(&format!("\n  {label}: {}", v.as_str().unwrap_or("?")));
                }
            }
            if row["run_by_hand"].as_array().is_some_and(|a| !a.is_empty()) {
                line.push_str(
                    "\n  `claude` is not on PATH, so the plugin is written but not loaded. Run, \
                     where it is:",
                );
                for v in row["run_by_hand"].as_array().into_iter().flatten() {
                    line.push_str(&format!("\n    {}", v.as_str().unwrap_or("?")));
                }
            }
            if let Some(note) = row["note"].as_str() {
                line.push_str(&format!("\n  {note}"));
            }
            for b in row["would_back_up"].as_array().into_iter().flatten() {
                line.push_str(&format!("\n  would back up {}", b.as_str().unwrap_or("?")));
            }
            out.push(line);
        }
        if r["dry_run"] == true {
            out.push("dry run, wrote nothing".to_string());
        }
        out.join("\n")
    };
    let bad = refused.len();
    if bad > 0 && json {
        // Extends the error envelope (docs/cli.md): `data` carries the report.
        crate::print_envelope(&serde_json::json!({
            "ok": false,
            "schema": crate::store::SCHEMA_VERSION,
            "error": {
                "code": "wiring-refused",
                "message": format!("setup --refresh: {bad} harness(es) refused or failed; see data"),
            },
            "data": report,
        }));
    } else {
        crate::emit(json, &report, human);
    }
    Ok(bad == 0)
}

/// Whether any harness is wired — `update`'s cue for the refresh hint.
pub fn any_wired() -> bool {
    Record::load().is_ok_and(|r| !r.harnesses.is_empty())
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
        // The deprecated `claude-plugin` shows only while it is still wired.
        .filter(|h| h.name != "claude-plugin" || installed.harnesses.contains_key(h.name))
        .map(|h| {
            let done = installed.harnesses.get(h.name);
            // A wired harness is judged on what install added (#306); an
            // unwired one on every surface, so a hand-wired server is named.
            let mcp = h.has_mcp() && done.is_none_or(Installed::has_mcp);
            let state_at = |path: Option<PathBuf>, state: &dyn Fn(&Path) -> String| {
                let state = path
                    .as_deref()
                    .map(state)
                    .unwrap_or_else(|| "unknown".to_string());
                (path.map(|p| p.display().to_string()), state)
            };
            let state_of = |rel: &str, state: &dyn Fn(&Path) -> String| {
                let path = path_in(h, rel).ok();
                let state = path
                    .as_deref()
                    .map(state)
                    .unwrap_or_else(|| "unknown".to_string());
                (path.map(|p| p.display().to_string()), state)
            };
            let configs: Vec<(Option<String>, String)> = h
                .entries_with(mcp)
                .map(|e| {
                    // The allow rule is judged by its parsed value (#425).
                    let rule = if is_rule(e) { rule_of(h, e) } else { None };
                    let (path, state) = state_at(config_path(h, e).ok(), &|path| {
                        config_state(done, path, rule.as_ref())
                    });
                    // A harness installed before the rule existed works
                    // without it: wired, with a refresh to add the rule.
                    let unrecorded = done.is_some_and(|d| {
                        !d.files
                            .iter()
                            .any(|f| f.kind == FileKind::Config && Some(&f.path) == path.as_ref())
                    });
                    let state = if rule.is_some()
                        && unrecorded
                        && matches!(state.as_str(), "absent" | "not-wired" | "foreign")
                    {
                        "wired-no-rule".to_string()
                    } else {
                        state
                    };
                    (path, state)
                })
                .chain(
                    h.clis_with(mcp)
                        .map(|c| state_of(c.config, &|path| cli_state(done, path, c.path))),
                )
                .collect();
            // An install missing an entry its recipe now wires is not wired
            // as this anamn would wire it, whatever its bytes say (#336).
            let configs = if done.is_some_and(|d| lacks_entries(h, d, true).unwrap_or(false)) {
                configs
                    .into_iter()
                    .map(|(path, state)| {
                        let state = if state == "wired" {
                            "outdated".to_string()
                        } else {
                            state
                        };
                        (path, state)
                    })
                    .collect()
            } else {
                configs
            };
            let companions: Vec<(Option<String>, String)> = h
                .files()
                .map(|f| {
                    state_at(file_path(h, f).ok(), &|path| {
                        companion_state(done, path, &file_bytes(h, f))
                    })
                })
                .collect();
            let skill = h
                .files()
                .zip(&companions)
                // The plugin's copy (#333) is the owner's to load, but the same
                // skill all the same.
                .find(|(f, _)| {
                    matches!(f.loaded, Loaded::Skill { .. }) || f.body == recipes::SKILL_MD
                })
                .map(|(_, (_, state))| state.clone());
            let beside: Vec<(Option<String>, String)> = h
                .entries_with(mcp)
                .flat_map(|e| e.beside)
                .map(|rel| state_of(rel, &|path| config_state(done, path, None)))
                .collect();
            let files: Vec<serde_json::Value> = configs
                .iter()
                .map(|row| (row, "config"))
                .chain(companions.iter().map(|row| (row, "companion")))
                .chain(beside.iter().map(|row| (row, "beside")))
                .map(|((path, state), kind)| {
                    serde_json::json!({ "path": path, "kind": kind, "state": state })
                })
                .collect();
            let (config, config_state) = configs.first().cloned().unwrap_or_else(|| {
                // A target that is only files (the settle timers, #330) has
                // no config to judge: its files say whether it is wired.
                // The worst file names the target, so one file gone from
                // a pair reads as `changed`, never `absent`.
                const WORST_FIRST: &[&str] = &[
                    "unreadable",
                    "changed",
                    "not-ours",
                    "foreign",
                    "ours-unrecorded",
                ];
                let states: Vec<&str> = companions.iter().map(|(_, s)| s.as_str()).collect();
                let state = if states.iter().all(|s| *s == "absent") {
                    "absent"
                } else if done.is_some() && states.iter().all(|s| *s == "ours") {
                    "wired"
                } else {
                    WORST_FIRST
                        .iter()
                        .copied()
                        .find(|w| states.contains(w))
                        .unwrap_or("changed")
                };
                (None, state.to_string())
            });
            let (companion, companion_state) = companions.first().cloned().unwrap_or_default();
            // The plugin (J6, #345): loaded when install ran its commands.
            // The hooks of the owner's own that run anamn are named, and
            // flagged when the plugin carries the same hook beside them.
            let plugin: Option<&str> = h.plugins().next().map(|_| {
                if done.is_some_and(|d| d.files.iter().any(|f| f.kind == FileKind::Plugin)) {
                    "registered"
                } else {
                    "not-registered"
                }
            });
            let config_state = if config_state == "wired" && plugin == Some("not-registered") {
                "plugin-not-loaded".to_string()
            } else {
                config_state
            };
            let foreign = if plugin.is_some() {
                foreign_hooks()
            } else {
                Vec::new()
            };
            let skip = foreign_skip(&foreign);
            let carries = |needle: &str| {
                h.files()
                    .filter(|f| f.path.ends_with("hooks/hooks.json"))
                    .filter_map(|f| file_path(h, f).ok())
                    .filter_map(|p| std::fs::read_to_string(p).ok())
                    .any(|text| text.contains(needle))
            };
            let overlap = (skip.recall && carries("anamn hook recall"))
                || (skip.capture && carries("anamn hook capture"));
            let jobs: Vec<serde_json::Value> = recipe_jobs(h, skip)
                .into_iter()
                .map(|(job, tracked)| serde_json::json!({"job": job, "tracked": tracked}))
                .collect();
            serde_json::json!({
                "name": h.name,
                "jobs": jobs,
                "wired": done.is_some()
                    && configs
                        .iter()
                        .all(|(_, state)| {
                            matches!(state.as_str(), "wired" | "wired-rewritten" | "wired-no-rule")
                        })
                    && plugin.is_none_or(|state| state == "registered")
                    && (!configs.is_empty() || companions.iter().all(|(_, s)| s == "ours")),
                "plugin": plugin,
                "foreign_hooks": foreign.iter().map(ForeignHook::shown).collect::<Vec<_>>(),
                "foreign_hooks_overlap": overlap,
                "recorded": done.is_some(),
                "config": config,
                "config_state": config_state,
                "hint": configs
                    .iter()
                    .any(|(_, state)| state == "wired-no-rule")
                    .then_some("run `anamn setup --refresh` to add the allow rule for anamn's commands"),
                "companion": companion,
                "companion_state": companion_state,
                // Which tool surface the model has (#306): the usage skill
                // and, with `--mcp`, the server.
                "surfaces": { "skill": skill, "mcp": mcp },
                // Whether the host will run the hooks (#374): Hermes skips
                // a hook it holds no consent for wherever no one can answer.
                "consent": done.and_then(|_| consent::state(h)),
                "files": files,
            })
        })
        .collect();
    serde_json::json!({
        "record": record_path,
        "record_readable": record_ok,
        "harnesses": harnesses,
    })
}

fn config_state(done: Option<&Installed>, path: &Path, rule: Option<&Listed>) -> String {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return "absent".to_string(),
        Err(_) => return "unreadable".to_string(),
    };
    let shown = path.display().to_string();
    let steps: Vec<&InstalledFile> = done
        .map(|done| {
            done.files
                .iter()
                .filter(|f| f.kind == FileKind::Config && f.path == shown)
                .collect()
        })
        .unwrap_or_default();
    if let Some(state) = steps_state(&text, &steps) {
        return match state {
            Recorded::Ours => "wired".to_string(),
            Recorded::Edited => "wired-edited".to_string(),
            Recorded::Changed => "changed".to_string(),
            Recorded::Duplicated => "duplicated".to_string(),
            Recorded::Rewritten => "wired-rewritten".to_string(),
        };
    }
    // An allow rule is foreign only when the list holds an item equal to it:
    // the owner's `mcp__anamn…` rule or a hook path names anamn and is not it.
    let names_us = match rule {
        Some((keys, item)) => list_holds(
            path.extension().is_some_and(|e| e == "toml"),
            &text,
            keys,
            item,
        ),
        None => text.to_lowercase().contains(MARKER),
    };
    if names_us {
        return "foreign".to_string();
    }
    "not-wired".to_string()
}

/// The list and item of an allow-rule entry.
fn rule_of(h: &Harness, e: &ConfigEntry) -> Option<Listed> {
    let value = entry_value(h, e).ok()?;
    listed_of(e, &item_text(e, &value)?)
}

/// A CLI step's config, judged by its parsed member: the file also names
/// anamn wherever a project lives in a checkout of that name.
fn cli_state(done: Option<&Installed>, path: &Path, members: &[&str]) -> String {
    let shown = path.display().to_string();
    let recorded = done.and_then(|done| {
        done.files
            .iter()
            .find(|f| f.kind == FileKind::Cli && f.path == shown)
    });
    if let Some(file) = recorded {
        return match cli_member_is(file) {
            Ok(Some(true)) => "wired",
            Ok(Some(false)) => "changed",
            Ok(None) if !path.exists() => "absent",
            Ok(None) => "removed",
            Err(_) => "unreadable",
        }
        .to_string();
    }
    let members: Vec<String> = members.iter().map(|k| k.to_string()).collect();
    match held_member(path, &members) {
        Ok(Some(_)) => "foreign",
        Ok(None) if !path.exists() => "absent",
        Ok(None) => "not-wired",
        Err(_) => "unreadable",
    }
    .to_string()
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
    /// what the foreign check ([`MARKER`]) and a human reading `$HOME` both key
    /// on: `anamn-recall`, `anamn-capture` (#314), `anamn-settle` (#318).
    const COMPANION_STEM: &str = "anamn-";

    /// J10 (#348): the jobs `doctor` derives from each recipe, pinned, so a
    /// recipe that gains or loses a hook (or a rewording the scan misses)
    /// fails here instead of silently changing the matrix.
    #[test]
    fn recipes_wire_the_jobs_doctor_reports() {
        let sorted = |mut v: Vec<(&'static str, bool)>| {
            v.sort();
            v
        };
        let all = |jobs: &[&'static str]| -> Vec<(&'static str, bool)> {
            sorted(jobs.iter().map(|j| (*j, true)).collect())
        };
        let none = recipes::Skip::default();
        let expected: [(&str, Vec<(&str, bool)>); 8] = [
            ("hermes", all(&["recall", "capture", "settle"])),
            ("pi", all(&["recall", "capture", "settle", "cue"])),
            ("omp", all(&["recall", "capture", "settle", "cue"])),
            (
                "opencode",
                sorted(vec![
                    ("recall", true),
                    ("capture", true),
                    ("settle", true),
                    ("compact", false),
                ]),
            ),
            // agy's `PostToolUse` takes no reply, so no cue (#401).
            ("agy", all(&["recall", "capture", "settle"])),
            ("dsh", all(&["recall", "capture", "settle"])),
            ("launchd", all(&["settle"])),
            ("systemd", all(&["settle"])),
        ];
        for (name, jobs) in expected {
            let h = HARNESSES.iter().find(|h| h.name == name).expect("harness");
            assert_eq!(sorted(recipe_jobs(h, none)), jobs, "{name}");
        }
        // Claude: from the structure of the generated hooks file with no
        // owner hook skipping any (the real settings.json is not read).
        assert_eq!(
            sorted(plugin_hook_jobs(&recipes::plugin_hooks(none))),
            all(&["recall", "compact", "capture", "settle"])
        );
        // An event the owner already runs is left out of the plugin.
        let skip = recipes::Skip {
            recall: true,
            capture: false,
        };
        assert_eq!(
            sorted(plugin_hook_jobs(&recipes::plugin_hooks(skip))),
            all(&["capture", "settle"])
        );
    }

    /// The Claude plugin (#333) is a manifest Claude Code reads and hooks
    /// that each run a command the CLI takes: recall on the prompt, capture
    /// at the turn's end, settle detached at the session's.
    #[test]
    fn the_claude_plugin_runs_only_what_the_cli_takes() {
        let h = &recipes::CLAUDE_PLUGIN;
        let body = |tail: &str| {
            h.files()
                .find(|f| f.path.ends_with(tail))
                .map(|f| f.body)
                .expect(tail)
        };
        let manifest: serde_json::Value =
            serde_json::from_str(body("/plugin.json")).expect("the manifest is JSON");
        assert_eq!(manifest["name"], "anamn");
        assert_eq!(
            body("/SKILL.md"),
            recipes::SKILL_MD,
            "the #306 skill, byte for byte"
        );
        let hooks: serde_json::Value =
            serde_json::from_str(body("/hooks.json")).expect("the hooks are JSON");
        let events = hooks["hooks"].as_object().expect("hooks by event");
        let mut seen = Vec::new();
        for (event, groups) in events {
            for hook in groups
                .as_array()
                .expect("groups")
                .iter()
                .flat_map(|g| g["hooks"].as_array().expect("hooks"))
            {
                assert_eq!(hook["type"], "command", "{event}");
                assert!(hook["timeout"].as_u64().is_some_and(|t| t <= 10), "{event}");
                let command = hook["command"].as_str().expect("command");
                let (_, tail) = command
                    .split_once("ANAMN_HARNESS=claude ")
                    .expect("each hook names its harness");
                let tail = tail.strip_prefix("nohup ").unwrap_or(tail);
                let argv: Vec<&str> = tail
                    .split(" >")
                    .next()
                    .expect("argv")
                    .split_whitespace()
                    .collect();
                assert_eq!(argv[..2], ["anamn", "hook"], "{event}: {command}");
                <crate::Cli as clap::Parser>::try_parse_from(&argv)
                    .unwrap_or_else(|e| panic!("{event}: {command}: {e}"));
                seen.push(format!("{event} {}", argv[2..].join(" ")));
            }
        }
        seen.sort();
        assert_eq!(
            seen,
            [
                "SessionEnd settle",
                "Stop capture",
                "UserPromptSubmit recall --payload"
            ]
        );
        let settle = events["SessionEnd"][0]["hooks"][0]["command"]
            .as_str()
            .expect("settle");
        assert!(
            settle.ends_with(" &"),
            "settle never holds the close: {settle}"
        );
    }

    /// The generated plugin (J6, #345): a marketplace that names the plugin
    /// directory, hooks that each run a command the CLI takes (recall on the
    /// prompt and after `/compact`, capture at the turn's end, settle
    /// detached), and a skipped event only where the owner's own hook runs it.
    #[test]
    fn the_claude_marketplace_plugin_runs_only_what_the_cli_takes() {
        let h = &recipes::CLAUDE;
        let body = |tail: &str| {
            h.files()
                .find(|f| f.path.ends_with(tail))
                .map(|f| f.body)
                .expect(tail)
        };
        let market: serde_json::Value =
            serde_json::from_str(body("/marketplace.json")).expect("marketplace JSON");
        assert_eq!(market["name"], recipes::MARKETPLACE);
        assert_eq!(market["plugins"][0]["name"], "anamn");
        let source = market["plugins"][0]["source"].as_str().expect("source");
        assert!(
            h.files()
                .any(|f| f.path.contains(&format!("plugins/{}/", &source[10..]))),
            "the plugin's files live where the catalog says: {source}"
        );
        assert_eq!(body("/SKILL.md"), recipes::SKILL_MD);

        let seen = |skip: recipes::Skip| {
            let hooks: serde_json::Value =
                serde_json::from_str(&recipes::plugin_hooks(skip)).expect("hooks JSON");
            let mut seen = Vec::new();
            for (event, groups) in hooks["hooks"].as_object().expect("by event") {
                for group in groups.as_array().expect("groups") {
                    for hook in group["hooks"].as_array().expect("hooks") {
                        assert_eq!(hook["type"], "command");
                        let command = hook["command"].as_str().expect("command");
                        let (_, tail) = command
                            .split_once("ANAMN_HARNESS=claude ")
                            .expect("each hook names its harness");
                        let tail = tail.strip_prefix("nohup ").unwrap_or(tail);
                        let argv: Vec<&str> = tail
                            .split(" >")
                            .next()
                            .expect("argv")
                            .split_whitespace()
                            .collect();
                        <crate::Cli as clap::Parser>::try_parse_from(&argv)
                            .unwrap_or_else(|e| panic!("{event}: {command}: {e}"));
                        let matcher = group["matcher"].as_str().unwrap_or("");
                        seen.push(format!("{event}[{matcher}] {}", argv[2..].join(" ")));
                    }
                }
            }
            seen.sort();
            seen
        };
        assert_eq!(
            seen(recipes::Skip::default()),
            [
                "SessionEnd[] settle",
                "SessionStart[compact] recall --payload",
                "Stop[] capture",
                "UserPromptSubmit[] recall --payload",
            ]
        );
        assert_eq!(
            seen(recipes::Skip {
                recall: true,
                capture: false
            }),
            ["SessionEnd[] settle", "Stop[] capture"]
        );
        assert_eq!(
            seen(recipes::Skip {
                recall: false,
                capture: true
            })
            .len(),
            3
        );

        // Each command that loads has the command that unloads it, and the
        // two sit in opposite verbs of the same marketplace and plugin.
        let cmds: Vec<&PluginCmd> = h.plugins().collect();
        assert_eq!(cmds.len(), 2);
        assert_eq!(cmds[0].add[..3], ["plugin", "marketplace", "add"]);
        assert_eq!(
            cmds[0].remove,
            ["plugin", "marketplace", "remove", "anamn-local"]
        );
        assert_eq!(
            cmds[1].add,
            ["plugin", "install", "anamn@anamn-local", "--scope", "user"]
        );
        assert_eq!(
            cmds[1].remove,
            [
                "plugin",
                "uninstall",
                "anamn@anamn-local",
                "--scope",
                "user"
            ]
        );
    }

    #[test]
    fn foreign_hooks_are_found_by_what_they_run() {
        let dir = std::env::temp_dir().join(format!("anamn-foreign-hooks-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        std::fs::write(
            dir.join("settings.json"),
            r#"{"hooks":{
              "SessionStart":[{"hooks":[{"type":"command","command":"anamn context --budget 1500"}]}],
              "Stop":[{"hooks":[{"type":"command","command":"echo done"},
                                {"type":"command","command":"ANAMN_HARNESS=claude anamn hook capture"}]}]
            }}"#,
        )
        .expect("settings");
        let found = foreign_hooks_in(&dir.join("settings.json"));
        let _ = std::fs::remove_dir_all(&dir);
        let shown: Vec<String> = found.iter().map(ForeignHook::shown).collect();
        assert_eq!(
            shown,
            [
                "SessionStart: anamn context --budget 1500",
                "Stop: ANAMN_HARNESS=claude anamn hook capture"
            ]
        );
        let skip = foreign_skip(&found);
        assert!(skip.recall && skip.capture);
        assert!(foreign_hooks_in(Path::new("/nonexistent/settings.json")).is_empty());
    }

    #[test]
    fn descriptors_are_unique_and_well_formed() {
        let mut names: Vec<&str> = Vec::new();
        for h in HARNESSES {
            assert!(!names.contains(&h.name), "duplicate harness {}", h.name);
            names.push(h.name);
            // Something wires it: an entry, a CLI, or — for a target that
            // is only files the owner loads (the settle timers, #330) — a
            // file.
            let wired_by_config = h.entries().next().is_some() || h.clis().next().is_some();
            assert!(
                wired_by_config || h.files().next().is_some(),
                "{}: nothing wires it",
                h.name
            );
            for f in h.files() {
                // A file is loaded exactly one way: an entry names it, or
                // the harness loads its directory or its skills, or — only
                // where nothing else wires the target — the owner does.
                let named = h
                    .entries()
                    .any(|e| matches!(e.value, Value::AbsPath(p) if p == f.path));
                assert_eq!(
                    named,
                    f.loaded == Loaded::Named,
                    "{}: {} must be loaded exactly one way",
                    h.name,
                    f.path
                );
                assert_eq!(
                    f.loaded == Loaded::Plugin,
                    h.plugins().next().is_some(),
                    "{}: {} is a plugin file exactly where a plugin command loads it",
                    h.name,
                    f.path
                );
                // Without a config, the harness loads its files itself (its
                // directory or its skills: grok's hooks, #401), or the owner
                // does — never through an entry.
                assert!(
                    f.loaded != Loaded::Owner || !wired_by_config,
                    "{}: {} is the owner's to load only on a target nothing else wires",
                    h.name,
                    f.path
                );
                // A harness that loads its own files is an agent, so it
                // carries the usage skill; a timer's file is the owner's.
                assert!(
                    wired_by_config
                        || f.loaded != Loaded::Dir
                        || h.files().any(|g| matches!(g.loaded, Loaded::Skill { .. })),
                    "{}: {} is loaded from its directory by a harness with no skill",
                    h.name,
                    f.path
                );
                // A skill is `<name>/SKILL.md`, so its directory carries
                // the mark; any other file carries it in its own name.
                let marked = match f.loaded {
                    Loaded::Skill { beside } => {
                        let tail = "/anamn-memory/SKILL.md";
                        assert!(
                            f.path.ends_with(tail)
                                && f.env_path.is_none_or(|p| p.ends_with(tail))
                                && beside.iter().all(|p| p.ends_with(tail)),
                            "{}: {} is the anamn-memory skill, wherever it is read",
                            h.name,
                            f.path
                        );
                        true
                    }
                    // A bundle the owner loads (the Claude plugin, #333)
                    // carries it in its own directory.
                    Loaded::Owner | Loaded::Plugin | Loaded::Bundle | Loaded::Listed => f
                        .path
                        .split('/')
                        .any(|part| part == "anamn" || part.contains(COMPANION_STEM)),
                    _ => f.path.split('/').next_back().is_some_and(|name| {
                        name.contains(COMPANION_STEM) || name.starts_with("anamn.")
                    }),
                };
                assert!(marked, "{}: {} must carry the maker's mark", h.name, f.path);
                // Wiring never writes a URL or a credential into a host config.
                for forbidden in ["http://", "https://", "api_key", "ANAMN_API_KEY", "token="] {
                    assert!(
                        !f.body.contains(forbidden),
                        "{}: {} must not write {forbidden}",
                        h.name,
                        f.path
                    );
                }
            }
            for e in h.entries() {
                if let Value::Json(value) | Value::Block(value) = e.value {
                    for forbidden in ["http://", "https://", "api_key", "ANAMN_API_KEY", "token="] {
                        assert!(
                            !value.contains(forbidden),
                            "{}: {} must not write {forbidden}",
                            h.name,
                            e.config
                        );
                    }
                }
                assert!(
                    e.fresh.is_empty() || e.fresh.contains("{ITEM}"),
                    "{}: a fresh {} must place the item",
                    h.name,
                    e.config
                );
            }
            for c in h.clis() {
                let argv = c.add.iter().chain(c.remove).chain([&c.value]);
                for arg in argv {
                    for forbidden in ["http://", "https://", "api_key", "ANAMN_API_KEY", "token="] {
                        assert!(
                            !arg.contains(forbidden),
                            "{}: {} must not write {forbidden}",
                            h.name,
                            c.program
                        );
                    }
                }
                assert!(
                    c.add.contains(&"{NAME}") && c.add.contains(&"{VALUE}"),
                    "{}: add names the server and passes its value",
                    h.name
                );
                assert!(
                    c.remove.contains(&"{NAME}"),
                    "{}: remove names the server",
                    h.name
                );
            }
            assert!(
                !h.note.is_empty(),
                "{}: a note says what is left to do",
                h.name
            );
        }
        let desktop = if cfg!(target_os = "macos") {
            "claude-desktop, "
        } else {
            ""
        };
        assert_eq!(
            known(),
            format!(
                "hermes, pi, omp, opencode, claude, claude-plugin, {desktop}grok, cursor, agy, dsh, launchd, systemd"
            )
        );
    }

    /// The usage skill cannot drift from the CLI (#306): every `anamn` line
    /// in it parses, and its frontmatter is one the hosts accept (pi's
    /// rules: a lowercase name of at most 64 characters, a description of at
    /// most 1024).
    #[test]
    fn the_usage_skill_names_only_what_the_cli_takes() {
        use clap::Parser;
        let body = recipes::SKILL_MD;
        let front = body
            .strip_prefix("---\n")
            .and_then(|rest| rest.split_once("\n---\n"))
            .map(|(front, _)| front)
            .expect("frontmatter");
        let field = |key: &str| {
            front
                .lines()
                .find_map(|l| l.strip_prefix(&format!("{key}: ")))
                .unwrap_or_else(|| panic!("{key} is missing"))
        };
        let name = field("name");
        assert_eq!(name, "anamn-memory");
        assert!(name.len() <= 64 && name.bytes().all(|b| b.is_ascii_lowercase() || b == b'-'));
        let description = field("description");
        assert!(!description.is_empty() && description.len() <= 1024);
        let mut seen = 0;
        let mut fenced = false;
        for line in body.lines().map(str::trim) {
            if line.starts_with("```") {
                fenced = !fenced;
                continue;
            }
            if !fenced {
                continue;
            }
            assert!(
                line.starts_with("anamn "),
                "a shell block runs anamn: {line}"
            );
            // Split like the shell would for these lines: a `  # ...`
            // comment dropped, words, and double-quoted strings as one word.
            let line = line.split_once("  # ").map_or(line, |(cmd, _)| cmd);
            let mut words = Vec::new();
            let mut rest = line;
            while let Some(c) = rest.chars().next() {
                if c == ' ' {
                    rest = &rest[1..];
                } else if c == '"' {
                    let end = rest[1..].find('"').expect("closing quote") + 1;
                    words.push(rest[1..end].to_string());
                    rest = &rest[end + 1..];
                } else {
                    let end = rest.find(' ').unwrap_or(rest.len());
                    words.push(rest[..end].to_string());
                    rest = &rest[end..];
                }
            }
            if let Err(e) = crate::Cli::try_parse_from(&words) {
                panic!("the skill's `{line}` does not parse: {e}");
            }
            seen += 1;
        }
        assert!(seen >= 6, "the skill shows the commands it names");
        assert!(!body.contains("{HARNESS}"), "one body for every harness");
    }

    /// Install writes a file before the entry naming it, and uninstall can
    /// only undo one splice per config exactly (its sha covers the whole
    /// file), so an entry that names a file names a file step of its own
    /// harness, and no two steps share a path.
    #[test]
    fn every_entry_names_its_own_file_and_no_file_shares_a_path() {
        for h in HARNESSES {
            for e in h.entries() {
                if let Value::AbsPath(file) = e.value {
                    assert!(
                        h.files().any(|f| f.path == file),
                        "{}: {} names {file}, which is not one of its files",
                        h.name,
                        e.config,
                    );
                }
            }
            // Entries may share a config (they splice into it in turn), but
            // a file of ours is written whole, so it shares a path with
            // nothing — and entries sharing a config agree on its format.
            let mut paths: Vec<&str> = Vec::new();
            for path in h.files().map(|f| f.path) {
                assert!(!paths.contains(&path), "{}: two steps write {path}", h.name);
                paths.push(path);
            }
            for e in h.entries() {
                assert!(
                    !paths.contains(&e.config),
                    "{}: {} is both a config and a file of ours",
                    h.name,
                    e.config
                );
                assert!(
                    h.entries()
                        .filter(|o| o.config == e.config)
                        .all(|o| o.format == e.format),
                    "{}: the entries in {} disagree on its format",
                    h.name,
                    e.config
                );
            }
        }
    }

    #[test]
    fn json_and_yaml_items_are_quoted_for_their_format() {
        for h in HARNESSES {
            for e in h.entries() {
                let value = entry_value(h, e).unwrap_or_else(|_| "/tmp/a-recall-file".into());
                assert!(
                    item_text(e, &value).is_some(),
                    "{}: the entry shape must fit the config format",
                    h.name
                );
            }
        }
        let entry = |name: &str| find(name).unwrap().entries().next().unwrap();
        assert_eq!(
            item_text(entry("opencode"), "{}").as_deref(),
            Some("\"anamn\": {}")
        );
        assert_eq!(
            item_text(entry("hermes"), "/tmp/a.py").as_deref(),
            Some("command: \"/tmp/a.py\"")
        );
    }

    /// The plugins frame `hook recall --json` themselves, so each carries
    /// the line `hook recall` frames its own output with (#415).
    #[test]
    fn every_plugin_frames_recall_with_the_same_preamble() {
        let preamble = format!("\"{}\"", crate::commands::hook::RECALL_PREAMBLE);
        for name in ["pi", "omp", "opencode", "dsh"] {
            let carried = find(name)
                .unwrap()
                .files()
                .any(|f| f.body.contains(&preamble) && f.body.contains("${memories}"));
            assert!(carried, "{name}: no file frames recall with {preamble}");
        }
    }

    /// Recall rides in as a hidden custom message, never a rewritten system
    /// prompt (#328): the block changes every turn, and a system prompt that
    /// changes every turn misses the host's prompt cache on every request.
    /// pi 1.3.0 (`BeforeAgentStartEventResult.message`) and omp 18.11.2
    /// (`emitBeforeAgentStart` collects `message`) both take this shape.
    #[test]
    fn the_extension_injects_recall_as_a_message_not_the_system_prompt() {
        for name in ["pi", "omp"] {
            let body = find(name).unwrap().files().next().unwrap().body;
            assert!(
                !body.contains("systemPrompt"),
                "{name}: the extension must not touch the system prompt"
            );
            assert!(
                body.contains(r#"customType: "anamn-context""#)
                    && body.contains("display: false")
                    && body.contains("return { message: {"),
                "{name}: recall is a hidden message"
            );
            // The message stays in the transcript, so a memory already
            // injected this session is skipped until compaction drops it.
            assert!(
                body.contains(r#"["--json", "hook", "recall""#)
                    && body.contains("!injected.has(i.id)")
                    && body.contains(r#"pi.on("session_compact", forgetInjected)"#),
                "{name}: recall skips what this session already holds"
            );
        }
    }

    /// pi and omp get the tools from `anamn mcp` (#291): one server, named
    /// `anamn`, attributed to the harness that runs it, and a valid JSON value
    /// whatever the harness's name.
    #[test]
    fn pi_omp_and_opencode_register_the_anamn_mcp_server() {
        for (name, config, path) in [
            ("pi", "mcp.json", &["mcpServers"][..]),
            ("omp", "mcp.json", &["mcpServers"][..]),
            (
                "opencode",
                "opencode/opencode.jsonc",
                &["mcp", "servers"][..],
            ),
        ] {
            let h = find(name).unwrap();
            let server = h
                .entries()
                .find(|e| matches!(e.wiring, Wiring::Member(p) if p == path))
                .unwrap_or_else(|| panic!("{name}: no MCP server entry"));
            assert_eq!(server.config, config, "{name}");
            let value = entry_value(h, server).unwrap();
            let parsed: serde_json::Value = serde_json::from_str(&value).unwrap();
            // opencode takes the whole argv as `command` and calls the
            // environment `environment`; pi and omp split them.
            let (argv, env) = if name == "opencode" {
                assert_eq!(parsed["type"], "local", "{name}");
                (parsed["command"].clone(), &parsed["environment"])
            } else {
                assert_eq!(parsed["args"], serde_json::json!(["mcp"]), "{name}");
                (serde_json::json!(["anamn", "mcp"]), &parsed["env"])
            };
            assert_eq!(argv, serde_json::json!(["anamn", "mcp"]), "{name}");
            assert_eq!(env["ANAMN_HARNESS"], name, "{name}");
            assert_eq!(
                item_text(server, &value).as_deref(),
                Some(format!("\"anamn\": {value}").as_str())
            );
            let fresh: serde_json::Value =
                serde_json::from_str(&fresh_config(server, &value)).unwrap();
            let held = path.iter().fold(&fresh, |v, k| &v[*k]);
            assert_eq!(held["anamn"], parsed, "{name}");
        }
    }

    /// pi's MCP default is `codemode` (docs/mcp.md, pi 1.3.0): a server's tools
    /// are reachable only through codemode scripts, never declared to the
    /// model. anamn's tools are few and used often, so the pi entry asks for
    /// `direct` (J7, #346). omp 18.11.3 has no such key, so its entry stays
    /// bare.
    #[test]
    fn only_the_pi_server_entry_declares_its_tools_directly() {
        for name in ["pi", "omp"] {
            let h = find(name).unwrap();
            let server = h
                .entries()
                .find(|e| matches!(e.wiring, Wiring::Member(p) if p == ["mcpServers"]))
                .unwrap();
            let parsed: serde_json::Value =
                serde_json::from_str(&entry_value(h, server).unwrap()).unwrap();
            if name == "pi" {
                assert_eq!(parsed["exposure"], "direct");
            } else {
                assert!(
                    parsed.get("exposure").is_none(),
                    "omp takes no exposure key"
                );
            }
        }
    }

    /// Hermes reads its servers from `mcp_servers` in the same config.yaml
    /// its hook is in (#304): one server named `anamn`, run as `anamn mcp`,
    /// attributed to hermes, spliced after the hook entry.
    #[test]
    fn hermes_registers_the_anamn_mcp_server_in_its_config() {
        let h = find("hermes").unwrap();
        let configs: Vec<&str> = h.entries().map(|e| e.config).collect();
        // The recall, capture (#314) and settle (#318) hooks, and the server.
        assert_eq!(configs, ["config.yaml"; 4]);
        let server = h
            .entries()
            .find(|e| matches!(e.wiring, Wiring::Member(p) if p == ["mcp_servers"]))
            .expect("hermes: no MCP server entry");
        assert!(server.format == Format::Yaml);
        let value = entry_value(h, server).unwrap();
        let ours =
            "anamn:\n  command: anamn\n  args:\n    - mcp\n  env:\n    ANAMN_HARNESS: hermes";
        assert_eq!(item_text(server, &value).as_deref(), Some(ours));
        assert_eq!(
            fresh_config(server, &value),
            "mcp_servers:\n  anamn:\n    command: anamn\n    args:\n      - mcp\n    env:\n      ANAMN_HARNESS: hermes\n"
        );
    }

    /// Claude Code's server goes through `claude mcp add-json --scope user`
    /// (#302): one server named `anamn`, run as `anamn mcp`, attributed to
    /// claude, in the user scope `mcpServers` of `.claude.json`.
    #[test]
    fn claude_adds_the_anamn_mcp_server_through_its_cli() {
        let h = find("claude").unwrap();
        let c = h.clis().next().expect("a CLI step");
        assert_eq!((c.program, c.config), ("claude", ".claude.json"));
        assert_eq!(c.path, &["mcpServers"]);
        let value = cli_value(h, c);
        let parsed: serde_json::Value = serde_json::from_str(&value).unwrap();
        assert_eq!(parsed["type"], "stdio");
        assert_eq!(parsed["command"], "anamn");
        assert_eq!(parsed["args"], serde_json::json!(["mcp"]));
        assert_eq!(parsed["env"]["ANAMN_HARNESS"], "claude");
        assert_eq!(
            cli_argv(c.add, &value),
            [
                "mcp",
                "add-json",
                "--scope",
                "user",
                "anamn",
                value.as_str()
            ]
        );
        assert_eq!(
            cli_argv(c.remove, &value),
            ["mcp", "remove", "--scope", "user", "anamn"]
        );
    }

    #[test]
    fn the_marker_is_what_a_foreign_check_looks_for() {
        assert_eq!(MARKER, "anamn");
    }

    /// #425: every harness chooses how the skill's commands run without a
    /// prompt, and the choice is what its steps do. A rule is exactly one
    /// list entry of ours in a config the host rewrites; an exemption gives
    /// its reason; a pending one names its issue; neither has the entry.
    #[test]
    fn every_harness_allows_anamns_commands_or_says_why_not() {
        // grok (#426) keeps its rule in config.toml, a TOML list.
        assert!(
            matches!(recipes::GROK.allow, Allow::Rule("Bash(anamn *)")),
            "grok allows `Bash(anamn *)`"
        );
        assert!(
            recipes::GROK
                .entries()
                .any(|e| is_rule(e) && e.format == Format::Toml),
            "grok's rule is a TOML entry"
        );
        for h in HARNESSES {
            let allowing: Vec<&ConfigEntry> = h.entries().filter(|e| is_rule(e)).collect();
            match h.allow {
                Allow::Rule(rule) => {
                    let [e] = allowing[..] else {
                        panic!("{}: a rule is exactly one allow-list entry", h.name);
                    };
                    assert!(!e.mcp, "{}: the rule is not the opt-in server", h.name);
                    assert!(
                        e.host_rewrites,
                        "{}: the host rewrites the file the rule is in",
                        h.name
                    );
                    assert!(
                        matches!(e.format, Format::Json | Format::Jsonc | Format::Toml),
                        "{}: a list entry is JSON or TOML",
                        h.name
                    );
                    let want = serde_json::Value::String(rule.to_string()).to_string();
                    assert!(
                        matches!(e.value, Value::Json(v) if v == want),
                        "{}: the entry holds exactly {want}",
                        h.name
                    );
                }
                Allow::Exempt(why) => {
                    assert!(!why.trim().is_empty(), "{}: say why", h.name);
                    assert!(allowing.is_empty(), "{}: an exemption has no rule", h.name);
                }
                Allow::Pending(issue) => {
                    assert!(issue.starts_with('#'), "{}: name the issue", h.name);
                    assert!(allowing.is_empty(), "{}: pending has no rule yet", h.name);
                }
            }
        }
    }

    /// #425: a config entry's directory is `Root` or follows the environment,
    /// in the order of the list, else `$HOME/<home>`; every lookup agrees
    /// because they all go through [`config_path`].
    #[test]
    fn a_config_that_moves_with_env_is_found_by_one_helper() {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let h = &recipes::CURSOR;
        let entry = |dir| ConfigEntry {
            config: "cli-config.json",
            dir,
            format: Format::Json,
            wiring: Wiring::Listed(&["permissions", "allow"]),
            value: Value::Json("\"x\""),
            fresh: "",
            beside: &[],
            mcp: false,
            host_rewrites: true,
        };
        let moved = Dir::Env {
            vars: &[("ANAMN_T425_FIRST", ""), ("ANAMN_T425_SECOND", "cursor")],
            home: ".cursor",
        };
        let set = |k: &str, v: Option<&str>| match v {
            // SAFETY: only this test reads these names, and the lock above
            // keeps it to one thread at a time.
            Some(v) => unsafe { std::env::set_var(k, v) },
            None => unsafe { std::env::remove_var(k) },
        };
        let at = |dir| config_path(h, &entry(dir)).expect("path");
        set("ANAMN_T425_FIRST", None);
        set("ANAMN_T425_SECOND", None);
        let under_home = home().expect("home").join(".cursor/cli-config.json");
        assert_eq!(at(moved), under_home, "neither set: under HOME");
        set("ANAMN_T425_SECOND", Some("/xdg"));
        assert_eq!(at(moved), PathBuf::from("/xdg/cursor/cli-config.json"));
        set("ANAMN_T425_FIRST", Some("/first"));
        assert_eq!(
            at(moved),
            PathBuf::from("/first/cli-config.json"),
            "the first variable wins, with its own (empty) suffix"
        );
        set("ANAMN_T425_FIRST", Some(""));
        assert_eq!(
            at(moved),
            PathBuf::from("/xdg/cursor/cli-config.json"),
            "an empty variable is unset"
        );
        set("ANAMN_T425_SECOND", None);
        set("ANAMN_T425_FIRST", None);
        assert_eq!(
            at(Dir::Root),
            path_in(h, "cli-config.json").expect("root"),
            "Root is the harness root"
        );
    }

    /// #425: a rollback after a failed plugin command must not throw away what
    /// `claude plugin …` wrote into the same settings.json meanwhile.
    #[test]
    fn a_rollback_takes_back_our_rule_and_not_what_the_host_wrote() {
        const KEYS: &[&str] = &["permissions", "allow"];
        let dir = std::env::temp_dir().join(format!("anamn-take-back-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let item = "\"Bash(anamn *)\"".to_string();
        let listed = Some((KEYS, item.clone()));
        let host_adds = |text: &str| text.replacen("{", "{\"enabledPlugins\": {\"a\": true},", 1);

        // A file install created, still exactly as written: it goes.
        let made = dir.join("made.json");
        let bytes = "{\"permissions\": {\"allow\": [\"Bash(anamn *)\"]}}".to_string();
        std::fs::write(&made, &bytes).expect("write");
        let create = Patch::Create {
            path: made.clone(),
            bytes: bytes.clone(),
            listed: listed.clone(),
        };
        take_back(&[], &[&create]);
        assert!(!made.exists());

        // The host wrote to it since: the file stays, minus our rule.
        std::fs::write(&made, host_adds(&bytes)).expect("write");
        take_back(&[], &[&create]);
        let left = std::fs::read_to_string(&made).expect("kept");
        assert!(
            left.contains("enabledPlugins") && !left.contains("anamn"),
            "{left}"
        );

        // A file install added to: untouched since, it is put back exactly.
        let before = "{\"permissions\": {\"allow\": [\"a\"]}}".to_string();
        let insert = splice::json_value_list_insert(&before, KEYS, &item).expect("insert");
        let edited = dir.join("edited.json");
        let insert_patch = Patch::Insert {
            path: edited.clone(),
            before: before.clone(),
            insert: insert.clone(),
            listed: listed.clone(),
        };
        std::fs::write(&edited, insert.apply(&before)).expect("write");
        take_back(&[], &[&insert_patch]);
        assert_eq!(std::fs::read_to_string(&edited).expect("file"), before);

        // Written to since: the host's key survives and only our rule goes.
        std::fs::write(&edited, host_adds(&insert.apply(&before))).expect("write");
        take_back(&[], &[&insert_patch]);
        let left = std::fs::read_to_string(&edited).expect("kept");
        assert!(
            left.contains("enabledPlugins") && left.contains("\"a\"") && !left.contains("anamn"),
            "{left}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
