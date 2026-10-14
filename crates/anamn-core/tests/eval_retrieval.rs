//! P0c keyless retrieval eval harness: recall@k + abstention over a committed fixture.
//!
//! WHAT: a deterministic, offline evaluation of the default keyless path —
//! `Store::search_ranked` for recall, `recommend::context` for abstention —
//! wired into `make validate` (serial `cargo test` picks up this file).
//! No LLM, no embeddings, no network, no keys beyond the Store password.
//! The `--semantic` arm is out of scope until its own harness packet.
//!
//! WHY THRESHOLDS EXIST: every later retrieval change (entity boost, RRF
//! fusion, perf work) must prove "better or no worse" with numbers, not
//! vibes. `recall@5 >= baseline - epsilon` fails CI on ranking regressions;
//! `abstention == 1.0` is exact on purpose — a garbage query that packs junk
//! is a credibility bug, and the bar only moves with a documented reason.
//!
//! LIFECYCLE PACK COST (packet 4, #280): the second half of the same oracle
//! is character cost. `pack_chars_full` is the packed-character total over
//! the fixed query set under `PackDetail::Full` (every stored body, the
//! pre-lifecycle baseline), `pack_chars_tiered` the total under
//! `PackDetail::Tiered` (the CLI default: the recorded tier picks the text),
//! both at one fixed budget large enough that no pack is budget-truncated.
//! The tiered run must cost strictly less while packing the same memories
//! for the same queries; the labels that guarantee the quality half are the
//! unchanged recall/abstention/exclusion ones below.
//!
//! RE-RECORDING THE BASELINE (local only, never in CI):
//!   EVAL_RECORD=1 cargo test -p anamn-core --test eval_retrieval
//! then review the `git diff` of `eval-baseline.txt` in the same PR.
//! Re-record mode refuses to run when `CI` is set. Fixture edits, label
//! edits, and threshold changes all require the re-recorded baseline in the
//! same commit; thresholds ratchet upward only.
//!
//! Run: `ANAMN_TEST_KEY=test-key-wp1a cargo test -p anamn-core --test eval_retrieval`

mod common;

use anamn_core::recommend::{
    CtxError, PackDetail, context, context_entity, context_with_filter_fused_detail,
};
use anamn_core::store::{Lifecycle, LinkRelation, NewMemory, Store, WriteResult};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Allowed recall@5 dip below the committed baseline (index noise guard).
const EPS: f64 = 0.02;
/// One fixed budget for the pack-cost oracle (packet 4, #280): far above
/// anything this fixture packs, so neither arm is truncated and the two
/// character totals compare the packing policy alone.
const PACK_BUDGET: usize = 20_000;
/// Eval wall-clock is report-only (never gates CI): slow hardware must not flake.
const BASELINE_FILE: &str = "eval-baseline.txt";

fn tmp_path() -> common::TempPath {
    common::file("anamn-eval")
}

fn cleanup(path: &Path) {
    let _ = std::fs::remove_file(path);
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut os = path.as_os_str().to_owned();
        os.push(suffix);
        let _ = std::fs::remove_file(PathBuf::from(os));
    }
}

struct Row {
    id: &'static str,
    body: &'static str,
    facets: &'static [&'static str],
    tags: &'static [&'static str],
}

fn remember_row(store: &mut Store, row: &Row) {
    match store
        .remember(NewMemory {
            id: Some(row.id.to_string()),
            body: row.body.to_string(),
            facets: row.facets.iter().map(|s| s.to_string()).collect(),
            tags: row.tags.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        })
        .expect("remember fixture row")
    {
        WriteResult::Created(_) => {}
        WriteResult::Conflict(_) => panic!("fixture id collision: {}", row.id),
    }
}

// --- fixture: 8 entities x 6 rows -------------------------------------------
// Each body carries its entity name plus a unique rare-word pair; topic words
// (atlas, deploy, sync, ...) are shared on purpose so ranking is exercised.

const ENTITY_ROWS: &[Row] = &[
    Row {
        id: "e001",
        body: "Marisol Vega approved the atlas deploy checklist after the halcyon drumlin review.",
        facets: &["project"],
        tags: &["entity:marisol-vega", "project:atlas"],
    },
    Row {
        id: "e002",
        body: "Marisol Vega flagged the beacon mailbox latency during the bramblewick lantern drill.",
        facets: &["tech"],
        tags: &["entity:marisol-vega", "project:beacon"],
    },
    Row {
        id: "e003",
        body: "Marisol Vega prefers morning sync windows before the cartography atlas export.",
        facets: &["preference"],
        tags: &["entity:marisol-vega"],
    },
    Row {
        id: "e004",
        body: "Marisol Vega documented the rollback runbook beside the obsidian lodestar notes.",
        facets: &["project"],
        tags: &["entity:marisol-vega", "project:atlas"],
    },
    Row {
        id: "e005",
        body: "Marisol Vega triaged the harbor import queue under the palimpsest meridian lights.",
        facets: &["tech"],
        tags: &["entity:marisol-vega", "project:harbor"],
    },
    Row {
        id: "e006",
        body: "Marisol Vega sketched the dashboard graph mockup near the vervain quarrel sketches.",
        facets: &["idea"],
        tags: &["entity:marisol-vega"],
    },
    Row {
        id: "e007",
        body: "Tobias Ryn measured sync batching throughput with the caliper sondheim gauges.",
        facets: &["tech"],
        tags: &["entity:tobias-ryn"],
    },
    Row {
        id: "e008",
        body: "Tobias Ryn paged the on-call rotation after the fuligin nocturne alert.",
        facets: &["project"],
        tags: &["entity:tobias-ryn", "project:atlas"],
    },
    Row {
        id: "e009",
        body: "Tobias Ryn keeps a global allowlist of trusted devices in the argosy tannin vault.",
        facets: &["global"],
        tags: &["entity:tobias-ryn"],
    },
    Row {
        id: "e010",
        body: "Tobias Ryn timed the watermark prune job against the kestrel zither clock.",
        facets: &["tech"],
        tags: &["entity:tobias-ryn"],
    },
    Row {
        id: "e011",
        body: "Tobias Ryn prefers terse commit messages in the juniper umlaut style.",
        facets: &["preference"],
        tags: &["entity:tobias-ryn"],
    },
    Row {
        id: "e012",
        body: "Tobias Ryn drafted the migration plan on the pagoda wimple stationery.",
        facets: &["project"],
        tags: &["entity:tobias-ryn"],
    },
    Row {
        id: "e013",
        body: "Priya Natarajan audited the export redaction rules with the garnet fulmar lens.",
        facets: &["global"],
        tags: &["entity:priya-natarajan"],
    },
    Row {
        id: "e014",
        body: "Priya Natarajan paired on the mailbox pagination fix during the harbor linstock session.",
        facets: &["tech"],
        tags: &["entity:priya-natarajan", "project:harbor"],
    },
    Row {
        id: "e015",
        body: "Priya Natarajan runs the atlas onboarding checklist every neutron molasses Monday.",
        facets: &["project"],
        tags: &["entity:priya-natarajan", "project:atlas"],
    },
    Row {
        id: "e016",
        body: "Priya Natarajan quarantined the volatile import batch behind the opal ransom screen.",
        facets: &["project"],
        tags: &["entity:priya-natarajan"],
    },
    Row {
        id: "e017",
        body: "Priya Natarajan prefers async written updates over the quokka sarsen standup.",
        facets: &["preference"],
        tags: &["entity:priya-natarajan"],
    },
    Row {
        id: "e018",
        body: "Priya Natarajan prototyped the dashboard filter chips with tessel violin strings.",
        facets: &["idea"],
        tags: &["entity:priya-natarajan"],
    },
    Row {
        id: "e019",
        body: "Elias Frost chased the foreign-origin sync skew through the umbral wyvern logs.",
        facets: &["tech"],
        tags: &["entity:elias-frost"],
    },
    Row {
        id: "e020",
        body: "Elias Frost signed the mirror artifacts with the xanthic yarrow key.",
        facets: &["global"],
        tags: &["entity:elias-frost"],
    },
    Row {
        id: "e021",
        body: "Elias Frost keeps deploy notes for beacon in a zephyr alcove binder.",
        facets: &["project"],
        tags: &["entity:elias-frost", "project:beacon"],
    },
    Row {
        id: "e022",
        body: "Elias Frost debugged the retry storm using the bravura clavier traces.",
        facets: &["tech"],
        tags: &["entity:elias-frost"],
    },
    Row {
        id: "e023",
        body: "Elias Frost prefers plain-text runbooks like the cinder dormer manual.",
        facets: &["preference"],
        tags: &["entity:elias-frost"],
    },
    Row {
        id: "e024",
        body: "Elias Frost imagined a relation graph explorer dubbed the echinus forum viewer.",
        facets: &["idea"],
        tags: &["entity:elias-frost"],
    },
    Row {
        id: "e025",
        body: "Yuki Tanaka tuned the FTS ranking weights on the gimbal halide bench.",
        facets: &["tech"],
        tags: &["entity:yuki-tanaka"],
    },
    Row {
        id: "e026",
        body: "Yuki Tanaka shipped the harbor export template after the indigo jackal review.",
        facets: &["project"],
        tags: &["entity:yuki-tanaka", "project:harbor"],
    },
    Row {
        id: "e027",
        body: "Yuki Tanaka files incident timelines under the kirtle limpet archive.",
        facets: &["project"],
        tags: &["entity:yuki-tanaka"],
    },
    Row {
        id: "e028",
        body: "Yuki Tanaka prefers quiet focus blocks marked by the lotus mantel chime.",
        facets: &["preference"],
        tags: &["entity:yuki-tanaka"],
    },
    Row {
        id: "e029",
        body: "Yuki Tanaka charted the sync topology as a nimbus osier diagram.",
        facets: &["idea"],
        tags: &["entity:yuki-tanaka"],
    },
    Row {
        id: "e030",
        body: "Yuki Tanaka verified the checksum manifest with the platinum rook seal.",
        facets: &["global"],
        tags: &["entity:yuki-tanaka"],
    },
    Row {
        id: "e031",
        body: "Omar Haddad hardened the mailbox endpoint against the quarrel sloop probes.",
        facets: &["tech"],
        tags: &["entity:omar-haddad"],
    },
    Row {
        id: "e032",
        body: "Omar Haddad rotated the sync credentials following the rubric tango policy.",
        facets: &["global"],
        tags: &["entity:omar-haddad"],
    },
    Row {
        id: "e033",
        body: "Omar Haddad owns the atlas release checklist and the sable undine calendar.",
        facets: &["project"],
        tags: &["entity:omar-haddad", "project:atlas"],
    },
    Row {
        id: "e034",
        body: "Omar Haddad prefers short-lived tokens over the tawny vapid vaults.",
        facets: &["preference"],
        tags: &["entity:omar-haddad"],
    },
    Row {
        id: "e035",
        body: "Omar Haddad sketched the link graph overlay with umber widgeon pencils.",
        facets: &["idea"],
        tags: &["entity:omar-haddad"],
    },
    Row {
        id: "e036",
        body: "Omar Haddad load-tested the pull pagination under vellum xenon lamps.",
        facets: &["tech"],
        tags: &["entity:omar-haddad"],
    },
    Row {
        id: "e037",
        body: "Ingrid Solberg proofread the sync runbook beneath the willow yodel pines.",
        facets: &["project"],
        tags: &["entity:ingrid-solberg"],
    },
    Row {
        id: "e038",
        body: "Ingrid Solberg encrypted the vault backups with the zircon albatross cipher.",
        facets: &["global"],
        tags: &["entity:ingrid-solberg"],
    },
    Row {
        id: "e039",
        body: "Ingrid Solberg tracks harbor milestones on the brass cygnet board.",
        facets: &["project"],
        tags: &["entity:ingrid-solberg", "project:harbor"],
    },
    Row {
        id: "e040",
        body: "Ingrid Solberg prefers checklists that fit the dapper egret format.",
        facets: &["preference"],
        tags: &["entity:ingrid-solberg"],
    },
    Row {
        id: "e041",
        body: "Ingrid Solberg debugged the timeout cascade with a fennec grotto map.",
        facets: &["tech"],
        tags: &["entity:ingrid-solberg"],
    },
    Row {
        id: "e042",
        body: "Ingrid Solberg mocked the empty-state art as a heron instability sketch.",
        facets: &["idea"],
        tags: &["entity:ingrid-solberg"],
    },
    Row {
        id: "e043",
        body: "Diego Fuentes automated the formula bump script past the igloo julep gate.",
        facets: &["project"],
        tags: &["entity:diego-fuentes"],
    },
    Row {
        id: "e044",
        body: "Diego Fuentes sampled the latency histogram on the kipper loblolly rig.",
        facets: &["tech"],
        tags: &["entity:diego-fuentes"],
    },
    Row {
        id: "e045",
        body: "Diego Fuentes keeps the beacon changelog terse like the mongrel nectar log.",
        facets: &["project"],
        tags: &["entity:diego-fuentes", "project:beacon"],
    },
    Row {
        id: "e046",
        body: "Diego Fuentes prefers pairing sessions scored by the oriole paschal metronome.",
        facets: &["preference"],
        tags: &["entity:diego-fuentes"],
    },
    Row {
        id: "e047",
        body: "Diego Fuentes graphed the outbox backlog as a quern raft diagram.",
        facets: &["idea"],
        tags: &["entity:diego-fuentes"],
    },
    Row {
        id: "e048",
        body: "Diego Fuentes pinned the toolchain versions with the sphinx thole manifest.",
        facets: &["global"],
        tags: &["entity:diego-fuentes"],
    },
];

// --- fixture: project facts (atlas/beacon/harbor) ----------------------------

const PROJECT_ROWS: &[Row] = &[
    Row {
        id: "p001",
        body: "Atlas deploy runs the checklist twice before the abacus zephyr window.",
        facets: &["project"],
        tags: &["project:atlas"],
    },
    Row {
        id: "p002",
        body: "Atlas sync flushes the outbox in batches under the banyan crucible lamps.",
        facets: &["tech"],
        tags: &["project:atlas"],
    },
    Row {
        id: "p003",
        body: "Atlas rollback restores the watermark from the cadence dhow manifest.",
        facets: &["project"],
        tags: &["project:atlas"],
    },
    Row {
        id: "p004",
        body: "Atlas dashboard graphs the relation edges near the daffodil estuary panel.",
        facets: &["tech"],
        tags: &["project:atlas"],
    },
    Row {
        id: "p005",
        body: "Atlas export renders the live set past the elm farrier gate.",
        facets: &["project"],
        tags: &["project:atlas"],
    },
    Row {
        id: "p006",
        body: "Atlas import quarantines vault rows inside the garland haddock bay.",
        facets: &["project"],
        tags: &["project:atlas"],
    },
    Row {
        id: "p007",
        body: "Atlas latency budget holds p95 under the haven ibex line.",
        facets: &["tech"],
        tags: &["project:atlas"],
    },
    Row {
        id: "p008",
        body: "Atlas migration pins glibc beside the Jacobian krait lockfile.",
        facets: &["tech"],
        tags: &["project:atlas"],
    },
    Row {
        id: "p009",
        body: "Atlas packaging signs the tarball with the larch marlin stamp.",
        facets: &["project"],
        tags: &["project:atlas"],
    },
    Row {
        id: "p010",
        body: "Atlas doctor probes the keystore through the narrow oculus lens.",
        facets: &["tech"],
        tags: &["project:atlas"],
    },
    Row {
        id: "p011",
        body: "Atlas setup prints the hook snippet over the ponder quail printer.",
        facets: &["project"],
        tags: &["project:atlas"],
    },
    Row {
        id: "p012",
        body: "Atlas capture drops cron turns into the rill sconce bin.",
        facets: &["project"],
        tags: &["project:atlas"],
    },
    Row {
        id: "p013",
        body: "Atlas reflect banks one observation per the tansy urchin rule.",
        facets: &["project"],
        tags: &["project:atlas"],
    },
    Row {
        id: "p014",
        body: "Atlas extract distills index cards with the veldt wahoo press.",
        facets: &["tech"],
        tags: &["project:atlas"],
    },
    Row {
        id: "p015",
        body: "Beacon mailbox pages the allowlist past the alder bison gate.",
        facets: &["tech"],
        tags: &["project:beacon"],
    },
    Row {
        id: "p016",
        body: "Beacon invite mints tokens under the chancel dogwood arch.",
        facets: &["project"],
        tags: &["project:beacon"],
    },
    Row {
        id: "p017",
        body: "Beacon accept probes credentials beside the ember finch post.",
        facets: &["project"],
        tags: &["project:beacon"],
    },
    Row {
        id: "p018",
        body: "Beacon gc prunes old events beyond the grove heron mark.",
        facets: &["tech"],
        tags: &["project:beacon"],
    },
    Row {
        id: "p019",
        body: "Beacon pull paginates the tail with the iris drawbridge log.",
        facets: &["tech"],
        tags: &["project:beacon"],
    },
    Row {
        id: "p020",
        body: "Beacon push batches twenty events under the jacana kelp mast.",
        facets: &["tech"],
        tags: &["project:beacon"],
    },
    Row {
        id: "p021",
        body: "Beacon revoke drops devices past the levee mussel checkpoint.",
        facets: &["project"],
        tags: &["project:beacon"],
    },
    Row {
        id: "p022",
        body: "Beacon enroll lists members on the nickel ouzel roster.",
        facets: &["project"],
        tags: &["project:beacon"],
    },
    Row {
        id: "p023",
        body: "Beacon WAF sends the user agent string via the parka quetzal header.",
        facets: &["tech"],
        tags: &["project:beacon"],
    },
    Row {
        id: "p024",
        body: "Beacon timeouts guard the sockets behind the reed sander wall.",
        facets: &["tech"],
        tags: &["project:beacon"],
    },
    Row {
        id: "p025",
        body: "Beacon retry backs off under the sedge tanager awning.",
        facets: &["tech"],
        tags: &["project:beacon"],
    },
    Row {
        id: "p026",
        body: "Beacon store caps statement batches at the vireo upland mark.",
        facets: &["tech"],
        tags: &["project:beacon"],
    },
    Row {
        id: "p027",
        body: "Beacon poison rows skip and count past the waxwing yardarm post.",
        facets: &["tech"],
        tags: &["project:beacon"],
    },
    Row {
        id: "p028",
        body: "Beacon watermark resets on url change near the xeric zelkova stone.",
        facets: &["project"],
        tags: &["project:beacon"],
    },
    Row {
        id: "p029",
        body: "Harbor import maps vault paths with the agate bunting index.",
        facets: &["project"],
        tags: &["project:harbor"],
    },
    Row {
        id: "p030",
        body: "Harbor stable ids hash the posix path under the chert dowel press.",
        facets: &["tech"],
        tags: &["project:harbor"],
    },
    Row {
        id: "p031",
        body: "Harbor distill writes index cards in the flint grouse cabin.",
        facets: &["project"],
        tags: &["project:harbor"],
    },
    Row {
        id: "p032",
        body: "Harbor audit flags dangling pointers past the jasper hover rail.",
        facets: &["tech"],
        tags: &["project:harbor"],
    },
    Row {
        id: "p033",
        body: "Harbor scaffold seeds decisions flow refs notes near the kyanite lark shelf.",
        facets: &["project"],
        tags: &["project:harbor"],
    },
    Row {
        id: "p034",
        body: "Harbor backfill rewrites frontmatter under the loess murre lamp.",
        facets: &["tech"],
        tags: &["project:harbor"],
    },
    Row {
        id: "p035",
        body: "Harbor ingestion caps large files at the nuthatch oyster line.",
        facets: &["tech"],
        tags: &["project:harbor"],
    },
    Row {
        id: "p036",
        body: "Harbor symlinks are refused beyond the pumice rail spur.",
        facets: &["tech"],
        tags: &["project:harbor"],
    },
    Row {
        id: "p037",
        body: "Harbor crlf endings are flagged by the quartz roper check.",
        facets: &["tech"],
        tags: &["project:harbor"],
    },
    Row {
        id: "p038",
        body: "Harbor case collisions surface on the scree teal report.",
        facets: &["tech"],
        tags: &["project:harbor"],
    },
    Row {
        id: "p039",
        body: "Harbor wikilinks avoid backslashes past the tuff urial gate.",
        facets: &["tech"],
        tags: &["project:harbor"],
    },
    Row {
        id: "p040",
        body: "Harbor pointer fences keep the ids block under the vitric wren seal.",
        facets: &["tech"],
        tags: &["project:harbor"],
    },
    Row {
        id: "p041",
        body: "Harbor frontmatter holds nine keys on the xylem yurt table.",
        facets: &["project"],
        tags: &["project:harbor"],
    },
    Row {
        id: "p042",
        body: "Harbor summary lines open each note above the zinc abbey line.",
        facets: &["project"],
        tags: &["project:harbor"],
    },
];

// --- fixture: preference/global + idea/page rows ------------------------------

const EXTRA_ROWS: &[Row] = &[
    Row {
        id: "g001",
        body: "Weekend deploys are frozen except for the amber bezel breakglass.",
        facets: &["global"],
        tags: &[],
    },
    Row {
        id: "g002",
        body: "Every incident gets a written timeline before the brocade cymbal review.",
        facets: &["global"],
        tags: &[],
    },
    Row {
        id: "g003",
        body: "Secrets live in the keystore, never in the derby eider notes.",
        facets: &["global"],
        tags: &[],
    },
    Row {
        id: "g004",
        body: "Releases cut from a clean main checkout past the felt grebe gate.",
        facets: &["global"],
        tags: &[],
    },
    Row {
        id: "g005",
        body: "Release tags are verified before the homespun ibis announcement.",
        facets: &["global"],
        tags: &[],
    },
    Row {
        id: "g006",
        body: "Morning pages beat status meetings under the jodhpur kite routine.",
        facets: &["preference"],
        tags: &[],
    },
    Row {
        id: "g007",
        body: "Deep work blocks guard the calendar like a lacquer merlin shield.",
        facets: &["preference"],
        tags: &[],
    },
    Row {
        id: "g008",
        body: "Walking one-on-ones follow the narwhal towpath octave.",
        facets: &["preference"],
        tags: &[],
    },
    Row {
        id: "g009",
        body: "Demo Fridays show working software on the poplin quintal stage.",
        facets: &["preference"],
        tags: &[],
    },
    Row {
        id: "g010",
        body: "Retros end with one owner per the raglan satchel action.",
        facets: &["preference"],
        tags: &[],
    },
    Row {
        id: "g011",
        body: "Oncall rotations cap at one week under the sateen tassel rule.",
        facets: &["global"],
        tags: &[],
    },
    Row {
        id: "g012",
        body: "Postmortems stay blameless under the ulster valance charter.",
        facets: &["global"],
        tags: &[],
    },
    Row {
        id: "g013",
        body: "Design docs fit two pages past the woad xebec limit.",
        facets: &["preference"],
        tags: &[],
    },
    Row {
        id: "g014",
        body: "Prototypes are disposable by the yare zinfandel rule.",
        facets: &["preference"],
        tags: &[],
    },
    Row {
        id: "g015",
        body: "Changelogs group entries under the aiglet bandolier headings.",
        facets: &["global"],
        tags: &[],
    },
    Row {
        id: "g016",
        body: "Version bumps update manifests lockfile and tag in the beryl cabochon pass.",
        facets: &["global"],
        tags: &[],
    },
    Row {
        id: "g017",
        body: "Dirty checkouts block the release under the damask epaulet rule.",
        facets: &["global"],
        tags: &[],
    },
    Row {
        id: "g018",
        body: "Formula pushes verify the pushed tag before the filigree gonfalon report.",
        facets: &["global"],
        tags: &[],
    },
    Row {
        id: "g019",
        body: "Notes keep flat frontmatter under the habutai inro lid.",
        facets: &["preference"],
        tags: &[],
    },
    Row {
        id: "g020",
        body: "Pointer fences close every note past the jet koto bar.",
        facets: &["preference"],
        tags: &[],
    },
    Row {
        id: "i001",
        body: "A reader mode that strips chrome to the kerchief lagoon.",
        facets: &["idea"],
        tags: &[],
    },
    Row {
        id: "i002",
        body: "Offline packs prefetch linked neighbors into the satin napkin bundle.",
        facets: &["idea"],
        tags: &[],
    },
    Row {
        id: "i003",
        body: "A timeline scrubber for version history on the organdy ottoman rail.",
        facets: &["idea"],
        tags: &[],
    },
    Row {
        id: "i004",
        body: "A graph minimap tinting relations by the paisley quill key.",
        facets: &["idea"],
        tags: &[],
    },
    Row {
        id: "i005",
        body: "Voice capture drafting memories from the rococo swatch mic.",
        facets: &["idea"],
        tags: &[],
    },
    Row {
        id: "i006",
        body: "A duplicate detector proposing merges on the taffeta valise screen.",
        facets: &["idea"],
        tags: &[],
    },
    Row {
        id: "i007",
        body: "Expiry nudges for stale windows past the welt xenops perch.",
        facets: &["idea"],
        tags: &[],
    },
    Row {
        id: "i008",
        body: "A trust dial surfacing tiers on the yoke zabra dial.",
        facets: &["idea"],
        tags: &[],
    },
    Row {
        id: "i009",
        body: "A meeting template stamping decisions with the arras buckle seal.",
        facets: &["page"],
        tags: &[],
    },
    Row {
        id: "i010",
        body: "A release checklist page behind the cowl dirndl tab.",
        facets: &["page"],
        tags: &[],
    },
    Row {
        id: "i011",
        body: "An incident playbook page under the epergne frock coat.",
        facets: &["page"],
        tags: &[],
    },
    Row {
        id: "i012",
        body: "A migration runbook page past the gusset hassock stair.",
        facets: &["page"],
        tags: &[],
    },
    Row {
        id: "i013",
        body: "The dashboard index explains every tile in the innings jerkin margin.",
        facets: &["page"],
        tags: &[],
    },
    Row {
        id: "i014",
        body: "The sync status page shows watermark lag on the mantelet oxford dial.",
        facets: &["page"],
        tags: &[],
    },
    Row {
        id: "i015",
        body: "A key rotation runbook under the pelisse quaker flap.",
        facets: &["page"],
        tags: &[],
    },
    Row {
        id: "i016",
        body: "The install guide fits one page beside the samite ascot card.",
        facets: &["page"],
        tags: &[],
    },
];

// --- fixture: superseded (old bodies must not surface), dropped, conflict -----

const SUPERSEDED_OLD: &[Row] = &[
    Row {
        id: "s01",
        body: "The old atlas token scheme used the anchor bollard vault.",
        facets: &["project"],
        tags: &["project:atlas"],
    },
    Row {
        id: "s02",
        body: "Beacon push once sent full snapshots past the ensign forecastle rail.",
        facets: &["tech"],
        tags: &["project:beacon"],
    },
    Row {
        id: "s03",
        body: "Harbor notes once allowed nested frontmatter in the icebox jorum drawer.",
        facets: &["tech"],
        tags: &["project:harbor"],
    },
    Row {
        id: "s04",
        body: "The dashboard once polled the store through the mizzen masthead loop.",
        facets: &["tech"],
        tags: &[],
    },
];

const SUPERSEDED_NEW: &[(&str, &str)] = &[
    (
        "s01",
        "The atlas token scheme now uses short-lived keystore tokens minted at the catenary davit post.",
    ),
    (
        "s02",
        "Beacon push now sends twenty-event batches from the gangway hawse log.",
    ),
    (
        "s03",
        "Harbor notes now require flat frontmatter checked at the keel lanyard gate.",
    ),
    (
        "s04",
        "The dashboard now renders cached packs beside the nunatak observatory rail.",
    ),
];

const DROPPED_ROWS: &[Row] = &[
    Row {
        id: "d01",
        body: "Retired experiment log for the iced oarlock rig.",
        facets: &["tech"],
        tags: &[],
    },
    Row {
        id: "d02",
        body: "Retired trial notes for the parrel qwerty keyboard.",
        facets: &["tech"],
        tags: &[],
    },
    Row {
        id: "d03",
        body: "Retired radio notes for the scupper triode set.",
        facets: &["tech"],
        tags: &[],
    },
    Row {
        id: "d04",
        body: "Retired posture study of the thwart ulna brace.",
        facets: &["idea"],
        tags: &[],
    },
];

const CONFLICT_ID: &str = "c01";
const CONFLICT_CURRENT: &str =
    "The canonical atlas budget figure lives in the umbra vignette ledger.";
const CONFLICT_RIVAL: &str = "A rival atlas budget figure scribbled on the yew zeppelin scrap.";

// --- fixture: shared-vocabulary distractors (no rare pairs) -------------------

const FILLER_ROWS: &[Row] = &[
    Row {
        id: "f001",
        body: "Atlas deploy checklist printed for the morning sync window.",
        facets: &["project"],
        tags: &["project:atlas"],
    },
    Row {
        id: "f002",
        body: "Beacon mailbox allowlist reviewed during the weekly sync call.",
        facets: &["tech"],
        tags: &["project:beacon"],
    },
    Row {
        id: "f003",
        body: "Harbor import queue drained before the evening sync run.",
        facets: &["project"],
        tags: &["project:harbor"],
    },
    Row {
        id: "f004",
        body: "Atlas rollback runbook attached to the release checklist.",
        facets: &["project"],
        tags: &["project:atlas"],
    },
    Row {
        id: "f005",
        body: "Beacon retry policy noted in the team sync minutes.",
        facets: &["tech"],
        tags: &["project:beacon"],
    },
    Row {
        id: "f006",
        body: "Harbor export template checked against the release checklist.",
        facets: &["project"],
        tags: &["project:harbor"],
    },
    Row {
        id: "f007",
        body: "Atlas dashboard link shared after the deploy sync.",
        facets: &["tech"],
        tags: &["project:atlas"],
    },
    Row {
        id: "f008",
        body: "Beacon timeout budget carried into the next sync cycle.",
        facets: &["tech"],
        tags: &["project:beacon"],
    },
    Row {
        id: "f009",
        body: "Harbor milestone board updated during the weekly sync.",
        facets: &["project"],
        tags: &["project:harbor"],
    },
    Row {
        id: "f010",
        body: "Atlas latency numbers pasted into the sync notes.",
        facets: &["tech"],
        tags: &["project:atlas"],
    },
    Row {
        id: "f011",
        body: "Beacon watermark lag mentioned on the sync status page.",
        facets: &["tech"],
        tags: &["project:beacon"],
    },
    Row {
        id: "f012",
        body: "Harbor summary lines reviewed in the release checklist.",
        facets: &["project"],
        tags: &["project:harbor"],
    },
    Row {
        id: "f013",
        body: "Marisol Vega joined the morning sync call.",
        facets: &["project"],
        tags: &["entity:marisol-vega"],
    },
    Row {
        id: "f014",
        body: "Tobias Ryn joined the morning sync call.",
        facets: &["project"],
        tags: &["entity:tobias-ryn"],
    },
    Row {
        id: "f015",
        body: "Priya Natarajan joined the morning sync call.",
        facets: &["project"],
        tags: &["entity:priya-natarajan"],
    },
    Row {
        id: "f016",
        body: "Elias Frost joined the morning sync call.",
        facets: &["project"],
        tags: &["entity:elias-frost"],
    },
    Row {
        id: "f017",
        body: "Yuki Tanaka joined the morning sync call.",
        facets: &["project"],
        tags: &["entity:yuki-tanaka"],
    },
    Row {
        id: "f018",
        body: "Omar Haddad joined the morning sync call.",
        facets: &["project"],
        tags: &["entity:omar-haddad"],
    },
    Row {
        id: "f019",
        body: "Ingrid Solberg joined the morning sync call.",
        facets: &["project"],
        tags: &["entity:ingrid-solberg"],
    },
    Row {
        id: "f020",
        body: "Diego Fuentes joined the morning sync call.",
        facets: &["project"],
        tags: &["entity:diego-fuentes"],
    },
];

// --- fixture: lifecycle rows (packet 4, #280) ---------------------------------
// Bodies longer than `recommend::SUMMARY_MAX_CHARS` (160 scalars), so a
// summary really displaces text, and worded from the shared topic words the
// filler rows already use — no rare-word pair, no entity name, no term a
// recall/exclusion/abstain query carries on its own — so their arrival moves
// no ranking and no label. They exist to be moved to `long-term`, where the
// tiered pack packs each one's summary instead of its body.

const LIFECYCLE_ROWS: &[Row] = &[
    Row {
        id: "L01",
        body: "The atlas deploy checklist ran twice during the morning sync window and the second run printed a clean summary for the release captain. The rollback runbook stayed attached to the same release note, and the dashboard link was shared after the deploy so the team could review the latency numbers pasted into the sync notes. The weekly harbor import queue was drained before the evening sync, and the export template was checked against the release checklist one more time.",
        facets: &["project"],
        tags: &["project:atlas"],
    },
    Row {
        id: "L02",
        body: "The beacon mailbox allowlist was reviewed during the weekly sync call, and the retry policy was noted in the team sync minutes. The timeout window carried into the next sync cycle without a rollback, so the release checklist stayed attached to the deploy notes through the morning review. The harbor import queue drained on the evening run and the export template was checked once more against the release checklist before the beacon mailbox lag showed up on the sync status page.",
        facets: &["tech"],
        tags: &["project:beacon"],
    },
    Row {
        id: "L03",
        body: "The harbor import queue drained during the morning sync, and the runbook for the release checklist was attached to the deploy notes after the rollback window closed. The beacon mailbox allowlist was reviewed in the weekly sync call, the retry policy was noted in the team minutes, and the dashboard link was shared for the latency numbers and the export template review. The harbor summary lines were reviewed against the same release checklist so the next sync cycle could start from the updated status page.",
        facets: &["project"],
        tags: &["project:harbor"],
    },
    Row {
        id: "L04",
        body: "The morning sync window opened with the deploy checklist and the release runbook beside the team minutes, and the sync notes carried the latency numbers into the next cycle. The dashboard link was shared after the weekly review, the mailbox allowlist and the retry policy stayed attached to the release checklist, and the harbor import queue was drained before the evening sync run so the export template and the watermark lag could be reviewed on the status page.",
        facets: &["global"],
        tags: &[],
    },
];

// --- queries: (FTS MATCH string, expected ids, primary first) ------------------

const RECALL_QUERIES: &[(&str, &[&str])] = &[
    (
        "\"marisol\" OR \"vega\" OR \"halcyon\" OR \"drumlin\"",
        &["e001"],
    ),
    (
        "\"tobias\" OR \"ryn\" OR \"kestrel\" OR \"zither\"",
        &["e010"],
    ),
    (
        "\"priya\" OR \"natarajan\" OR \"tessel\" OR \"violin\"",
        &["e018"],
    ),
    (
        "\"elias\" OR \"frost\" OR \"bravura\" OR \"clavier\"",
        &["e022"],
    ),
    (
        "\"yuki\" OR \"tanaka\" OR \"nimbus\" OR \"osier\"",
        &["e029"],
    ),
    (
        "\"omar\" OR \"haddad\" OR \"tawny\" OR \"vapid\"",
        &["e034"],
    ),
    (
        "\"ingrid\" OR \"solberg\" OR \"fennec\" OR \"grotto\"",
        &["e041"],
    ),
    (
        "\"diego\" OR \"fuentes\" OR \"sphinx\" OR \"thole\"",
        &["e048"],
    ),
    (
        "\"marisol\" OR \"vega\" OR \"obsidian\" OR \"lodestar\"",
        &["e004"],
    ),
    (
        "\"priya\" OR \"natarajan\" OR \"opal\" OR \"ransom\"",
        &["e016"],
    ),
    ("\"atlas\" OR \"abacus\" OR \"zephyr\"", &["p001"]),
    ("\"atlas\" OR \"cadence\" OR \"dhow\"", &["p003"]),
    ("\"atlas\" OR \"jacobian\" OR \"krait\"", &["p008"]),
    ("\"atlas\" OR \"tansy\" OR \"urchin\"", &["p013"]),
    ("\"beacon\" OR \"chancel\" OR \"dogwood\"", &["p016"]),
    ("\"beacon\" OR \"jacana\" OR \"kelp\"", &["p020"]),
    ("\"beacon\" OR \"parka\" OR \"quetzal\"", &["p023"]),
    ("\"beacon\" OR \"xeric\" OR \"zelkova\"", &["p028"]),
    ("\"harbor\" OR \"agate\" OR \"bunting\"", &["p029"]),
    ("\"harbor\" OR \"kyanite\" OR \"lark\"", &["p033"]),
    ("\"harbor\" OR \"quartz\" OR \"roper\"", &["p037"]),
    ("\"harbor\" OR \"xylem\" OR \"yurt\"", &["p041"]),
    (
        "\"brocade\" OR \"cymbal\" OR \"incident\" OR \"timeline\"",
        &["g002"],
    ),
    ("\"lacquer\" OR \"merlin\" OR \"calendar\"", &["g007"]),
    ("\"aiglet\" OR \"bandolier\" OR \"changelog\"", &["g015"]),
    ("\"damask\" OR \"epaulet\" OR \"checkout\"", &["g017"]),
    ("\"kerchief\" OR \"lagoon\" OR \"reader\"", &["i001"]),
    ("\"taffeta\" OR \"valise\" OR \"duplicate\"", &["i006"]),
    ("\"catenary\" OR \"davit\" OR \"token\"", &["s01"]),
    ("\"keel\" OR \"lanyard\" OR \"frontmatter\"", &["s03"]),
    ("\"umbra\" OR \"vignette\" OR \"budget\"", &["c01"]),
    (
        "\"yuki\" OR \"tanaka\" OR \"platinum\" OR \"rook\"",
        &["e030"],
    ),
];

// Queries over tombstoned / replaced / conflict text: the stale id must not surface.
const EXCLUSION_QUERIES: &[(&str, &str)] = &[
    ("\"anchor\" OR \"bollard\"", "s01"),
    ("\"ensign\" OR \"forecastle\"", "s02"),
    ("\"icebox\" OR \"jorum\"", "s03"),
    ("\"mizzen\" OR \"masthead\"", "s04"),
    ("\"iced\" OR \"oarlock\"", "d01"),
    ("\"parrel\" OR \"qwerty\"", "d02"),
    ("\"scupper\" OR \"triode\"", "d03"),
    ("\"thwart\" OR \"ulna\"", "d04"),
    ("\"yew\" OR \"zeppelin\"", "c01"),
];

// Zero lexical overlap with every live, superseded, and dropped body.
const ABSTAIN_QUERIES: &[&str] = &[
    "xqzt blorpt wugfleet",
    "zarnak quifl vroomdal",
    "skex thwipnor glorph",
    "chazzwo plovek ynd",
    "drizzt kexel quomble",
    "florp zindle wock",
    "grimbel snaff wozzeck",
    "hobblequik trindle zax",
    "jibbernox quelt vamil",
    "kwyjibo zorf blint",
];

fn fnv1a_hex(s: &str) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}

fn fixture_digest_input() -> String {
    let mut s = String::new();
    for row in ENTITY_ROWS
        .iter()
        .chain(PROJECT_ROWS)
        .chain(EXTRA_ROWS)
        .chain(SUPERSEDED_OLD)
        .chain(DROPPED_ROWS)
        .chain(FILLER_ROWS)
        .chain(LIFECYCLE_ROWS)
    {
        s.push_str(row.id);
        s.push('\0');
        s.push_str(row.body);
        s.push('\0');
        s.push_str(&row.facets.join(","));
        s.push('\0');
        s.push_str(&row.tags.join(","));
        s.push('\n');
    }
    for (id, body) in SUPERSEDED_NEW {
        s.push_str("supersede\0");
        s.push_str(id);
        s.push('\0');
        s.push_str(body);
        s.push('\n');
    }
    for id in ["d01", "d02", "d03", "d04"] {
        s.push_str("tombstone\0");
        s.push_str(id);
        s.push('\n');
    }
    s.push_str("conflict\0");
    s.push_str(CONFLICT_ID);
    s.push('\0');
    s.push_str(CONFLICT_CURRENT);
    s.push('\0');
    s.push_str(CONFLICT_RIVAL);
    s.push('\n');
    for (q, ids) in RECALL_QUERIES {
        s.push_str("recall\0");
        s.push_str(q);
        s.push('\0');
        s.push_str(&ids.join(","));
        s.push('\n');
    }
    for (q, id) in EXCLUSION_QUERIES {
        s.push_str("exclude\0");
        s.push_str(q);
        s.push('\0');
        s.push_str(id);
        s.push('\n');
    }
    for q in ABSTAIN_QUERIES {
        s.push_str("abstain\0");
        s.push_str(q);
        s.push('\n');
    }
    s
}

fn build_store(path: &Path) -> Store {
    let mut store = Store::open(path, "eval-key").expect("open eval store");
    for row in ENTITY_ROWS
        .iter()
        .chain(PROJECT_ROWS)
        .chain(EXTRA_ROWS)
        .chain(SUPERSEDED_OLD)
        .chain(DROPPED_ROWS)
        .chain(FILLER_ROWS)
        .chain(LIFECYCLE_ROWS)
    {
        remember_row(&mut store, row);
    }
    // Conflict pair: the rival write records a conflict; the current stays live.
    match store
        .remember(NewMemory {
            id: Some(CONFLICT_ID.to_string()),
            body: CONFLICT_CURRENT.to_string(),
            facets: vec!["project".to_string()],
            tags: vec!["project:atlas".to_string()],
            ..Default::default()
        })
        .expect("remember conflict current")
    {
        WriteResult::Created(_) => {}
        WriteResult::Conflict(_) => panic!("conflict current collided"),
    }
    match store
        .remember(NewMemory {
            id: Some(CONFLICT_ID.to_string()),
            body: CONFLICT_RIVAL.to_string(),
            facets: vec!["project".to_string()],
            tags: vec!["project:atlas".to_string()],
            ..Default::default()
        })
        .expect("remember conflict rival")
    {
        WriteResult::Created(_) => panic!("rival write should conflict, not create"),
        WriteResult::Conflict(_) => {}
    }
    for (id, body) in SUPERSEDED_NEW {
        store
            .supersede(id, body, None, None)
            .expect("supersede fixture row");
    }
    for id in ["d01", "d02", "d03", "d04"] {
        store.tombstone(id).expect("tombstone fixture row");
    }
    store
        .alias_add("marisol-vega", "e001")
        .expect("alias fixture row");
    store
        .link("e001", "e004", LinkRelation::Relates)
        .expect("link fixture rows");
    store
        .link("e007", "e010", LinkRelation::Follows)
        .expect("link fixture rows");
    store
        .link("p001", "p002", LinkRelation::Relates)
        .expect("link fixture rows");

    // Seed the lifecycle rows' tier through product paths (packet 4, #280):
    // a later pack referenced them (the recorded reuse evidence), and one
    // pass eight days on consolidates every reused row past its quiet
    // window. `t0` is taken once, after every row is written, so the pass
    // sees ages relative to this run and nothing here depends on the wall
    // clock: the same fixture yields the same tiers on every run.
    let t0 = anamn_core::store::now_secs();
    store
        .record_served(
            &LIFECYCLE_ROWS
                .iter()
                .map(|row| (row.id.to_string(), row.body.to_string()))
                .collect::<Vec<_>>(),
            t0,
        )
        .expect("record the lifecycle rows as served");
    let now = t0 + 8 * 86_400;
    let moves = store.lifecycle_gauge(now).expect("lifecycle gauge").moves;
    store
        .apply_lifecycle_moves(&moves, now)
        .expect("apply the lifecycle pass");
    store
}

/// The recorded eval baseline (P0c + packet 4, #280). The four pack fields
/// are the character-cost half of the oracle: the budget the packs ran at,
/// how many of the fixed queries packed at all, and the packed-character
/// totals for the full-detail and the tiered policies.
struct Baseline {
    digest: String,
    recall_at_1: f64,
    recall_at_5: f64,
    abstention: f64,
    pack_budget: usize,
    pack_queries: usize,
    pack_chars_full: usize,
    pack_chars_tiered: usize,
}

fn baseline_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join(BASELINE_FILE)
}

fn read_baseline() -> Result<Baseline, String> {
    let text =
        std::fs::read_to_string(baseline_path()).map_err(|e| format!("read baseline: {e}"))?;
    let mut digest = None;
    let mut recall_at_1 = None;
    let mut recall_at_5 = None;
    let mut abstention = None;
    let mut pack_budget = None;
    let mut pack_queries = None;
    let mut pack_chars_full = None;
    let mut pack_chars_tiered = None;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (k, v) = line
            .split_once('=')
            .ok_or_else(|| format!("bad baseline line: {line}"))?;
        let int = || -> Result<usize, String> {
            v.trim()
                .parse::<usize>()
                .map_err(|e| format!("bad baseline {}: {e}", k.trim()))
        };
        match k.trim() {
            "fixture_digest" => digest = Some(v.trim().to_string()),
            "recall_at_1" => {
                recall_at_1 = Some(v.trim().parse::<f64>().map_err(|e| e.to_string())?);
            }
            "recall_at_5" => {
                recall_at_5 = Some(v.trim().parse::<f64>().map_err(|e| e.to_string())?);
            }
            "abstention" => {
                abstention = Some(v.trim().parse::<f64>().map_err(|e| e.to_string())?);
            }
            "pack_budget" => pack_budget = Some(int()?),
            "pack_queries" => pack_queries = Some(int()?),
            "pack_chars_full" => pack_chars_full = Some(int()?),
            "pack_chars_tiered" => pack_chars_tiered = Some(int()?),
            _ => {}
        }
    }
    Ok(Baseline {
        digest: digest.ok_or("baseline missing fixture_digest")?,
        recall_at_1: recall_at_1.ok_or("baseline missing recall_at_1")?,
        recall_at_5: recall_at_5.ok_or("baseline missing recall_at_5")?,
        abstention: abstention.ok_or("baseline missing abstention")?,
        pack_budget: pack_budget.ok_or("baseline missing pack_budget")?,
        pack_queries: pack_queries.ok_or("baseline missing pack_queries")?,
        pack_chars_full: pack_chars_full.ok_or("baseline missing pack_chars_full")?,
        pack_chars_tiered: pack_chars_tiered.ok_or("baseline missing pack_chars_tiered")?,
    })
}

/// Record the baseline (`EVAL_RECORD=1` only). The header states what the
/// two character counts are, because they are the cost half of the oracle
/// and the only way they move is a re-record through this function.
fn write_baseline(b: &Baseline) {
    let Baseline {
        digest,
        recall_at_1,
        recall_at_5,
        abstention,
        pack_budget,
        pack_queries,
        pack_chars_full,
        pack_chars_tiered,
    } = b;
    let content = format!(
        "# anamn keyless retrieval eval baseline (P0c + packet 4, #280). Do not hand-edit:\n\
         # re-record with\n\
         #   EVAL_RECORD=1 cargo test -p anamn-core --test eval_retrieval\n\
         # (local only, refused under CI) and review the diff in the same PR.\n\
         # Thresholds: recall@5 >= baseline - {EPS}; abstention == 1.0 exactly.\n\
         # pack_chars_full / pack_chars_tiered = sum of pack `used_chars` over the\n\
         # fixed query set at `pack_budget` (large enough that no pack is truncated),\n\
         # under `PackDetail::Full` (every stored body) and `PackDetail::Tiered`\n\
         # (the recorded lifecycle tier picks body or summary). `pack_queries` is how\n\
         # many of the queries packed at all; the tiered total must stay below the\n\
         # full one, on the same members, which is what the test asserts.\n\
         fixture_digest = {digest}\n\
         recall_queries = {}\n\
         abstain_queries = {}\n\
         recall_at_1 = {recall_at_1:.4}\n\
         recall_at_5 = {recall_at_5:.4}\n\
         abstention = {abstention:.4}\n\
         pack_budget = {pack_budget}\n\
         pack_queries = {pack_queries}\n\
         pack_chars_full = {pack_chars_full}\n\
         pack_chars_tiered = {pack_chars_tiered}\n",
        RECALL_QUERIES.len(),
        ABSTAIN_QUERIES.len(),
    );
    std::fs::write(baseline_path(), content).expect("write baseline");
}

#[test]
fn keyless_retrieval_eval() {
    let record = std::env::var("EVAL_RECORD").as_deref() == Ok("1");
    if record && std::env::var("CI").is_ok() {
        panic!("EVAL_RECORD=1 is local-only; refusing under CI");
    }
    let started = Instant::now();
    let path = tmp_path();
    let store = build_store(&path);

    // Recall via the keyless search path (pure BM25 + trust partition; every
    // fixture row is same-device user tier, so order is deterministic).
    let mut hits_at_1 = 0usize;
    let mut hits_at_5 = 0usize;
    let mut misses: Vec<(&str, Vec<String>)> = Vec::new();
    for (query, expected) in RECALL_QUERIES {
        let ranked = store.search_ranked(query).expect("eval search");
        let top: Vec<&str> = ranked.iter().take(5).map(|(m, _)| m.id.as_str()).collect();
        let expected_set: HashSet<&str> = expected.iter().copied().collect();
        if top.first() == Some(&expected[0]) {
            hits_at_1 += 1;
        }
        if top.iter().any(|id| expected_set.contains(id)) {
            hits_at_5 += 1;
        } else {
            misses.push((query, top.iter().map(|s| s.to_string()).collect()));
        }
    }

    // Stale rows must never surface: replaced versions, tombstones, conflicts.
    let mut exclusions_failed: Vec<(&str, &str, Vec<String>)> = Vec::new();
    for (query, stale_id) in EXCLUSION_QUERIES {
        let ranked = store.search_ranked(query).expect("eval exclusion search");
        let ids: Vec<String> = ranked.iter().map(|(m, _)| m.id.clone()).collect();
        if ids.iter().any(|id| id == stale_id) {
            exclusions_failed.push((query, stale_id, ids));
        }
    }

    // Abstention via the context path: zero-overlap queries must abstain,
    // and raw search must return no rows (never junk).
    let mut abstained = 0usize;
    let mut abstain_failed: Vec<(&str, String)> = Vec::new();
    for query in ABSTAIN_QUERIES {
        let search_hits = store.search_ranked(query).expect("eval abstain search");
        match context(&store, query, 4000) {
            Err(CtxError::Abstain(_)) if search_hits.is_empty() => abstained += 1,
            Err(CtxError::Abstain(_)) => {
                abstain_failed.push((
                    query,
                    format!("search returned {} junk rows", search_hits.len()),
                ));
            }
            Err(CtxError::Store(e)) => abstain_failed.push((query, format!("store error: {e}"))),
            Ok(pack) => abstain_failed.push((
                query,
                format!("packed {} items instead of abstaining", pack.items.len()),
            )),
        }
    }

    // Entity-linked coverage: the tagged + aliased + linked set packs together.
    let entity_pack = context_entity(&store, "marisol-vega", 4000).expect("entity pack");
    assert_eq!(
        entity_pack.items.len(),
        7,
        "marisol-vega pack should hold 6 entity rows + 1 name-sharing filler"
    );
    assert!(
        store.linked_id_set().expect("linked set").contains("e001"),
        "e001 should carry a link edge"
    );

    // The tier the seeded pass above recorded: recorded reuse plus eight days
    // of age put every lifecycle row in `long-term`, which is what makes the
    // tiered arm pack their summaries. Asserted so the cost drop is
    // attributable to the tier and not merely to longer fixture rows.
    for row in LIFECYCLE_ROWS {
        assert_eq!(
            store.get(row.id).expect("lifecycle row").lifecycle,
            Lifecycle::LongTerm,
            "{} should be long-term after the seeded pass",
            row.id
        );
    }

    // Character cost of the same fixed query set (packet 4, #280): one
    // recorded budget, two packing policies. `Full` carries every stored body
    // — the pre-lifecycle baseline; `Tiered` is the CLI default, where the
    // recorded tier picks the text. The budget exceeds any pack this fixture
    // produces, so neither arm is truncated: the two totals differ only in
    // how much text each packed memory contributes, never in which ones are
    // packed. The quality half of the oracle is asserted live (the id lists
    // and the expected primary below) and by the unchanged recall label set
    // above; the recorded totals are the magnitude the drop is reviewed at.
    let mut pack_queries = 0usize;
    let mut pack_chars_full = 0usize;
    let mut pack_chars_tiered = 0usize;
    let mut strictly_fewer: Vec<(&str, usize, usize)> = Vec::new();
    for (query, expected) in RECALL_QUERIES {
        let pack = |detail: PackDetail| {
            context_with_filter_fused_detail(
                &store,
                query,
                PACK_BUDGET,
                None,
                None,
                &[],
                &[],
                false,
                None,
                detail,
            )
        };
        match (pack(PackDetail::Full), pack(PackDetail::Tiered)) {
            // Both arms abstained: the query packs nothing either way.
            (Err(CtxError::Abstain(_)), Err(CtxError::Abstain(_))) => {}
            (Err(CtxError::Store(e)), _) | (_, Err(CtxError::Store(e))) => {
                panic!("pack cost: store error on {query:?}: {e}")
            }
            (Err(CtxError::Abstain(_)), Ok(t)) => panic!(
                "pack cost: {query:?} abstains under Full but packs {} items under Tiered",
                t.pack.items.len()
            ),
            (Ok(f), Err(CtxError::Abstain(_))) => panic!(
                "pack cost: {query:?} packs {} items under Full but abstains under Tiered",
                f.pack.items.len()
            ),
            (Ok(f), Ok(t)) => {
                let full_ids: Vec<String> =
                    f.pack.items.iter().map(|i| i.memory.id.clone()).collect();
                let tiered_ids: Vec<String> =
                    t.pack.items.iter().map(|i| i.memory.id.clone()).collect();
                assert_eq!(
                    full_ids, tiered_ids,
                    "pack cost: {query:?} packs different memories under Tiered"
                );
                assert!(
                    f.pack.items.iter().all(|i| !i.memory.body.is_empty())
                        && t.pack.items.iter().all(|i| !i.memory.body.is_empty()),
                    "pack cost: {query:?} packed an empty text"
                );
                assert!(
                    tiered_ids.iter().any(|id| id.as_str() == expected[0]),
                    "pack cost: {query:?} packed without its expected primary {}",
                    expected[0]
                );
                pack_queries += 1;
                pack_chars_full += f.pack.used_chars;
                pack_chars_tiered += t.pack.used_chars;
                if t.pack.used_chars < f.pack.used_chars {
                    strictly_fewer.push((query, f.pack.used_chars, t.pack.used_chars));
                }
            }
        }
    }
    assert!(
        !strictly_fewer.is_empty(),
        "no fixed query packed strictly fewer characters under Tiered"
    );
    assert!(
        pack_chars_tiered < pack_chars_full,
        "tiered packing cost {pack_chars_tiered} is not below the full-detail cost {pack_chars_full}"
    );

    let n_recall = RECALL_QUERIES.len() as f64;
    let n_abstain = ABSTAIN_QUERIES.len() as f64;
    let recall_at_1 = hits_at_1 as f64 / n_recall;
    let recall_at_5 = hits_at_5 as f64 / n_recall;
    let abstention = abstained as f64 / n_abstain;
    let elapsed = started.elapsed();
    println!(
        "eval: recall@1={recall_at_1:.4} ({hits_at_1}/{}) recall@5={recall_at_5:.4} ({hits_at_5}/{}) abstention={abstention:.4} ({abstained}/{}) elapsed={:.1}s",
        RECALL_QUERIES.len(),
        RECALL_QUERIES.len(),
        ABSTAIN_QUERIES.len(),
        elapsed.as_secs_f64()
    );
    println!(
        "eval: pack chars full={pack_chars_full} tiered={pack_chars_tiered} (drop {}) over {pack_queries}/{} packed queries at budget {PACK_BUDGET} (strictly fewer on {})",
        pack_chars_full - pack_chars_tiered,
        RECALL_QUERIES.len(),
        strictly_fewer.len()
    );

    assert!(
        exclusions_failed.is_empty(),
        "stale rows surfaced in search: {exclusions_failed:?}"
    );
    assert!(
        abstain_failed.is_empty(),
        "abstain queries did not abstain: {abstain_failed:?}"
    );
    assert!(
        misses.is_empty(),
        "recall@5 misses (primary not in top 5): {misses:?}"
    );

    let digest = fnv1a_hex(&fixture_digest_input());
    if record {
        write_baseline(&Baseline {
            digest: digest.clone(),
            recall_at_1,
            recall_at_5,
            abstention,
            pack_budget: PACK_BUDGET,
            pack_queries,
            pack_chars_full,
            pack_chars_tiered,
        });
        println!("eval: baseline re-recorded (digest {digest})");
    } else {
        let base = read_baseline().expect("valid eval baseline");
        assert_eq!(
            base.digest, digest,
            "fixture changed without a baseline re-record: run EVAL_RECORD=1 locally and review the diff"
        );
        assert!(
            recall_at_5 + EPS >= base.recall_at_5,
            "recall@5 regression: {recall_at_5:.4} < baseline {:.4} - {EPS}",
            base.recall_at_5
        );
        assert!(
            (abstention - 1.0).abs() < f64::EPSILON,
            "abstention must be exact 1.0, got {abstention:.4}"
        );
        assert!(
            (base.abstention - 1.0).abs() < f64::EPSILON,
            "baseline abstention must be 1.0"
        );
        // The cost half of the oracle must be measured at the recorded budget
        // and over the same packing queries; the drop itself is asserted live
        // above, so a config change cannot quietly move what is compared.
        assert_eq!(
            base.pack_budget, PACK_BUDGET,
            "baseline was recorded at budget {}, not {PACK_BUDGET}",
            base.pack_budget
        );
        assert_eq!(
            pack_queries, base.pack_queries,
            "packed-query count moved: {pack_queries} vs baseline {}",
            base.pack_queries
        );
        println!(
            "eval: baseline ok (digest {digest} recall@1 baseline {:.4} recall@5 baseline {:.4} pack baseline {} -> {} chars, live {} -> {} chars)",
            base.recall_at_1,
            base.recall_at_5,
            base.pack_chars_full,
            base.pack_chars_tiered,
            pack_chars_full,
            pack_chars_tiered
        );
    }

    drop(store);
    cleanup(&path);
}
