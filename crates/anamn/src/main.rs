//! `anamn`: local-first AI-memory CLI (WP1 domain + WP2 context + WP3 portability).
//!
//! Commands: `remember`, `get`, `search`, `history`, `supersede`, `resolve`,
//! `context`, `export`, `import`.
//! Global `--json` prints the versioned envelope
//! `{ "ok", "schema": 1, "data" | "error": { "code", "message" } }`.
//! Exit codes: 0 ok, 1 failure, 2 usage (clap), 3 abstained
//! (`context` weak signal: no matches, not a failure).

use anamn_core::keystore::SecretStore;
use anamn_core::portable::{self, export_passphrase};
use anamn_core::recommend::{self, CtxError};
use anamn_core::scrub::ScrubMode;
use anamn_core::store::{self, Error, NewMemory, Store, WriteResult};
use clap::{Parser, Subcommand};

mod config;
mod dash;
mod extract;
mod import_hermes;
mod import_md;
mod judge;
mod notes;
mod semantic;
mod update;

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
        /// Harness writing this memory (claude, codex, opencode, omp, pi,
        /// agy, or custom). Overrides `ANAMN_HARNESS`. Recorded in
        /// provenance for trust ranking; self-asserted, never auth.
        #[arg(long)]
        harness: Option<String>,
        /// Session id within the harness (free string). Overrides
        /// `ANAMN_SESSION`. Recorded alongside harness, same caveat.
        #[arg(long)]
        session: Option<String>,
        /// Validity window start: unix seconds, or a duration from now
        /// like `7d`/`12h`. Optional.
        #[arg(long)]
        valid_from: Option<String>,
        /// Validity window end (expiry): unix seconds, or a duration from
        /// now like `30d`. Once it passes, `review`/`maintain` list the
        /// memory as expired validity. Optional.
        #[arg(long)]
        valid_until: Option<String>,
        /// Opt-in secret scrub: rewrite known token shapes (`redact`,
        /// the default) or refuse the write (`block`). Omit to store
        /// the body as-is. Only the matched pattern labels are reported.
        #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "redact")]
        scrub: Option<String>,
    },
    /// Import markdown files as memories (symlinks never followed).
    ImportMd {
        /// Files or directories to import (directories walk for *.md).
        paths: Vec<std::path::PathBuf>,
        /// Facet (repeatable; defaults to `project` when omitted).
        #[arg(long = "facet")]
        facets: Vec<String>,
        /// Tag (repeatable).
        #[arg(long = "tag")]
        tags: Vec<String>,
        /// Vault root: when specified, memories compute stable IDs and provenance
        /// from vault-relative POSIX paths, making IDs consistent across OSes.
        #[arg(long)]
        vault: Option<std::path::PathBuf>,
        /// Print what would import; write nothing.
        #[arg(long)]
        dry_run: bool,
        /// Opt-in secret scrub (`redact` default, or `block`). Blocked
        /// files are skipped and reported; omit to store bodies as-is.
        #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "redact")]
        scrub: Option<String>,
        /// Import each file as one memory even when it has headings.
        /// Default splits structured files on ATX headings above 1200
        /// bytes, one memory per section with stable per-section ids.
        #[arg(long)]
        no_split: bool,
    },
    /// Quarantine-import Hermes L1 (`MEMORY.md`/`USER.md`) and/or OMH
    /// records. Rows land quarantined; `promote` before `context` sees them.
    ImportHermes {
        /// Hermes L1 store: a `MEMORY.md`/`USER.md` file, or a directory
        /// holding them.
        #[arg(long)]
        l1: Option<std::path::PathBuf>,
        /// OMH records directory (`*.json`).
        #[arg(long)]
        omh: Option<std::path::PathBuf>,
        /// Print what would import; write nothing.
        #[arg(long)]
        dry_run: bool,
        /// Include volatile-retention OMH records (skipped by default).
        #[arg(long)]
        include_volatile: bool,
        /// Opt-in secret scrub (`redact` default, or `block`).
        #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "redact")]
        scrub: Option<String>,
    },
    /// Opt-in Hermes turn capture: drops cron/subagent/flush turns and stores
    /// `primary` turns as quarantined experience rows (`promote` to use).
    CaptureTurn {
        /// User turn text.
        #[arg(long)]
        user: String,
        /// Assistant turn text (optional).
        #[arg(long)]
        assistant: Option<String>,
        /// Session id within the harness.
        #[arg(long)]
        session: Option<String>,
        /// Hermes `agent_context`: `primary` (default), `cron`, `subagent`,
        /// or `flush`. Anything but `primary` is dropped and counted.
        #[arg(long, default_value = "primary")]
        agent_context: String,
        /// Opt-in secret scrub (`redact` default, or `block`).
        #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "redact")]
        scrub: Option<String>,
    },
    /// Fetch the current version of a memory.
    Get {
        id: String,
        /// Include linked neighbors (`{"memory":…, "linked":[…]}`).
        #[arg(long)]
        linked: bool,
    },
    /// Full-text search over current memories.
    Search {
        query: String,
        /// Show results as of this unix timestamp (time travel).
        #[arg(long)]
        as_of: Option<i64>,
        /// Prefer this harness's rows within each trust tier.
        /// Defaults to `ANAMN_HARNESS` when set.
        #[arg(long)]
        prefer_harness: Option<String>,
        /// Maximum rows to return (default 50). `*` returns the whole
        /// live set and ignores `--limit`/`--offset`. `--json` reports
        /// `total`/`truncated`.
        #[arg(long, default_value_t = 50)]
        limit: usize,
        /// Skip this many ranked rows before returning (paging).
        /// Ignored by `*`, which returns the whole live set.
        #[arg(long, default_value_t = 0)]
        offset: usize,
        /// Blend a recency decay into the ranking: halves a row's recency
        /// weight every DAYS. Off by default (0), which keeps today's
        /// pure-BM25 order byte-identical.
        #[arg(long, default_value_t = 0.0)]
        recency_half_life: f64,
    },
    /// All versions of a memory, oldest first, plus open conflicts.
    History {
        id: String,
        /// Show versions created at or before this unix timestamp.
        #[arg(long)]
        as_of: Option<i64>,
    },
    /// Replace a memory's body with a new version (old kept, tombstoned).
    Supersede {
        old: String,
        #[arg(long)]
        text: String,
        /// New validity window start: unix seconds, or a duration from now
        /// (`7d`/`12h`). Omit to carry the current window over.
        #[arg(long)]
        valid_from: Option<String>,
        /// New validity window end (expiry): unix seconds, or a duration
        /// from now. Omit to carry the current window over.
        #[arg(long)]
        valid_until: Option<String>,
    },
    /// Resolve a conflict: `--promote` takes the attempted body as a new
    /// current version, `--keep` dismisses the attempt.
    Resolve {
        conflict: String,
        /// Promote the conflicting attempt to a new current version.
        #[arg(long, conflicts_with = "keep")]
        promote: bool,
        /// Keep the version that is already current and dismiss the attempt.
        #[arg(long, conflicts_with = "promote")]
        keep: bool,
    },
    /// Lift a memory out of quarantine (trust becomes user-tier, local
    /// only). Use after reviewing an import or foreign row. `--drop`
    /// removes the promotion again.
    Promote {
        id: String,
        #[arg(long)]
        drop: bool,
    },
    /// Record local retrieval feedback for a memory (never synced):
    /// `up`, `down`, or `clear`.
    Feedback {
        id: String,
        /// up | down | clear
        action: String,
    },
    /// Record a typed edge between two memories (both must exist).
    /// Relations: follows (temporal chain), relates, duplicates
    /// (feeds maintain proposals). Edges queue sync events and
    /// converge across devices.
    Link {
        from: String,
        to: String,
        /// Edge relation (default relates).
        #[arg(long, default_value = "relates")]
        as_: String,
    },
    /// Remove edges between two memories (both directions). With
    /// `--as`, only that relation. Idempotent. Queues sync events
    /// like `link`, so removals converge across devices.
    Unlink {
        from: String,
        to: String,
        #[arg(long, value_name = "REL")]
        as_: Option<String>,
    },
    /// List stale review candidates (untouched-old, expired validity,
    /// long-open conflicts), oldest first. Keep is the default (do
    /// nothing); `--drop <id>` tombstones one memory (recoverable via
    /// history + supersede, never deleted).
    Review {
        /// Age in days past which untouched memories count as stale.
        #[arg(long, default_value_t = 90)]
        older_than: u64,
        /// Tombstone one candidate memory by id. Memory ids only:
        /// conflicts surface here for explicit `resolve`, and an
        /// unknown id fails `not-found` with nothing written.
        #[arg(long)]
        drop: Option<String>,
    },
    /// Propose deterministic maintenance (near-duplicate pairs, expired
    /// validity, conflict nudges). Dry-run prints by default; `--apply`
    /// tombstones the proposed drop ids (nudges are surface-only).
    Maintain {
        /// Age in days past which untouched memories count as stale.
        #[arg(long, default_value_t = 90)]
        older_than: u64,
        /// Execute the proposed drops (default prints without writing).
        #[arg(long)]
        apply: bool,
        /// Ask a local model for verdicts on duplicate pairs (Apple FM,
        /// then Ollama, auto-discovered; explicit `--provider` wins).
        /// Deterministic proposals always run first; rejected pairs are
        /// excluded from `--apply`. Never a default: pass the flag.
        #[arg(long)]
        with_llm: bool,
        /// Judge provider: apple-fm, ollama, opencode-zen, openrouter, or
        /// openai-compatible. Cloud presets send candidate text off-device.
        #[arg(long)]
        provider: Option<String>,
        /// Judge model (default: first discovered local model, else
        /// `ANAMN_MAINTAIN_MODEL`).
        #[arg(long)]
        model: Option<String>,
        /// Wire protocol for a cloud judge: `chat` (default) or
        /// `responses`. Explicit; never inferred from the model name.
        #[arg(long)]
        protocol: Option<String>,
        /// Prune old rows instead of proposing maintenance: keep the newest
        /// `--keep-versions` versions per id and drop resolved conflicts /
        /// `sync_applied` rows older than `--older-than`. Dry-run unless
        /// `--apply`.
        #[arg(long)]
        prune: bool,
        /// Versions to keep per memory id when pruning.
        #[arg(long, default_value_t = 10)]
        keep_versions: usize,
    },
    /// Pack relevant memories for a question (offline BM25 + recency +
    /// facet boosts; abstains on weak signal).
    Context {
        /// Maximum characters of packed body text.
        #[arg(long, default_value_t = 4000)]
        budget: usize,
        /// The question (words are joined with spaces).
        question: Vec<String>,
        /// Pack over the live set as of this unix timestamp.
        #[arg(long)]
        as_of: Option<i64>,
        /// Boost this harness's rows within each trust tier.
        /// Defaults to `ANAMN_HARNESS` when set.
        #[arg(long)]
        prefer_harness: Option<String>,
        /// Pack only memories carrying this entity (explicit alias or an
        /// `entity:<name>` tag). The question is ignored in this mode.
        #[arg(long)]
        entity: Option<String>,
        /// Optional embeddings endpoint (OpenAI-compatible `/embeddings`
        /// shape). Enables the semantic arm; on failure it falls back to BM25.
        #[arg(long)]
        semantic: Option<String>,
        /// Bodies embedded per `--semantic` call (default 200). Raise it to
        /// widen recall; the JSON reports how many were actually embedded.
        #[arg(long, default_value_t = recommend::SEMANTIC_CANDIDATE_CAP)]
        semantic_candidates: usize,
        /// Model name sent to the embeddings endpoint (optional).
        #[arg(long)]
        semantic_model: Option<String>,
    },
    /// List canonical entity names, or map a memory to one:
    /// `entity <name> <id>` adds an explicit alias (`--drop` removes it).
    Entity {
        /// Canonical entity name (omit `name` and `id` to list all).
        name: Option<String>,
        /// Memory id to alias to `name`.
        id: Option<String>,
        /// Remove the alias instead of adding it.
        #[arg(long)]
        drop: bool,
    },
    /// Reflect over the bank: read a context pack (or explicit ids) and, with
    /// a provider, write one quarantined `observation` linked to the sources.
    /// Without a provider it prints the pack and writes nothing.
    Reflect {
        /// Question to build the source pack from (ignored with `--ids`).
        question: Vec<String>,
        /// Explicit source ids (repeatable or comma-separated).
        #[arg(long = "ids", value_delimiter = ',')]
        ids: Vec<String>,
        /// Budget for the source pack.
        #[arg(long, default_value_t = 4000)]
        budget: usize,
        #[arg(long)]
        provider: Option<String>,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        base_url: Option<String>,
        /// Wire protocol: `chat` (default) or `responses`. Explicit; never
        /// inferred from the model name.
        #[arg(long)]
        protocol: Option<String>,
        /// Print the resolved settings and the endpoint that would be
        /// called, then exit without sending anything.
        #[arg(long)]
        dry_run: bool,
        /// Add an opt-in `evidence` block to `--json`: the source ids,
        /// versions, sizes and a short quote for each. Default off, so the
        /// default output is unchanged.
        #[arg(long)]
        evidence: bool,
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
    /// Write a deterministic MEMORY.md projection of the live set
    /// (agent session-start file). Stdout by default; `--out` writes
    /// a file (`--json` needs `--out`, like encrypted export).
    ExportMd {
        /// Write to PATH instead of stdout.
        #[arg(long)]
        out: Option<std::path::PathBuf>,
        /// Opt-in secret scrub of the exported markdown (`redact`
        /// default, or `block`). Off by default: `export` is a faithful
        /// encrypted backup and never scrubs, but a shared MEMORY.md can
        /// be cleaned.
        #[arg(long, value_name = "MODE", num_args = 0..=1, default_missing_value = "redact")]
        scrub: Option<String>,
    },
    /// Import an export file (age-encrypted or plaintext JSON).
    Import { path: std::path::PathBuf },
    /// Create the local store. Bootstraps the DB key on first run (generates + stores + confirms recovery). Optional --sync URL or invite; omit = local only.
    Init {
        /// Worker URL (`https://…`) or invite (`anamn-sync:1|…`). Skip = local.
        #[arg(long)]
        sync: Option<String>,
    },
    /// Distill text or a note file with an optional LLM. remember/search/context never call this.
    Extract {
        /// Raw text to distill (mutually exclusive with --file).
        #[arg(long)]
        text: Option<String>,
        /// Path to a markdown note to read and distill into a memory.
        #[arg(long)]
        file: Option<std::path::PathBuf>,
        #[arg(long)]
        provider: Option<String>,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        base_url: Option<String>,
        /// Wire protocol: `chat` (default) or `responses`. Explicit; never
        /// inferred from the model name.
        #[arg(long)]
        protocol: Option<String>,
        /// Print the resolved settings and the endpoint that would be
        /// called, then exit without sending anything.
        #[arg(long)]
        dry_run: bool,
    },
    /// Show resolved config path (never prints secrets).
    ConfigPath,
    /// Local dashboard on 127.0.0.1 only (same key as the CLI).
    Dash {
        /// Bind address. Only loopback: 127.0.0.1, localhost, or ::1.
        #[arg(long, default_value = "127.0.0.1")]
        bind: String,
        /// TCP port. 0 = ephemeral (tests).
        #[arg(long, default_value_t = 7431)]
        port: u16,
        /// Require this token on every route (or `ANAMN_DASH_TOKEN`).
        /// Pass `--token` with no value to mint a random one and print it.
        #[arg(long, num_args = 0..=1, default_missing_value = "")]
        token: Option<String>,
    },
    /// Check the local store and report status (never prints the key).
    Doctor {
        /// Also run read-only vault-side note checks under DIR.
        #[arg(long, value_name = "DIR")]
        vault: Option<std::path::PathBuf>,
        /// Rebuild the full-text index from the live rows, then report.
        #[arg(long)]
        rebuild_fts: bool,
    },
    /// Rewrite SQLCipher key material (`anamn key rekey`).
    Key {
        #[command(subcommand)]
        action: KeyAction,
    },
    /// Print or write harness setup snippets (CLI hooks, never MCP).
    Setup {
        /// Print snippets to stdout and write nothing.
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
        /// Shell snippet labelled for omp.
        #[arg(long)]
        omp: bool,
        /// Shell snippet labelled for pi.
        #[arg(long)]
        pi: bool,
        /// Shell snippet labelled for agy.
        #[arg(long)]
        agy: bool,
        /// Hermes hook snippet (CLI hook; does not occupy `memory.provider`).
        #[arg(long)]
        hermes: bool,
    },
    /// Programmatic harness hooks (W4, #206): a pre-turn injector that
    /// never breaks a turn, plus the wrapper that calls it.
    Hook {
        #[command(subcommand)]
        action: HookAction,
    },
    /// Print a shell completion script for the whole command tree.
    Completions {
        /// bash | zsh | fish
        shell: String,
    },
    /// Self-update from signed release artifacts (or just check).
    Update {
        /// Only report current vs latest; download nothing.
        #[arg(long)]
        check: bool,
        /// Apply the update without further prompting.
        #[arg(long)]
        yes: bool,
        /// Install a specific mirror tag (e.g. `anamn-v0.2.0-1`).
        #[arg(long)]
        version: Option<String>,
        /// Install the new binary into DIR instead of replacing us.
        #[arg(long)]
        dir: Option<std::path::PathBuf>,
    },
    /// Sync via a mailbox: a local dir (`file:///...`) or a Worker
    /// (`https://...`); invite/enroll/devices/revoke are HTTPS-only.
    Sync {
        #[command(subcommand)]
        action: SyncAction,
    },
    /// Obsidian vault note scaffolding and template operations.
    Notes {
        #[command(subcommand)]
        action: NotesAction,
    },
}

/// Note operations under `anamn notes ...`.
#[derive(Subcommand, Debug)]
enum NotesAction {
    /// Initialize standard project note folders (decisions, flow, refs, notes).
    Init {
        /// Target directory under vault (e.g. `Notes/Tech/Side Project/foo` or vault root).
        dir: std::path::PathBuf,
        /// Project name (defaults to dir name).
        #[arg(long)]
        project: Option<String>,
    },
    /// Create a new compliant markdown note under vault.
    New {
        /// Note type: decision, flow, ref, or note.
        note_type: notes::NoteType,
        /// Note title.
        title: String,
        /// Vault root directory.
        #[arg(long)]
        vault: std::path::PathBuf,
        /// Project name (defaults to 'project').
        #[arg(long)]
        project: Option<String>,
        /// Facet (repeatable; defaults to note type standard).
        #[arg(long = "facet")]
        facets: Vec<String>,
        /// Tag (repeatable; project name added automatically).
        #[arg(long = "tag")]
        tags: Vec<String>,
    },
    /// Link existing memory IDs into an Obsidian note's frontmatter and pointer fence.
    Link {
        /// Note path (relative to vault or absolute).
        note: std::path::PathBuf,
        /// Memory IDs to add (repeatable or space-separated).
        ids: Vec<String>,
        /// Vault root directory.
        #[arg(long)]
        vault: std::path::PathBuf,
    },
}

/// Sync actions (`anamn sync ...`): `file://` dir or `https://` Worker mailbox.
#[derive(Subcommand, Debug)]
enum SyncAction {
    /// Show sync state: device id, mailbox URL, pending outbox events.
    Status,
    /// Enable sync with a mailbox URL: `file:///path/to/mailbox`
    /// or a Worker `https://...`. Refused on Windows (`unsupported`).
    On {
        /// Mailbox URL: `file:///path/to/mailbox` or `https://...` Worker.
        url: String,
    },
    /// Disable sync (keeps the stored URL for `status`).
    Off,
    /// Push origin events and pull/apply remote ones now.
    Now,
    /// Print a pasteable HTTPS invite (`anamn-sync:1|url|token|key`).
    Invite,
    /// Accept a pasteable HTTPS invite on this device.
    Accept {
        /// Invite string from `anamn sync invite`.
        invite: String,
    },
    /// Write an age-encrypted snapshot of the live set to `--out`
    /// (chunked as `<out>.000`... when over 128 KiB).
    Snapshot {
        /// Snapshot base path, e.g. `/path/to/snap.age`.
        #[arg(long)]
        out: std::path::PathBuf,
    },
    /// Enroll this device in the mailbox allowlist (P7). First enroll
    /// activates enforcement: enroll every keeper in one pass, then
    /// removed devices get 403 on push/pull. Idempotent.
    Enroll,
    /// List enrolled mailbox devices (empty = shared-token mode).
    Devices,
    /// Revoke a device id from the mailbox allowlist. Its pushes and
    /// pulls then fail 403; its stale local data is unstoppable (on
    /// its disk) but it reads/writes nothing new. Idempotent.
    Revoke {
        /// Device id to remove (see `sync devices`).
        device_id: String,
    },
    /// Catch up a store: import the snapshot at `--from`, ack the
    /// borrowed outbox rows it queued (local rows stay queued), then
    /// pull/apply the mailbox tail.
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

/// Harness hook actions (`anamn hook ...`).
#[derive(Subcommand, Debug)]
enum HookAction {
    /// Print the packed memory for a turn prompt as plain text: the
    /// injector a harness hook runs before the provider call. Abstains —
    /// and swallows every failure — as an empty output with exit 0, so a
    /// turn is never broken (missing key, corrupt store, dead endpoint).
    Recall {
        /// Character budget for the injected pack.
        #[arg(long, default_value_t = 1200)]
        budget: usize,
        /// The turn prompt (or the latest user message). Read from stdin
        /// when omitted.
        question: Vec<String>,
    },
    /// Print a wrapper that runs `hook recall` before each turn.
    Install {
        /// Emit the Hermes-shaped wrapper.
        #[arg(long)]
        hermes: bool,
    },
}

/// Mint a random dash token (32 CSPRNG bytes, base64url). Fails loudly
/// rather than falling back to a guessable value.
fn mint_dash_token() -> Result<String, Error> {
    use base64::Engine as _;
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| {
        Error::Io(std::io::Error::other(format!(
            "dash: cannot get randomness: {e}"
        )))
    })?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes))
}

/// P4f (#173): the `--dry-run` envelope for an LLM path. Shows the
/// resolved endpoint and protocol and whether a key is present — never
/// the key, never a request.
fn extract_dry_run(settings: &config::ExtractSettings, input_chars: usize) -> serde_json::Value {
    serde_json::json!({
        "dry_run": true,
        "provider": settings.provider,
        "model": settings.model,
        "base_url": settings.base_url,
        "protocol": settings.protocol.name(),
        "endpoint": extract::endpoint(settings),
        "api_key": if settings.api_key.is_some() { "set" } else { "unset" },
        "input_chars": input_chars,
    })
}

/// The wrapper a harness calls. `hook recall` is silent and safe by
/// construction, so the wrapper only has to forward the prompt.
fn hook_snippet(hermes: bool) -> String {
    let label = if hermes { "Hermes" } else { "generic" };
    format!(
        "# anamn auto-recall ({label}) — run before each turn.\n\
         # Injects the packed memory for the turn prompt within the budget.\n\
         # Silent no-op on any failure: a turn is never broken.\n\
         anamn hook recall --budget 1200 -- \"$PROMPT\" 2>/dev/null || true\n\
         # Optional session-end retain (quarantined; promote before it is trusted):\n\
         # anamn capture-turn --user \"$USER_TURN\" --assistant \"$ASSISTANT_TURN\" >/dev/null 2>&1 || true\n"
    )
}

/// Key material actions (`anamn key ...`).
#[derive(Subcommand, Debug)]
enum KeyAction {
    /// Rewrite the SQLCipher file under `ANAMN_REKEY`. Old key must then fail.
    Rekey,
    /// Store the database key in the OS keystore (TTY prompt, never argv).
    Set,
    /// Report key sources only (env vs os vs missing; never values).
    Status,
}

fn main() {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(err) => {
            use clap::error::ErrorKind;
            match err.kind() {
                // Help/version are not errors: keep clap's behavior
                // (text on stdout, exit 0) even under `--json`.
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion => err.exit(),
                // Usage errors exit 2. Under `--json` they emit the
                // error envelope on stdout (contract docs/cli.md);
                // otherwise clap's message goes to stderr, unchanged.
                _ => {
                    if json_flag_in_args() {
                        let message = err
                            .to_string()
                            .split_whitespace()
                            .collect::<Vec<_>>()
                            .join(" ");
                        print_json(false, &failure_json(&message, "invalid"));
                        std::process::exit(2);
                    }
                    err.exit()
                }
            }
        }
    };
    // Thread the parsed flag: the failure path must not re-scan argv,
    // or a *value* of `--json` (e.g. `--text=--json`) would flip a
    // human run into JSON output (issues #131/#157).
    let json = cli.json;
    match run(cli) {
        Ok(()) => {}
        Err(Failure { message, code }) => {
            if json {
                print_json(false, &failure_json(&message, &code));
            } else {
                eprintln!("anamn: error [{code}]: {message}");
            }
            // Abstention is "no memory", not breakage: agents branch on
            // the exit code instead of parsing `error.code` (issue #83).
            std::process::exit(if code == ABSTAIN_CODE { 3 } else { 1 });
        }
    }
}

/// `error.code` (and exit code 3) for weak-signal `context` abstention.
const ABSTAIN_CODE: &str = "abstained";

/// `--json` detection for the usage-error path, where clap parsing
/// failed so no parsed `Cli` exists. A standalone `--json` token before
/// `--` counts, in either verb order (`anamn --json <verb>` and
/// `anamn <verb> --json`). A `--json` passed as an option *value*
/// (`--text=--json`) is a single different token and never matches;
/// tokens after `--` are positional. This mirrors clap itself, which
/// never consumes a hyphen-leading token as an option value, so the
/// rule agrees with the parsed `cli.json` on every successful parse.
fn json_flag_in_args() -> bool {
    std::env::args_os()
        .skip(1)
        .take_while(|a| a.to_string_lossy() != "--")
        .any(|a| a == "--json")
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
    if let Cmd::Setup {
        dry_run,
        claude,
        codex,
        opencode,
        omp,
        pi,
        agy,
        hermes,
    } = &cli.cmd
    {
        let text = setup_text(*claude, *codex, *opencode, *omp, *pi, *agy, *hermes);
        if *dry_run {
            if cli.json {
                print_json(true, &serde_json::json!({"snippets": text}));
            } else {
                println!("{text}");
            }
            return Ok(());
        }
        let path = write_setup_hooks(&text).map_err(Failure::new)?;
        let report = serde_json::json!({
            "written": path.display().to_string(),
        });
        emit(cli.json, &report, |r| {
            format!("wrote {}", r["written"].as_str().unwrap_or("?"))
        });
        return Ok(());
    }
    if let Cmd::Update {
        check,
        yes,
        version,
        dir,
    } = &cli.cmd
    {
        // `update` never touches the store: check the network, not the db.
        let opts = update::UpdateOptions {
            check: *check,
            yes: *yes,
            version: version.clone(),
            dir: dir.clone(),
            api_base: None,
            trust_pem: None,
        };
        let report = update::run_update(&opts).map_err(Failure::new)?;
        emit(cli.json, &report, |r| {
            if r.applied {
                format!(
                    "updated to {} (was {}) at {}",
                    r.latest,
                    r.current,
                    r.path.as_deref().unwrap_or("?")
                )
            } else if r.update_available {
                format!(
                    "update available: {} -> {} (re-run with --yes to apply)",
                    r.current, r.latest
                )
            } else {
                format!("already current ({})", r.current)
            }
        });
        return Ok(());
    }
    if let Cmd::ConfigPath = &cli.cmd {
        let p = config::config_path();
        let report = serde_json::json!({"path": p.display().to_string()});
        emit(cli.json, &report, |r| {
            r["path"].as_str().unwrap_or("?").to_string()
        });
        return Ok(());
    }
    if let Cmd::Key { action } = &cli.cmd {
        match action {
            KeyAction::Set => return key_set(cli.json),
            KeyAction::Status => return key_status(cli.json),
            KeyAction::Rekey => {}
        }
    }
    // `init` bootstraps the DB key on first run, so it must run before
    // any store open: a keyless machine would otherwise die in
    // `open_with_resolved_key` before reaching init.
    if let Cmd::Init { sync } = &cli.cmd {
        return init_flow(cli.json, sync.clone());
    }

    // Harness hooks (W4, #206) run before the store is even opened: a
    // missing key, an unreadable store or a dead endpoint must inject
    // nothing and exit 0, never break the caller's turn.
    if let Cmd::Hook { action } = &cli.cmd {
        match action {
            HookAction::Recall { budget, question } => {
                let prompt = if question.is_empty() {
                    // Never block an interactive turn: only read stdin when
                    // it is piped (W4 review).
                    use std::io::IsTerminal as _;
                    let mut buf = String::new();
                    if !std::io::stdin().is_terminal()
                        && std::io::Read::read_to_string(&mut std::io::stdin(), &mut buf).is_ok()
                    {
                        buf
                    } else {
                        String::new()
                    }
                } else {
                    question.join(" ")
                };
                let prompt = prompt.trim().to_string();
                if !prompt.is_empty() && *budget > 0 {
                    // Any failure — no key, unreadable store, abstention —
                    // injects nothing. Success prints the bare bodies the
                    // caller can paste into the prompt.
                    if let Ok(path) = Store::default_path() {
                        if let Ok((store, _)) = Store::open_with_resolved_key(&path) {
                            let prefer = caller_harness(None);
                            if let Ok(pack) = recommend::context_with(
                                &store,
                                &prompt,
                                *budget,
                                None,
                                prefer.as_deref(),
                            ) {
                                for item in pack.items {
                                    println!("{}", item.memory.body);
                                }
                            }
                        }
                    }
                }
                return Ok(());
            }
            HookAction::Install { hermes } => {
                let snippet = hook_snippet(*hermes);
                let report = serde_json::json!({
                    "harness": if *hermes { "hermes" } else { "generic" },
                    "snippet": snippet,
                });
                emit(cli.json, &report, |r| {
                    r["snippet"].as_str().unwrap_or("").to_string()
                });
                return Ok(());
            }
        }
    }

    // Completions need neither the store nor the key: print and exit.
    if let Cmd::Completions { shell } = &cli.cmd {
        use clap::CommandFactory as _;
        let generator = match shell.as_str() {
            "bash" => clap_complete::Shell::Bash,
            "zsh" => clap_complete::Shell::Zsh,
            "fish" => clap_complete::Shell::Fish,
            other => {
                return Err(Failure::new(Error::Invalid(format!(
                    "completions: unknown shell `{other}` (want bash|zsh|fish)"
                ))))
            }
        };
        let mut cmd = Cli::command();
        clap_complete::generate(generator, &mut cmd, "anamn", &mut std::io::stdout());
        return Ok(());
    }

    // `notes` operations (init, new) operate purely on the Obsidian vault
    // filesystem and do not require the encrypted database or key.
    if let Cmd::Notes { action } = &cli.cmd {
        match action {
            NotesAction::Init { dir, project } => {
                let rep = notes::init_project(dir, project.as_deref()).map_err(Failure::new)?;
                emit(cli.json, &rep, |r| {
                    format!(
                        "initialized notes structure for '{}' at {}\ncreated folders: {}\ncreated files: {}",
                        r.project,
                        r.root,
                        if r.created_dirs.is_empty() { "none (already present)".to_string() } else { r.created_dirs.join(", ") },
                        if r.created_files.is_empty() { "none".to_string() } else { r.created_files.join(", ") }
                    )
                });
                return Ok(());
            }
            NotesAction::New {
                note_type,
                title,
                vault,
                project,
                facets,
                tags,
            } => {
                let rep =
                    notes::new_note(vault, project.as_deref(), *note_type, title, facets, tags)
                        .map_err(Failure::new)?;
                emit(cli.json, &rep, |r| {
                    format!("created {} note: {}", r.note_type.as_str(), r.vault_rel)
                });
                return Ok(());
            }
            NotesAction::Link { note, ids, vault } => {
                let rep = notes::link_note_id(vault, note, ids).map_err(Failure::new)?;
                emit(cli.json, &rep, |r| {
                    format!(
                        "linked [{}] to note {}: total [{}]",
                        r.added_ids.join(", "),
                        r.vault_rel,
                        r.all_ids.join(", ")
                    )
                });
                return Ok(());
            }
        }
    }

    let path = Store::default_path().map_err(Failure::new)?;
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(Error::from)
                .map_err(Failure::new)?;
        }
    }
    let (mut store, key_source) = Store::open_with_resolved_key(&path).map_err(Failure::new)?;
    let json = cli.json;

    match cli.cmd {
        Cmd::Remember {
            text,
            facets,
            tags,
            id,
            harness,
            session,
            valid_from,
            valid_until,
            scrub,
        } => {
            // ADR-0003: no explicit facet means `project`.
            let facets = if facets.is_empty() {
                vec!["project".to_string()]
            } else {
                facets
            };
            let valid_from = valid_from
                .as_deref()
                .map(parse_when)
                .transpose()
                .map_err(Failure::new)?;
            let valid_to = valid_until
                .as_deref()
                .map(parse_when)
                .transpose()
                .map_err(Failure::new)?;
            if matches!((valid_from, valid_to), (Some(from), Some(to)) if from > to) {
                return Err(Failure::new(Error::Invalid(
                    "valid-from is after valid-until".to_string(),
                )));
            }
            // Opt-in secret scrub (#63): rewrite or refuse before storing.
            let (body, scrub_labels): (String, Option<Vec<&'static str>>) = match scrub.as_deref() {
                None => (text, None),
                Some(mode_str) => {
                    let mode = ScrubMode::parse(mode_str).ok_or_else(|| {
                        Failure::new(Error::Invalid(format!(
                            "unknown --scrub value `{mode_str}` (want redact|block)"
                        )))
                    })?;
                    let s = anamn_core::scrub::scrub(&text, mode);
                    if mode == ScrubMode::Block && s.hits() > 0 {
                        return Err(Failure::new(Error::Invalid(format!(
                            "scrub: refusing to store {} secret(s): {}",
                            s.hits(),
                            s.labels.join(", ")
                        ))));
                    }
                    (s.text, Some(s.labels))
                }
            };
            match store
                .remember(NewMemory {
                    id,
                    body,
                    facets,
                    tags,
                    provenance: compose_provenance(harness.as_deref(), session.as_deref()),
                    valid_from,
                    valid_to,
                })
                .map_err(Failure::new)?
            {
                WriteResult::Created(mem) => {
                    if json {
                        let mut env = serde_json::json!({
                            "ok": true,
                            "schema": store::SCHEMA_VERSION,
                            "data": mem,
                        });
                        if let Some(labels) = &scrub_labels {
                            env["scrubbed"] = serde_json::json!(labels);
                        }
                        print_envelope(&env);
                    } else {
                        let mut msg = format!("remembered {} (v{})", mem.id, mem.version);
                        if let Some(labels) = &scrub_labels {
                            if !labels.is_empty() {
                                msg.push_str(&format!(" (scrubbed: {})", labels.join(", ")));
                            }
                        }
                        println!("{msg}");
                    }
                }
                WriteResult::Conflict(c) => {
                    let msg = format!(
                        "conflict {} on {} (current v{} kept); resolve with: anamn resolve {} --promote or --keep",
                        c.id, c.memory_id, c.current_version, c.id
                    );
                    let data = serde_json::json!({"status": "conflict", "conflict": c});
                    emit(json, &data, |_| msg);
                }
            }
        }
        Cmd::Get { id, linked } => {
            let mem = store.get(&id).map_err(Failure::new)?;
            // Neighbors ride along for chain walks: human output always
            // shows them; `--linked` wraps the envelope (default shape
            // frozen for existing consumers).
            let neighbors = store.neighbors(&id).map_err(Failure::new)?;
            let link_lines: Vec<String> = neighbors
                .iter()
                .map(|n| {
                    format!(
                        "linked {} [{}:{}]",
                        n.id,
                        n.relation.name(),
                        if n.direction == anamn_core::store::LinkDirection::Out {
                            "out"
                        } else {
                            "in"
                        }
                    )
                })
                .collect();
            if linked {
                let report = serde_json::json!({"memory": mem, "linked": neighbors});
                emit(json, &report, |r| {
                    let mut s = format!(
                        "{} (v{}, facets: {})\n{}",
                        r["memory"]["id"].as_str().unwrap_or("?"),
                        r["memory"]["version"].as_i64().unwrap_or(0),
                        r["memory"]["facets"]
                            .as_array()
                            .map(|a| a
                                .iter()
                                .filter_map(|v| v.as_str())
                                .collect::<Vec<_>>()
                                .join(","))
                            .unwrap_or_default(),
                        r["memory"]["body"].as_str().unwrap_or("")
                    );
                    for l in &link_lines {
                        s.push_str(&format!("\n{l}"));
                    }
                    s
                });
            } else {
                emit(json, &mem, |m| {
                    let mut s = format!(
                        "{} (v{}, facets: {})\n{}",
                        m.id,
                        m.version,
                        m.facets.join(","),
                        m.body
                    );
                    for l in &link_lines {
                        s.push_str(&format!("\n{l}"));
                    }
                    s
                });
            }
        }
        Cmd::Search {
            query,
            as_of,
            prefer_harness,
            limit,
            offset,
            recency_half_life,
        } => {
            let prefer = caller_harness(prefer_harness);
            let page = match as_of {
                Some(ts) => {
                    store.search_ranked_as_of_page(&query, ts, prefer.as_deref(), limit, offset)
                }
                None => store.search_ranked_preferring_page_with(
                    &query,
                    prefer.as_deref(),
                    limit,
                    offset,
                    anamn_core::store::RankingOptions {
                        recency_half_life_days: (recency_half_life > 0.0)
                            .then_some(recency_half_life),
                    },
                ),
            }
            .map_err(Failure::new)?;
            let total = page.total;
            let truncated = page.truncated(offset);
            let hits: Vec<store::Memory> = page.hits.into_iter().map(|(m, _)| m).collect();
            if json {
                print_search_json(&hits, total, truncated);
            } else if hits.is_empty() {
                println!("no matches");
                if offset > 0 && total > 0 {
                    println!(
                        "(no rows at offset {}; {} matches total; page with --offset/--limit)",
                        offset, total
                    );
                }
            } else {
                for m in &hits {
                    println!("{} (v{}): {}", m.id, m.version, m.body);
                }
                if truncated {
                    println!(
                        "(showing {} of {}; page with --offset/--limit)",
                        hits.len(),
                        total
                    );
                }
            }
        }
        Cmd::History { id, as_of } => {
            let versions = match as_of {
                Some(ts) => store.history_as_of(&id, ts).map_err(Failure::new)?,
                None => store.history(&id).map_err(Failure::new)?,
            };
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
            let neighbors = store.neighbors(&id).map_err(Failure::new)?;
            for n in &neighbors {
                lines.push(format!(
                    "linked {} [{}:{}]",
                    n.id,
                    n.relation.name(),
                    if n.direction == anamn_core::store::LinkDirection::Out {
                        "out"
                    } else {
                        "in"
                    }
                ));
            }
            let msg = lines.join("\n");
            // Journey (P2d, #172): versions plus dismissed attempts, in
            // order, with why each transition happened. Under --as-of the
            // view is cut at that timestamp and the last version visible
            // then is the current one for that view.
            let mut journey = store.journey(&id).map_err(Failure::new)?;
            if let Some(ts) = as_of {
                journey.retain(|s| s.at <= ts);
                if let Some(last) = journey.iter_mut().rev().find(|s| s.version.is_some()) {
                    if last.reason == "superseded" {
                        last.reason = "current";
                    }
                }
            }
            let data = serde_json::json!({
                "versions": versions,
                "open_conflicts": conflicts,
                "linked": neighbors,
                "journey": journey,
            });
            emit(json, &data, |_| msg);
        }
        Cmd::Supersede {
            old,
            text,
            valid_from,
            valid_until,
        } => {
            let valid_from = valid_from
                .as_deref()
                .map(parse_when)
                .transpose()
                .map_err(Failure::new)?;
            let valid_to = valid_until
                .as_deref()
                .map(parse_when)
                .transpose()
                .map_err(Failure::new)?;
            let mem = store
                .supersede(&old, &text, valid_from, valid_to)
                .map_err(Failure::new)?;
            emit(json, &mem, |m| {
                format!("superseded {} -> v{}", m.id, m.version)
            });
        }
        Cmd::Resolve {
            conflict,
            promote,
            keep,
        } => {
            let preference = match (promote, keep) {
                (true, false) => anamn_core::store::ResolvePreference::Promote,
                (false, true) => anamn_core::store::ResolvePreference::KeepCurrent,
                _ => {
                    return Err(Failure::new(Error::Invalid(
                        "resolve: pass exactly one of --promote or --keep".to_string(),
                    )))
                }
            };
            let mem = store.resolve(&conflict, preference).map_err(Failure::new)?;
            emit(json, &mem, |m| {
                format!("resolved -> {} v{}: {}", m.id, m.version, m.body)
            });
        }
        Cmd::Promote { id, drop } => {
            if drop {
                store.unpromote(&id).map_err(Failure::new)?;
                let report = serde_json::json!({"id": id, "promoted": false});
                emit(json, &report, |_| format!("unpromoted {id}"));
            } else {
                store.promote(&id).map_err(Failure::new)?;
                let tier = store
                    .get(&id)
                    .map_err(Failure::new)
                    .and_then(|m| store.trust_tier(&m).map_err(Failure::new))?;
                let report = serde_json::json!({"id": id, "promoted": true, "trust": tier.name()});
                emit(json, &report, |_| {
                    format!("promoted {id} (trust: {})", tier.name())
                });
            }
        }
        // Handled before the store opens (silent-no-op contract), and
        // completions likewise never touch the store.
        Cmd::Hook { .. } => return Ok(()),
        Cmd::Completions { .. } => return Ok(()),
        Cmd::Feedback { id, action } => {
            let score = match action.as_str() {
                "up" => store
                    .feedback_set(&id, store.feedback_of(&id).map_err(Failure::new)? + 1)
                    .map_err(Failure::new)?,
                "down" => store
                    .feedback_set(&id, store.feedback_of(&id).map_err(Failure::new)? - 1)
                    .map_err(Failure::new)?,
                "clear" => {
                    store.feedback_clear(&id).map_err(Failure::new)?;
                    0
                }
                other => {
                    return Err(Failure::new(Error::Invalid(format!(
                        "unknown feedback action `{other}` (want up|down|clear)"
                    ))))
                }
            };
            let report = serde_json::json!({"id": id, "action": action, "feedback": score});
            emit(json, &report, |r| {
                format!(
                    "{}: feedback {}",
                    r["action"].as_str().unwrap_or("?"),
                    r["feedback"]
                )
            });
        }
        Cmd::Link { from, to, as_ } => {
            let relation = anamn_core::store::LinkRelation::parse(&as_).ok_or_else(|| Failure {
                code: "invalid".to_string(),
                message: "invalid: relation must be follows, relates, or duplicates".to_string(),
            })?;
            store.link(&from, &to, relation).map_err(Failure::new)?;
            let rel = relation.name();
            let report = serde_json::json!({"from": from, "to": to, "relation": rel});
            emit(json, &report, |_| format!("linked {from} -> {to} ({rel})"));
        }
        Cmd::Unlink { from, to, as_ } => {
            let relation = match as_.as_deref() {
                None => None,
                Some(s) => {
                    Some(
                        anamn_core::store::LinkRelation::parse(s).ok_or_else(|| Failure {
                            code: "invalid".to_string(),
                            message: "invalid: relation must be follows, relates, or duplicates"
                                .to_string(),
                        })?,
                    )
                }
            };
            let removed = store.unlink(&from, &to, relation).map_err(Failure::new)?;
            let report = serde_json::json!({"from": from, "to": to, "removed": removed});
            emit(json, &report, |_| {
                format!("unlinked {from} <-> {to} ({removed})")
            });
        }
        Cmd::Review { older_than, drop } => {
            use anamn_core::maintain;
            if let Some(id) = drop {
                // Drops target memories only; open conflicts on the id
                // stay open for explicit resolve (never auto-dismissed).
                store.tombstone(&id).map_err(Failure::new)?;
                let report = serde_json::json!({"id": id, "dropped": true});
                emit(json, &report, |_| {
                    format!("dropped {id} (tombstoned; recover via history + supersede)")
                });
            } else {
                let now = store::now_secs();
                let cands = maintain::review_candidates(
                    &store,
                    now,
                    (older_than as i64).saturating_mul(86_400),
                )
                .map_err(Failure::new)?;
                let report = serde_json::json!({"candidates": cands});
                emit(json, &report, |r| {
                    let list = r["candidates"].as_array().cloned().unwrap_or_default();
                    if list.is_empty() {
                        return "review: nothing stale".to_string();
                    }
                    let mut lines = vec![format!("review: {} candidate(s)", list.len())];
                    for c in &list {
                        lines.push(format!(
                            "- {} [{}] {}",
                            c["id"].as_str().unwrap_or("?"),
                            c["reason"].as_str().unwrap_or("?"),
                            c["detail"].as_str().unwrap_or("")
                        ));
                    }
                    lines.join("\n")
                });
            }
        }
        Cmd::Maintain {
            older_than,
            apply,
            with_llm,
            provider,
            model,
            protocol,
            prune,
            keep_versions,
        } => {
            use anamn_core::maintain;
            if prune {
                let report = store
                    .prune(anamn_core::store::PruneOptions {
                        keep_versions,
                        older_than_secs: (older_than as i64).saturating_mul(86_400),
                        dry_run: !apply,
                    })
                    .map_err(Failure::new)?;
                emit(json, &report, |r| {
                    format!(
                        "{}\nversions: {}  conflicts: {}  sync_applied: {}  fts rows: {}\nwindow: keep {} version(s) per id, older than {} day(s)",
                        if r.dry_run {
                            "prune (dry run; pass --apply to delete)"
                        } else {
                            "pruned"
                        },
                        r.versions,
                        r.conflicts,
                        r.sync_applied,
                        r.fts_rows,
                        r.keep_versions,
                        older_than
                    )
                });
                return Ok(());
            }
            let now = store::now_secs();
            let props = maintain::maintain_proposals(
                &store,
                now,
                (older_than as i64).saturating_mul(86_400),
            )
            .map_err(Failure::new)?;
            // Verdicts first (all-or-nothing): every Duplicate pair is
            // judged before anything is tombstoned, so a model failure
            // aborts with zero writes. Rejected pairs leave `applied`.
            let mut verdicts: Vec<serde_json::Value> = Vec::new();
            let mut rejected: Vec<String> = Vec::new();
            if with_llm {
                let dups: Vec<&maintain::Proposal> = props
                    .iter()
                    .filter(|p| p.kind == maintain::ProposalKind::Duplicate)
                    .collect();
                if !dups.is_empty() {
                    let settings =
                        judge::resolve_judge(provider, model, protocol).map_err(Failure::new)?;
                    if !judge::is_local(&settings) {
                        eprintln!(
                            "anamn: warning: judge provider `{}` is remote; candidate text leaves this machine",
                            settings.provider
                        );
                    }
                    for p in dups {
                        let bodies: Vec<String> = p
                            .ids
                            .iter()
                            .map(|id| store.get(id).map(|m| m.body.clone()).map_err(Failure::new))
                            .collect::<Result<_, _>>()?;
                        let (a, b) = match bodies.as_slice() {
                            [a, b] => (a, b),
                            _ => {
                                return Err(Failure {
                                    code: "internal".to_string(),
                                    message: "internal: duplicate proposal left pair shape"
                                        .to_string(),
                                })
                            }
                        };
                        let v = judge::judge_pair(&settings, a, b).map_err(Failure::new)?;
                        verdicts.push(serde_json::json!({
                            "ids": p.ids,
                            "duplicate": v.duplicate,
                            "reason": v.reason,
                        }));
                        if !v.duplicate {
                            let rid = p.drop_id.clone().ok_or_else(|| Failure {
                                code: "internal".to_string(),
                                message: "internal: duplicate proposal left drop_id".to_string(),
                            })?;
                            rejected.push(rid);
                        }
                    }
                }
            }
            let mut applied: Vec<String> = Vec::new();
            let mut skipped_nudge = 0usize;
            if apply {
                for p in &props {
                    match (&p.kind, &p.drop_id) {
                        (maintain::ProposalKind::ConflictNudge, _) => skipped_nudge += 1,
                        (_, Some(id)) if !applied.contains(id) && !rejected.contains(id) => {
                            store.tombstone(id).map_err(Failure::new)?;
                            applied.push(id.clone());
                        }
                        _ => {}
                    }
                }
            }
            let report = serde_json::json!({
                "proposals": props,
                "verdicts": verdicts,
                "rejected": rejected,
                "applied": applied,
                "skipped_nudges": skipped_nudge,
                "dry_run": !apply,
            });
            emit(json, &report, |r| {
                let list = r["proposals"].as_array().cloned().unwrap_or_default();
                let mut lines = vec![format!(
                    "maintain: {} proposal(s){}",
                    list.len(),
                    if r["dry_run"] == true {
                        " (dry run — re-run with --apply)"
                    } else {
                        ""
                    }
                )];
                for p in &list {
                    lines.push(format!(
                        "- {} {} {}",
                        p["kind"].as_str().unwrap_or("?"),
                        p["ids"]
                            .as_array()
                            .map(|a| a
                                .iter()
                                .filter_map(|x| x.as_str())
                                .collect::<Vec<_>>()
                                .join(","))
                            .unwrap_or_default(),
                        p["detail"].as_str().unwrap_or("")
                    ));
                }
                for v in r["verdicts"].as_array().cloned().unwrap_or_default() {
                    lines.push(format!(
                        "- verdict {}: {} ({})",
                        if v["duplicate"] == true {
                            "duplicate"
                        } else {
                            "keep-both"
                        },
                        v["ids"]
                            .as_array()
                            .map(|a| a
                                .iter()
                                .filter_map(|x| x.as_str())
                                .collect::<Vec<_>>()
                                .join(","))
                            .unwrap_or_default(),
                        v["reason"].as_str().unwrap_or("")
                    ));
                }
                lines.join("\n")
            });
        }
        Cmd::Export {
            out,
            plaintext,
            confirm,
        } => {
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
                        anamn_core::fs::write_private_file(&path, text.as_bytes())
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
                let bytes =
                    portable::export_encrypted(&store, &passphrase).map_err(Failure::new)?;
                match out {
                    Some(path) => {
                        let n = bytes.len();
                        anamn_core::fs::write_private_file(&path, &bytes)
                            .map_err(Error::from)
                            .map_err(Failure::new)?;
                        emit(
                            json,
                            &serde_json::json!({"format": "age", "bytes": n, "out": path}),
                            |_| format!("exported age archive ({} bytes) to {}", n, path.display()),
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
        Cmd::ExportMd { out, scrub } => {
            let mut md = portable::export_markdown(&store).map_err(Failure::new)?;
            // Opt-in scrub of the shared markdown (P4e, #85). `export`
            // (the encrypted backup) never scrubs: a backup has to
            // round-trip exactly.
            let mut scrub_labels: Option<Vec<&'static str>> = None;
            if let Some(mode_str) = scrub.as_deref() {
                let mode = ScrubMode::parse(mode_str).ok_or_else(|| Failure {
                    code: "invalid".to_string(),
                    message: format!("unknown --scrub value `{mode_str}` (want redact|block)"),
                })?;
                let found = anamn_core::scrub::scrub(&md, mode);
                if !found.labels.is_empty() {
                    if mode == ScrubMode::Block {
                        return Err(Failure {
                            code: "scrubbed".to_string(),
                            message: format!(
                                "scrub: refusing to export {} secret(s): {}",
                                found.labels.len(),
                                found.labels.join(", ")
                            ),
                        });
                    }
                    md = found.text;
                }
                scrub_labels = Some(found.labels);
            }
            match out {
                Some(path) => {
                    let n = md.len();
                    anamn_core::fs::write_private_file(&path, md.as_bytes())
                        .map_err(Error::from)
                        .map_err(Failure::new)?;
                    let count = store.list_live().map_err(Failure::new)?.len();
                    let mut report = serde_json::json!({
                        "format": "memory-md", "memories": count, "bytes": n, "out": path
                    });
                    let mut note = String::new();
                    if let Some(labels) = &scrub_labels {
                        report["scrubbed"] = serde_json::json!(labels);
                        if !labels.is_empty() {
                            note = format!(" (scrubbed: {})", labels.join(", "));
                        }
                    }
                    emit(json, &report, |_| {
                        format!(
                            "exported MEMORY.md ({count} memories) to {}{note}",
                            path.display()
                        )
                    });
                }
                // Raw markdown to stdout; already machine-readable, so
                // --json adds nothing here.
                None => {
                    if json {
                        return Err(Failure {
                            code: "invalid".to_string(),
                            message: "invalid: --json needs --out for MEMORY.md export".to_string(),
                        });
                    }
                    if let Some(labels) = &scrub_labels {
                        if !labels.is_empty() {
                            eprintln!("scrubbed: {}", labels.join(", "));
                        }
                    }
                    print!("{md}");
                }
            }
        }
        Cmd::Import { path } => {
            let bytes = std::fs::read(&path)
                .map_err(Error::from)
                .map_err(Failure::new)?;
            // Plaintext imports need no key; age imports accept the
            // dedicated export passphrase or the DB key (P5d, #203).
            let report = portable::import_bytes_with(
                &mut store,
                &bytes,
                &portable::export_passphrase_candidates(),
            )
            .map_err(Failure::new)?;
            emit(json, &report, |r| {
                format!("imported {}, conflicts {}", r.imported, r.conflicts)
            });
        }
        Cmd::ImportMd {
            paths,
            facets,
            tags,
            vault,
            dry_run,
            no_split,
            scrub,
        } => {
            // Empty facets fall through to the per-memory project default below.
            let (files, mut skipped) = import_md::collect(&paths).map_err(Failure::new)?;
            let any_seen = !files.is_empty() || !skipped.is_empty();
            let mut budget = import_md::MAX_TOTAL_BYTES;
            let mut imported: Vec<String> = Vec::new();
            let mut conflict_ids: Vec<String> = Vec::new();
            let mut bytes = 0u64;
            let mut scrubbed: std::collections::BTreeSet<&'static str> =
                std::collections::BTreeSet::new();
            // Parse the mode once, before the loop: a bad `--scrub` value is a
            // usage error even when there is no file to import.
            let scrub_mode = match scrub.as_deref() {
                None => None,
                Some(mode_str) => Some(ScrubMode::parse(mode_str).ok_or_else(|| {
                    Failure::new(Error::Invalid(format!(
                        "unknown --scrub value `{mode_str}` (want redact|block)"
                    )))
                })?),
            };
            for path in &files {
                let cand = match import_md::read_candidate(path, &mut budget) {
                    Ok(c) => c,
                    Err(s) => {
                        skipped.push(s);
                        continue;
                    }
                };
                bytes += cand.bytes.len() as u64;
                let body = String::from_utf8(cand.bytes)
                    .map_err(|e| Failure::new(Error::Invalid(format!("import-md: {e}"))))?;
                // Opt-in secret scrub (#63): redact, or skip the file on
                // `block`. Only labels are reported, never the secret.
                let body = match scrub_mode {
                    None => body,
                    Some(mode) => {
                        let s = anamn_core::scrub::scrub(&body, mode);
                        if mode == ScrubMode::Block && s.hits() > 0 {
                            skipped.push(import_md::Skipped {
                                path: cand.display.clone(),
                                reason: format!("scrub:blocked ({})", s.labels.join(", ")),
                            });
                            continue;
                        }
                        for label in s.labels {
                            scrubbed.insert(label);
                        }
                        s.text
                    }
                };
                let facets = if facets.is_empty() {
                    vec!["project".to_string()]
                } else {
                    facets.clone()
                };
                // Stable id per source path (hash): re-imports record
                // conflicts instead of duplicating. With --vault the id and
                // provenance come from the vault-relative POSIX path.
                let (base_id, base_prov) = match vault
                    .as_deref()
                    .and_then(|vroot| import_md::vault_relative_posix(vroot, &cand.path))
                {
                    Some(rel) => (import_md::stable_id_str(&rel), format!("vault:{rel}")),
                    None => (
                        import_md::stable_id(&cand.path),
                        format!("import:{}", import_md::provenance_name(&cand.path)),
                    ),
                };
                // P2f (#207): a structured file becomes one memory per
                // section, each with a stable id derived from the same base
                // plus its heading chain, so re-imports conflict instead of
                // duplicating. Small files stay atomic.
                let sections = import_md::sections_for(&body, !no_split);
                let split = sections.len() > 1;
                for section in sections {
                    let (id, prov, label) = if split {
                        let key = section.key.clone();
                        (
                            import_md::stable_id_str(&format!("{base_id}#{key}")),
                            format!("{base_prov}#{key}"),
                            format!("{}#{key}", cand.display),
                        )
                    } else {
                        (base_id.clone(), base_prov.clone(), cand.display.clone())
                    };
                    if dry_run {
                        // Preview the resulting memories (one per section).
                        imported.push(label);
                        continue;
                    }
                    match store
                        .remember(NewMemory {
                            id: Some(id),
                            body: section.body,
                            facets: facets.clone(),
                            tags: tags.clone(),
                            provenance: Some(prov),
                            ..Default::default()
                        })
                        .map_err(Failure::new)?
                    {
                        WriteResult::Created(mem) => imported.push(mem.id),
                        WriteResult::Conflict(c) => conflict_ids.push(c.id),
                    }
                }
            }
            let conflicts = conflict_ids.len();
            // Exit nonzero only if nothing was imported at all.
            if !dry_run && imported.is_empty() && conflicts == 0 && any_seen {
                return Err(Failure::new(Error::Invalid(
                    "import-md: all files skipped".to_string(),
                )));
            }
            let skipped: Vec<serde_json::Value> = skipped
                .iter()
                .map(|s| serde_json::json!({"path": s.path, "reason": s.reason}))
                .collect();
            let report = serde_json::json!({
                "imported": imported,
                "conflicts": conflicts,
                "conflict_ids": conflict_ids,
                "skipped": skipped,
                "bytes": bytes,
                "scrubbed": scrubbed.iter().copied().collect::<Vec<_>>(),
                "dry_run": dry_run,
            });
            emit(json, &report, |r| {
                let mut out = format!(
                    "import-md: {} imported, {} conflicts, {} skipped ({} bytes)",
                    r["imported"].as_array().map(|a| a.len()).unwrap_or(0),
                    r["conflicts"],
                    r["skipped"].as_array().map(|a| a.len()).unwrap_or(0),
                    r["bytes"]
                );
                // A dry run previews the resulting memories, one per line
                // (a split file shows every section it would create).
                if dry_run {
                    if let Some(items) = r["imported"].as_array() {
                        for item in items {
                            out.push('\n');
                            out.push_str(item.as_str().unwrap_or("?"));
                        }
                    }
                }
                out
            });
        }
        Cmd::ImportHermes {
            l1,
            omh,
            dry_run,
            include_volatile,
            scrub,
        } => {
            if l1.is_none() && omh.is_none() {
                return Err(Failure::new(Error::Invalid(
                    "import-hermes: pass --l1 and/or --omh".to_string(),
                )));
            }
            let scrub_mode = match scrub.as_deref() {
                None => None,
                Some(m) => Some(ScrubMode::parse(m).ok_or_else(|| {
                    Failure::new(Error::Invalid(format!(
                        "unknown --scrub value `{m}` (want redact|block)"
                    )))
                })?),
            };
            let mut pending = Vec::new();
            let mut skipped = Vec::new();
            if let Some(p) = l1.as_deref() {
                let (mut rows, mut s) =
                    import_hermes::collect_l1(p).map_err(|e| Failure::new(Error::Invalid(e)))?;
                pending.append(&mut rows);
                skipped.append(&mut s);
            }
            if let Some(p) = omh.as_deref() {
                let (mut rows, mut s) = import_hermes::collect_omh(p, include_volatile)
                    .map_err(|e| Failure::new(Error::Invalid(e)))?;
                pending.append(&mut rows);
                skipped.append(&mut s);
            }
            // Proposed facet counts (the dry-run reports these).
            let mut facets: std::collections::BTreeMap<String, usize> =
                std::collections::BTreeMap::new();
            let entries = pending.len();
            let mut scrubbed: std::collections::BTreeSet<&'static str> =
                std::collections::BTreeSet::new();
            let mut to_store = Vec::new();
            for mut row in pending {
                for f in &row.facets {
                    *facets.entry(f.clone()).or_insert(0) += 1;
                }
                if let Some(mode) = scrub_mode {
                    let s = anamn_core::scrub::scrub(&row.body, mode);
                    if mode == ScrubMode::Block && s.hits() > 0 {
                        skipped.push(import_md::Skipped {
                            path: row.source.clone(),
                            reason: format!("scrub:blocked ({})", s.labels.join(", ")),
                        });
                        continue;
                    }
                    for label in s.labels {
                        scrubbed.insert(label);
                    }
                    row.body = s.text;
                }
                to_store.push(row);
            }
            let mut imported: Vec<String> = Vec::new();
            let mut conflict_ids: Vec<String> = Vec::new();
            if !dry_run {
                for row in to_store {
                    match store
                        .remember(NewMemory {
                            id: Some(row.id),
                            body: row.body,
                            facets: row.facets,
                            tags: row.tags,
                            provenance: Some(row.provenance),
                            valid_from: None,
                            valid_to: None,
                        })
                        .map_err(Failure::new)?
                    {
                        WriteResult::Created(mem) => imported.push(mem.id),
                        WriteResult::Conflict(c) => conflict_ids.push(c.id),
                    }
                }
            }
            let skipped_json: Vec<serde_json::Value> = skipped
                .iter()
                .map(|s| serde_json::json!({"path": s.path, "reason": s.reason}))
                .collect();
            let report = serde_json::json!({
                "dry_run": dry_run,
                "entries": entries,
                "facets": facets,
                "imported": imported,
                "conflicts": conflict_ids.len(),
                "conflict_ids": conflict_ids,
                "skipped": skipped_json,
                "scrubbed": scrubbed.iter().copied().collect::<Vec<_>>(),
            });
            emit(json, &report, |r| {
                format!(
                    "import-hermes: {} entr{}, {} imported, {} conflicts, {} skipped{}",
                    r["entries"].as_u64().unwrap_or(0),
                    if r["entries"].as_u64() == Some(1) {
                        "y"
                    } else {
                        "ies"
                    },
                    r["imported"].as_array().map(|a| a.len()).unwrap_or(0),
                    r["conflicts"],
                    r["skipped"].as_array().map(|a| a.len()).unwrap_or(0),
                    if r["dry_run"] == serde_json::json!(true) {
                        " (dry-run)"
                    } else {
                        ""
                    }
                )
            });
        }
        Cmd::CaptureTurn {
            user,
            assistant,
            session,
            agent_context,
            scrub,
        } => {
            // #62: opt-in capture. Skip anything that is not a primary turn
            // (never copy Hindsight's bug of retaining cron/subagent runs).
            const CAPTURE_MAX_CHARS: usize = 8000;
            let ctx = agent_context.trim().to_ascii_lowercase();
            let body = match assistant.as_deref() {
                Some(a) if !a.trim().is_empty() => format!("{user}\n\n{a}"),
                _ => user.clone(),
            };
            let chars = body.chars().count();
            if ctx != "primary" || chars > CAPTURE_MAX_CHARS {
                let reason = if ctx != "primary" {
                    format!("agent_context={ctx}")
                } else {
                    format!("oversize ({chars} > {CAPTURE_MAX_CHARS} chars)")
                };
                let report = serde_json::json!({
                    "stored": false,
                    "skipped": true,
                    "reason": reason,
                });
                emit(json, &report, |r| {
                    format!("capture: skipped ({})", r["reason"].as_str().unwrap_or(""))
                });
            } else {
                let (body, scrub_labels): (String, Option<Vec<&'static str>>) =
                    match scrub.as_deref() {
                        None => (body, None),
                        Some(m) => {
                            let mode = ScrubMode::parse(m).ok_or_else(|| {
                                Failure::new(Error::Invalid(format!(
                                    "unknown --scrub value `{m}` (want redact|block)"
                                )))
                            })?;
                            let s = anamn_core::scrub::scrub(&body, mode);
                            if mode == ScrubMode::Block && s.hits() > 0 {
                                return Err(Failure::new(Error::Invalid(format!(
                                    "scrub: refusing to store {} secret(s): {}",
                                    s.hits(),
                                    s.labels.join(", ")
                                ))));
                            }
                            (s.text, Some(s.labels))
                        }
                    };
                let prov = match session.as_deref().filter(|s| !s.trim().is_empty()) {
                    Some(s) => format!("import:capture:{s}"),
                    None => "import:capture".to_string(),
                };
                match store
                    .remember(NewMemory {
                        id: None,
                        body,
                        facets: vec!["experience".to_string()],
                        tags: vec!["capture".to_string()],
                        provenance: Some(prov),
                        valid_from: None,
                        valid_to: None,
                    })
                    .map_err(Failure::new)?
                {
                    WriteResult::Created(mem) => {
                        let report = serde_json::json!({
                            "stored": true,
                            "id": mem.id,
                            "scrubbed": scrub_labels,
                        });
                        emit(json, &report, |r| {
                            format!(
                                "captured {} (quarantined; promote to use)",
                                r["id"].as_str().unwrap_or("?")
                            )
                        });
                    }
                    // id is None, so a new row is always Created.
                    WriteResult::Conflict(_) => {}
                }
            }
        }
        Cmd::Init { .. } => {
            return Err(Failure {
                code: "internal".to_string(),
                message: "internal: init must be handled before the store opens".to_string(),
            })
        }
        Cmd::Extract {
            text,
            file: file_path,
            provider,
            model,
            base_url,
            protocol,
            dry_run,
        } => {
            let (input_text, is_note, prov_note) = match (text, file_path) {
                (Some(t), None) => (t, false, None),
                (None, Some(p)) => {
                    let bytes = std::fs::read(&p)
                        .map_err(Error::from)
                        .map_err(Failure::new)?;
                    let content = String::from_utf8(bytes).map_err(|_| {
                        Failure::new(Error::Invalid(format!(
                            "file is not valid UTF-8: {}",
                            p.display()
                        )))
                    })?;
                    let prov_str = format!(
                        "extract:file:{}",
                        p.file_name().and_then(|n| n.to_str()).unwrap_or("note")
                    );
                    (content, true, Some(prov_str))
                }
                (Some(_), Some(_)) => {
                    return Err(Failure {
                        code: "invalid".to_string(),
                        message: "extract: cannot pass both --text and --file".to_string(),
                    });
                }
                (None, None) => {
                    return Err(Failure {
                        code: "invalid".to_string(),
                        message: "extract: either --text or --file is required".to_string(),
                    });
                }
            };
            let file = config::load_file().map_err(Failure::new)?;
            let settings = config::resolve_extract(&file, provider, model, base_url, protocol)
                .map_err(|e| Failure {
                    code: "extract-error".to_string(),
                    message: e.to_string(),
                })?;
            // P4f (#173): show what a call would do, send nothing.
            if dry_run {
                let report = extract_dry_run(&settings, input_text.chars().count());
                emit(json, &report, |r| {
                    format!(
                        "dry run: POST {} ({}) model {} (key {})\ninput: {} chars; nothing sent",
                        r["endpoint"].as_str().unwrap_or(""),
                        r["protocol"].as_str().unwrap_or(""),
                        r["model"].as_str().unwrap_or(""),
                        r["api_key"].as_str().unwrap_or(""),
                        r["input_chars"]
                    )
                });
                return Ok(());
            }
            let prompt = if is_note {
                Some(extract::note_system_prompt())
            } else {
                None
            };
            let distilled =
                extract::distill(&settings, &input_text, prompt).map_err(|e| Failure {
                    code: "extract-error".to_string(),
                    message: e.to_string(),
                })?;
            let provenance = prov_note
                .unwrap_or_else(|| format!("extract:{}:{}", settings.provider, settings.model));
            match store
                .remember(NewMemory {
                    body: distilled,
                    facets: vec!["idea".to_string()],
                    provenance: Some(provenance),
                    ..Default::default()
                })
                .map_err(Failure::new)?
            {
                WriteResult::Created(mem) => {
                    let report = serde_json::json!({
                        "id": mem.id,
                        "body": mem.body,
                        "provider": settings.provider,
                        "model": settings.model,
                    });
                    emit(json, &report, |r| {
                        format!(
                            "extracted {} ({})",
                            r["id"].as_str().unwrap_or("?"),
                            settings.model
                        )
                    });
                }
                WriteResult::Conflict(c) => {
                    let report = serde_json::json!({"status": "conflict", "conflict": c});
                    emit(json, &report, |_| format!("conflict {}", c.id));
                }
            }
        }
        Cmd::Dash { bind, port, token } => {
            // Token precedence: the flag (empty = mint one), then the env
            // var, then none (documented as trusting every local user).
            let token = match token {
                Some(t) if t.is_empty() => Some(mint_dash_token().map_err(Failure::new)?),
                Some(t) => Some(t),
                None => std::env::var("ANAMN_DASH_TOKEN")
                    .ok()
                    .filter(|t| !t.is_empty()),
            };
            dash::serve(&store, &bind, port, json, token).map_err(Failure::new)?;
        }
        Cmd::ConfigPath => {
            return Err(Failure {
                code: "internal".to_string(),
                message: "internal: ConfigPath must be handled before the store opens".to_string(),
            })
        }
        Cmd::Update { .. } => {
            return Err(Failure {
                code: "internal".to_string(),
                message: "internal: update must be handled before the store opens".to_string(),
            })
        }
        Cmd::Doctor { vault, rebuild_fts } => {
            let report = doctor_report(&path, &store, key_source.name(), vault, rebuild_fts)
                .map_err(Failure::new)?;
            emit(json, &report, |r| {
                let mut out = format!(
                    "db: {}\njournal_mode: {}\nfile_mode: {}\nkey_source: {}\ninstall_method: {}\nmemories_live: {}\ndb_bytes: {}\nversions: {} conflicts_open: {} sync_applied: {} fts_rows: {}",
                    r.db_path,
                    r.journal_mode,
                    r.file_mode,
                    r.key_source,
                    r.install_method,
                    r.memories_live,
                    r.db_bytes,
                    r.rows.versions,
                    r.rows.conflicts_open,
                    r.rows.sync_applied,
                    r.rows.fts_rows
                );
                if let Some(v) = r.vault.as_ref() {
                    out.push_str(&format!(
                        "\nvault: {} files, {} dangling, {} missing-ids, {} drift, {} oversize, {} crlf, {} case-collisions, {} backslash-links, {} unreadable",
                        v.files_scanned,
                        v.dangling_pointers.len(),
                        v.missing_anamn_ids.len(),
                        v.pointer_drift.len(),
                        v.oversize_notes.len(),
                        v.crlf_notes.len(),
                        v.case_collisions.len(),
                        v.backslash_links.len(),
                        v.unreadable.len()
                    ));
                }
                out
            });
        }
        Cmd::Key {
            action: KeyAction::Rekey,
        } => {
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
            // Pre-flight the OS write-back: the rekey itself cannot be
            // undone, so prove the keystore accepts a write first. A
            // failure here leaves the store openable with the old key
            // (P5c, #145).
            if matches!(key_source, anamn_core::keystore::KeySource::Os) {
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
            // Unconditional recovery hint, before anything irreversible:
            // no later failure can leave the user without the instruction.
            eprintln!(
                "anamn: rekeying; if the write-back fails, recover with `anamn key set` using {}",
                store::REKEY_ENV
            );
            store.rekey(&new_key).map_err(Failure::new)?;
            // The store was opened with the OLD key; route the NEW key to
            // the source in use. Env-owned keys need a manual rc-file edit.
            // A failed OS write-back is fatal here: the DB is already under
            // the new key, so recovery is `anamn key set` with the ANAMN_REKEY
            // value still in the environment.
            let stored_in = match key_source {
                anamn_core::keystore::KeySource::Os => {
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
                anamn_core::keystore::KeySource::Env => {
                    if anamn_core::keystore::os_key_present(&anamn_core::keystore::OsStore) {
                        eprintln!(
                            "anamn: warning: OS keystore still holds the OLD key; update or remove it"
                        );
                    }
                    "env-var (update it yourself)"
                }
            };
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
        }
        Cmd::Key {
            action: KeyAction::Set,
        }
        | Cmd::Key {
            action: KeyAction::Status,
        } => {
            return Err(Failure {
                code: "internal".to_string(),
                message: "internal: key set/status must be handled before the store opens"
                    .to_string(),
            })
        }
        Cmd::Setup { .. } => {
            return Err(Failure {
                code: "internal".to_string(),
                message: "internal: setup must be handled before the store opens".to_string(),
            })
        }
        Cmd::Notes { .. } => {
            return Err(Failure {
                code: "internal".to_string(),
                message: "internal: notes operations must be handled before the store opens"
                    .to_string(),
            })
        }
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
                if anamn_sync::is_http_url(&url) {
                    if !anamn_sync::tls_or_loopback(&url) {
                        return Err(Failure::new(Error::SyncBadUrl(
                            "refuse HTTP (non-loopback); use https://".to_string(),
                        )));
                    }
                    let token = std::env::var("ANAMN_MAILBOX_TOKEN")
                        .ok()
                        .filter(|s| !s.is_empty());
                    let key = std::env::var("ANAMN_MAILBOX_KEY")
                        .ok()
                        .filter(|s| !s.is_empty());
                    match (&token, &key) {
                        (Some(_), Some(_)) | (None, None) => {}
                        _ => {
                            return Err(Failure::new(Error::SyncCredentials(
                                "set both ANAMN_MAILBOX_TOKEN and ANAMN_MAILBOX_KEY, or neither"
                                    .to_string(),
                            )));
                        }
                    }
                    store.set_sync_url(&url).map_err(Failure::new)?;
                    if let (Some(t), Some(k)) = (token, key) {
                        store.set_mailbox_creds(&t, &k).map_err(Failure::new)?;
                    }
                } else {
                    let dir = anamn_sync::mailbox_dir_from_url(&url).map_err(Failure::new)?;
                    std::fs::create_dir_all(&dir)
                        .map_err(Error::from)
                        .map_err(Failure::new)?;
                    store.set_sync_url(&url).map_err(Failure::new)?;
                }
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
                    return Err(Failure::new(Error::SyncNotOn(
                        "sync is not on (run: anamn sync on … or sync accept)".to_string(),
                    )));
                };
                if !store.sync_enabled().map_err(Failure::new)? {
                    return Err(Failure::new(Error::SyncOff("sync is off".to_string())));
                }
                if anamn_sync::is_http_url(&url) {
                    let token = store
                        .mailbox_token()
                        .map_err(Failure::new)?
                        .ok_or_else(|| {
                            Failure::new(Error::SyncCredentials(
                                "missing mailbox token (sync accept or ANAMN_MAILBOX_TOKEN)"
                                    .to_string(),
                            ))
                        })?;
                    let key = store.mailbox_key().map_err(Failure::new)?.ok_or_else(|| {
                        Failure::new(Error::SyncCredentials(
                            "missing mailbox key (sync accept or ANAMN_MAILBOX_KEY)".to_string(),
                        ))
                    })?;
                    let (pushed, pulled, applied, skipped) =
                        anamn_sync::http_sync_now(&mut store, &url, &token, &key)
                            .map_err(Failure::new)?;
                    let report = serde_json::json!({
                        "pushed": pushed,
                        "pulled": pulled,
                        "applied": applied,
                        "skipped": skipped,
                        "mailbox": url,
                    });
                    emit(json, &report, |r| {
                        format!(
                            "sync now: pushed {} pulled {} applied {} skipped {} ({})",
                            r["pushed"], r["pulled"], r["applied"], r["skipped"], url
                        )
                    });
                } else {
                    let dir = anamn_sync::mailbox_dir_from_url(&url).map_err(Failure::new)?;
                    let report = anamn_sync::sync_now(&mut store, &dir).map_err(Failure::new)?;
                    if report.skipped_over_budget > 0 {
                        eprintln!(
                            "anamn: warning: {} mailbox file(s) skipped for exceeding {} bytes",
                            report.skipped_over_budget,
                            anamn_sync::MAX_MAILBOX_FILE_BYTES
                        );
                    }
                    emit(json, &report, |r| {
                        format!(
                            "sync now: pushed {} pulled {} applied {} skipped_over_budget {} ({})",
                            r.pushed, r.pulled, r.applied, r.skipped_over_budget, r.mailbox
                        )
                    });
                }
            }
            SyncAction::Invite => {
                let url = store.sync_url().map_err(Failure::new)?.ok_or_else(|| {
                    Failure::new(Error::SyncNotOn(
                        "set a Worker URL first (anamn sync on https://…)".to_string(),
                    ))
                })?;
                if !anamn_sync::is_http_url(&url) {
                    return Err(Failure::new(Error::SyncBadUrl(
                        "invite requires an http(s) mailbox URL".to_string(),
                    )));
                }
                let (token, key) = match (
                    store.mailbox_token().map_err(Failure::new)?,
                    store.mailbox_key().map_err(Failure::new)?,
                ) {
                    (Some(t), Some(k)) => (t, k),
                    _ => {
                        let (t, k) = anamn_sync::mint_secrets();
                        store.set_mailbox_creds(&t, &k).map_err(Failure::new)?;
                        (t, k)
                    }
                };
                let invite = anamn_sync::format_invite(&url, &token, &key);
                // Secret channel (#79, #97): the invite carries the
                // mailbox token + box key, so it goes to stderr (visible
                // in a terminal, never in a piped log). Stdout keeps a
                // redacted pointer under the existing `invite` key.
                eprintln!("{invite}");
                let report = serde_json::json!({"invite": "redacted: see stderr", "url": url});
                emit(json, &report, |r| {
                    format!(
                        "invite for {} written to stderr (never stdout)",
                        r["url"].as_str().unwrap_or("?")
                    )
                });
            }
            SyncAction::Accept { invite } => {
                if !anamn_sync::sync_allowed() {
                    return Err(Failure {
                        code: "unsupported".to_string(),
                        message: "unsupported: sync is refused on Windows".to_string(),
                    });
                }
                let inv = anamn_sync::parse_invite(&invite).map_err(Failure::new)?;
                // Membership first (404-tolerant for pre-P7 workers): on an
                // active allowlist the probe pull would 403, so enroll this
                // device (token in hand = owner trust) before probing.
                // Enrolling touches no local state: a bad invite still
                // destroys nothing.
                let mut enrolled_now = false;
                match anamn_sync::mailbox_membership(&inv.url, &inv.token) {
                    Ok(anamn_sync::MailboxMembership::Active { members }) => {
                        let device = store.device_id().map_err(Failure::new)?;
                        if !members.iter().any(|m| m == &device) {
                            anamn_sync::enroll_device(&inv.url, &inv.token, &device)
                                .map_err(Failure::new)?;
                            enrolled_now = true;
                        }
                    }
                    Ok(_) => {}
                    // Preserve the structured sync code (401/403/429/
                    // network map to sync-* via error_code()).
                    Err(e) => {
                        return Err(Failure::new(e));
                    }
                }
                // Probe first: a bad invite must not destroy working creds.
                // Identify as this device: anonymous pulls 403 on active
                // allowlists (we enrolled above when needed).
                let own = store.device_id().map_err(Failure::new)?;
                anamn_sync::probe_mailbox_as(&inv.url, &inv.token, &own).map_err(Failure::new)?;
                // silently skip the new mailbox's early rows.
                let epoch_changed = store.sync_url().map_err(Failure::new)?.as_deref()
                    != Some(inv.url.as_str())
                    || store.mailbox_key().map_err(Failure::new)?.as_deref()
                        != Some(inv.key.as_str());
                store.set_sync_url(&inv.url).map_err(Failure::new)?;
                store
                    .set_mailbox_creds(&inv.token, &inv.key)
                    .map_err(Failure::new)?;
                if epoch_changed {
                    store.set_pull_seq(0).map_err(Failure::new)?;
                }
                store.set_sync_enabled(true).map_err(Failure::new)?;
                let report = serde_json::json!({
                    "enabled": true,
                    "url": inv.url,
                    "watermark_reset": epoch_changed,
                    "enrolled": enrolled_now,
                });
                emit(json, &report, |_| format!("sync accepted {}", inv.url));
            }
            SyncAction::Enroll => {
                let (url, token) = http_mailbox_creds(&store)?;
                let device = store.device_id().map_err(Failure::new)?;
                let fresh =
                    anamn_sync::enroll_device(&url, &token, &device).map_err(Failure::new)?;
                let report = serde_json::json!({"device_id": device, "enrolled": fresh});
                emit(json, &report, |_| {
                    if fresh {
                        format!("enrolled {device} (allowlist now enforced)")
                    } else {
                        format!("{device} already enrolled")
                    }
                });
            }
            SyncAction::Devices => {
                let (url, token) = http_mailbox_creds(&store)?;
                match anamn_sync::mailbox_membership(&url, &token).map_err(Failure::new)? {
                    anamn_sync::MailboxMembership::Legacy => {
                        let report = serde_json::json!({"mode": "shared-token", "devices": []});
                        emit(json, &report, |_| {
                            "shared-token mode (pre-P7 worker or empty allowlist)".to_string()
                        });
                    }
                    anamn_sync::MailboxMembership::Open => {
                        let report = serde_json::json!({"mode": "shared-token", "devices": []});
                        emit(json, &report, |_| {
                            "shared-token mode (allowlist empty; enroll to activate)".to_string()
                        });
                    }
                    anamn_sync::MailboxMembership::Active { members } => {
                        let report = serde_json::json!({"mode": "allowlist", "devices": members});
                        emit(json, &report, |r| {
                            r["devices"]
                                .as_array()
                                .map(|ds| {
                                    ds.iter()
                                        .filter_map(|d| d.as_str())
                                        .collect::<Vec<_>>()
                                        .join("\n")
                                })
                                .unwrap_or_default()
                        });
                    }
                }
            }
            SyncAction::Revoke { device_id } => {
                let (url, token) = http_mailbox_creds(&store)?;
                let removed =
                    anamn_sync::revoke_device(&url, &token, &device_id).map_err(Failure::new)?;
                let report = serde_json::json!({"device_id": device_id, "revoked": removed});
                emit(json, &report, |_| {
                    if removed {
                        format!("revoked {device_id}")
                    } else {
                        format!("{device_id} was not enrolled")
                    }
                });
            }
            SyncAction::Snapshot { out } => {
                let passphrase = portable::export_passphrase().map_err(Failure::new)?;
                let bytes =
                    portable::export_encrypted(&store, &passphrase).map_err(Failure::new)?;
                let report = anamn_sync::write_snapshot(&bytes, &out).map_err(Failure::new)?;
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
                // Snapshot OUR queued rows before the import: import_bytes
                // replays through remember (queueing borrowed rows), so ack
                // only the rows the import added — never our own earlier
                // rows, which still need pushing.
                let before: std::collections::HashSet<String> = store
                    .outbox_pending()
                    .map_err(Failure::new)?
                    .into_iter()
                    .map(|ev| ev.event_id)
                    .collect();
                let bytes = anamn_sync::read_snapshot(&from).map_err(Failure::new)?;
                // Snapshots are always age-encrypted; accept the dedicated
                // export passphrase or the DB key, so a snapshot written
                // before the domains were separated still opens (P5d).
                let import = portable::import_bytes_with(
                    &mut store,
                    &bytes,
                    &portable::export_passphrase_candidates(),
                )
                .map_err(Failure::new)?;
                let borrowed: Vec<String> = store
                    .outbox_pending()
                    .map_err(Failure::new)?
                    .into_iter()
                    .map(|ev| ev.event_id)
                    .filter(|id| !before.contains(id))
                    .collect();
                store.ack_outbox(&borrowed).map_err(Failure::new)?;
                if let Some(url) = mailbox {
                    if anamn_sync::is_http_url(&url) {
                        if !anamn_sync::tls_or_loopback(&url) {
                            return Err(Failure::new(Error::SyncBadUrl(
                                "refuse HTTP (non-loopback); use https://".to_string(),
                            )));
                        }
                        store.set_sync_url(&url).map_err(Failure::new)?;
                        store.set_sync_enabled(true).map_err(Failure::new)?;
                        // Same trust as accept: the bearer token is in hand
                        // (stored or env), so join active allowlists before
                        // the import — a later 403 would leave a half
                        // catch-up that conflicts on retry.
                        let token =
                            store
                                .mailbox_token()
                                .map_err(Failure::new)?
                                .ok_or_else(|| {
                                    Failure::new(Error::SyncCredentials(
                                    "missing mailbox token (sync accept or ANAMN_MAILBOX_TOKEN)"
                                        .to_string(),
                                ))
                                })?;
                        if matches!(
                            anamn_sync::mailbox_membership(&url, &token).map_err(Failure::new)?,
                            anamn_sync::MailboxMembership::Active { .. }
                        ) {
                            let device = store.device_id().map_err(Failure::new)?;
                            anamn_sync::enroll_device(&url, &token, &device)
                                .map_err(Failure::new)?;
                        }
                    } else {
                        let dir = anamn_sync::mailbox_dir_from_url(&url).map_err(Failure::new)?;
                        std::fs::create_dir_all(&dir)
                            .map_err(Error::from)
                            .map_err(Failure::new)?;
                        store.set_sync_url(&url).map_err(Failure::new)?;
                        store.set_sync_enabled(true).map_err(Failure::new)?;
                    }
                }
                // Mailbox tail: stored URL when sync is on, else nothing.
                // HTTP tails need the mailbox key (invite-accept first, or
                // ANAMN_MAILBOX_KEY); without it we stop after the import
                // instead of failing the whole catch-up.
                let pull = match store.sync_url().map_err(Failure::new)? {
                    Some(url)
                        if store.sync_enabled().map_err(Failure::new)?
                            && anamn_sync::is_http_url(&url) =>
                    {
                        let token =
                            store
                                .mailbox_token()
                                .map_err(Failure::new)?
                                .ok_or_else(|| {
                                    Failure::new(Error::SyncCredentials(
                                    "missing mailbox token (sync accept or ANAMN_MAILBOX_TOKEN)"
                                        .to_string(),
                                ))
                                })?;
                        let key = store.mailbox_key().map_err(Failure::new)?.ok_or_else(|| {
                            Failure::new(Error::SyncCredentials(
                                "missing mailbox key (sync accept or ANAMN_MAILBOX_KEY)"
                                    .to_string(),
                            ))
                        })?;
                        let (pulled, applied, skipped) =
                            anamn_sync::http_pull_apply(&mut store, &url, &token, &key)
                                .map_err(Failure::new)?;
                        anamn_sync::PullReport {
                            seen: pulled,
                            applied,
                            skipped_over_budget: skipped,
                        }
                    }
                    Some(url) if store.sync_enabled().map_err(Failure::new)? => {
                        let dir = anamn_sync::mailbox_dir_from_url(&url).map_err(Failure::new)?;
                        anamn_sync::pull_apply(&mut store, &dir).map_err(Failure::new)?
                    }
                    _ => anamn_sync::PullReport {
                        seen: 0,
                        applied: 0,
                        skipped_over_budget: 0,
                    },
                };
                if pull.skipped_over_budget > 0 {
                    eprintln!(
                        "anamn: warning: {} tail row(s) skipped (undecryptable or over {} bytes)",
                        pull.skipped_over_budget,
                        anamn_sync::MAX_MAILBOX_FILE_BYTES
                    );
                }
                let report = serde_json::json!({
                    "imported": import.imported,
                    "conflicts": import.conflicts,
                    "pulled": pull.seen,
                    "applied": pull.applied,
                    "skipped_over_budget": pull.skipped_over_budget,
                });
                emit(json, &report, |_| {
                    format!(
                        "catch-up: imported {} conflicts {} pulled {} applied {} skipped_over_budget {}",
                        import.imported,
                        import.conflicts,
                        pull.seen,
                        pull.applied,
                        pull.skipped_over_budget
                    )
                });
            }
        },
        Cmd::Context {
            budget,
            question,
            as_of,
            prefer_harness,
            entity,
            semantic,
            semantic_model,
            semantic_candidates,
        } => {
            if budget == 0 {
                return Err(Failure {
                    code: "invalid".to_string(),
                    message: "invalid: budget must be > 0".to_string(),
                });
            }
            // `--entity` packs a curated, deterministic set; the ranking
            // flags cannot apply to it. Refusing beats accepting them and
            // quietly ignoring them (P4d, #160). Checked before the harness
            // fallback consumes the flag.
            if entity.is_some() {
                let mut unsupported: Vec<&str> = Vec::new();
                if as_of.is_some() {
                    unsupported.push("--as-of");
                }
                if prefer_harness.is_some() {
                    unsupported.push("--prefer-harness");
                }
                if semantic.is_some() {
                    unsupported.push("--semantic");
                }
                if !unsupported.is_empty() {
                    return Err(Failure::new(Error::Invalid(format!(
                        "context --entity packs a curated set: {} cannot be combined with it",
                        unsupported.join(", ")
                    ))));
                }
            }
            let prefer = caller_harness(prefer_harness);
            let packed = if let Some(name) = entity.as_deref() {
                recommend::context_entity(&store, name, budget)
            } else if let Some(url) = semantic.as_deref() {
                // Opt-in HTTP embeddings arm; core stays network-free.
                let embedder = semantic::HttpEmbedder {
                    url: url.to_string(),
                    model: semantic_model.clone(),
                    api_key: std::env::var("ANAMN_SEMANTIC_API_KEY")
                        .ok()
                        .filter(|k| !k.is_empty()),
                };
                recommend::context_with_semantic(
                    &store,
                    &question.join(" "),
                    budget,
                    as_of,
                    prefer.as_deref(),
                    semantic_candidates,
                    &embedder,
                )
            } else {
                recommend::context_with(
                    &store,
                    &question.join(" "),
                    budget,
                    as_of,
                    prefer.as_deref(),
                )
            };
            match packed {
                Ok(pack) => emit(json, &pack, |p| {
                    if p.items.is_empty() {
                        return format!("no memories fit within {budget} chars");
                    }
                    let mut out: Vec<String> =
                        p.items.iter().map(|i| i.memory.body.clone()).collect();
                    let note = match p.semantic {
                        Some(s) => format!(" ({s})"),
                        None => String::new(),
                    };
                    out.push(format!("---\n{}/{} chars{note}", p.used_chars, p.budget));
                    out.join("\n")
                }),
                Err(CtxError::Abstain(reason)) => {
                    // Bare reason: the human line already prints
                    // `anamn: error [abstained]: ...`, so prefixing the
                    // message again would double it (issue #83).
                    return Err(Failure {
                        code: ABSTAIN_CODE.to_string(),
                        message: reason,
                    });
                }
                Err(CtxError::Store(e)) => return Err(Failure::new(e)),
            }
        }
        Cmd::Entity { name, id, drop } => match (name, id) {
            (None, None) => {
                let names = store.entity_names().map_err(Failure::new)?;
                let report = serde_json::json!({
                    "entities": names
                        .iter()
                        .map(|(n, c)| serde_json::json!({"name": n, "count": c}))
                        .collect::<Vec<_>>(),
                });
                emit(json, &report, |r| {
                    let list = r["entities"].as_array().cloned().unwrap_or_default();
                    if list.is_empty() {
                        return "no entities".to_string();
                    }
                    list.iter()
                        .map(|e| format!("{} ({})", e["name"].as_str().unwrap_or("?"), e["count"]))
                        .collect::<Vec<_>>()
                        .join("\n")
                });
            }
            (Some(n), Some(i)) => {
                if drop {
                    let removed = store.alias_remove(&n, &i).map_err(Failure::new)?;
                    let report = serde_json::json!({"entity": n, "id": i, "removed": removed});
                    emit(json, &report, |r| {
                        format!(
                            "removed alias {} <-> {} ({})",
                            r["entity"].as_str().unwrap_or("?"),
                            r["id"].as_str().unwrap_or("?"),
                            r["removed"]
                        )
                    });
                } else {
                    store.alias_add(&n, &i).map_err(Failure::new)?;
                    let report = serde_json::json!({"entity": n, "id": i, "aliased": true});
                    emit(json, &report, |_| format!("aliased {n} <-> {i}"));
                }
            }
            _ => {
                return Err(Failure::new(Error::Invalid(
                    "entity: pass both <name> and <id>, or neither to list".to_string(),
                )));
            }
        },
        Cmd::Reflect {
            question,
            ids,
            budget,
            provider,
            model,
            base_url,
            protocol,
            dry_run,
            evidence,
        } => {
            // Never on the hot path and never a default cloud call: a model is
            // reached only when a provider is explicitly configured.
            const REFLECT_SYSTEM: &str = "You are given several stored memories. Write one short, durable observation (a belief) that synthesizes them. No preamble, no markdown fences.";
            // P2d (#122): what the verdict was based on, opt-in so the
            // default envelope stays byte-identical.
            let evidence_block = |sources: &[store::Memory]| -> Option<serde_json::Value> {
                evidence.then(|| {
                    serde_json::json!({
                        "count": sources.len(),
                        "budget": budget,
                        "sources": sources
                            .iter()
                            .map(|m| {
                                serde_json::json!({
                                    "id": m.id,
                                    "version": m.version,
                                    "chars": m.body.chars().count(),
                                    "quote": m.body.chars().take(200).collect::<String>(),
                                })
                            })
                            .collect::<Vec<_>>(),
                    })
                })
            };
            let sources: Vec<store::Memory> = if !ids.is_empty() {
                let mut v = Vec::new();
                for id in &ids {
                    v.push(store.get(id).map_err(Failure::new)?);
                }
                v
            } else {
                if budget == 0 {
                    return Err(Failure {
                        code: "invalid".to_string(),
                        message: "invalid: budget must be > 0".to_string(),
                    });
                }
                match recommend::context_with(&store, &question.join(" "), budget, None, None) {
                    Ok(pack) => pack.items.into_iter().map(|i| i.memory).collect(),
                    Err(CtxError::Abstain(reason)) => {
                        let mut report = serde_json::json!({"wrote": false, "reason": reason});
                        if let Some(ev) = evidence_block(&[]) {
                            report["evidence"] = ev;
                        }
                        emit(json, &report, |r| {
                            format!(
                                "reflect: nothing to reflect on ({})",
                                r["reason"].as_str().unwrap_or("")
                            )
                        });
                        return Ok(());
                    }
                    Err(CtxError::Store(e)) => return Err(Failure::new(e)),
                }
            };
            let source_ids: Vec<String> = sources.iter().map(|m| m.id.clone()).collect();
            let pack_text = sources
                .iter()
                .map(|m| m.body.clone())
                .collect::<Vec<_>>()
                .join("\n---\n");

            let file = config::load_file().map_err(Failure::new)?;
            let have_provider = provider.as_deref().is_some_and(|s| !s.trim().is_empty())
                || std::env::var("ANAMN_EXTRACT_PROVIDER")
                    .map(|s| !s.trim().is_empty())
                    .unwrap_or(false)
                || file
                    .extract
                    .provider
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty());
            if !have_provider {
                let mut report = serde_json::json!({
                    "wrote": false,
                    "ids": source_ids,
                    "pack": pack_text,
                });
                if let Some(ev) = evidence_block(&sources) {
                    report["evidence"] = ev;
                }
                emit(json, &report, |r| {
                    format!(
                        "reflect: no provider configured; pack only ({} source(s))\n{}",
                        r["ids"].as_array().map(|a| a.len()).unwrap_or(0),
                        r["pack"].as_str().unwrap_or("")
                    )
                });
                return Ok(());
            }
            let settings = config::resolve_extract(&file, provider, model, base_url, protocol)
                .map_err(|e| Failure {
                    code: "reflect-error".to_string(),
                    message: e.to_string(),
                })?;
            if dry_run {
                let report = extract_dry_run(&settings, pack_text.chars().count());
                emit(json, &report, |r| {
                    format!(
                        "dry run: POST {} ({}) model {} (key {})\npack: {} chars; nothing sent",
                        r["endpoint"].as_str().unwrap_or(""),
                        r["protocol"].as_str().unwrap_or(""),
                        r["model"].as_str().unwrap_or(""),
                        r["api_key"].as_str().unwrap_or(""),
                        r["input_chars"]
                    )
                });
                return Ok(());
            }
            let observation = extract::complete(
                &settings,
                REFLECT_SYSTEM,
                &pack_text,
                "reflect-error",
                "reflect",
                None,
            )
            .map_err(|e| Failure {
                code: "reflect-error".to_string(),
                message: e.to_string(),
            })?;
            let prov = format!("import:reflect:{}:{}", settings.provider, settings.model);
            let mem = match store
                .remember(NewMemory {
                    id: None,
                    body: observation,
                    facets: vec!["observation".to_string()],
                    tags: vec!["reflect".to_string()],
                    provenance: Some(prov),
                    valid_from: None,
                    valid_to: None,
                })
                .map_err(Failure::new)?
            {
                WriteResult::Created(m) => m,
                WriteResult::Conflict(_) => {
                    return Err(Failure::new(Error::Invalid(
                        "reflect: unexpected conflict".to_string(),
                    )))
                }
            };
            // Source ids ride as `relates` edges so a bad belief can be
            // `review --drop`'d without losing the facts.
            for id in &source_ids {
                store
                    .link(&mem.id, id, anamn_core::store::LinkRelation::Relates)
                    .map_err(Failure::new)?;
            }
            let mut report = serde_json::json!({
                "wrote": true,
                "id": mem.id,
                "ids": source_ids,
                "provider": settings.provider,
                "model": settings.model,
            });
            if let Some(ev) = evidence_block(&sources) {
                report["evidence"] = ev;
            }
            emit(json, &report, |r| {
                format!(
                    "reflected {} (observation; quarantined)",
                    r["id"].as_str().unwrap_or("?")
                )
            });
        }
    }
    Ok(())
}

fn doctor_report(
    path: &std::path::Path,
    store: &Store,
    key_source: &str,
    vault: Option<std::path::PathBuf>,
    rebuild_fts: bool,
) -> Result<DoctorReport, Error> {
    let fts_rebuilt = if rebuild_fts {
        Some(store.rebuild_fts()?)
    } else {
        None
    };
    #[cfg(unix)]
    let file_mode = {
        use std::os::unix::fs::PermissionsExt;
        format!(
            "{:o}",
            std::fs::metadata(path)?.permissions().mode() & 0o777
        )
    };
    #[cfg(not(unix))]
    let file_mode = "n/a".to_string();
    let vault_report = match vault {
        Some(dir) => Some(notes::check_vault(&dir, store)?),
        None => None,
    };
    Ok(DoctorReport {
        db_path: path.display().to_string(),
        journal_mode: store.journal_mode()?,
        file_mode,
        key_source: key_source.to_string(),
        install_method: std::env::current_exe()
            .map(|exe| update::install_method(&exe).name().to_string())
            .unwrap_or_else(|_| "unknown".to_string()),
        memories_live: store.list_live()?.len(),
        db_bytes: std::fs::metadata(path).map(|m| m.len()).unwrap_or(0),
        rows: store.row_counts()?,
        vault: vault_report,
        fts_rebuilt,
    })
}

/// `doctor` report. The key source is resolved at open time: either the
/// env var *name* or `os-keystore`. The key material never appears here.
#[derive(serde::Serialize)]
struct DoctorReport {
    db_path: String,
    journal_mode: String,
    file_mode: String,
    key_source: String,
    install_method: String,
    memories_live: usize,
    /// Size of the store file in bytes (where the growth shows up).
    db_bytes: u64,
    /// Row census: versions, live rows, conflicts by state, sync_applied.
    rows: anamn_core::store::RowCounts,
    #[serde(skip_serializing_if = "Option::is_none")]
    vault: Option<notes::VaultReport>,
    /// Present only when `--rebuild-fts` ran: rows now in the index.
    #[serde(skip_serializing_if = "Option::is_none")]
    fts_rebuilt: Option<usize>,
}

fn write_setup_hooks(text: &str) -> Result<std::path::PathBuf, Error> {
    let base = match std::env::var("XDG_CONFIG_HOME") {
        Ok(xdg) if !xdg.is_empty() => std::path::PathBuf::from(xdg),
        _ => {
            let home = std::env::var("HOME")
                .map_err(|_| Error::Invalid("no HOME directory".to_string()))?;
            std::path::PathBuf::from(home).join(".config")
        }
    };
    let dir = base.join("anamn").join("hooks");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("setup.md");
    std::fs::write(&path, text)?;
    Ok(path)
}
fn keystore_fault(f: anamn_core::keystore::StoreFault) -> Failure {
    use anamn_core::keystore::StoreFault;
    match f {
        StoreFault::Denied(msg) => Failure {
            code: "keystore-error".to_string(),
            message: format!("keystore error: {msg}"),
        },
        StoreFault::Unavailable(msg) => Failure {
            code: "keystore-error".to_string(),
            message: format!("keystore error: OS keystore unreachable: {msg}"),
        },
        StoreFault::Absent => Failure {
            code: "keystore-error".to_string(),
            message: "keystore error: no OS keystore available on this machine".to_string(),
        },
    }
}
/// Refuses piped stdin and refuses while env shadows the store.
/// Runs before the store opens, so it works on a fresh machine.
/// Each keystroke echoes `*` (length leaks to observers; content never
/// does) — a deliberate trade of sudo-parity silence for typed feedback.
fn prompt_key(label: &str) -> Result<String, Failure> {
    rpassword::prompt_password_with_config(
        label,
        rpassword::ConfigBuilder::new()
            .password_feedback_mask('*')
            .build(),
    )
    .map_err(|e| Failure {
        code: "io-error".to_string(),
        message: format!("io error: {e}"),
    })
}

fn key_set(json: bool) -> Result<(), Failure> {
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

/// `anamn key status`: sources only, never values. Runs before the
/// store opens, so it reports `missing` instead of failing. A faulted
/// store (locked/transient) surfaces as `os_error`, never as `missing`.
fn key_status(json: bool) -> Result<(), Failure> {
    use anamn_core::keystore::OsKeyState;
    let env_present = store::key_from_env().is_some();
    let os_state = anamn_core::keystore::os_key_state(&anamn_core::keystore::OsStore);
    let (os_present, os_error) = match &os_state {
        OsKeyState::Present => (true, None),
        OsKeyState::Absent => (false, None),
        OsKeyState::Fault(msg) => (false, Some(msg.clone())),
    };
    let source = match (env_present, &os_state) {
        (true, _) => "env",
        (false, OsKeyState::Present) => "os-keystore",
        (false, OsKeyState::Fault(_)) => "os-error",
        (false, OsKeyState::Absent) => "missing",
    };
    let report = serde_json::json!({
        "env_present": env_present,
        "os_present": os_present,
        "os_error": os_error,
        "source": source,
    });
    emit(json, &report, |r| {
        let mut s = format!(
            "key source: {} (env: {}, os-keystore: {})",
            r["source"].as_str().unwrap_or("?"),
            r["env_present"],
            r["os_present"]
        );
        if let Some(e) = r["os_error"].as_str() {
            s.push_str(&format!(" [os store fault: {e}]"));
        }
        s
    });
    Ok(())
}

/// Fresh 32-byte DB key, base64-encoded. CSPRNG; never user-typed.
fn generate_db_key() -> Result<String, Failure> {
    use base64::Engine as _;
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| Failure {
        code: "io-error".to_string(),
        message: format!("io error: cannot get randomness: {e}"),
    })?;
    Ok(base64::engine::general_purpose::STANDARD.encode(bytes))
}

/// One-time recovery rendering: 4-char groups for copying.
fn chunk_recovery(key: &str) -> String {
    key.chars()
        .collect::<Vec<_>>()
        .chunks(4)
        .map(|c| c.iter().collect::<String>())
        .collect::<Vec<_>>()
        .join(" ")
}
/// Compose the provenance string for a `remember` write. Precedence per
/// source: explicit flag > `ANAMN_HARNESS` / `ANAMN_SESSION` env >
/// absent. The OS is always recorded (compile-time constant, no privacy
/// surprise on a personal scope). Returns `None` for a bare user write
/// so existing rows and JSON shapes stay byte-identical.
fn compose_provenance(harness: Option<&str>, session: Option<&str>) -> Option<String> {
    fn clean(s: &str) -> Option<String> {
        let s = s.trim().to_lowercase();
        if s.is_empty() {
            None
        } else {
            Some(s)
        }
    }
    let harness = harness
        .map(str::to_string)
        .or_else(|| std::env::var("ANAMN_HARNESS").ok())
        .as_deref()
        .and_then(clean);
    let session = session
        .map(str::to_string)
        .or_else(|| std::env::var("ANAMN_SESSION").ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(128).collect::<String>());
    match (harness, session) {
        (None, None) => None,
        (h, s) => {
            let mut parts = Vec::new();
            if let Some(h) = h {
                parts.push(format!("harness:{h}"));
            }
            if let Some(s) = s {
                parts.push(format!("session:{s}"));
            }
            parts.push(format!("os:{}", std::env::consts::OS));
            Some(parts.join(" "))
        }
    }
}

/// Recovery comparison ignores whitespace only (base64 is case-sensitive).
fn normalize_recovery(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).collect()
}

/// True when the OS store answers at all (a present key or a working
/// empty store both count; absent/faulted means headless-style).
fn os_store_working() -> bool {
    anamn_core::keystore::OsStore.get_key().is_ok()
}

/// `anamn init`: create the store, bootstrapping the DB key when none
/// resolves. Runs before any store open. Existing keys and databases
/// behave exactly as before.
fn init_flow(json: bool, sync: Option<String>) -> Result<(), Failure> {
    let path = Store::default_path().map_err(Failure::new)?;
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(Error::from)
                .map_err(Failure::new)?;
        }
    }
    let (store, key_source, export_line) = match Store::open_with_resolved_key(&path) {
        Ok((store, src)) => (store, src.name().to_string(), None),
        Err(Error::MissingKey) => bootstrap_key(&path, json)?,
        Err(e) => return Err(Failure::new(e)),
    };
    init_finish(json, store, &path, sync, &key_source, export_line)
}

/// Try candidates against an existing store without storing anything.
/// Raw first (spaced user keys stay valid), then whitespace-stripped
/// (chunked recovery pastes). Returns the working canonical form.
fn verify_join_candidate(path: &std::path::Path, pasted: &str) -> Result<String, Failure> {
    if pasted.is_empty() {
        return Err(Failure {
            code: "missing-key".to_string(),
            message: "refusing empty key; nothing stored".to_string(),
        });
    }
    // Raw first so intentionally-spaced keys keep working.
    if Store::open(path, pasted).is_ok() {
        return Ok(pasted.to_string());
    }
    let stripped = normalize_recovery(pasted);
    if stripped != pasted && Store::open(path, &stripped).is_ok() {
        return Ok(stripped);
    }
    Err(Failure {
        code: "invalid".to_string(),
        message: "invalid: key does not open the existing store; nothing stored".to_string(),
    })
}

/// Bootstrap a key for a fresh home: generate, then store (interactive)
/// or print (headless). Refuses when a database file already exists:
/// joining it needs its own key, never a silent re-key.
fn bootstrap_key(
    path: &std::path::Path,
    json: bool,
) -> Result<(Store, String, Option<String>), Failure> {
    if path.exists() {
        let interactive = std::io::IsTerminal::is_terminal(&std::io::stdin()) && os_store_working();
        if interactive {
            // Join: paste the recovery value from the first device. The
            // candidate must open the store before anything is stored.
            let pasted = prompt_key("recovery value: ").map_err(|mut f: Failure| {
                f.message.push_str("; nothing stored");
                f
            })?;
            let canonical = verify_join_candidate(path, &pasted)?;
            // verify_join_candidate tries raw first (spaced live keys)
            // then whitespace-stripped (chunked recovery pastes).
            anamn_core::keystore::OsStore
                .set_key(&canonical)
                .map_err(keystore_fault)?;
            let store = Store::open(path, &canonical).map_err(Failure::new)?;
            return Ok((store, "joined-os-keystore".to_string(), None));
        }
        return Err(Failure {
            code: "missing-key".to_string(),
            message: format!(
                "missing key: a store already exists at {}; set {} (or the legacy {}) to its key, or run `anamn key set` with the recovery value",
                path.display(),
                store::KEY_ENV,
                store::TEST_KEY_ENV
            ),
        });
    }
    let key = generate_db_key()?;
    let interactive = std::io::IsTerminal::is_terminal(&std::io::stdin()) && os_store_working();
    if interactive {
        // Shown once, on stderr so `--json` stays parseable.
        eprintln!(
            "recovery value (save it now — never shown again):\n{}\n",
            chunk_recovery(&key)
        );
        let again = prompt_key("confirm recovery: ").map_err(|mut f: Failure| {
            f.message.push_str("; nothing stored");
            f
        })?;
        if normalize_recovery(&again) != normalize_recovery(&key) {
            return Err(Failure {
                code: "invalid".to_string(),
                message: "invalid: recovery mismatch; nothing stored, re-run `anamn init`"
                    .to_string(),
            });
        }
        anamn_core::keystore::OsStore
            .set_key(&key)
            .map_err(keystore_fault)
            .map_err(|mut f: Failure| {
                f.message
                    .push_str("; the recovery value above was NOT stored — save it or re-run");
                f
            })?;
        let store = Store::open(path, &key).map_err(Failure::new)?;
        return Ok((store, "generated-os-keystore".to_string(), None));
    }
    let line = format!("export {}=\"{}\"", store::KEY_ENV, key);
    let store = Store::open(path, &key).map_err(Failure::new)?;
    // Secret channel (#79): stderr, never stdout, so a piped log cannot
    // persist the key. Printed here — before any later step can fail —
    // because the store above is already written: `init --sync <bad>`
    // must never leave a written DB whose key was never shown.
    eprintln!("{line}\nno usable OS keystore here: set this in your shell before other commands");
    Ok((store, "generated-printed".to_string(), json.then_some(line)))
}

/// Finish `init` against an open store: optional sync pairing, then the
/// report. Identical for existing and bootstrapped keys.
fn init_finish(
    json: bool,
    store: Store,
    path: &std::path::Path,
    sync: Option<String>,
    key_source: &str,
    export_line: Option<String>,
) -> Result<(), Failure> {
    if let Some(s) = sync {
        if !anamn_sync::sync_allowed() {
            return Err(Failure {
                code: "unsupported".to_string(),
                message: "unsupported: sync is refused on Windows".to_string(),
            });
        }
        if s.starts_with("anamn-sync:1") {
            let inv = anamn_sync::parse_invite(&s).map_err(Failure::new)?;
            store.set_sync_url(&inv.url).map_err(Failure::new)?;
            store
                .set_mailbox_creds(&inv.token, &inv.key)
                .map_err(Failure::new)?;
            store.set_sync_enabled(true).map_err(Failure::new)?;
        } else if anamn_sync::is_http_url(&s) {
            if !anamn_sync::tls_or_loopback(&s) {
                return Err(Failure::new(Error::SyncBadUrl(
                    "refuse HTTP (non-loopback); use https://".to_string(),
                )));
            }
            store.set_sync_url(&s).map_err(Failure::new)?;
            store.set_sync_enabled(true).map_err(Failure::new)?;
        } else {
            let dir = anamn_sync::mailbox_dir_from_url(&s).map_err(Failure::new)?;
            std::fs::create_dir_all(&dir)
                .map_err(Error::from)
                .map_err(Failure::new)?;
            store.set_sync_url(&s).map_err(Failure::new)?;
            store.set_sync_enabled(true).map_err(Failure::new)?;
        }
    }
    let mut report = serde_json::json!({
        "db": path.display().to_string(),
        "device_id": store.device_id().map_err(Failure::new)?,
        "sync_enabled": store.sync_enabled().map_err(Failure::new)?,
        "url": store.sync_url().map_err(Failure::new)?,
        "key_source": key_source,
    });
    if export_line.is_some() {
        // Secret channel (#79, #97): `bootstrap_key` already printed the
        // key line to stderr, before any later step could fail; the
        // envelope keeps only a redacted pointer under the existing key.
        report["export"] = serde_json::json!("redacted: see stderr");
    }
    emit(json, &report, |r| {
        format!(
            "init {}\ndevice: {}\nsync: {}",
            r["db"].as_str().unwrap_or("?"),
            r["device_id"].as_str().unwrap_or("?"),
            if r["sync_enabled"] == true {
                "on"
            } else {
                "off"
            }
        )
    });
    Ok(())
}

/// Harness setup snippets. Pure strings: `setup` prints them and writes
/// nothing. Each harness shells out to `anamn --json` / `anamn remember`.
fn setup_text(
    claude: bool,
    codex: bool,
    opencode: bool,
    omp: bool,
    pi: bool,
    agy: bool,
    hermes: bool,
) -> String {
    const CLAUDE: &str = "# target: .claude/settings.json SessionStart / UserPromptSubmit\n\
        #   export ANAMN_HARNESS=claude ANAMN_SESSION=\"$SESSION_ID\"  # session id when the hook provides one\n\
        #   anamn --json context --budget 2000 -- \"$PROMPT\"\n\
        # CLAUDE.md: durable fact → anamn remember --text \"…\" --facet project";
    const CODEX: &str = "# target: ~/.codex/AGENTS.md and repo AGENTS.md\n\
        #   export ANAMN_HARNESS=codex  # plus ANAMN_SESSION=<id> when known\n\
        # Before planning: anamn --json context --budget 2000 -- \"<task>\"\n\
        # Durable decision: anamn remember --text \"…\" --facet project";
    const OPENCODE: &str = "# target: opencode.json hooks or AGENTS.md\n\
        #   export ANAMN_HARNESS=opencode  # plus ANAMN_SESSION=<id> when known\n\
        #   anamn --json context --budget 2000 -- \"$PROMPT\"\n\
        #   anamn remember --text \"…\" --facet project";
    const OMP: &str = "# omp: shell out to the CLI (no MCP)\n\
        #   export ANAMN_HARNESS=omp  # plus ANAMN_SESSION=<id> when known\n\
        #   anamn --json context --budget 2000 -- \"<task>\"\n\
        #   anamn remember --text \"…\" --facet project";
    const PI: &str = "# pi: shell out to the CLI (no MCP)\n\
        #   export ANAMN_HARNESS=pi  # plus ANAMN_SESSION=<id> when known\n\
        #   anamn --json context --budget 2000 -- \"<task>\"\n\
        #   anamn remember --text \"…\" --facet project";
    const AGY: &str = "# agy: shell out to the CLI (no MCP)\n\
        #   export ANAMN_HARNESS=agy  # plus ANAMN_SESSION=<id> when known\n\
        #   anamn --json context --budget 2000 -- \"<task>\"\n\
        #   anamn remember --text \"…\" --facet project";
    const HERMES: &str = "# target: Hermes Agent hooks or AGENTS.md (shell out to the CLI)\n\
        #   This is a CLI hook. It does NOT occupy Hermes `memory.provider`\n\
        #   and does not replace the OMH plugin tools; no MCP server is added.\n\
        #   export ANAMN_HARNESS=hermes  # plus ANAMN_SESSION=<id> when known\n\
        #   anamn --json context --budget 2000 -- \"$PROMPT\"   # abstain when the pack is empty\n\
        #   anamn remember --json --text \"…\" --facet project  # durable facts only, never chatter\n\
        #   Never send cron, subagent, or flush turns (skip unless agent_context is primary).\n\
        #   Capture is off by default; opt in with `anamn capture-turn` (never on Stop).";
    const HOOK: &str =
        "# capture hook (any shell, explicit only — do not auto-remember on Stop):\n\
        anamn remember --text \"...\" --facet global";

    let selected = [
        (claude, "claude", CLAUDE),
        (codex, "codex", CODEX),
        (opencode, "opencode", OPENCODE),
        (omp, "omp", OMP),
        (pi, "pi", PI),
        (agy, "agy", AGY),
        (hermes, "hermes", HERMES),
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

/// Parse a validity bound: absolute unix seconds, or a duration from now
/// (`30s`/`5m`/`12h`/`7d`/`2w`). Local only — nothing here needs a
/// network or a provider.
fn parse_when(s: &str) -> Result<i64, Error> {
    let s = s.trim();
    if s.is_empty() {
        return Err(Error::Invalid("empty time value".to_string()));
    }
    if s.bytes().all(|b| b.is_ascii_digit()) {
        return s
            .parse::<i64>()
            .map_err(|_| Error::Invalid(format!("bad unix timestamp: {s}")));
    }
    let (num, unit) = s.split_at(s.len() - 1);
    let n: i64 = num
        .parse()
        .map_err(|_| Error::Invalid(format!("bad time `{s}` (want <n>s|m|h|d|w)")))?;
    if n < 0 {
        return Err(Error::Invalid(format!(
            "negative duration `{s}` (use an absolute unix second to point at the past)"
        )));
    }
    let scale: i64 = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3_600,
        "d" => 86_400,
        "w" => 604_800,
        _ => {
            return Err(Error::Invalid(format!(
                "unknown time unit in `{s}` (want s|m|h|d|w)"
            )))
        }
    };
    Ok(store::now_secs().saturating_add(n.saturating_mul(scale)))
}

fn emit<T: serde::Serialize>(json: bool, data: &T, human: impl FnOnce(&T) -> String) {
    if json {
        print_json(true, data);
    } else {
        println!("{}", human(data));
    }
}

/// `search --json`: the standard envelope plus `total`/`truncated`, so a
/// caller can distinguish "50 matches" from "50 of 72" and page with
/// `--offset`/`--limit` (issue #65). `data` stays the memory array.
fn print_search_json(hits: &[store::Memory], total: usize, truncated: bool) {
    let envelope = serde_json::json!({
        "ok": true,
        "schema": store::SCHEMA_VERSION,
        "data": hits,
        "total": total,
        "truncated": truncated,
    });
    match serde_json::to_string(&envelope) {
        Ok(s) => println!("{s}"),
        Err(_) => println!(
            "{{\"ok\":false,\"schema\":{},\"error\":{{\"code\":\"internal\",\"message\":\"internal: failed to serialize response\"}}}}",
            store::SCHEMA_VERSION
        ),
    }
}

fn print_json<T: serde::Serialize>(ok: bool, data: &T) {
    let envelope = if ok {
        serde_json::json!({"ok": true, "schema": store::SCHEMA_VERSION, "data": data})
    } else {
        serde_json::json!({"ok": false, "schema": store::SCHEMA_VERSION, "error": data})
    };
    print_envelope(&envelope);
}

/// Print an already-built envelope. This prints the failure envelope
/// itself, so it never panics: a serialization failure falls back to a
/// hardcoded minimal envelope rather than an empty line.
fn print_envelope(envelope: &serde_json::Value) {
    match serde_json::to_string(envelope) {
        Ok(s) => println!("{s}"),
        Err(_) => println!(
            "{{\"ok\":false,\"schema\":{},\"error\":{{\"code\":\"internal\",\"message\":\"internal: failed to serialize response\"}}}}",
            store::SCHEMA_VERSION
        ),
    }
}

fn failure_json(message: &str, code: &str) -> serde_json::Value {
    serde_json::json!({"code": code, "message": message})
}

/// Caller harness for precedence: explicit flag wins, else
/// `ANAMN_HARNESS` env, else none. Empty strings count as none.
fn caller_harness(flag: Option<String>) -> Option<String> {
    flag.filter(|h| !h.trim().is_empty()).or_else(|| {
        std::env::var("ANAMN_HARNESS")
            .ok()
            .filter(|h| !h.trim().is_empty())
    })
}

/// Stored HTTPS mailbox (url, token) for device commands. `file://`
/// mailboxes have no server to enforce membership: P7 is HTTPS-only.
fn http_mailbox_creds(store: &Store) -> Result<(String, String), Failure> {
    let url = store.sync_url().map_err(Failure::new)?.ok_or_else(|| {
        Failure::new(Error::SyncNotOn(
            "sync is not on (run: anamn sync on … or sync accept)".to_string(),
        ))
    })?;
    if !anamn_sync::is_http_url(&url) {
        return Err(Failure::new(Error::SyncBadUrl(
            "device commands need an HTTPS mailbox (file:// has no registry)".to_string(),
        )));
    }
    let token = store
        .mailbox_token()
        .map_err(Failure::new)?
        .ok_or_else(|| {
            Failure::new(Error::SyncCredentials(
                "missing mailbox token (sync accept or ANAMN_MAILBOX_TOKEN)".to_string(),
            ))
        })?;
    Ok((url, token))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn join_fixture(tag: &str, key: &str) -> std::path::PathBuf {
        let path =
            std::env::temp_dir().join(format!("anamn-join-unit-{}-{}.db", std::process::id(), tag));
        let _ = std::fs::remove_file(&path);
        Store::open(&path, key).expect("fixture open");
        path
    }

    #[test]
    fn join_accepts_exact_key() {
        let path = join_fixture("exact", "join-exact-key-1");
        let got = match verify_join_candidate(&path, "join-exact-key-1") {
            Ok(v) => v,
            Err(_) => panic!("exact opens"),
        };
        assert_eq!(got, "join-exact-key-1");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn join_accepts_chunked_recovery_paste() {
        let key = "cRt3GmFgtcu+5qxbKijHtW1tLtT07MKZQg4ijIinHdc=";
        let path = join_fixture("chunked", key);
        let pasted = chunk_recovery(key);
        assert!(pasted.contains(' '));
        let got = match verify_join_candidate(&path, &pasted) {
            Ok(v) => v,
            Err(_) => panic!("chunked paste opens"),
        };
        assert_eq!(got, key);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn join_rejects_wrong_key_before_any_store() {
        let path = join_fixture("wrong", "join-live-key-1");
        let err = match verify_join_candidate(&path, "definitely-wrong-key") {
            Ok(_) => panic!("wrong key must refuse"),
            Err(e) => e,
        };
        assert_eq!(err.code, "invalid");
        assert!(err.message.contains("nothing stored"));
        // Fixture still opens with the live key: verification wrote nothing.
        assert!(Store::open(&path, "join-live-key-1").is_ok());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn join_rejects_empty_key() {
        let path = join_fixture("empty", "join-live-key-2");
        let err = match verify_join_candidate(&path, "") {
            Ok(_) => panic!("empty must refuse"),
            Err(e) => e,
        };
        assert_eq!(err.code, "missing-key");
        let _ = std::fs::remove_file(&path);
    }

    /// #66: a validity bound is either an absolute unix second or a
    /// duration from now, and the offset is applied against the clock.
    #[test]
    fn parse_when_accepts_unix_seconds_and_durations() {
        assert_eq!(parse_when("0").expect("epoch"), 0);
        assert_eq!(parse_when("1700000000").expect("absolute"), 1_700_000_000);
        for (spec, secs) in [
            ("30s", 30),
            ("5m", 300),
            ("12h", 43_200),
            ("7d", 604_800),
            ("2w", 1_209_600),
        ] {
            let before = store::now_secs();
            let got = parse_when(spec).expect(spec);
            let after = store::now_secs();
            assert!(
                (before + secs..=after + secs).contains(&got),
                "{spec}: {got} outside {}..={}",
                before + secs,
                after + secs
            );
        }
    }

    #[test]
    fn parse_when_rejects_bad_input() {
        for spec in [
            "",
            "  ",
            "d",
            "3q",
            "1D",
            "-5d",
            "-1",
            "99999999999999999999d",
        ] {
            assert!(parse_when(spec).is_err(), "{spec:?} must be refused");
        }
    }
}
