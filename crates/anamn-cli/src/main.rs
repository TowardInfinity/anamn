//! `anamn`: local-first AI-memory CLI (WP1 domain + WP2 context + WP3 portability).
//!
//! Commands: `remember`, `get`, `search`, `history`, `supersede`, `resolve`,
//! `context`, `export`, `import`.
//! Global `--json` prints the versioned envelope
//! `{ "ok", "schema": 1, "data" | "error": { "code", "message" } }`.
//! Exit codes: 0 ok, 2 usage (clap), 1 failure (including `abstain`).

use anamn_core::portable::{self, export_passphrase};
use anamn_core::recommend::{self, CtxError};
use anamn_core::store::{self, Error, NewMemory, Store, WriteResult};
use clap::{Parser, Subcommand};

#[derive(Parser, Debug)]
#[command(name = "anamn", version, about = "Local-first AI-memory CLI")]
struct Cli {
    /// Emit the versioned JSON envelope instead of human-readable output.
    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// Store a new memory.
    Remember {
        /// Body text to remember.
        #[arg(long)]
        text: String,
        /// Facet (repeatable; many can be true).
        #[arg(long = "facet")]
        facets: Vec<String>,
        /// Tag (repeatable).
        #[arg(long = "tag")]
        tags: Vec<String>,
        /// Explicit id (advanced: reusing an existing id records a conflict).
        #[arg(long)]
        id: Option<String>,
    },
    /// Fetch the current version of a memory.
    Get {
        id: String,
    },
    /// Full-text search over current memories.
    Search {
        query: String,
    },
    /// All versions of a memory, oldest first, plus open conflicts.
    History {
        id: String,
    },
    /// Replace a memory's body with a new version (old kept, tombstoned).
    Supersede {
        old: String,
        #[arg(long)]
        text: String,
    },
    /// Resolve a conflict: prefer the conflict id (promote) or the memory
    /// id (keep current).
    Resolve {
        conflict: String,
        #[arg(long)]
        prefer: String,
    },
    /// Pack relevant memories for a question (offline BM25 + recency +
    /// facet boosts; abstains on weak signal).
    Context {
        /// Maximum characters of packed body text.
        #[arg(long, default_value_t = 4000)]
        budget: usize,
        /// The question (words are joined with spaces).
        question: Vec<String>,
    },
    /// Export live memories as an age-encrypted archive (stdout or --out).
    Export {
        /// Write to PATH instead of stdout.
        #[arg(long)]
        out: Option<std::path::PathBuf>,
        /// Write the raw JSON array instead of the encrypted archive.
        #[arg(long)]
        plaintext: bool,
        /// Required acknowledgement for --plaintext (refused without it).
        #[arg(long)]
        confirm: bool,
    },
    /// Import an export file (age-encrypted or plaintext JSON).
    Import {
        path: std::path::PathBuf,
    },
    /// Check the local store and report status (never prints the key).
    Doctor,
    /// Print harness setup snippets. Never writes files (only --dry-run).
    Setup {
        /// Print snippets to stdout and write nothing (required).
        #[arg(long)]
        dry_run: bool,
        /// Claude Code settings snippet.
        #[arg(long)]
        claude: bool,
        /// Codex config snippet.
        #[arg(long)]
        codex: bool,
        /// opencode config snippet.
        #[arg(long)]
        opencode: bool,
        /// Generic MCP-stdio snippet labelled for omp.
        #[arg(long)]
        omp: bool,
        /// Generic MCP-stdio snippet labelled for pi.
        #[arg(long)]
        pi: bool,
        /// Generic MCP-stdio snippet labelled for agy.
        #[arg(long)]
        agy: bool,
        /// Generic MCP client snippet.
        #[arg(long)]
        mcp: bool,
    },
    /// Run the stdio MCP server over the local store (no network).
    Mcp,
    /// Filesystem sync: share origin-device events via a local mailbox dir.
    Sync {
        #[command(subcommand)]
        action: SyncAction,
    },
}

/// Filesystem sync actions (`anamn sync ...`).
#[derive(Subcommand, Debug)]
enum SyncAction {
    /// Show sync state: device id, mailbox URL, pending outbox events.
    Status,
    /// Enable sync with a local mailbox dir URL like
    /// `file:///path/to/mailbox`. Refused on Windows (`unsupported`).
    On {
        /// Mailbox URL, e.g. `file:///path/to/mailbox`.
        url: String,
    },
    /// Disable sync (keeps the stored URL for `status`).
    Off,
    /// Push origin events and pull/apply remote ones now.
    Now,
    /// Write an age-encrypted snapshot of the live set to `--out`
    /// (chunked as `<out>.000`... when over 128 KiB).
    Snapshot {
        /// Snapshot base path, e.g. `/path/to/snap.age`.
        #[arg(long)]
        out: std::path::PathBuf,
    },
    /// Catch up an empty store: import the snapshot at `--from`, drop
    /// the borrowed outbox rows, then pull/apply the mailbox tail.
    CatchUp {
        /// Snapshot base path previously written by `sync snapshot`.
        #[arg(long)]
        from: std::path::PathBuf,
        /// Mailbox URL (stored and enabled when given; else the stored
        /// URL is used when sync is on).
        #[arg(long)]
        mailbox: Option<String>,
    },
}

fn main() {
    let cli = Cli::parse();
    match run(cli) {
        Ok(()) => {}
        Err(Failure { message, code }) => {
            if use_json_flag() {
                print_json(false, &failure_json(&message, &code));
            } else {
                eprintln!("anamn: error [{code}]: {message}");
            }
            std::process::exit(1);
        }
    }
}

/// Failure path needs the `--json` flag after `Cli` moved into `run`;
/// re-read it from argv (cheap, parse-free).
fn use_json_flag() -> bool {
    std::env::args_os().any(|a| a == "--json")
}

struct Failure {
    message: String,
    code: String,
}

impl Failure {
    fn new(e: Error) -> Self {
        Failure {
            code: store::error_code(&e).to_string(),
            message: e.to_string(),
        }
    }
}

fn run(cli: Cli) -> Result<(), Failure> {
    // `setup` never touches the store (and never the filesystem): handle it
    // before any db open so --dry-run provably writes nothing.
    if let Cmd::Setup { dry_run, claude, codex, opencode, omp, pi, agy, mcp } = &cli.cmd {
        if !dry_run {
            return Err(Failure {
                code: "invalid".to_string(),
                message: "invalid: setup only supports --dry-run (it never writes files)"
                    .to_string(),
            });
        }
        let text = setup_text(*claude, *codex, *opencode, *omp, *pi, *agy, *mcp);
        if cli.json {
            print_json(true, &serde_json::json!({"snippets": text}));
        } else {
            println!("{text}");
        }
        return Ok(());
    }
    let path = Store::default_path().map_err(Failure::new)?;
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(Error::from).map_err(Failure::new)?;
        }
    }
    let mut store = Store::open_with_env_key(&path).map_err(Failure::new)?;
    let json = cli.json;

    match cli.cmd {
        Cmd::Remember { text, facets, tags, id } => {
            match store
                .remember(NewMemory {
                    id,
                    body: text,
                    facets,
                    tags,
                    ..Default::default()
                })
                .map_err(Failure::new)?
            {
                WriteResult::Created(mem) => {
                    emit(json, &mem, |m| format!("remembered {} (v{})", m.id, m.version));
                }
                WriteResult::Conflict(c) => {
                    let msg = format!(
                        "conflict {} on {} (current v{} kept); resolve with: anamn resolve {} --prefer <id>",
                        c.id, c.memory_id, c.current_version, c.id
                    );
                    let data = serde_json::json!({"status": "conflict", "conflict": c});
                    emit(json, &data, |_| msg);
                }
            }
        }
        Cmd::Get { id } => {
            let mem = store.get(&id).map_err(Failure::new)?;
            emit(json, &mem, |m| {
                format!(
                    "{} (v{}, facets: {})\n{}",
                    m.id,
                    m.version,
                    m.facets.join(","),
                    m.body
                )
            });
        }
        Cmd::Search { query } => {
            let hits = store.search(&query).map_err(Failure::new)?;
            emit(json, &hits, |h| {
                if h.is_empty() {
                    return "no matches".to_string();
                }
                h.iter()
                    .map(|m| format!("{} (v{}): {}", m.id, m.version, m.body))
                    .collect::<Vec<_>>()
                    .join("\n")
            });
        }
        Cmd::History { id } => {
            let versions = store.history(&id).map_err(Failure::new)?;
            let conflicts = store.open_conflicts(&id).map_err(Failure::new)?;
            let mut lines: Vec<String> = versions
                .iter()
                .map(|m| {
                    format!(
                        "{} v{}{}: {}",
                        m.id,
                        m.version,
                        if m.tombstone { " (replaced)" } else { "" },
                        m.body
                    )
                })
                .collect();
            for c in &conflicts {
                lines.push(format!(
                    "conflict {} (base v{:?}): {}",
                    c.id, c.base_version, c.body
                ));
            }
            let msg = lines.join("\n");
            let data = serde_json::json!({"versions": versions, "open_conflicts": conflicts});
            emit(json, &data, |_| msg);
        }
        Cmd::Supersede { old, text } => {
            let mem = store.supersede(&old, &text).map_err(Failure::new)?;
            emit(json, &mem, |m| format!("superseded {} -> v{}", m.id, m.version));
        }
        Cmd::Resolve { conflict, prefer } => {
            let mem = store.resolve(&conflict, &prefer).map_err(Failure::new)?;
            emit(json, &mem, |m| {
                format!("resolved -> {} v{}: {}", m.id, m.version, m.body)
            });
        }
        Cmd::Export { out, plaintext, confirm } => {
            if plaintext {
                if !confirm {
                    return Err(Failure {
                        code: "invalid".to_string(),
                        message: "invalid: refusing plaintext export without --confirm".to_string(),
                    });
                }
                let text = portable::export_plaintext(&store).map_err(Failure::new)?;
                match out {
                    Some(path) => {
                        std::fs::write(&path, text.as_bytes())
                            .map_err(Error::from)
                            .map_err(Failure::new)?;
                        emit(
                            json,
                            &serde_json::json!({"format": "plaintext", "out": path}),
                            |_| format!("exported plaintext to {}", path.display()),
                        );
                    }
                    // Raw array to stdout; already machine-readable, so
                    // --json adds nothing here.
                    None => println!("{text}"),
                }
            } else {
                let passphrase = export_passphrase().map_err(Failure::new)?;
                let bytes = portable::export_encrypted(&store, &passphrase).map_err(Failure::new)?;
                match out {
                    Some(path) => {
                        let n = bytes.len();
                        std::fs::write(&path, &bytes)
                            .map_err(Error::from)
                            .map_err(Failure::new)?;
                        emit(
                            json,
                            &serde_json::json!({"format": "age", "bytes": n, "out": path}),
                            |_| {
                                format!(
                                    "exported age archive ({} bytes) to {}",
                                    n,
                                    path.display()
                                )
                            },
                        );
                    }
                    None => {
                        if json {
                            return Err(Failure {
                                code: "invalid".to_string(),
                                message: "invalid: --json needs --out for encrypted export"
                                    .to_string(),
                            });
                        }
                        std::io::Write::write_all(&mut std::io::stdout(), &bytes)
                            .map_err(Error::from)
                            .map_err(Failure::new)?;
                    }
                }
            }
        }
        Cmd::Import { path } => {
            let bytes = std::fs::read(&path).map_err(Error::from).map_err(Failure::new)?;
            // Plaintext imports need no key; age imports use ANAMN_TEST_KEY.
            let passphrase = std::env::var("ANAMN_TEST_KEY").unwrap_or_default();
            let report = portable::import_bytes(&mut store, &bytes, &passphrase).map_err(Failure::new)?;
            emit(json, &report, |r| {
                format!("imported {}, conflicts {}", r.imported, r.conflicts)
            });
        }
        Cmd::Doctor => {
            let report = doctor_report(&path, &store).map_err(Failure::new)?;
            emit(json, &report, |r| {
                format!(
                    "db: {}\njournal_mode: {}\nfile_mode: {}\nkey_source: {}\nmemories_live: {}",
                    r.db_path, r.journal_mode, r.file_mode, r.key_source, r.memories_live
                )
            });
        }
        Cmd::Setup { .. } => unreachable!("handled before the store opens"),
        Cmd::Sync { action } => match action {
            SyncAction::Status => {
                let report = serde_json::json!({
                    "device_id": store.device_id().map_err(Failure::new)?,
                    "enabled": store.sync_enabled().map_err(Failure::new)?,
                    "url": store.sync_url().map_err(Failure::new)?,
                    "pending": store.outbox_pending().map_err(Failure::new)?.len(),
                });
                emit(json, &report, |r| {
                    format!(
                        "device: {}\nenabled: {}\nurl: {}\npending: {}",
                        r["device_id"].as_str().unwrap_or("?"),
                        r["enabled"],
                        r["url"].as_str().unwrap_or("(none)"),
                        r["pending"]
                    )
                });
            }
            SyncAction::On { url } => {
                if !anamn_sync::sync_allowed() {
                    return Err(Failure {
                        code: "unsupported".to_string(),
                        message: "unsupported: sync on is refused on Windows (local-only there)"
                            .to_string(),
                    });
                }
                let dir = anamn_sync::mailbox_dir_from_url(&url).map_err(Failure::new)?;
                std::fs::create_dir_all(&dir).map_err(Error::from).map_err(Failure::new)?;
                store.set_sync_url(&url).map_err(Failure::new)?;
                store.set_sync_enabled(true).map_err(Failure::new)?;
                let report = serde_json::json!({"enabled": true, "url": url});
                emit(json, &report, |_| format!("sync on {url}"));
            }
            SyncAction::Off => {
                store.set_sync_enabled(false).map_err(Failure::new)?;
                let report = serde_json::json!({
                    "enabled": false,
                    "url": store.sync_url().map_err(Failure::new)?,
                });
                emit(json, &report, |_| "sync off".to_string());
            }
            SyncAction::Now => {
                let url = store.sync_url().map_err(Failure::new)?;
                let Some(url) = url else {
                    return Err(Failure {
                        code: "invalid".to_string(),
                        message: "invalid: sync is not on (run: anamn sync on file:///.../mailbox)"
                            .to_string(),
                    });
                };
                if !store.sync_enabled().map_err(Failure::new)? {
                    return Err(Failure {
                        code: "invalid".to_string(),
                        message: "invalid: sync is off (run: anamn sync on file:///.../mailbox)"
                            .to_string(),
                    });
                }
                let dir = anamn_sync::mailbox_dir_from_url(&url).map_err(Failure::new)?;
                let report = anamn_sync::sync_now(&mut store, &dir).map_err(Failure::new)?;
                emit(json, &report, |r| {
                    format!(
                        "sync now: pushed {} pulled {} applied {} ({})",
                        r.pushed, r.pulled, r.applied, r.mailbox
                    )
                });
            }
            SyncAction::Snapshot { out } => {
                let passphrase = portable::export_passphrase().map_err(Failure::new)?;
                let bytes =
                    portable::export_encrypted(&store, &passphrase).map_err(Failure::new)?;
                let report =
                    anamn_sync::write_snapshot(&bytes, &out).map_err(Failure::new)?;
                emit(json, &report, |r| {
                    format!(
                        "snapshot {} ({} bytes, {} chunk{})",
                        r.out,
                        r.bytes,
                        r.chunks,
                        if r.chunks == 1 { "" } else { "s" }
                    )
                });
            }
            SyncAction::CatchUp { from, mailbox } => {
                let bytes = anamn_sync::read_snapshot(&from).map_err(Failure::new)?;
                // Snapshots are always age-encrypted; the passphrase is
                // ANAMN_TEST_KEY like every other export on this VM.
                let passphrase = portable::export_passphrase().map_err(Failure::new)?;
                let import =
                    portable::import_bytes(&mut store, &bytes, &passphrase).map_err(Failure::new)?;
                // Snapshot contents came from elsewhere: drop the borrowed
                // outbox rows so this device never re-uploads them.
                store.clear_outbox().map_err(Failure::new)?;
                if let Some(url) = mailbox {
                    let dir =
                        anamn_sync::mailbox_dir_from_url(&url).map_err(Failure::new)?;
                    std::fs::create_dir_all(&dir).map_err(Error::from).map_err(Failure::new)?;
                    store.set_sync_url(&url).map_err(Failure::new)?;
                    store.set_sync_enabled(true).map_err(Failure::new)?;
                }
                // Mailbox tail: stored URL when sync is on, else nothing.
                let (pulled, applied) =
                    match store.sync_url().map_err(Failure::new)? {
                        Some(url) if store.sync_enabled().map_err(Failure::new)? => {
                            let dir = anamn_sync::mailbox_dir_from_url(&url)
                                .map_err(Failure::new)?;
                            anamn_sync::pull_apply(&mut store, &dir).map_err(Failure::new)?
                        }
                        _ => (0, 0),
                    };
                let report = serde_json::json!({
                    "imported": import.imported,
                    "conflicts": import.conflicts,
                    "pulled": pulled,
                    "applied": applied,
                });
                emit(json, &report, |_| {
                    format!(
                        "catch-up: imported {} conflicts {} pulled {} applied {}",
                        import.imported, import.conflicts, pulled, applied
                    )
                });
            }
        },
        Cmd::Mcp => {
            anamn_mcp::serve(&mut store, std::io::stdin().lock(), std::io::stdout())
                .map_err(Failure::new)?;
        }
        Cmd::Context { budget, question } => {
            if budget == 0 {
                return Err(Failure {
                    code: "invalid".to_string(),
                    message: "invalid: budget must be > 0".to_string(),
                });
            }
            match recommend::context(&store, &question.join(" "), budget) {
                Ok(pack) => emit(json, &pack, |p| {
                    if p.items.is_empty() {
                        return format!("no memories fit within {budget} chars");
                    }
                    let mut out: Vec<String> = p.items.iter().map(|i| i.memory.body.clone()).collect();
                    out.push(format!("---\n{}/{} chars", p.used_chars, p.budget));
                    out.join("\n")
                }),
                Err(CtxError::Abstain(reason)) => {
                    return Err(Failure {
                        code: "abstain".to_string(),
                        message: format!("abstain: {reason}"),
                    });
                }
                Err(CtxError::Store(e)) => return Err(Failure::new(e)),
            }
        }
    }
    Ok(())
}

/// `doctor` report. The key source is the env var *name* only: the key
/// material itself never appears here.
#[derive(serde::Serialize)]
struct DoctorReport {
    db_path: String,
    journal_mode: String,
    file_mode: String,
    key_source: String,
    memories_live: usize,
}

fn doctor_report(path: &std::path::Path, store: &Store) -> Result<DoctorReport, Error> {
    #[cfg(unix)]
    let file_mode = {
        use std::os::unix::fs::PermissionsExt;
        format!("{:o}", std::fs::metadata(path)?.permissions().mode() & 0o777)
    };
    #[cfg(not(unix))]
    let file_mode = "n/a".to_string();
    Ok(DoctorReport {
        db_path: path.display().to_string(),
        journal_mode: store.journal_mode()?,
        file_mode,
        key_source: anamn_core::store::TEST_KEY_ENV.to_string(),
        memories_live: store.list_live()?.len(),
    })
}

/// Harness setup snippets. Pure strings: `setup` prints them and writes
/// nothing. `mcp` is the generic MCP-stdio stanza; the others target a
/// harness config file named in the header (adapt paths as needed).
fn setup_text(
    claude: bool,
    codex: bool,
    opencode: bool,
    omp: bool,
    pi: bool,
    agy: bool,
    mcp: bool,
) -> String {
    const MCP_GENERIC: &str = "# generic MCP client: add to your MCP config file\n\
        {\n  \"mcpServers\": {\n    \"anamn\": { \"command\": \"anamn\", \"args\": [\"mcp\"] }\n  }\n}";
    const CLAUDE: &str = "# target: .claude/settings.json\n\
        {\n  \"mcpServers\": {\n    \"anamn\": { \"command\": \"anamn\", \"args\": [\"mcp\"] }\n  }\n}\n\
        # optional session hook: anamn context --budget 4000 \"$PROMPT\"";
    const CODEX: &str = "# target: ~/.codex/config.toml\n\
        [mcp_servers.anamn]\ncommand = \"anamn\"\nargs = [\"mcp\"]";
    const OPENCODE: &str = "# target: opencode.json\n\
        {\n  \"$schema\": \"https://opencode.ai/config.json\",\n  \
        \"mcp\": {\n    \"anamn\": { \"type\": \"local\", \"command\": [\"anamn\", \"mcp\"], \"enabled\": true }\n  }\n}";
    const OMP: &str = "# omp: generic MCP-stdio stanza, adapt to your omp config\n\
        { \"command\": \"anamn\", \"args\": [\"mcp\"] }";
    const PI: &str = "# pi: generic MCP-stdio stanza, adapt to your pi config\n\
        { \"command\": \"anamn\", \"args\": [\"mcp\"] }";
    const AGY: &str = "# agy: generic MCP-stdio stanza, adapt to your agy config\n\
        { \"command\": \"anamn\", \"args\": [\"mcp\"] }";
    const HOOK: &str = "# capture hook (any shell): anamn remember --text \"...\" --facet global";

    let selected = [
        (claude, "claude", CLAUDE),
        (codex, "codex", CODEX),
        (opencode, "opencode", OPENCODE),
        (omp, "omp", OMP),
        (pi, "pi", PI),
        (agy, "agy", AGY),
        (mcp, "mcp", MCP_GENERIC),
    ];
    let any = selected.iter().any(|(on, _, _)| *on);
    let mut out = Vec::new();
    for (on, name, body) in selected {
        if on || !any {
            out.push(format!("## {name}\n{body}"));
        }
    }
    out.push(HOOK.to_string());
    out.join("\n\n")
}

fn emit<T: serde::Serialize>(json: bool, data: &T, human: impl FnOnce(&T) -> String) {    if json {
        print_json(true, data);
    } else {
        println!("{}", human(data));
    }
}

fn print_json<T: serde::Serialize>(ok: bool, data: &T) {
    let envelope = if ok {
        serde_json::json!({"ok": true, "schema": store::SCHEMA_VERSION, "data": data})
    } else {
        serde_json::json!({"ok": false, "schema": store::SCHEMA_VERSION, "error": data})
    };
    println!("{}", serde_json::to_string(&envelope).unwrap());
}

fn failure_json(message: &str, code: &str) -> serde_json::Value {
    serde_json::json!({"code": code, "message": message})
}
