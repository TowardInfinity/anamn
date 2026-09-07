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

fn emit<T: serde::Serialize>(json: bool, data: &T, human: impl FnOnce(&T) -> String) {
    if json {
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
