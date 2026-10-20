//! `anamn`: local-first AI-memory CLI (WP1 domain + WP2 context + WP3 portability).
//!
//! Commands: `remember`, `get`, `search`, `history`, `supersede`, `resolve`,
//! `context`, `export`, `import`.
//! Global `--json` prints the versioned envelope
//! `{ "ok", "schema": 1, "data" | "error": { "code", "message" } }`.
//! Exit codes: 0 ok, 1 failure, 2 usage (clap), 3 abstained
//! (`context` weak signal: no matches, not a failure).

use anamn_core::keystore::SecretStore;
use anamn_core::recommend;
use anamn_core::store::{self, Error, Store};
use clap::{Parser, Subcommand};

mod bench;
mod commands;
mod config;
mod dash;
mod extract;
mod import_hermes;
mod import_md;
mod judge;
mod notes;
mod semantic;
mod update;
mod wiring;

#[derive(Parser, Debug)]
#[command(name = "anamn", version, about = "Local-first AI-memory CLI")]
struct Cli {
    /// Emit the versioned JSON envelope instead of human-readable output.
    #[arg(long, global = true)]
    json: bool,

    /// Scoped auth token for dispatch authentication (or ANAMN_TOKEN).
    /// Pass with no value on `dash` to mint a startup `write`-scope token.
    /// `--token=<token>`: `=` is required because the value is optional, so
    /// a space-separated form would swallow the next positional
    /// (`anamn --token get mem_1` reads `get` as the credential).
    #[arg(long, global = true, num_args = 0..=1, require_equals = true, default_missing_value = "")]
    token: Option<String>,

    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// Store a new memory.
    Remember {
        /// Body text to remember.
        #[arg(long, required_unless_present = "body")]
        text: Option<String>,
        /// The body text, given without `--text` (`anamn remember "..."`):
        /// the form an agent guesses when it has not read the skill.
        #[arg(value_name = "TEXT", conflicts_with = "text")]
        body: Option<String>,
        /// Facet (repeatable; many can be true).
        #[arg(long = "facet")]
        facets: Vec<String>,
        /// Tag (repeatable).
        #[arg(long = "tag")]
        tags: Vec<String>,
        /// Cue (repeatable): `cmd:<prefix>`, `path:<glob>` or `err:<text>`,
        /// stored as a `cue:` tag. `hook cue` surfaces the memory when a
        /// tool call hits it.
        #[arg(long = "cue")]
        cues: Vec<String>,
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
        /// Opt-in capture-time dedup (#201): when the body is a
        /// near-duplicate (Jaccard >= 0.85) of a live memory, store nothing
        /// and return that memory's id instead.
        #[arg(long)]
        dedup: bool,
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
        /// Opt-in noise scrub (`redact` default, or `block`): heartbeat
        /// keep-alives, `NO_REPLY` no-ops, and restated system prompts.
        /// A section that is nothing but noise is skipped, not stored.
        #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "redact")]
        scrub_noise: Option<String>,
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
        /// Opt-in noise scrub (`redact` default, or `block`): heartbeat
        /// keep-alives, `NO_REPLY` no-ops, and restated system prompts.
        #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "redact")]
        scrub_noise: Option<String>,
    },
    /// Ingest a repository's commit history as memories (offline; one
    /// memory per commit, merge commits skipped). Re-imports conflict.
    ImportGit {
        /// Repository directory (defaults to the current directory).
        #[arg(long, default_value = ".")]
        repo: std::path::PathBuf,
        /// Newest N commits to read (1..=2000).
        #[arg(long, default_value_t = 200)]
        limit: usize,
        /// Only commits after REV: the `REV..HEAD` range. A value that
        /// starts with `-` is refused, so it can never become a git option.
        #[arg(long)]
        after: Option<String>,
        /// Facet (repeatable; defaults to `project` when omitted).
        #[arg(long = "facet")]
        facets: Vec<String>,
        /// Tag (repeatable).
        #[arg(long = "tag")]
        tags: Vec<String>,
        /// Print what would import; write nothing.
        #[arg(long)]
        dry_run: bool,
        /// Opt-in secret scrub (`redact` default, or `block`).
        #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "redact")]
        scrub: Option<String>,
        /// Opt-in noise scrub (`redact` default, or `block`): heartbeat
        /// keep-alives, `NO_REPLY` no-ops, and restated system prompts.
        #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "redact")]
        scrub_noise: Option<String>,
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
        /// Opt-in capture-time dedup (#201): a turn that is a
        /// near-duplicate of a live memory is not stored; its id is
        /// reported instead.
        #[arg(long)]
        dedup: bool,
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
        /// live set and ignores `--limit`/`--offset` (unless `--since`,
        /// `--until` or `--sort` makes it a paged listing). `--json` reports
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
        /// Only rows carrying every one of these facets (repeatable or
        /// comma-separated). Refused with `--as-of`, whose scan does not
        /// carry the filter (P6g, #205).
        #[arg(long = "facet", value_delimiter = ',', conflicts_with = "as_of")]
        facet: Vec<String>,
        /// Only rows carrying every one of these tags (repeatable or
        /// comma-separated). Refused with `--as-of`.
        #[arg(long = "tag", value_delimiter = ',', conflicts_with = "as_of")]
        tag: Vec<String>,
        /// Rank by the offline SimHash sketch instead of BM25: closest by
        /// Hamming distance first. v6 rows carry a sketch; older ones need
        /// `doctor --rebuild-sketches`. Refused with `--as-of` and
        /// `--recency-half-life` (#201 item 10).
        #[arg(long)]
        sketch: bool,
        /// Report, per hit, which retrieval arms produced it and which score
        /// terms moved it. `--json` gains a top-level `explain` array
        /// parallel to `data`; the human output gains one indented
        /// `explain:` line per hit. Ranking is unchanged (#258).
        #[arg(long)]
        explain: bool,
        /// Named ranking fusion: `weighted` (default) or `rrf` (reciprocal
        /// rank fusion over the signals that can discriminate). Refused with
        /// `--sketch`, `--as-of` and the whole-set `*`, which do not rank by
        /// the named signals, and refused where `[search]` in config.toml
        /// configures one. `--explain` reports the mode and the weights in
        /// force (#261).
        #[arg(long, conflicts_with_all = ["sketch", "as_of"])]
        fusion: Option<String>,
        /// Set one named ranking weight: `--weight NAME=VALUE`, repeatable
        /// or comma-separated. This command ranks by `bm25` and `recency`;
        /// the recency arm exists only with `--recency-half-life`, so a
        /// non-zero `recency` weight without it is refused (`0` is accepted).
        /// Defaults come from `[search.weights]` in config.toml; this flag
        /// wins.
        #[arg(long = "weight", value_delimiter = ',', conflicts_with_all = ["sketch", "as_of"])]
        weight: Vec<String>,
        /// Only rows last written at or after this time: a duration back
        /// from now (`30m`, `2h`, `1d`, `7d`, `2w`) or a unix timestamp.
        /// Filters on the current version's `updated_at`. With a query of
        /// `*` or empty, lists every live row in range (J4, #342).
        #[arg(long, value_parser = parse_ago_arg, conflicts_with_all = ["sketch", "as_of"])]
        since: Option<i64>,
        /// Only rows last written at or before this time (same forms as
        /// `--since`).
        #[arg(long, value_parser = parse_ago_arg, conflicts_with_all = ["sketch", "as_of"])]
        until: Option<i64>,
        /// `relevance` (default) or `recent` (newest `updated_at` first,
        /// no trust partition). Refused with `--sketch`, `--as-of`,
        /// `--recency-half-life`, `--fusion` and `--weight`.
        #[arg(
            long,
            value_enum,
            conflicts_with_all = ["sketch", "as_of", "recency_half_life", "fusion", "weight"]
        )]
        sort: Option<SearchSort>,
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
        /// Add a cue (repeatable), as `remember --cue`; the memory's other
        /// tags carry over.
        #[arg(long = "cue")]
        cues: Vec<String>,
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
    /// Relations: follows (temporal chain), relates (default),
    /// duplicates (feeds maintain proposals), extends, derives.
    /// Edges queue sync events and converge across devices.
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
        /// Apply one pending settle proposal (`sp_…`) and print its receipt;
        /// the other proposals stay pending.
        #[arg(long, value_name = "ID", conflicts_with_all = ["apply", "prune", "with_llm", "reject", "older_than", "provider", "model", "protocol", "keep_versions"])]
        accept: Option<String>,
        /// Discard one pending settle proposal (`sp_…`); no memory changes.
        #[arg(long, value_name = "ID", conflicts_with_all = ["apply", "prune", "with_llm", "older_than", "provider", "model", "protocol", "keep_versions"])]
        reject: Option<String>,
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
        /// A cleartext non-loopback base is refused before any request (#265).
        /// `--facet`/`--tag` narrow the candidate set before embedding (#260).
        #[arg(long)]
        semantic: Option<String>,
        /// Bodies embedded per `--semantic` call (default 200). Raise it to
        /// widen recall; the JSON reports how many were actually embedded.
        #[arg(long, default_value_t = recommend::SEMANTIC_CANDIDATE_CAP)]
        semantic_candidates: usize,
        /// Model name sent to the embeddings endpoint (optional).
        #[arg(long)]
        semantic_model: Option<String>,
        /// Only rows carrying every one of these facets (repeatable or
        /// comma-separated). Narrow the eligible rows before scoring, on
        /// the lexical and the `--semantic` path alike — under `--semantic`
        /// they are applied before embedding, so filtered-out bodies are
        /// never paid for (#260). Refused with `--as-of` and `--entity`,
        /// which select their own candidate sets (P6g, #205).
        #[arg(
            long = "facet",
            value_delimiter = ',',
            conflicts_with_all = ["as_of", "entity"]
        )]
        facet: Vec<String>,
        /// Only rows carrying every one of these tags (repeatable or
        /// comma-separated). Same conflicts as `--facet`.
        #[arg(
            long = "tag",
            value_delimiter = ',',
            conflicts_with_all = ["as_of", "entity"]
        )]
        tag: Vec<String>,
        /// Record the packed bodies in the local serve log, so a later
        /// `import --skip-served` can refuse to re-ingest them. Local
        /// only (never synced) and off by default (#201).
        #[arg(long)]
        record: bool,
        /// Report, per packed item, which retrieval arms produced it and
        /// which score terms moved it, plus a `{"packed": false, "reason":
        /// "over-budget"}` entry for every scored row that did not fit.
        /// `--json` gains a top-level `explain` array; the human output
        /// gains one indented `explain:` line per packed item. Ranking is
        /// unchanged (#258).
        #[arg(long)]
        explain: bool,
        /// Pack the stored body in full. Without it, each packed item
        /// carries a deterministic summary of its body — computed at pack
        /// time, no model call, no network — of at most 160 characters
        /// *including* its trailing `…`: a body over that keeps its first
        /// 159 characters, cut back to the last whitespace there, so the
        /// cut never lands mid-word (with no whitespace in those 159 it is
        /// a hard cut), and a body of 160 or fewer packs unchanged.
        /// `--explain` reports `summary_displaced`, how many body
        /// characters each summary left out; it is absent when nothing was
        /// displaced, which includes `--detail` (#270).
        #[arg(long)]
        detail: bool,
        /// Named ranking fusion: `weighted` (default) or `rrf` (reciprocal
        /// rank fusion over the signals that can discriminate). Refused with
        /// `--semantic` and `--entity`, which do not rank by the named
        /// signals, and refused where `[context]` in config.toml configures
        /// one. `--explain` reports the mode and the weights in force
        /// (#261).
        #[arg(long, conflicts_with_all = ["semantic", "entity"])]
        fusion: Option<String>,
        /// Set one named ranking weight: `--weight NAME=VALUE`, repeatable
        /// or comma-separated. Signals: bm25, recency, facet, link, entity,
        /// harness, feedback, penalty-imported, penalty-foreign, validity.
        /// Defaults come from `[context.weights]` in config.toml; this flag
        /// wins.
        #[arg(long = "weight", value_delimiter = ',', conflicts_with_all = ["semantic", "entity"])]
        weight: Vec<String>,
    },
    /// List canonical entity names, or map a memory to one:
    /// `entity <name> <id>` adds an explicit alias (`--drop` removes it).
    Entity {
        /// Canonical entity name (omit `name` and `id` to list all).
        #[arg(requires = "id")]
        name: Option<String>,
        /// Memory id to alias to `name`.
        #[arg(requires = "name")]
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
        /// Print the resolved settings, the transport class
        /// (`loopback`/`public-tls`) and the endpoint that would be called,
        /// then exit without sending anything. A base the guard refuses
        /// (`refused`) exits 1 with the same error the real call gives.
        #[arg(long)]
        dry_run: bool,
        /// Add an opt-in `evidence` block to `--json`: the source ids,
        /// versions, sizes and a short quote for each. Default off, so the
        /// default output is unchanged.
        #[arg(long)]
        evidence: bool,
        /// Drop sources whose bodies a previous `context --record` pack
        /// already served (#201). Off by default.
        #[arg(long)]
        skip_served: bool,
        /// Refine an existing observation instead of minting a new one
        /// (#201 item 1): when the verdict is a near-duplicate of a live
        /// observation, link the new sources to it and report the proof
        /// count. Its body is never rewritten. Off by default.
        #[arg(long)]
        consolidate: bool,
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
    Import {
        path: std::path::PathBuf,
        /// Opt-in secret scrub (`redact`, the default, or `block`).
        /// `block` skips an entry that carries a secret (#85).
        #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "redact")]
        scrub: Option<String>,
        /// Opt-in noise scrub (`redact`, the default, or `block`): heartbeat
        /// keep-alives, `NO_REPLY` no-ops, and restated system prompts. A
        /// body that is nothing but noise is skipped, not stored (#201).
        #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "redact")]
        scrub_noise: Option<String>,
        /// Refuse an entry whose body a previous `context --record` pack
        /// already served, so a re-ingestion loop cannot re-add it (#201).
        #[arg(long)]
        skip_served: bool,
    },
    /// Create the local store. Bootstraps the DB key on first run (generates + stores + confirms recovery). Optional --sync URL or invite; omit = local only.
    Init {
        /// Worker URL (`https://…`) or invite (`anamn-sync:1|…`, `:2|…`, `:3|…`). Skip = local.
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
        /// Print the resolved settings, the transport class
        /// (`loopback`/`public-tls`) and the endpoint that would be called,
        /// then exit without sending anything. A base the guard refuses
        /// (`refused`) exits 1 with the same error the real call gives.
        #[arg(long)]
        dry_run: bool,
    },
    /// Show resolved config path (never prints secrets).
    ConfigPath,
    /// Measure one provider+model over the LLM bench fixture (opt-in, local;
    /// numbers stay internal). Reports per task: quality, cold and warm
    /// latency, and a closed set of failure classes.
    Bench {
        /// Base URL of the OpenAI-compatible endpoint. The shared transport
        /// guard applies: `https://` or a loopback `http://`. Required for
        /// every provider except `apple-fm`, which resolves its own base.
        #[arg(long)]
        base_url: Option<String>,
        /// Model to measure.
        #[arg(long)]
        model: String,
        /// Provider preset for the key env and default protocol (`ollama`,
        /// `openai-compatible`, `openrouter`, `opencode-zen`), or `apple-fm`
        /// for the local Apple rung (resolved through the maintain probe).
        #[arg(long)]
        provider: Option<String>,
        /// Wire protocol: `chat` (default) or `responses`. Never inferred.
        #[arg(long)]
        protocol: Option<String>,
        /// Task kind to measure (repeatable): extraction, dedup, reflection,
        /// rerank. Omit for all of them.
        #[arg(long = "task")]
        tasks: Vec<String>,
        /// Attempts per fixture case: the first is the cold sample, the rest
        /// are warm (default 2).
        #[arg(long, default_value_t = 2)]
        attempts: usize,
        /// Per-request timeout in seconds (default 30, the product's own).
        #[arg(long, default_value_t = 30)]
        timeout_secs: u64,
    },
    /// Local dashboard on 127.0.0.1 only (same key as the CLI).
    Dash {
        /// Bind address. Only loopback: 127.0.0.1, localhost, or ::1.
        #[arg(long, default_value = "127.0.0.1")]
        bind: String,
        /// TCP port. 0 = ephemeral (tests).
        #[arg(long, default_value_t = 7431)]
        port: u16,
        /// Register the dash token with admin scope (minting one when none
        /// is given), which unlocks Sync now, Revoke device and Invite a
        /// device in the console (#384).
        #[arg(long)]
        admin: bool,
    },
    /// Summarize the bank: trust-tier mix, repeated entities, facet counts.
    Profile,
    /// Check the local store and report status (never prints the key).
    Doctor {
        /// Also run read-only vault-side note checks under DIR.
        #[arg(long, value_name = "DIR")]
        vault: Option<std::path::PathBuf>,
        /// Rebuild the full-text index from the live rows, then report.
        #[arg(long)]
        rebuild_fts: bool,
        /// Recompute every live row's embedding sketch, then report (#201).
        #[arg(long)]
        rebuild_sketches: bool,
        /// Also ask a remote (https) LLM base whether it answers. Loopback
        /// and tailnet bases are always asked; a remote one only with this.
        #[arg(long)]
        probe: bool,
    },
    /// Manage the database key: set it in the OS keystore, report where it
    /// comes from, rekey the database, or print it for safekeeping.
    Key {
        #[command(subcommand)]
        action: KeyAction,
    },
    /// Print or write harness setup snippets (CLI hooks; MCP hosts run `anamn mcp`).
    Setup {
        /// Print snippets to stdout and write nothing (with --install/--uninstall: print the plan).
        #[arg(long)]
        dry_run: bool,
        /// Wire a harness: write the anamn hook entry into its own config.
        #[arg(long, value_name = "HARNESS")]
        install: Option<String>,
        /// With --install: add the `anamn mcp` server as well (the usage
        /// skill and the CLI are the default).
        #[arg(long, requires = "install")]
        mcp: bool,
        /// Unwire a harness: remove exactly what `--install` added.
        #[arg(long, value_name = "HARNESS")]
        uninstall: Option<String>,
        /// Re-record a wired harness's config as it is now (edited by hand
        /// since install) as the baseline, so doctor reads it as wired and
        /// --uninstall/--refresh work on it again. Writes only the record.
        #[arg(long, value_name = "HARNESS", conflicts_with_all = ["install", "uninstall", "mcp", "claude", "codex", "opencode", "omp", "pi", "agy", "hermes"])]
        adopt: Option<String>,
        /// Re-install every wired harness whose wiring is outdated or whose
        /// recipe changed, with the flags it was installed with. Exits 1 if
        /// any harness was refused (a file edited since install).
        #[arg(long, conflicts_with_all = ["install", "uninstall", "adopt", "mcp", "claude", "codex", "opencode", "omp", "pi", "agy", "hermes"])]
        refresh: bool,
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
    /// Serve the Model Context Protocol over stdio (local only; no listener).
    Mcp {
        /// Expose read tools only: `remember` is refused.
        #[arg(long)]
        read_only: bool,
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
    /// Manage scoped auth tokens: create, list, revoke, log (issue #273).
    Token {
        #[command(subcommand)]
        action: TokenAction,
    },
    /// Forget a memory: local tombstone by default, or permanent erasure with `--hard`.
    Forget {
        /// Memory id to forget.
        id: String,
        /// Permanently remove all versions, links, feedback, and conflicts for this id.
        #[arg(long)]
        hard: bool,
    },
}

/// Scoped token operations under `anamn token ...`.
#[derive(Subcommand, Debug)]
enum TokenAction {
    /// Mint a new scoped token. Prints plaintext once.
    Create {
        /// Token name (unique).
        #[arg(long)]
        name: String,
        /// Privilege scope: read, write, or admin.
        #[arg(long)]
        scope: String,
        /// Expiry: a duration from now (`30d`, `12h`, `3600s`), or an
        /// absolute unix timestamp (same convention as
        /// `remember --valid-until`).
        #[arg(long)]
        ttl: Option<String>,
        /// Allowed daily UTC time window (HH:MM-HH:MM, e.g. 09:00-19:00).
        #[arg(long)]
        window: Option<String>,
        /// Host harness this token is minted for (e.g. claude, opencode, agy).
        #[arg(long)]
        harness: Option<String>,
    },
    /// List stored tokens (metadata only; never displays tokens or hashes).
    List,
    /// Revoke a token by name or id.
    Revoke {
        /// Token name or id to revoke.
        name_or_id: String,
    },
    /// Show the token audit log.
    Log,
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
    /// Print a pasteable HTTPS invite (`anamn-sync:3|url|key|nonce`): the
    /// one-time nonce admits exactly one device, and no credential travels
    /// in the string (#272).
    Invite {
        /// Bind the nonce to one device id. Required to give an enrolled
        /// device that has no write key its first one.
        #[arg(long = "for")]
        for_device: Option<String>,
    },
    /// Accept a pasteable HTTPS invite on this device.
    Accept {
        /// Invite string from `anamn sync invite`, or `-` to read it from
        /// stdin (keeps the mailbox key out of the process list).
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
        /// Retire the last device on purpose. That empties the allowlist,
        /// which returns the mailbox to legacy bearer-only mode (any Bearer
        /// can read and prune), so it must be asked for explicitly (#272).
        #[arg(long)]
        reopen_bootstrap: bool,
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
        /// Read stdin as the host's JSON payload (`prompt`, `session_id`,
        /// grok's `sessionId` or cursor's `conversation_id`),
        /// as Claude Code's `UserPromptSubmit` sends it, instead of as the
        /// prompt's bare text. agy's `PreInvocation` payload names its
        /// `conversationId` and a `transcriptPath` instead, and the prompt
        /// is read from that transcript, once per turn.
        #[arg(long, conflicts_with = "question")]
        payload: bool,
        /// Print the bodies as a prompt hook's JSON reply instead of bare
        /// text: `nested` (the default) is Claude's
        /// `{"hookSpecificOutput":{"additionalContext":…}}`, `flat` is
        /// cursor's `{"additional_context":…}` (#401), `steps` is agy's
        /// `{"injectSteps":[{"ephemeralMessage":…}]}`. A value needs `=`
        /// (`--hook-output=flat`); wins over `--json`. An abstention
        /// prints nothing, or `{}` for `steps`.
        #[arg(
            long,
            value_enum,
            num_args = 0..=1,
            require_equals = true,
            default_missing_value = "nested"
        )]
        hook_output: Option<HookOutput>,
        /// The turn prompt (or the latest user message). Read from stdin
        /// when omitted.
        question: Vec<String>,
    },
    /// Encode a finished turn from the harness's JSON payload on stdin
    /// (`user`/`prompt`, `assistant`/`last_assistant_message`, `session_id`,
    /// grok's camelCase `lastAssistantMessage`/`sessionId`, or cursor's
    /// `text`/`conversation_id`, whose prompt comes only from the stash
    /// `hook recall --payload` keeps, or agy's `Stop`, whose turn is read
    /// from its `transcriptPath`).
    /// Keeps only salient turns (an explicit "remember/always/from now on"
    /// or a correction), scrubbed and served from the next turn; a repeat
    /// reinforces the memory it duplicates. On unless `[hooks] capture =
    /// false` in config.toml. Silent with exit 0 on any failure.
    Capture {
        /// Store every primary turn, not only salient ones.
        #[arg(long)]
        all: bool,
    },
    /// Consolidate at session end: `maintain` proposals (dry-run, nothing
    /// applied), `sync now` when sync is on, and, with a named LLM, pending
    /// distil/supersede proposals from the turns captured since the last
    /// settle, at most once per window per device. The report is kept for
    /// `doctor`. Silent with exit 0 on any failure.
    Settle {
        /// Minutes a settle holds its window on this device.
        #[arg(long, default_value_t = 30)]
        every: u64,
    },
    /// Surface cued memories for a finished tool call, from the host's
    /// JSON payload on stdin (`tool_name`, `command` or `tool_input.command`,
    /// `paths` or `tool_input.file_path`, `error` for a failed call,
    /// `session_id` or `conversation_id`). Prints at most two bodies, each memory once per
    /// session, never a quarantined one. On unless `[hooks] cue = false` in
    /// config.toml. Silent with exit 0 on any failure.
    Cue {
        /// Print the bodies as a tool hook's JSON reply, which the host
        /// reads from stdout and hands to the model (#401): `nested` (the
        /// default) is grok's and Claude's `hookSpecificOutput` reply for
        /// `PostToolUse`, `flat` is cursor's `{"additional_context":…}`. A
        /// value needs `=` (`--hook-output=flat`); wins over `--json`.
        #[arg(
            long,
            value_enum,
            num_args = 0..=1,
            require_equals = true,
            default_missing_value = "nested"
        )]
        hook_output: Option<HookOutput>,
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
/// resolved endpoint and protocol, the transport class the call would use,
/// and whether a key is present — never the key, never a request.
///
/// #262: the preview runs the *same* transport guard as the real call, with
/// the caller's own namespace, so a preview can never promise a POST the
/// call then refuses. The refusal carries the transport class.
fn extract_dry_run(
    settings: &config::ExtractSettings,
    input_chars: usize,
    ns_transport: &str,
) -> Result<serde_json::Value, Error> {
    let transport =
        extract::guard_base_url(ns_transport, &settings.base_url, &settings.allow_hosts)
            .map_err(|f| f.error)?;
    Ok(serde_json::json!({
        "dry_run": true,
        "provider": settings.provider,
        "model": settings.model,
        "base_url": settings.base_url,
        "protocol": settings.protocol.name(),
        "endpoint": extract::endpoint(settings),
        "transport": transport.as_str(),
        "api_key": if settings.api_key.is_some() { "set" } else { "unset" },
        "input_chars": input_chars,
    }))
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
    /// Print the store key to stderr for safekeeping, after a typed
    /// confirmation. Never stdout (P5d, #203).
    ExportRecovery,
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

/// What a credential must be able to do to run a command (issue #273).
/// Ordered `Read < Write < Admin`, so `max` reads as "the stronger of the
/// two" when a flag raises a command's requirement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Access {
    Read,
    Write,
    Admin,
}

impl Access {
    fn name(self) -> &'static str {
        match self {
            Access::Read => "read",
            Access::Write => "write",
            Access::Admin => "admin",
        }
    }

    fn satisfied_by(self, scope: store::Scope) -> bool {
        match self {
            Access::Read => scope.can_read(),
            Access::Write => scope.can_write(),
            Access::Admin => scope.can_admin(),
        }
    }
}

/// Where a command's credential is checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Gate {
    /// The command opens the store and needs at least this access.
    Store(Access),
    /// The command runs before the store is opened, so there is no store to
    /// validate a credential against: `init` creates it, `key set` exists for
    /// a store that will not open, and `setup`/`update`/`bench`/`config-path`
    /// never touch it. `hook` and `completions` run on every turn and on
    /// shell startup, and must never break on an ambient `ANAMN_TOKEN`. A
    /// token is ignored here (never accepted, never refused): keep these
    /// commands off any credential you export.
    PreStore,
    /// The command validates the credential itself, per request, because it
    /// accepts one per call rather than once at startup: `dash` takes it as a
    /// URL/header/cookie and enforces a scope per route, `mcp` takes it per
    /// JSON-RPC call. See their modules for the per-route scopes.
    SelfGated,
}

/// The default-deny allowlist (issue #273). `review`/`doctor`/`context`/
/// `entity`/`reflect`/`maintain`/`forget` sit at the *least* access their
/// command needs; `Cmd::required_access` raises that for the flags that turn
/// a reader into a writer. `None` means the name is not classified, which
/// `Cmd::required_access` treats as `Admin` and
/// `every_subcommand_is_classified` refuses to let through.
///
/// The old shape was a denylist (`requires_admin`/`requires_write`), so any
/// command it forgot — `key` was one — fell through to the weakest
/// credential. This table inverts that: a command is reachable only by the
/// scopes it is listed for.
fn command_gate(name: &str) -> Option<Gate> {
    Some(match name {
        // Read: they never write to the store.
        "get" | "search" | "history" | "context" | "profile" | "export" | "export-md"
        | "doctor" | "review" | "reflect" | "entity" | "maintain" => Gate::Store(Access::Read),
        // Write: they add to, or tombstone, the store.
        "remember" | "supersede" | "resolve" | "promote" | "feedback" | "link" | "unlink"
        | "import" | "import-md" | "import-hermes" | "import-git" | "capture-turn" | "extract"
        | "forget" => Gate::Store(Access::Write),
        // Admin: they own the store's key, its credentials, its sync state,
        // or its irreversible maintenance. `key` is the *name-level* default
        // for its actions; `key_gate` splits it, because three of the four
        // never open the store.
        "key" | "token" | "sync" => Gate::Store(Access::Admin),
        // Gated per request by the command itself.
        "dash" | "mcp" => Gate::SelfGated,
        // No store, so no credential to check against.
        "init" | "setup" | "update" | "bench" | "config-path" | "hook" | "completions"
        | "notes" => Gate::PreStore,
        _ => return None,
    })
}

impl Cmd {
    /// The clap subcommand name for this value.
    fn name(&self) -> &'static str {
        match self {
            Cmd::Remember { .. } => "remember",
            Cmd::ImportMd { .. } => "import-md",
            Cmd::ImportHermes { .. } => "import-hermes",
            Cmd::ImportGit { .. } => "import-git",
            Cmd::CaptureTurn { .. } => "capture-turn",
            Cmd::Get { .. } => "get",
            Cmd::Search { .. } => "search",
            Cmd::History { .. } => "history",
            Cmd::Supersede { .. } => "supersede",
            Cmd::Resolve { .. } => "resolve",
            Cmd::Promote { .. } => "promote",
            Cmd::Feedback { .. } => "feedback",
            Cmd::Link { .. } => "link",
            Cmd::Unlink { .. } => "unlink",
            Cmd::Review { .. } => "review",
            Cmd::Maintain { .. } => "maintain",
            Cmd::Context { .. } => "context",
            Cmd::Entity { .. } => "entity",
            Cmd::Reflect { .. } => "reflect",
            Cmd::Export { .. } => "export",
            Cmd::ExportMd { .. } => "export-md",
            Cmd::Import { .. } => "import",
            Cmd::Init { .. } => "init",
            Cmd::Extract { .. } => "extract",
            Cmd::ConfigPath => "config-path",
            Cmd::Bench { .. } => "bench",
            Cmd::Dash { .. } => "dash",
            Cmd::Profile => "profile",
            Cmd::Doctor { .. } => "doctor",
            Cmd::Key { .. } => "key",
            Cmd::Setup { .. } => "setup",
            Cmd::Mcp { .. } => "mcp",
            Cmd::Hook { .. } => "hook",
            Cmd::Completions { .. } => "completions",
            Cmd::Update { .. } => "update",
            Cmd::Sync { .. } => "sync",
            Cmd::Notes { .. } => "notes",
            Cmd::Token { .. } => "token",
            Cmd::Forget { .. } => "forget",
        }
    }

    /// The access the flags raise a command to, for the flags that turn a
    /// reader into a writer. Never lowers, so an unlisted flag combination
    /// cannot fall below the command's floor in `command_gate`.
    fn flagged_access(&self) -> Access {
        match self {
            Cmd::Context { record: true, .. } => Access::Write,
            Cmd::Review { drop: Some(_), .. } => Access::Write,
            // `entity <name> <id>` writes an alias; `--drop` removes it.
            Cmd::Entity { name: Some(_), .. } | Cmd::Entity { id: Some(_), .. } => Access::Write,
            // `--provider` writes a quarantined observation, `--consolidate`
            // links one; without a provider nothing is written.
            Cmd::Reflect {
                provider: Some(_), ..
            }
            | Cmd::Reflect {
                consolidate: true, ..
            } => Access::Write,
            Cmd::Doctor {
                rebuild_fts: true, ..
            }
            | Cmd::Doctor {
                rebuild_sketches: true,
                ..
            } => Access::Write,
            Cmd::Maintain { apply: true, .. } => Access::Admin,
            // One proposal, accepted or rejected (#383): the same writes as
            // `review --drop` and `supersede`, so write scope, not admin.
            Cmd::Maintain {
                accept: Some(_), ..
            }
            | Cmd::Maintain {
                reject: Some(_), ..
            } => Access::Write,
            Cmd::Forget { hard: true, .. } => Access::Admin,
            _ => Access::Read,
        }
    }

    /// The access this command requires, or `None` when no credential is
    /// checked here (`Gate::PreStore` / `Gate::SelfGated`). Default-deny: an
    /// unclassified name is treated as admin.
    fn required_access(&self) -> Option<Access> {
        let gate = match self {
            // `key` is the one command that splits by action: `rekey` runs
            // against the open store, the other three run before it is opened.
            Cmd::Key { action } => key_gate(action),
            _ => match command_gate(self.name()) {
                Some(gate) => gate,
                None => Gate::Store(Access::Admin),
            },
        };
        match gate {
            Gate::Store(base) => Some(base.max(self.flagged_access())),
            Gate::PreStore | Gate::SelfGated => None,
        }
    }
}

/// `anamn key` splits by action. `rekey` rewrites the store's key, so it needs
/// the open store and an admin credential; `set`, `status` and
/// `export-recovery` run *before* the store is opened — a store that will not
/// open is exactly why `key set` exists — so there is nothing to validate a
/// credential against and none is checked (documented in `docs/cli.md`).
fn key_gate(action: &KeyAction) -> Gate {
    match action {
        KeyAction::Rekey => Gate::Store(Access::Admin),
        KeyAction::Set | KeyAction::Status | KeyAction::ExportRecovery => Gate::PreStore,
    }
}

/// Refuse a command the presented credential's scope does not reach
/// (issue #273). Runs before any command dispatch, so a refusal has written
/// nothing.
fn check_token_access(cmd: &Cmd, token: &str, store: &mut Store) -> Result<(), Failure> {
    let Some(required) = cmd.required_access() else {
        // `dash` and `mcp` authenticate per request, and a command handled
        // before the store opens never sees a credential. An empty value is
        // meaningful to `dash` (it mints one), so it is only refused for the
        // commands this gate actually covers.
        return Ok(());
    };
    if token.is_empty() {
        return Err(Failure::new(Error::Invalid(
            "refusing empty token".to_string(),
        )));
    }
    let auth = store.token_validate(token).map_err(Failure::new)?;
    if !required.satisfied_by(auth.scope) {
        return Err(Failure::new(Error::Invalid(format!(
            "{} scope required for this command",
            required.name()
        ))));
    }
    Ok(())
}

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

/// The harness descriptor for a `--install`/`--uninstall` name, or a usage
/// error that names the harnesses anamn knows.
fn harness(name: &str) -> Result<&'static wiring::Harness, Failure> {
    wiring::find(name).ok_or_else(|| {
        Failure::new(Error::Invalid(format!(
            "setup: unknown harness `{name}` (known: {})",
            wiring::known()
        )))
    })
}

fn run(cli: Cli) -> Result<(), Failure> {
    // `setup` never touches the store (and never the filesystem): handle it
    // before any db open so --dry-run provably writes nothing.
    if let Cmd::Setup {
        dry_run,
        install,
        mcp,
        uninstall,
        adopt,
        refresh,
        claude,
        codex,
        opencode,
        omp,
        pi,
        agy,
        hermes,
    } = &cli.cmd
    {
        if *refresh {
            if !wiring::refresh(*dry_run, cli.json)? {
                std::process::exit(1);
            }
            return Ok(());
        }
        if let Some(name) = adopt.as_deref() {
            return wiring::adopt(harness(name)?, *dry_run, cli.json);
        }
        // Wiring a harness is a config patch: no store, no key, no network.
        if install.is_some() || uninstall.is_some() {
            if *claude || *codex || *opencode || *omp || *pi || *agy || *hermes {
                return Err(Failure::new(Error::Invalid(
                    "setup: pass either --install/--uninstall or a snippet flag, not both"
                        .to_string(),
                )));
            }
            if install.is_some() && uninstall.is_some() {
                return Err(Failure::new(Error::Invalid(
                    "setup: pass either --install or --uninstall, not both".to_string(),
                )));
            }
        }
        if let Some(name) = install.as_deref() {
            // `claude-plugin` (#333) is folded into `claude` (J6, #345):
            // still accepted, and installs `claude`. `--uninstall
            // claude-plugin` keeps taking back what 0.8.0 wrote.
            let name = if name == "claude-plugin" {
                eprintln!(
                    "setup: `claude-plugin` is deprecated and folded into `claude`; \
                     installing `claude`"
                );
                "claude"
            } else {
                name
            };
            let h = harness(name)?;
            if *mcp && !h.has_mcp() {
                return Err(Failure::new(Error::Invalid(format!(
                    "setup: {name} has no MCP server to add; drop --mcp"
                ))));
            }
            return wiring::install(h, *mcp, *dry_run, cli.json);
        }
        if let Some(name) = uninstall.as_deref() {
            let h = harness(name)?;
            return wiring::uninstall(h, *dry_run, cli.json);
        }
        let any_harness = *claude || *codex || *opencode || *omp || *pi || *agy || *hermes;
        let text = setup_text(*claude, *codex, *opencode, *omp, *pi, *agy, *hermes);
        // A bare `setup` (no harness flag) is a preview: print and write
        // nothing, so a curious first run cannot silently drop an
        // all-harness file into the config dir (#150, #165). Only an
        // explicit harness flag writes.
        if *dry_run || !any_harness {
            if cli.json {
                print_json(true, &serde_json::json!({"snippets": text}));
            } else {
                println!("{text}");
            }
            if !*dry_run && let Ok(path) = setup_hooks_path() {
                eprintln!(
                    "anamn: no harness flag: printed the snippets and wrote nothing; pass --claude/--codex/--opencode/--omp/--pi/--agy/--hermes to write {}",
                    path.display()
                );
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
        // The running process is the old binary, and a harness is outdated
        // by the new binary's recipes, which only the new binary can judge.
        // So the cue is a wiring record, not a verdict (stderr, so `--json`
        // stdout stays one envelope).
        if report.applied && wiring::any_wired() {
            eprintln!(
                "anamn: run `anamn setup --refresh` to bring wired harnesses up to this release"
            );
        }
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
    // The bench measures a provider, not the bank: it opens no store, so a
    // missing key or store cannot mask a model result.
    if let Cmd::Bench {
        base_url,
        model,
        provider,
        protocol,
        tasks,
        attempts,
        timeout_secs,
    } = &cli.cmd
    {
        return bench::run(
            bench::BenchOptions {
                provider: provider.clone(),
                model: model.clone(),
                base_url: base_url.clone(),
                protocol: protocol.clone(),
                tasks: tasks.clone(),
                attempts: *attempts,
                timeout_secs: *timeout_secs,
            },
            cli.json,
        );
    }
    if let Cmd::Key { action } = &cli.cmd {
        match action {
            KeyAction::Set => return commands::key::set(cli.json),
            KeyAction::Status => return commands::key::status(cli.json),
            KeyAction::ExportRecovery => return commands::key::export_recovery(cli.json),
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
        commands::hook::run(action, cli.json)?;
        return Ok(());
    }

    // Completions need neither the store nor the key: print and exit.
    if let Cmd::Completions { shell } = &cli.cmd {
        commands::completions::print(shell)?;
        return Ok(());
    }

    // `notes` operations (init, new) operate purely on the Obsidian vault
    // filesystem and do not require the encrypted database or key.
    if let Cmd::Notes { action } = &cli.cmd {
        return commands::notes::run(action, cli.json);
    }

    let resolved_token = cli
        .token
        .clone()
        .or_else(|| std::env::var("ANAMN_TOKEN").ok().filter(|t| !t.is_empty()));

    // The MCP server owns its own process lifetime and opens no store of its
    // own: each tool call opens what it needs. Handling it here means the
    // server answers the handshake even when the store is missing or unkeyed,
    // and the per-call failure is reported where the model can read it.
    if let Cmd::Mcp { read_only } = &cli.cmd {
        return commands::mcp::run(commands::mcp::Options {
            read_only: *read_only,
            token: resolved_token,
        });
    }

    let path = Store::default_path().map_err(Failure::new)?;
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(Error::from)
            .map_err(Failure::new)?;
    }
    let (mut store, key_source) = Store::open_with_resolved_key(&path).map_err(Failure::new)?;

    // Scoped token enforcement (issue #273): a per-scope allowlist, default
    // deny, applied before any command runs. `dash` and `mcp` are excluded
    // because they validate the credential per request themselves (a token
    // can arrive with each call, not only at startup); commands handled
    // above return before this point and never see the store.
    if let Some(tok_str) = &resolved_token {
        check_token_access(&cli.cmd, tok_str, &mut store)?;
    }

    let json = cli.json;

    match cli.cmd {
        Cmd::Remember {
            text,
            body,
            facets,
            tags,
            cues,
            id,
            harness,
            session,
            valid_from,
            valid_until,
            scrub,
            dedup,
        } => {
            commands::remember::run(
                &mut store,
                commands::remember::Options {
                    // clap requires exactly one of the two.
                    text: text.or(body).unwrap_or_default(),
                    facets,
                    tags,
                    cues,
                    id,
                    harness,
                    session,
                    valid_from,
                    valid_until,
                    scrub,
                    dedup,
                },
                json,
            )?;
        }
        Cmd::Get { id, linked } => {
            commands::query::get(&mut store, id, linked, json)?;
        }
        Cmd::Search {
            query,
            as_of,
            prefer_harness,
            limit,
            offset,
            recency_half_life,
            facet,
            tag,
            sketch,
            explain,
            fusion,
            weight,
            since,
            until,
            sort,
        } => {
            commands::query::search(
                &mut store,
                commands::query::SearchOptions {
                    query,
                    as_of,
                    prefer_harness,
                    limit,
                    offset,
                    recency_half_life,
                    facet,
                    tag,
                    sketch,
                    explain,
                    fusion,
                    weight,
                    since,
                    until,
                    sort,
                },
                json,
            )?;
        }
        Cmd::History { id, as_of } => {
            commands::query::history(&mut store, id, as_of, json)?;
        }
        Cmd::Supersede {
            old,
            text,
            valid_from,
            valid_until,
            cues,
        } => {
            commands::transitions::supersede(
                &mut store,
                commands::transitions::SupersedeOptions {
                    old,
                    text,
                    valid_from,
                    valid_until,
                    cues,
                },
                json,
            )?;
        }
        Cmd::Resolve {
            conflict,
            promote,
            keep,
        } => {
            commands::transitions::resolve(&mut store, conflict, promote, keep, json)?;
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
        Cmd::Feedback { id, action } => commands::review::feedback(&mut store, id, action, json)?,
        Cmd::Link { from, to, as_ } => {
            commands::links::link(&mut store, from, to, as_, json)?;
        }
        Cmd::Unlink { from, to, as_ } => {
            commands::links::unlink(&mut store, from, to, as_, json)?;
        }
        Cmd::Review { older_than, drop } => {
            commands::review::review(&mut store, older_than, drop, json)?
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
            accept,
            reject,
        } => {
            if let Some(id) = accept {
                let receipt =
                    commands::maintain::accept_proposal(&mut store, &id).map_err(Failure::new)?;
                emit(json, &receipt, commands::maintain::receipt_line);
                return Ok(());
            }
            if let Some(id) = reject {
                let receipt =
                    commands::maintain::reject_proposal(&mut store, &id).map_err(Failure::new)?;
                emit(json, &receipt, commands::maintain::receipt_line);
                return Ok(());
            }
            commands::maintain::run(
                &mut store,
                commands::maintain::Options {
                    older_than,
                    apply,
                    with_llm,
                    provider,
                    model,
                    protocol,
                    prune,
                    keep_versions,
                },
                json,
            )?;
        }
        Cmd::Export {
            out,
            plaintext,
            confirm,
        } => {
            commands::export::run(
                &mut store,
                commands::export::Options {
                    out,
                    plaintext,
                    confirm,
                },
                json,
            )?;
        }
        Cmd::ExportMd { out, scrub } => {
            commands::export::markdown(&mut store, out, scrub, json)?;
        }
        Cmd::Import {
            path,
            scrub,
            scrub_noise,
            skip_served,
        } => {
            commands::import::run(&mut store, path, scrub, scrub_noise, skip_served, json)?;
        }
        Cmd::ImportMd {
            paths,
            facets,
            tags,
            vault,
            dry_run,
            no_split,
            scrub,
            scrub_noise,
        } => {
            commands::import::run_md(
                &mut store,
                commands::import::ImportMdOptions {
                    paths,
                    facets,
                    tags,
                    vault,
                    dry_run,
                    scrub,
                    noise: scrub_noise,
                    no_split,
                },
                json,
            )?;
        }
        Cmd::ImportHermes {
            l1,
            omh,
            dry_run,
            include_volatile,
            scrub,
            scrub_noise,
        } => {
            commands::import::run_hermes(
                &mut store,
                commands::import::ImportHermesOptions {
                    l1,
                    omh,
                    dry_run,
                    include_volatile,
                    scrub,
                    noise: scrub_noise,
                },
                json,
            )?;
        }
        Cmd::ImportGit {
            repo,
            limit,
            after,
            facets,
            tags,
            dry_run,
            scrub,
            scrub_noise,
        } => {
            commands::import_git::run(
                &mut store,
                commands::import_git::ImportGitOptions {
                    repo,
                    limit,
                    after,
                    facets,
                    tags,
                    dry_run,
                    scrub,
                    noise: scrub_noise,
                },
                json,
            )?;
        }
        Cmd::CaptureTurn {
            user,
            assistant,
            session,
            agent_context,
            scrub,
            dedup,
        } => {
            commands::capture::run(
                &mut store,
                commands::capture::CaptureTurnOptions {
                    user,
                    assistant,
                    session,
                    agent_context,
                    scrub,
                    dedup,
                },
                json,
            )?;
        }
        Cmd::Init { .. } => {
            return Err(Failure {
                code: "internal".to_string(),
                message: "internal: init must be handled before the store opens".to_string(),
            });
        }
        Cmd::Bench { .. } => {
            return Err(Failure {
                code: "internal".to_string(),
                message: "internal: bench must be handled before the store opens".to_string(),
            });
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
            commands::extract::run(
                &mut store,
                commands::extract::ExtractOptions {
                    text,
                    file: file_path,
                    provider,
                    model,
                    base_url,
                    protocol,
                    dry_run,
                },
                json,
            )?;
        }
        Cmd::Dash { bind, port, admin } => {
            // Token precedence: the flag (empty = mint one), then the env
            // var, then none (documented as trusting every local user).
            // `--admin` always has one: admin actions need a credential.
            let token = match resolved_token {
                Some(t) if t.is_empty() => Some(mint_dash_token().map_err(Failure::new)?),
                Some(t) => Some(t),
                None => std::env::var("ANAMN_DASH_TOKEN")
                    .ok()
                    .filter(|t| !t.is_empty()),
            };
            let token = match token {
                None if admin => Some(mint_dash_token().map_err(Failure::new)?),
                t => t,
            };
            let health = dash::Health {
                db_path: &path,
                key_source: key_source.name(),
            };
            dash::serve(&mut store, &bind, port, json, token, admin, health)
                .map_err(Failure::new)?;
        }
        Cmd::ConfigPath => {
            return Err(Failure {
                code: "internal".to_string(),
                message: "internal: ConfigPath must be handled before the store opens".to_string(),
            });
        }
        Cmd::Update { .. } => {
            return Err(Failure {
                code: "internal".to_string(),
                message: "internal: update must be handled before the store opens".to_string(),
            });
        }
        Cmd::Profile => {
            commands::profile::run(&store, json)?;
        }
        Cmd::Doctor {
            vault,
            rebuild_fts,
            rebuild_sketches,
            probe,
        } => {
            commands::doctor::run(
                &store,
                &path,
                key_source,
                vault,
                rebuild_fts,
                rebuild_sketches,
                probe,
                json,
            )?;
        }
        Cmd::Key {
            action: KeyAction::Rekey,
        } => {
            commands::key::rekey(&mut store, key_source, json)?;
        }
        Cmd::Key {
            action: KeyAction::Set,
        }
        | Cmd::Key {
            action: KeyAction::Status,
        }
        | Cmd::Key {
            action: KeyAction::ExportRecovery,
        } => return Err(Failure {
            code: "internal".to_string(),
            message:
                "internal: key set/status/export-recovery must be handled before the store opens"
                    .to_string(),
        }),
        Cmd::Setup { .. } => {
            return Err(Failure {
                code: "internal".to_string(),
                message: "internal: setup must be handled before the store opens".to_string(),
            });
        }
        Cmd::Mcp { .. } => {
            return Err(Failure {
                code: "internal".to_string(),
                message: "internal: mcp must be handled before the store opens".to_string(),
            });
        }
        Cmd::Notes { .. } => {
            return Err(Failure {
                code: "internal".to_string(),
                message: "internal: notes operations must be handled before the store opens"
                    .to_string(),
            });
        }
        Cmd::Sync { action } => {
            commands::sync::run(&mut store, action, json)?;
        }
        Cmd::Context {
            budget,
            question,
            as_of,
            prefer_harness,
            entity,
            semantic,
            semantic_model,
            semantic_candidates,
            facet,
            tag,
            record,
            explain,
            fusion,
            weight,
            detail,
        } => {
            commands::context::run(
                &mut store,
                commands::context::ContextOptions {
                    budget,
                    question,
                    as_of,
                    prefer_harness,
                    entity,
                    semantic,
                    semantic_model,
                    semantic_candidates,
                    facet,
                    tag,
                    record,
                    explain,
                    fusion,
                    weight,
                    detail,
                },
                json,
            )?;
        }
        Cmd::Entity { name, id, drop } => {
            commands::entity::run(&mut store, name, id, drop, json)?;
        }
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
            skip_served,
            consolidate,
        } => {
            commands::reflect::run(
                &mut store,
                commands::reflect::ReflectOptions {
                    question,
                    ids,
                    budget,
                    provider,
                    model,
                    base_url,
                    protocol,
                    dry_run,
                    evidence,
                    skip_served,
                    consolidate,
                },
                json,
            )?;
        }
        Cmd::Token { action } => match action {
            TokenAction::Create {
                name,
                scope,
                ttl,
                window,
                harness,
            } => {
                commands::token::create(
                    &mut store,
                    &name,
                    &scope,
                    ttl.as_deref(),
                    window.as_deref(),
                    harness.as_deref(),
                    json,
                )?;
            }
            TokenAction::List => {
                commands::token::list(&store, json)?;
            }
            TokenAction::Revoke { name_or_id } => {
                commands::token::revoke(&mut store, &name_or_id, json)?;
            }
            TokenAction::Log => {
                commands::token::log(&store, json)?;
            }
        },
        Cmd::Forget { id, hard } => {
            if hard {
                let deleted = store.hard_delete(&id).map_err(Failure::new)?;
                if !deleted {
                    return Err(Failure::new(Error::NotFound(format!(
                        "memory not found: {id}"
                    ))));
                }
                if json {
                    print_json(
                        true,
                        &serde_json::json!({"id": id, "hard": true, "deleted": true}),
                    );
                } else {
                    println!("permanently erased memory {id}");
                }
            } else {
                store.tombstone(&id).map_err(Failure::new)?;
                if json {
                    print_json(true, &serde_json::json!({"id": id, "tombstone": true}));
                } else {
                    println!("tombstoned memory {id}");
                }
            }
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
    rebuild_sketches: bool,
    probe: LlmProbe,
) -> Result<DoctorReport, Error> {
    let fts_rebuilt = if rebuild_fts {
        Some(store.rebuild_fts()?)
    } else {
        None
    };
    let sketches_rebuilt = if rebuild_sketches {
        Some(store.rebuild_sketches()?)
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
    let wiring = wiring::report();
    let hooks = hooks_report(store)?;
    Ok(DoctorReport {
        db_path: path.display().to_string(),
        journal_mode: store.journal_mode()?,
        file_mode,
        key_source: key_source.to_string(),
        key_warning: anamn_core::keystore::test_key_warning(),
        install_method: std::env::current_exe()
            .map(|exe| update::install_method(&exe).name().to_string())
            .unwrap_or_else(|_| "unknown".to_string()),
        memories_live: store.list_live()?.len(),
        db_bytes: std::fs::metadata(path).map(|m| m.len()).unwrap_or(0),
        rows: store.row_counts()?,
        lifecycle: LifecycleCensus::of(store)?,
        vault: vault_report,
        fts_rebuilt,
        sketches_rebuilt,
        harnesses: commands::doctor::harness_matrix(&wiring, &hooks),
        wiring,
        hooks,
        llm: llm_report(probe),
    })
}

/// The `llm` section of `doctor` (#340): which endpoint the LLM steps would
/// call and the transport class the guard gives it, without sending
/// anything. Unconfigured when neither `[extract]` nor its env vars name a
/// provider or base URL — the steps that need a model are then skipped.
/// How far `doctor`'s LLM section may reach: `Never` for the dash, whose
/// single-threaded listener must not wait on a base (#382); `Local` asks
/// loopback and tailnet bases (the CLI default); `All` is `--probe`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum LlmProbe {
    Never,
    Local,
    All,
}

fn llm_report(probe: LlmProbe) -> serde_json::Value {
    let file = match config::load_file() {
        Ok(f) => f,
        Err(e) => return serde_json::json!({"configured": false, "error": e.to_string()}),
    };
    if !config::extract_named(&file) {
        return serde_json::json!({"configured": false});
    }
    match config::resolve_extract(&file, None, None, None, None) {
        Ok(s) => {
            let class = extract::transport_class(&s.base_url, &s.allow_hosts);
            let mut out = serde_json::json!({
                "configured": true,
                "provider": s.provider,
                "model": s.model,
                "base_url": s.base_url,
                "transport": class.as_str(),
            });
            // Local-first: loopback and tailnet bases are asked by default;
            // a remote one only when `--probe` says so. The env opt-out
            // beats the flag.
            if probe == LlmProbe::Never {
                out["probe"] = "skipped (dash)".into();
            } else if std::env::var("ANAMN_DOCTOR_PROBE").is_ok_and(|v| v == "off") {
                out["probe"] = "skipped (ANAMN_DOCTOR_PROBE=off)".into();
            } else if class == extract::TransportClass::PublicTls && probe != LlmProbe::All {
                out["probe"] = "skipped-remote".into();
            } else {
                let (reachable, probe) = match extract::probe(&s, extract::PROBE_TIMEOUT) {
                    extract::Probe::Reachable { status } => {
                        (true, format!("answered HTTP {status}"))
                    }
                    extract::Probe::Refused => {
                        (false, "refused by the transport guard".to_string())
                    }
                    extract::Probe::Timeout => (
                        false,
                        format!("no answer in {}s", extract::PROBE_TIMEOUT.as_secs()),
                    ),
                    extract::Probe::Unreachable(e) => (false, e),
                };
                out["reachable"] = reachable.into();
                out["probe"] = probe.into();
            }
            out
        }
        Err(e) => serde_json::json!({"configured": true, "error": e.to_string()}),
    }
}

/// The `hooks` section of `doctor` (A12). A config.toml that fails to load
/// leaves every switch off — the hooks read it the same way — and its error
/// is named, since `context` and `search` refuse the same file.
fn hooks_report(store: &Store) -> Result<serde_json::Value, Error> {
    let (switches, config_error) = match config::load_file() {
        Ok(c) => (
            serde_json::json!({"capture": c.hooks.capture, "cue": c.hooks.cue}),
            None,
        ),
        Err(e) => (
            serde_json::json!({"capture": false, "cue": false}),
            Some(e.to_string()),
        ),
    };
    let settle = store.hook_run("settle").ok().flatten().map(|(at, detail)| {
        serde_json::json!({
            "last_at": at,
            "report": detail.and_then(|d| serde_json::from_str::<serde_json::Value>(&d).ok()),
        })
    });
    let mut hooks = serde_json::json!({
        "switches": switches,
        // A read error here leaves the rest of `doctor` standing.
        "fired": store.hook_fired().unwrap_or_default(),
        "settle": settle,
    });
    if let Some(e) = config_error {
        hooks["config_error"] = serde_json::json!(e);
    }
    Ok(hooks)
}

/// Per-tier census for `doctor` (packet 4, #280): what the store records,
/// plus the dry run of the next `maintain` pass. The counts and the moves
/// come from the one `Store::lifecycle_gauge` call that `profile` and
/// `maintain` also use, so the three cannot disagree.
#[derive(serde::Serialize)]
struct LifecycleCensus {
    working: usize,
    episodic: usize,
    #[serde(rename = "long-term")]
    long_term: usize,
    /// How many memories the next `maintain` pass would move; the moves
    /// themselves are what `maintain` (dry run) lists.
    would_move: usize,
    /// Unix seconds at which the additive migration derived the tier of a
    /// store that predates the column (packet 4, #280). Absent when the store
    /// had the column from its first open. It is the boundary `--as-of`
    /// states: a tier reported for an instant before it is that derivation,
    /// not a replay, because the pre-packet bank recorded no transitions.
    #[serde(skip_serializing_if = "Option::is_none")]
    backfilled_at: Option<i64>,
}

impl LifecycleCensus {
    fn of(store: &Store) -> Result<Self, Error> {
        let gauge = store.lifecycle_gauge(anamn_core::store::now_secs())?;
        Ok(LifecycleCensus {
            working: gauge.working,
            episodic: gauge.episodic,
            long_term: gauge.long_term,
            would_move: gauge.moves.len(),
            backfilled_at: store.lifecycle_backfilled_at()?,
        })
    }
}

/// `doctor` report. The key source is resolved at open time: either the
/// env var *name* or `os-keystore`. The key material never appears here.
#[derive(serde::Serialize)]
struct DoctorReport {
    db_path: String,
    journal_mode: String,
    file_mode: String,
    key_source: String,
    /// The key came from the test-only variable in a release build (#297).
    #[serde(skip_serializing_if = "Option::is_none")]
    key_warning: Option<String>,
    install_method: String,
    memories_live: usize,
    /// Size of the store file in bytes (where the growth shows up).
    db_bytes: u64,
    /// Row census: versions, live rows, conflicts by state, sync_applied.
    rows: anamn_core::store::RowCounts,
    /// Per-tier census and the moves the next `maintain` pass would make
    /// (packet 4, #280).
    lifecycle: LifecycleCensus,
    #[serde(skip_serializing_if = "Option::is_none")]
    vault: Option<notes::VaultReport>,
    /// Present only when `--rebuild-fts` ran: rows now in the index.
    #[serde(skip_serializing_if = "Option::is_none")]
    fts_rebuilt: Option<usize>,
    /// Present only when `--rebuild-sketches` ran: rows now sketched.
    #[serde(skip_serializing_if = "Option::is_none")]
    sketches_rebuilt: Option<usize>,
    /// Which harnesses are wired to which binary, and anything foreign found
    /// in a host config (#256). Read-only.
    wiring: serde_json::Value,
    /// The automatic hooks on this device (A12): their `[hooks]` switches,
    /// when each fired for each harness, and the last settle report.
    hooks: serde_json::Value,
    /// Per harness, which jobs its recipe wires and when each last fired
    /// (J10, #348).
    harnesses: serde_json::Value,
    /// The LLM endpoint, its transport class (#340) and whether it answers
    /// (J10, #348); only a bounded `GET /models` is sent, and only to a
    /// base the owner named.
    llm: serde_json::Value,
}

/// anamn's own config directory: `$XDG_CONFIG_HOME/anamn`, else
/// `~/.config/anamn`. `setup` writes its snippet under it and `wiring`
/// keeps its record there — the harness's own config never holds anamn's
/// bookkeeping.
pub(crate) fn anamn_config_dir() -> Result<std::path::PathBuf, Error> {
    let base = match std::env::var("XDG_CONFIG_HOME") {
        Ok(xdg) if !xdg.is_empty() => std::path::PathBuf::from(xdg),
        _ => {
            let home = std::env::var("HOME")
                .map_err(|_| Error::Invalid("no HOME directory".to_string()))?;
            std::path::PathBuf::from(home).join(".config")
        }
    };
    Ok(base.join("anamn"))
}

/// Where `setup <harness>` writes the hook snippet.
fn setup_hooks_path() -> Result<std::path::PathBuf, Error> {
    Ok(anamn_config_dir()?.join("hooks").join("setup.md"))
}

fn write_setup_hooks(text: &str) -> Result<std::path::PathBuf, Error> {
    let path = setup_hooks_path()?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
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
    // Whitespace inside a value becomes `_`, so each stays one token and
    // cannot smuggle another (`capture:explicit`, `import:`) into the string.
    fn one_token(s: &str) -> String {
        s.split_whitespace().collect::<Vec<_>>().join("_")
    }
    fn clean(s: &str) -> Option<String> {
        let s = one_token(&s.to_lowercase());
        if s.is_empty() { None } else { Some(s) }
    }
    let harness = harness
        .map(str::to_string)
        .or_else(|| std::env::var("ANAMN_HARNESS").ok())
        .as_deref()
        .and_then(clean);
    let session = session
        .map(str::to_string)
        .or_else(|| std::env::var("ANAMN_SESSION").ok())
        .map(|s| one_token(&s))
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
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(Error::from)
            .map_err(Failure::new)?;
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
        if s.starts_with("anamn-sync:") {
            // v1/v2 carry a credential; v3 (an active allowlist) carries
            // only the mailbox key and the enrollment nonce (#272). Store
            // whatever the invite has; `sync accept` is what uses the nonce.
            let inv = anamn_sync::parse_invite(&s).map_err(Failure::new)?;
            store.set_sync_url(&inv.url).map_err(Failure::new)?;
            match inv.token.as_deref() {
                Some(token) => store
                    .set_mailbox_creds(token, &inv.key)
                    .map_err(Failure::new)?,
                None => store.set_mailbox_key(&inv.key).map_err(Failure::new)?,
            }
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
        # CLAUDE.md: durable fact → anamn remember --text \"…\" --facet project\n\
        # tools: anamn setup --install claude (anamn-memory skill; --mcp adds the MCP server through claude mcp)";
    const CODEX: &str = "# target: ~/.codex/AGENTS.md and repo AGENTS.md\n\
        #   export ANAMN_HARNESS=codex  # plus ANAMN_SESSION=<id> when known\n\
        # Before planning: anamn --json context --budget 2000 -- \"<task>\"\n\
        # Durable decision: anamn remember --text \"…\" --facet project";
    const OPENCODE: &str = "# target: anamn setup --install opencode (anamn-memory skill; --mcp adds the MCP server) or AGENTS.md\n\
        #   export ANAMN_HARNESS=opencode  # plus ANAMN_SESSION=<id> when known\n\
        #   anamn --json context --budget 2000 -- \"$PROMPT\"\n\
        #   anamn remember --text \"…\" --facet project";
    const OMP: &str = "# omp: shell out to the CLI (MCP hosts: anamn mcp)\n\
        #   export ANAMN_HARNESS=omp  # plus ANAMN_SESSION=<id> when known\n\
        #   anamn --json context --budget 2000 -- \"<task>\"\n\
        #   anamn remember --text \"…\" --facet project";
    const PI: &str = "# pi: shell out to the CLI (MCP hosts: anamn mcp)\n\
        #   export ANAMN_HARNESS=pi  # plus ANAMN_SESSION=<id> when known\n\
        #   anamn --json context --budget 2000 -- \"<task>\"\n\
        #   anamn remember --text \"…\" --facet project";
    const AGY: &str = "# agy: shell out to the CLI (MCP hosts: anamn mcp)\n\
        #   export ANAMN_HARNESS=agy  # plus ANAMN_SESSION=<id> when known\n\
        #   anamn --json context --budget 2000 -- \"<task>\"\n\
        #   anamn remember --text \"…\" --facet project";
    const HERMES: &str = "# target: Hermes Agent hooks or AGENTS.md (shell out to the CLI)\n\
        #   This is a CLI hook. It does NOT occupy Hermes `memory.provider`\n\
        #   and does not replace the OMH plugin tools; MCP hosts run anamn mcp.\n\
        #   export ANAMN_HARNESS=hermes  # plus ANAMN_SESSION=<id> when known\n\
        #   anamn --json context --budget 2000 -- \"$PROMPT\"   # abstain when the pack is empty\n\
        #   anamn remember --json --text \"…\" --facet project  # durable facts only, never chatter\n\
        #   Never send cron, subagent, or flush turns (skip unless agent_context is primary).\n\
        #   Capture is off by default; opt in with `anamn capture-turn` (never on Stop).\n\
        # tools: anamn setup --install hermes (recall hook and anamn-memory skill; --mcp adds the MCP server)";
    // A heading, and the default facet the CLI applies to a bare remember,
    // so the example matches what the command actually does (P6g, #205).
    const HOOK: &str = "## Generic capture hook (any shell)\n\
        #   Explicit only - never auto-remember on Stop.\n\
        #   Facets: project (default), idea, tech.\n\
        #   MCP hosts: anamn mcp serves the same store over stdio.\n\
        anamn remember --text \"...\" --facet project";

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
/// (`30s`/`5m`/`12h`/`7d`/`2w`). One convention for every time value in the
/// CLI (`remember --valid-until`, `supersede`, `token create --ttl`). Local
/// only — nothing here needs a network or a provider.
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
    // Cut the trailing unit character on a char boundary: a byte index
    // (`split_at(s.len() - 1)`) panics for a non-ASCII last character
    // (`--ttl 3é`, `--valid-until 3é`) instead of erroring.
    let mut chars = s.chars();
    let unit = chars.next_back().expect("checked non-empty above");
    let num = chars.as_str();
    let n: i64 = num
        .parse()
        .map_err(|_| Error::Invalid(format!("bad time `{s}` (want <n>s|m|h|d|w)")))?;
    if n < 0 {
        return Err(Error::Invalid(format!(
            "negative duration `{s}` (use an absolute unix second to point at the past)"
        )));
    }
    let scale: i64 = match unit {
        's' => 1,
        'm' => 60,
        'h' => 3_600,
        'd' => 86_400,
        'w' => 604_800,
        _ => {
            return Err(Error::Invalid(format!(
                "unknown time unit in `{s}` (want s|m|h|d|w)"
            )));
        }
    };
    Ok(store::now_secs().saturating_add(n.saturating_mul(scale)))
}

/// Parse a `search --since/--until` bound: a unix timestamp, or a duration
/// **back** from now (`30s`/`5m`/`12h`/`7d`/`2w`). The mirror of
/// [`parse_when`], which counts forward. Local only.
fn parse_ago(s: &str) -> Result<i64, Error> {
    let s = s.trim();
    if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) {
        return s
            .parse::<i64>()
            .map_err(|_| Error::Invalid(format!("bad unix timestamp: {s}")));
    }
    // `parse_when` validates the unit and the number; it counts forward, so
    // reflect its offset about now. A bad value keeps its message.
    let now = store::now_secs();
    let ahead = parse_when(s)?;
    Ok(now.saturating_sub(ahead.saturating_sub(now)))
}

/// clap `value_parser` for `--since`/`--until`: a bad value is a usage
/// error (exit 2) that names the accepted forms, not a runtime failure.
fn parse_ago_arg(s: &str) -> Result<i64, String> {
    parse_ago(s).map_err(|e| match e {
        Error::Invalid(m) => {
            format!("{m} (want a unix timestamp or a duration like 30m, 2h, 1d, 7d)")
        }
        other => other.to_string(),
    })
}

/// `hook recall|cue --hook-output`: the JSON a host reads a hook's
/// context from (#401).
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum HookOutput {
    /// `{"hookSpecificOutput":{"hookEventName":…,"additionalContext":…}}`
    /// (Claude Code, grok).
    Nested,
    /// `{"additional_context":…}` (cursor-agent).
    Flat,
    /// `{"injectSteps":[{"ephemeralMessage":…}]}`, and `{}` when there is
    /// nothing to add (agy).
    Steps,
}

/// `search --sort`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum SearchSort {
    Relevance,
    Recent,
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
/// `--explain` adds the parallel `explain` array beside `data`.
fn print_search_json(
    hits: &[store::Memory],
    total: usize,
    truncated: bool,
    explain: Option<&[recommend::Explain]>,
) {
    let mut envelope = serde_json::json!({
        "ok": true,
        "schema": store::SCHEMA_VERSION,
        "data": hits,
        "total": total,
        "truncated": truncated,
    });
    if let Some(explain) = explain {
        envelope["explain"] = serde_json::json!(explain);
    }
    print_envelope(&envelope);
}

/// `context --json --explain`: the standard envelope with the parallel
/// `explain` array beside `data` (issue #258).
fn print_json_explained<T: serde::Serialize>(data: &T, explain: &[recommend::Explain]) {
    print_envelope(&serde_json::json!({
        "ok": true,
        "schema": store::SCHEMA_VERSION,
        "data": data,
        "explain": explain,
    }));
}

/// One human `explain:` line for a scored hit (issue #258):
/// `  explain: total=0.94 arms=bm25:0.83 terms=relevance:0.83,recency:0.11
/// notes=trust-partition`. Fixed order (the canonical arm/term/note lists),
/// comma-separated `name:value`, values at two decimals. A run with a named
/// fusion in force appends `fusion=<mode> weights=<name:value,…>` (issue
/// #261) and prints a magnitude below `0.1` with four decimals — RRF's
/// contributions are around `1/60`, which two decimals cannot tell apart —
/// while a run with no fusion in play prints exactly what the pre-fusion CLI
/// printed, which the default byte-identity comparison depends on.
pub(crate) fn explain_line(explain: &recommend::Explain) -> String {
    let precise = explain.fusion.is_some();
    let render = |value: f64| -> String {
        // A hair below zero must not print as `-0.00`: the JSON keeps the
        // exact value, the human line reports the rounded one.
        let value = if value.abs() < 0.005 { 0.0 } else { value };
        if value == 0.0 {
            "0.00".to_string()
        } else if precise && value.abs() < 0.1 {
            format!("{value:.4}")
        } else {
            format!("{value:.2}")
        }
    };
    let pairs = |values: &[(String, f64)]| -> String {
        values
            .iter()
            .map(|(name, value)| format!("{name}:{}", render(*value)))
            .collect::<Vec<_>>()
            .join(",")
    };
    let arms: Vec<(String, f64)> = explain
        .arms
        .as_deref()
        .unwrap_or_default()
        .iter()
        .map(|a| (a.name.to_string(), a.value))
        .collect();
    let terms: Vec<(String, f64)> = explain
        .terms
        .as_deref()
        .unwrap_or_default()
        .iter()
        .map(|t| (t.name.to_string(), t.value))
        .collect();
    let notes = explain.notes.as_deref().unwrap_or_default().join(",");
    let fusion = match &explain.fusion {
        Some(f) => {
            let weights: Vec<(String, f64)> = f
                .weights
                .iter()
                .map(|w| (w.name.to_string(), w.value))
                .collect();
            format!(" fusion={} weights={}", f.mode, pairs(&weights))
        }
        None => String::new(),
    };
    // The body scalars the pack's summary left out (#270): absent on the
    // `--detail` path and when the summary packed the body unchanged, so a
    // short memory's line is exactly the pre-#270 one.
    let summary = match explain.summary_displaced {
        Some(n) => format!(" summary-packed={n}"),
        None => String::new(),
    };
    format!(
        "  explain: total={} arms={} terms={} notes={notes}{fusion}{summary}",
        render(explain.total.unwrap_or(0.0)),
        pairs(&arms),
        pairs(&terms),
    )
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

/// Stored HTTPS mailbox (url, optional owner credential) for device
/// commands. The bearer is optional: a device paired by a v3 invite holds
/// only its own write key and signs every request (#272). `file://`
/// mailboxes have no server to enforce membership: P7 is HTTPS-only.
fn http_mailbox_creds(store: &Store) -> Result<(String, Option<String>), Failure> {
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
    let token = store.mailbox_token().map_err(Failure::new)?;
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

    /// Parse a full argv into the subcommand, the way `main` does. Building
    /// the value through clap also proves the flag maps to the field the
    /// classification reads.
    fn cmd_of(args: &[&str]) -> Cmd {
        let mut argv = vec!["anamn"];
        argv.extend_from_slice(args);
        Cli::parse_from(argv).cmd
    }

    /// Issue #273: authorization is a default-deny allowlist, so every clap
    /// subcommand must be classified. A command added later would otherwise
    /// fall back to admin (safe, but silently unclassified) — this test is
    /// the gap detector, and it enumerates clap's own tree rather than a
    /// hand-kept list.
    #[test]
    fn every_subcommand_is_classified() {
        use clap::CommandFactory as _;
        // The whole tree, through the parser (`Subcommand` itself has no
        // `CommandFactory`).
        let command = Cli::command();
        let declared: Vec<String> = command
            .get_subcommands()
            .map(|c| c.get_name().to_string())
            .collect();
        assert!(
            declared.len() > 30,
            "the whole tree is enumerated: {declared:?}"
        );
        let missing: Vec<&String> = declared
            .iter()
            .filter(|name| command_gate(name).is_none())
            .collect();
        assert!(missing.is_empty(), "unclassified subcommands: {missing:?}");
        // Nested subcommands (token sync notes key hook) are reached through
        // their parent's gate.
        for parent in ["token", "sync", "notes", "key", "hook"] {
            let sub = command
                .find_subcommand(parent)
                .unwrap_or_else(|| panic!("{parent} exists"));
            assert!(
                sub.get_subcommands().next().is_some(),
                "{parent} has subcommands"
            );
        }
    }

    /// The flag-shaped writers, and the commands the old denylist forgot
    /// (issue #273 findings 1 and 2).
    #[test]
    fn flag_shaped_writers_are_classified() {
        for (args, want) in [
            (vec!["get", "mem_1"], Some(Access::Read)),
            (vec!["search", "q"], Some(Access::Read)),
            (vec!["context", "q"], Some(Access::Read)),
            (vec!["context", "--record", "q"], Some(Access::Write)),
            (vec!["review"], Some(Access::Read)),
            (vec!["review", "--drop", "mem_1"], Some(Access::Write)),
            (vec!["entity"], Some(Access::Read)),
            (vec!["entity", "Probe", "mem_1"], Some(Access::Write)),
            (
                vec!["entity", "Probe", "mem_1", "--drop"],
                Some(Access::Write),
            ),
            (vec!["reflect", "q"], Some(Access::Read)),
            (
                vec!["reflect", "--provider", "ollama", "q"],
                Some(Access::Write),
            ),
            (vec!["reflect", "q", "--consolidate"], Some(Access::Write)),
            (vec!["doctor"], Some(Access::Read)),
            (vec!["doctor", "--rebuild-fts"], Some(Access::Write)),
            (vec!["doctor", "--rebuild-sketches"], Some(Access::Write)),
            (vec!["maintain"], Some(Access::Read)),
            (vec!["maintain", "--prune"], Some(Access::Read)),
            (vec!["maintain", "--apply"], Some(Access::Admin)),
            (vec!["maintain", "--accept", "sp_1"], Some(Access::Write)),
            (vec!["maintain", "--reject", "sp_1"], Some(Access::Write)),
            (vec!["forget", "mem_1"], Some(Access::Write)),
            (vec!["forget", "mem_1", "--hard"], Some(Access::Admin)),
            (vec!["remember", "--text", "x"], Some(Access::Write)),
            (vec!["extract", "--text", "x"], Some(Access::Write)),
            (vec!["key", "rekey"], Some(Access::Admin)),
            // The other three actions return before the store is opened, so
            // no credential can be checked for them (`key_gate`).
            (vec!["key", "set"], None),
            (vec!["key", "status"], None),
            (vec!["key", "export-recovery"], None),
            (vec!["token", "list"], Some(Access::Admin)),
            (vec!["sync", "status"], Some(Access::Admin)),
            // No store is opened, so no credential can be checked.
            (vec!["update"], None),
            (vec!["completions", "zsh"], None),
            // Validated per request by the command itself.
            (vec!["dash"], None),
            (vec!["mcp"], None),
        ] {
            assert_eq!(cmd_of(&args).required_access(), want, "{args:?}");
        }
    }

    /// Scope ordering, and the default-deny backstop for a name nobody
    /// classified.
    #[test]
    fn scopes_map_to_access_least_to_most() {
        use store::Scope;
        for (access, allowed) in [
            (Access::Read, vec![Scope::Read, Scope::Write, Scope::Admin]),
            (Access::Write, vec![Scope::Write, Scope::Admin]),
            (Access::Admin, vec![Scope::Admin]),
        ] {
            for scope in [Scope::Read, Scope::Write, Scope::Admin] {
                assert_eq!(
                    access.satisfied_by(scope),
                    allowed.contains(&scope),
                    "{access:?} vs {scope:?}"
                );
            }
        }
        assert_eq!(command_gate("a-command-added-later"), None);
        // The per-name default for `key` stays admin, so a `KeyAction` added
        // later is gated unless `key_gate` says otherwise.
        assert_eq!(command_gate("key"), Some(Gate::Store(Access::Admin)));
    }

    /// A non-ASCII time value must be an error, not a panic on a byte index
    /// (issue #273 finding 6; this is the `remember --valid-until` site).
    #[test]
    fn parse_when_refuses_non_ascii_without_panicking() {
        for spec in ["3é", "é", "1١", "2é", "3\u{200b}"] {
            assert!(parse_when(spec).is_err(), "{spec:?} must be refused");
        }
    }

    /// A hair below zero must not print as `-0.00`, and a `-0.0` arm value
    /// (an exact sketch match) prints as `0.00` (issue #258).
    #[test]
    fn explain_line_never_prints_negative_zero() {
        let entry = recommend::Explain::scored(
            "01TEST".to_string(),
            &[("sketch", -0.0)],
            &[("validity", -0.0001)],
            &[],
            None,
        );
        assert_eq!(
            explain_line(&entry),
            "  explain: total=0.00 arms=sketch:0.00 terms=validity:0.00 notes="
        );
    }
}
