//! WP2 recommendation: offline context packing, no LLM, no embeddings.
//!
//! Pipeline (all local, one FTS query):
//!
//! 1. Extract searchable terms from the question (lowercased, stopwords and
//!    short tokens dropped) and query FTS5 with `OR` semantics, fetching the
//!    `bm25` rank per hit.
//! 2. Score each hit: `2.0 * (-bm25) + 1.0 * recency + facet boost`, where
//!    recency is exponential decay with a 30-day half-life on `updated_at`.
//! 3. Abstain with an empty pack when nothing matches, when the question has
//!    no searchable terms, or when the top two hits tie on relevance
//!    (relative BM25 gap under 5%): recency and facet boosts order clear
//!    winners but never rescue a tied field.
//! 4. Pack winners in score order with first-fit under `budget` characters of
//!    body text. The budget is never exceeded.

use crate::store::{self, Lifecycle, Memory, Store};

/// FTS5 `bm25()` weight (more negative rank = more relevant).
const W_BM25: f64 = 2.0;
/// Recency (30-day half-life) weight.
const W_RECENCY: f64 = 1.0;
/// Half-life for recency decay, in seconds.
const HALF_LIFE_SECS: f64 = 30.0 * 86_400.0;
/// Minimum relative relevance gap `(r1 - r2) / r1` between the top two hits;
/// below it the signal is too weak and we abstain.
const MIN_REL_GAP: f64 = 0.05;
/// Trust penalty: quarantined tiers lose a flat amount. Calibrated so a
/// penalty never hides (BM25 gaps dominate within a tier) but always
/// demotes across tiers: imported below any same-relevance local hit,
/// foreign below imported.
const PENALTY_IMPORTED: f64 = 1.0;
const PENALTY_FOREIGN: f64 = 2.0;
/// Link boost: memories wired to any live edge rank modestly higher.
/// Deliberately smaller than any facet boost so links nudge packing
/// order without overriding trust or relevance.
/// Rows carrying an entity the query names (an `entity:NAME` tag, or an
/// explicit alias) get this boost, so an entity query outranks equal-BM25
/// rows without it. Smaller than `PENALTY_IMPORTED`: a boost must never
/// lift a quarantined row above an equivalent local one (P3b, #171).
const ENTITY_BOOST: f64 = 0.3;

/// Local feedback (P3c, #170) nudges the pack by at most
/// `FEEDBACK_WEIGHT * FEEDBACK_MAX` = 0.45, well under the quarantined
/// tier penalties: feedback is a boost, trust stays the gate.
const FEEDBACK_WEIGHT: f64 = 0.15;

/// A row whose validity window has not started yet, or has expired, is
/// down-ranked in packing — never hidden: the window says the fact
/// stopped being true, not that it never happened (P3d, #199).
const VALIDITY_PENALTY: f64 = 0.5;

/// Penalty for a row outside its validity window at `now`.
fn validity_penalty(memory: &Memory, now: i64) -> f64 {
    let expired = memory.valid_to.is_some_and(|t| t < now);
    let not_yet = memory.valid_from.is_some_and(|f| f > now);
    if expired || not_yet {
        VALIDITY_PENALTY
    } else {
        0.0
    }
}

const LINK_BOOST: f64 = 0.05;
/// Same-harness precedence boost: when the caller names its harness,
/// its own agent's rows rank first within a trust tier. Smaller than
/// the link boost so chains still beat authorship.
const HARNESS_BOOST: f64 = 0.02;
/// Semantic-arm weight added to `W_BM25 * relevance` when an embedder is
/// supplied. Cosine similarity is in `[-1, 1]`, so this dominates the tiny
/// BM25 magnitudes for a paraphrase that shares no content words, while
/// BM25 still leads on an exact term hit.
const W_SEMANTIC: f64 = 4.0;

/// Named fusion over the ranking signals (issue #261). `Weighted` is the
/// default: every signal contributes `weight * base`, which with the
/// default weights is exactly the pre-fusion score. `Rrf` ranks the
/// candidates once per signal and sums `weight / (RRF_K + rank)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Fusion {
    #[default]
    Weighted,
    Rrf,
}

impl Fusion {
    /// Parse the explicit setting: `weighted` or `rrf`. An unknown value is
    /// an error at the call site, never a silent default.
    pub fn parse(s: &str) -> Option<Fusion> {
        match s.trim().to_ascii_lowercase().as_str() {
            "weighted" => Some(Fusion::Weighted),
            "rrf" => Some(Fusion::Rrf),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Fusion::Weighted => "weighted",
            Fusion::Rrf => "rrf",
        }
    }
}

/// The closed set of named ranking signals, in canonical output order.
/// `search` fuses `bm25` and `recency`; `context` fuses all of them.
pub const WEIGHT_ORDER: [&str; 10] = [
    "bm25",
    "recency",
    "facet",
    "link",
    "entity",
    "harness",
    "feedback",
    "penalty-imported",
    "penalty-foreign",
    "validity",
];

/// The signals `search` can weight. `context` takes every [`WEIGHT_ORDER`]
/// name; a name a command has no signal for is refused, never ignored.
pub const SEARCH_WEIGHTS: [&str; 2] = ["bm25", "recency"];

/// Rank constant of reciprocal rank fusion, from Cormack, Clarke and
/// Büttcher, *Reciprocal Rank Fusion outperforms Condorcet and individual
/// Rank Learning Methods* (SIGIR 2009), which every RRF implementation
/// quotes. Ranks here are 0-based (`RRF_K + rank`), so this code's first
/// contribution is `1/RRF_K` where the paper's 1-based convention starts at
/// `1/(k + 1)`: both are monotone in rank, so the offset cannot reorder
/// anything.
pub const RRF_K: f64 = 60.0;

/// One named weight in force (`--explain`, issue #261).
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize)]
pub struct Weight {
    pub name: &'static str,
    pub value: f64,
}

/// The weights in force: a multiplier per named signal, `1.0` meaning the
/// signal contributes exactly its documented base amount. Every default is
/// `1.0`, so an unconfigured run ranks exactly as it did before fusion
/// existed.
#[derive(Debug, Clone, PartialEq)]
pub struct Weights {
    values: [f64; WEIGHT_ORDER.len()],
}

impl Default for Weights {
    fn default() -> Self {
        Weights {
            values: [1.0; WEIGHT_ORDER.len()],
        }
    }
}

impl Weights {
    /// The weight of `name`; `1.0` for a name outside the closed set, which
    /// only an internal caller with a literal could pass.
    pub fn get(&self, name: &str) -> f64 {
        WEIGHT_ORDER
            .iter()
            .position(|n| *n == name)
            .map(|i| self.values[i])
            .unwrap_or(1.0)
    }

    /// Set one named weight. False when `name` is outside the closed set, so
    /// a typo'd name is refused rather than silently dropped.
    pub fn set(&mut self, name: &str, value: f64) -> bool {
        match WEIGHT_ORDER.iter().position(|n| *n == name) {
            Some(i) => {
                self.values[i] = value;
                true
            }
            None => false,
        }
    }

    /// The weights in force for `names`, in canonical order: what
    /// `--explain` reports and what the docs call the weight surface.
    pub fn report(&self, names: &[&'static str]) -> Vec<Weight> {
        WEIGHT_ORDER
            .iter()
            .filter(|n| names.contains(n))
            .map(|name| Weight {
                name,
                value: self.get(name),
            })
            .collect()
    }
}

/// A fusion in play (issue #261): the mode plus the weights it applies.
/// `None` at a call site means the caller asked for no fusion, which is the
/// pre-fusion path — byte-identical output, no fusion block in `--explain`.
#[derive(Debug, Clone, PartialEq)]
pub struct FusionChoice {
    pub mode: Fusion,
    pub weights: Weights,
}

impl FusionChoice {
    /// The `--explain` attribution for one hit: the mode in force and the
    /// weights applied to exactly the signals `names`.
    pub fn report(&self, names: &[&'static str]) -> FusionReport {
        FusionReport {
            mode: self.mode.name(),
            weights: self.weights.report(names),
        }
    }
}

/// `--explain`'s fusion attribution (issue #261), per hit like `notes`: the
/// mode the row was ordered by and the weights in force for that command.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct FusionReport {
    pub mode: &'static str,
    pub weights: Vec<Weight>,
}

/// Per-candidate, per-signal fused contributions (issue #261): for each
/// candidate, `(signal, weight / (RRF_K + rank))`. The values the fused
/// score summed, which is what `--explain` reports as `terms`.
pub type FusedTerms = Vec<Vec<(&'static str, f64)>>;

/// Reciprocal rank fusion: each signal ranks the candidates on its own
/// (value descending, ties by the candidate's id, so no hash order can reach
/// the outcome) and the fused score sums `weight / (RRF_K + rank)`. A signal
/// weighted zero does not participate. `ids` is in candidate order. With
/// `detail`, each candidate's per-signal contributions come back too.
fn rrf_fuse(
    arms: &[(&'static str, Vec<f64>)],
    ids: &[String],
    weights: &Weights,
    detail: bool,
) -> (Vec<f64>, FusedTerms) {
    let mut scores = vec![0.0f64; ids.len()];
    let mut contributions: FusedTerms = if detail {
        vec![Vec::new(); ids.len()]
    } else {
        Vec::new()
    };
    for (name, values) in arms {
        let weight = weights.get(name);
        if weight == 0.0 {
            continue;
        }
        // A signal that takes one value across the whole candidate set
        // carries no ranking information: its "rank order" would just be the
        // candidate order, and giving it a full `1/(RRF_K + rank)` term would
        // let a constant signal outweigh every discriminating one (with a
        // homogeneous pack, the eight constant signals beat the two that
        // vary). It contributes nothing instead, and the terms say so by
        // leaving it out.
        let first = values.first();
        if values.iter().all(|value| Some(value) == first) {
            continue;
        }
        let mut order: Vec<usize> = (0..ids.len()).collect();
        order.sort_by(|&a, &b| {
            values[b]
                .total_cmp(&values[a])
                .then_with(|| ids[a].cmp(&ids[b]))
        });
        for (rank, &i) in order.iter().enumerate() {
            let value = weight / (RRF_K + rank as f64);
            scores[i] += value;
            if detail {
                contributions[i].push((name, value));
            }
        }
    }
    (scores, contributions)
}

/// Reciprocal rank fusion over caller-supplied arms (issue #261): the fused
/// score per candidate, in `ids` order, plus — when `detail` — each
/// candidate's per-signal contributions, the values the score summed.
/// [`rrf_fuse`] owns the rule.
pub fn fuse_arms(
    arms: &[(&'static str, Vec<f64>)],
    ids: &[String],
    weights: &Weights,
    detail: bool,
) -> (Vec<f64>, FusedTerms) {
    rrf_fuse(arms, ids, weights, detail)
}

/// Tokens too common to carry signal for MATCH queries.
const STOPWORDS: &[&str] = &[
    "what", "when", "where", "which", "who", "whom", "whose", "how", "why", "is", "are", "was",
    "were", "be", "been", "do", "does", "did", "the", "a", "an", "of", "to", "for", "in", "on",
    "and", "or", "me", "my", "you", "your", "it", "tell", "about", "show", "find", "get", "with",
];

/// Whether `term` (lowercased) is one of the ranking stopwords.
pub(crate) fn is_stopword(term: &str) -> bool {
    STOPWORDS.contains(&term)
}

/// One packed memory with its final score.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Item {
    #[serde(flatten)]
    pub memory: Memory,
    pub score: f64,
    /// `stable` for durable facts, `recent` for captured episodes (a row
    /// facetted `experience`), so a caller — or a model reading the pack —
    /// can tell a fact from a turn transcript (P3f, #124).
    pub section: &'static str,
    /// The body the store actually holds (issue #270). The item's
    /// `memory.body` is the text the pack carries — a summary by default,
    /// the body itself with `--detail` — so what the serve log hashes and
    /// `--record` writes stays the stored body whatever the packing mode.
    /// Never serialized.
    #[serde(skip)]
    pub stored_body: String,
}

/// Character cap on a packed summary, the trailing `…` included (issue
/// #270). A body at or under this cap packs in full — no marker — so short
/// memories are unchanged; a longer one keeps at most `cap - 1` of its
/// leading characters, cut back to the last whitespace inside that window,
/// and gains the marker. The summary, marker included, is therefore never
/// longer than the cap.
pub const SUMMARY_MAX_CHARS: usize = 160;

/// Deterministic summary of a body, computed at pack time from the text the
/// store already holds (issue #270): no model call, no network, no stored
/// column, so the same body always yields the same summary and a pack is
/// reproducible.
///
/// A cut summary is at most [`SUMMARY_MAX_CHARS`] scalars long and carries a
/// trailing `…`. With no whitespace in its window the cut is hard: the
/// window itself is kept, so the marker only marks that scalars were
/// dropped, it does not stand in for one. The marker tells a cut from a body
/// that fits, but it is not a unique tag — two bodies sharing the kept
/// prefix pack as the same text, and a stored body that already ends in `…`
/// is indistinguishable from a cut. The JSON pack keeps every item's `id`
/// (and `--detail` packs the stored body), so the identity is never lost
/// there; the human output prints the packed text alone.
pub fn summarize(body: &str) -> String {
    summarize_displaced(body).0
}

/// [`summarize`] plus how many body scalars the summary left out (issue
/// #270): `0` when the body itself is the packed text. The marker is not
/// body text, so it never counts as a kept scalar.
fn summarize_displaced(body: &str) -> (String, usize) {
    let total = body.chars().count();
    if total <= SUMMARY_MAX_CHARS {
        return (body.to_string(), 0);
    }
    // One scalar is reserved for the marker, so the window is cap - 1.
    let window: String = body.chars().take(SUMMARY_MAX_CHARS - 1).collect();
    let kept = window.rfind(char::is_whitespace).unwrap_or(window.len());
    let text = &window[..kept];
    (format!("{text}…"), total - text.chars().count())
}

/// How much of an item a pack carries (packet 4, #280).
///
/// A **policy**, not a per-item flag: the recorded lifecycle tier picks the
/// detail under [`PackDetail::Tiered`], which is the default the CLI takes.
/// Nothing here changes *which* memories are eligible — ranking, `search`
/// membership, `history`, and `forget` are untouched by a tier — only how
/// much text an eligible memory contributes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackDetail {
    /// Every item carries its stored body, byte for byte (`--detail`, and
    /// every core caller before the summary default).
    Full,
    /// Every item carries its deterministic summary (#271's default).
    Summary,
    /// The recorded tier decides: `working` bodies, `long-term` summaries,
    /// `episodic` per the budget (see [`pack_item`]).
    Tiered,
}

/// One packed item plus its displacement (issue #270): the stored row with
/// `memory.body` replaced by the text the pack carries, and — on a summary
/// path — how many body scalars that text left out. `None` when nothing
/// stood in for the body: `--detail`, and a body the summary packs
/// unchanged, so `--explain` on a short memory is exactly the pre-#270
/// output.
///
/// `remaining` is the budget still free, and the tier decides what to try:
///
/// - `working` packs its **body** — it is the memory of a session in
///   flight, and a summary of it would misreport what the session wrote.
/// - `long-term` packs its **summary** — a consolidated memory is recalled
///   by gist, and `--detail` still returns the body.
/// - `episodic` packs its **body while the budget allows**, and its summary
///   once it does not (plan L3's "per the budget"): a week-old memory is
///   still worth its detail while there is room, and is not dropped merely
///   because its body grew.
///
/// A form that does not fit is not packed: the caller records the row as
/// over budget exactly as before, so a tier never hides a memory (it is
/// still in `search`, in `history`, and behind `--detail`).
/// The row a pack at this instant is allowed to carry, for a row that enters
/// outside the ranked candidate list (a one-hop neighbour, an alias-only
/// row).
///
/// A live pack reads the current version and skips a tombstoned one; an
/// `--as-of` pack reads the version in play then, tier replayed from the
/// recorded timeline ([`Store::live_as_of`], the same rule the candidate list
/// came from). Without this, an as-of pack took today's tier — and today's
/// text — for exactly those rows, which would make the pack a function of the
/// clock rather than of the instant (packet 4, #280).
fn row_in_play(store: &Store, id: &str, as_of: Option<i64>, now: i64) -> Option<Memory> {
    match as_of {
        Some(_) => store.live_as_of(id, now).ok().flatten(),
        None => store.get(id).ok().filter(|m| !m.tombstone),
    }
}

fn pack_item(
    memory: &Memory,
    score: f64,
    detail: PackDetail,
    remaining: usize,
) -> Option<(Item, Option<usize>)> {
    let stored_body = memory.body.clone();
    let fits = |text: &str| text.chars().count() <= remaining;
    let (text, omitted) = match detail {
        PackDetail::Full => {
            if !fits(&stored_body) {
                return None;
            }
            (stored_body.clone(), 0)
        }
        PackDetail::Summary => {
            let (text, omitted) = summarize_displaced(&stored_body);
            if !fits(&text) {
                return None;
            }
            (text, omitted)
        }
        PackDetail::Tiered => {
            let (text, omitted) = match memory.lifecycle {
                Lifecycle::Working => {
                    if !fits(&stored_body) {
                        return None;
                    }
                    (stored_body.clone(), 0)
                }
                Lifecycle::LongTerm => summarize_displaced(&stored_body),
                Lifecycle::Episodic => {
                    if fits(&stored_body) {
                        (stored_body.clone(), 0)
                    } else {
                        summarize_displaced(&stored_body)
                    }
                }
            };
            if !fits(&text) {
                return None;
            }
            (text, omitted)
        }
    };
    let mut memory = memory.clone();
    memory.body = text;
    Some((
        Item {
            section: section_of(&memory),
            memory,
            score,
            stored_body,
        },
        (omitted > 0).then_some(omitted),
    ))
}

/// Section label for a packed row (P3f, #124).
pub fn section_of(memory: &Memory) -> &'static str {
    if memory.facets.iter().any(|f| f == "experience") {
        "recent"
    } else {
        "stable"
    }
}

/// Packed context: winners in score order, within budget.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Pack {
    pub items: Vec<Item>,
    /// Character budget for packed bodies.
    pub budget: usize,
    /// Characters of body text actually packed. Always `<= budget`.
    pub used_chars: usize,
    /// `Some("ran"|"fallback")` only when the optional semantic arm was
    /// requested. Absent (byte-identical output) for plain `context`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub semantic: Option<&'static str>,
    /// Bodies actually sent to the embedder by the semantic arm. The arm
    /// is per-query billed, so the caller gets to see the cost (P3a #136).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub semantic_candidates: Option<usize>,
}

/// Upper bound on bodies embedded in one `context --semantic` call. Without
/// it the arm is O(whole bank) per query: one HTTP round trip per live row
/// plus the user's token bill (P3a, #136). Callers can raise it.
pub const SEMANTIC_CANDIDATE_CAP: usize = 200;

/// The `--explain` output order for arms: a closed, fixed list, so the
/// human line and the JSON array cannot drift (issue #258).
const ARM_ORDER: [&str; 3] = ["bm25", "sketch", "semantic"];
/// The `--explain` output order for score terms.
const TERM_ORDER: [&str; 10] = [
    "relevance",
    "recency",
    "facet",
    "link",
    "entity",
    "harness",
    "feedback",
    "penalty-imported",
    "penalty-foreign",
    "validity",
];
/// The `--explain` output order for non-additive notes.
const NOTE_ORDER: [&str; 6] = [
    "trust-partition",
    "harness-preference",
    "facet-filter",
    "tag-filter",
    "sketch-arm",
    "semantic-arm",
];

/// One retrieval arm's contribution to a hit (`--explain`, issue #258).
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Arm {
    pub name: &'static str,
    pub value: f64,
}

/// One additive score term (`--explain`, issue #258). `Explain::total` is
/// the sum of these, so a consumer can add them up and get the ordering
/// score back.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Term {
    pub name: &'static str,
    pub value: f64,
}

/// Why one row ranked where it did (`--explain`, issue #258): the arms that
/// produced it, the score terms that ranked it, the non-additive effects
/// applied to its result set (`notes`), and `total`, the score it was
/// ordered by.
///
/// `packed` is `context` only; `search` omits it. A row that was scored but
/// did not fit the budget is reported as `{id, packed: false, reason}`
/// alone — nothing ranked it against the packed rows.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Explain {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub arms: Option<Vec<Arm>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub terms: Option<Vec<Term>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<Vec<&'static str>>,
    /// Set when a summary stood in for this row's body (issue #270): how
    /// many body scalars the summary left unpacked. Absent when nothing was
    /// displaced — the `--detail` path, which packs the body itself, and a
    /// body the summary packs unchanged — so a short memory's entry is
    /// exactly the pre-#270 shape.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary_displaced: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub packed: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<&'static str>,
    /// The fusion the row was ordered by, present only when the caller asked
    /// for one (issue #261). Absent for an unconfigured run, which keeps the
    /// default output byte-identical to the pre-fusion CLI.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fusion: Option<FusionReport>,
}

/// The names that are in the closed set, in the canonical output order.
/// A name outside the set is dropped (and asserted in debug): a typo'd
/// producer must never ship a name the closed set does not define, and it
/// must not be sorted as if it were the last one either.
///
/// `drop_zero` is for `terms`; `arms` keep a zero contribution when that
/// arm is the one that retrieved the row (an exact sketch match), and a
/// computed `-0.0` is reported as `0.0`.
fn canon(
    order: &[&str],
    values: &[(&'static str, f64)],
    drop_zero: bool,
) -> Vec<(&'static str, f64)> {
    let mut kept: Vec<(usize, &'static str, f64)> = Vec::with_capacity(values.len());
    for (name, value) in values {
        let Some(idx) = order.iter().position(|o| o == name) else {
            debug_assert!(false, "explain name {name} is not in the closed set");
            continue;
        };
        if drop_zero && *value == 0.0 {
            continue;
        }
        // Normalize the negative zero a subtraction can produce.
        kept.push((idx, name, if *value == 0.0 { 0.0 } else { *value }));
    }
    kept.sort_by_key(|(idx, _, _)| *idx);
    kept.into_iter()
        .map(|(_, name, value)| (name, value))
        .collect()
}

/// The notes, deduplicated, in the canonical output order.
fn canon_notes(notes: &[&'static str]) -> Vec<&'static str> {
    let mut kept: Vec<&'static str> = Vec::with_capacity(notes.len());
    for note in notes {
        if !kept.contains(note) {
            kept.push(note);
        }
    }
    let mut kept: Vec<(usize, &'static str)> = kept
        .into_iter()
        .filter_map(|name| match NOTE_ORDER.iter().position(|o| *o == name) {
            Some(idx) => Some((idx, name)),
            None => {
                debug_assert!(false, "explain note {name} is not in the closed set");
                None
            }
        })
        .collect();
    kept.sort_by_key(|(idx, _)| *idx);
    kept.into_iter().map(|(_, name)| name).collect()
}

impl Explain {
    /// A scored row. `arms` are the retrieval arms that produced it, in the
    /// canonical order — reported even at a zero contribution, because that
    /// is still why the row is here; only the producer knows which arms
    /// those are, so callers pass just those. `terms` drop their zero
    /// contributions. Both serialize in the canonical order, so two runs
    /// (and the two commands) agree byte for byte. `total` is the sum of
    /// the kept terms — the score the row was ordered by.
    pub fn scored(
        id: String,
        arms: &[(&'static str, f64)],
        terms: &[(&'static str, f64)],
        notes: &[&'static str],
        packed: Option<bool>,
    ) -> Explain {
        let arms = canon(&ARM_ORDER, arms, false);
        let terms = canon(&TERM_ORDER, terms, true);
        // Summed by hand: `Iterator::sum` folds from `-0.0`, so a row with
        // no contributions at all (an explicit `*` request, a curated
        // entity pack) would report `-0.00` — a negative ordering score
        // the ranking never had.
        let mut total = 0.0f64;
        for (_, value) in &terms {
            total += value;
        }
        Explain {
            id,
            arms: Some(
                arms.into_iter()
                    .map(|(name, value)| Arm { name, value })
                    .collect(),
            ),
            terms: Some(
                terms
                    .into_iter()
                    .map(|(name, value)| Term { name, value })
                    .collect(),
            ),
            total: Some(total),
            notes: Some(canon_notes(notes)),
            summary_displaced: None,
            packed,
            reason: None,
            fusion: None,
        }
    }

    /// Attach the fusion this row was ordered by (`--explain`, issue #261).
    /// `None` leaves the entry exactly as the pre-fusion CLI printed it.
    pub fn with_fusion(mut self, fusion: Option<FusionReport>) -> Explain {
        self.fusion = fusion;
        self
    }

    /// Record that a summary stood in for this row's body, and how many
    /// body scalars it left unpacked (`--explain`, issue #270). `None`
    /// leaves the entry exactly as the pre-#270 CLI printed it — which is
    /// also what a body the summary packs unchanged reports, so the field
    /// means "a summary displaced scalars", not "this row was packed".
    pub fn with_summary_displaced(mut self, displaced: Option<usize>) -> Explain {
        self.summary_displaced = displaced;
        self
    }

    /// A row that was scored but did not fit the budget: it has no ordering
    /// score of its own, so it reports only why it is absent.
    pub fn over_budget(id: String) -> Explain {
        Explain {
            id,
            arms: None,
            terms: None,
            total: None,
            notes: None,
            summary_displaced: None,
            packed: Some(false),
            reason: Some("over-budget"),
            fusion: None,
        }
    }
}

/// Failure modes: abstention (empty pack, caller reports code `abstain`)
/// or a storage error.
#[derive(Debug)]
pub enum CtxError {
    Abstain(String),
    Store(store::Error),
}

impl std::fmt::Display for CtxError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CtxError::Abstain(reason) => write!(f, "abstain: {reason}"),
            CtxError::Store(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for CtxError {}

impl From<store::Error> for CtxError {
    fn from(e: store::Error) -> Self {
        CtxError::Store(e)
    }
}
/// Build context for `question` within `budget` body characters.
///
/// Entity names the question mentions: known entity names (case
/// insensitive) or an explicit `entity:NAME` token. Offline, no model.
fn query_entities(store: &Store, question: &str) -> Vec<String> {
    let known = store.entity_names().unwrap_or_default();
    let mut out: Vec<String> = Vec::new();
    for raw in question.split_whitespace() {
        let token =
            raw.trim_matches(|c: char| !c.is_alphanumeric() && c != ':' && c != '_' && c != '-');
        if token.is_empty() {
            continue;
        }
        let lower = token.to_ascii_lowercase();
        let name = match lower.strip_prefix("entity:") {
            Some(name) if !name.is_empty() => name.to_string(),
            Some(_) => continue,
            None => match known.iter().find(|(n, _)| n.eq_ignore_ascii_case(&lower)) {
                Some((n, _)) => n.clone(),
                None => continue,
            },
        };
        if !out.iter().any(|x| x.eq_ignore_ascii_case(&name)) {
            out.push(name);
        }
    }
    out
}

/// Ids aliased to any of `names` (one query per name, not per row).
fn aliased_ids(store: &Store, names: &[String]) -> std::collections::BTreeSet<String> {
    let mut ids = std::collections::BTreeSet::new();
    for name in names {
        if let Ok(found) = store.alias_ids(name) {
            ids.extend(found);
        }
    }
    ids
}

/// Entity coverage for one row: an `entity:NAME` tag or an explicit alias.
fn entity_boost(
    memory: &Memory,
    names: &[String],
    aliased: &std::collections::BTreeSet<String>,
) -> f64 {
    if names.is_empty() {
        return 0.0;
    }
    let tagged = names.iter().any(|name| {
        let tag = format!("entity:{name}");
        memory.tags.iter().any(|t| t.eq_ignore_ascii_case(&tag))
    });
    if tagged || aliased.contains(&memory.id) {
        ENTITY_BOOST
    } else {
        0.0
    }
}

/// A context pack plus the per-hit `--explain` breakdown (issue #258): one
/// entry per packed item, in item order, then one entry per scored row that
/// did not fit the budget (score order).
#[derive(Debug, Clone)]
pub struct ExplainedContext {
    pub pack: Pack,
    pub explain: Vec<Explain>,
}

/// One scored lexical candidate: the row, the relevance its arm produced,
/// the final ordering score, every signal the fusion may use, and — only
/// when `--explain` asked for it — the arms and terms that produced that
/// score. `None` keeps the default path free of per-row allocations.
struct Scored {
    memory: Memory,
    relevance: f64,
    score: f64,
    signals: Signals,
    detail: Option<Terms>,
}

/// One scored semantic candidate. This path ranks `lexical + cosine` inline
/// and the embedder arm is not part of the named fusion (issue #261), so it
/// carries no [`Signals`] — a row type of its own, rather than signal values
/// that nothing reads and that would not reproduce this score.
struct SemanticScored {
    memory: Memory,
    score: f64,
    detail: Option<Terms>,
}

/// The named signals one candidate carries, each already at its documented
/// base amount. A fusion multiplies and sums them (`weighted`) or ranks the
/// candidates by each in turn (`rrf`); neither reading changes a signal.
#[derive(Debug, Clone, Copy)]
struct Signals {
    /// BM25 relevance, `-rank` clamped at zero.
    relevance: f64,
    /// Recency decay, `W_RECENCY * 0.5^(age / half-life)`.
    recency: f64,
    facet: f64,
    link: f64,
    harness: f64,
    entity: f64,
    feedback: f64,
    /// Trust penalty magnitude for this row's tier (0 for a local row).
    penalty: f64,
    /// The signal name that penalty belongs to, for `--explain`.
    penalty_name: &'static str,
    /// Validity-window penalty magnitude.
    validity: f64,
}

impl Signals {
    /// The tier penalty as its own named signal (0.0 for the other tier).
    fn penalty_imported(&self) -> f64 {
        if self.penalty_name == "penalty-imported" {
            self.penalty
        } else {
            0.0
        }
    }

    fn penalty_foreign(&self) -> f64 {
        if self.penalty_name == "penalty-foreign" {
            self.penalty
        } else {
            0.0
        }
    }

    /// The weighted sum: the pre-fusion expression, with each named
    /// contribution multiplied by its weight. Every weight defaults to
    /// `1.0`, so the default result is bit-identical to the pre-fusion
    /// score (multiplying by one is exact), and the terms are added in the
    /// same order they always were.
    fn weighted_score(&self, weights: &Weights) -> f64 {
        weights.get("bm25") * W_BM25 * self.relevance
            + weights.get("recency") * self.recency
            + weights.get("facet") * self.facet
            - weights.get(self.penalty_name) * self.penalty
            + weights.get("link") * self.link
            + weights.get("harness") * self.harness
            + weights.get("entity") * self.entity
            + weights.get("feedback") * self.feedback
            - weights.get("validity") * self.validity
    }

    /// The `weighted` mode's `--explain` terms: one per signal, each the
    /// contribution it made to the score above.
    fn weighted_terms(&self, weights: &Weights) -> Vec<(&'static str, f64)> {
        vec![
            ("relevance", weights.get("bm25") * W_BM25 * self.relevance),
            ("recency", weights.get("recency") * self.recency),
            ("facet", weights.get("facet") * self.facet),
            ("link", weights.get("link") * self.link),
            ("entity", weights.get("entity") * self.entity),
            ("harness", weights.get("harness") * self.harness),
            ("feedback", weights.get("feedback") * self.feedback),
            (
                self.penalty_name,
                -weights.get(self.penalty_name) * self.penalty,
            ),
            ("validity", -weights.get("validity") * self.validity),
        ]
    }
}

/// The context signals as RRF arms: `(signal name, its value per
/// candidate)`. The penalties are negated so a row that paid none sorts
/// first when the signal is ranked.
fn rrf_arms(rows: &[Scored]) -> Vec<(&'static str, Vec<f64>)> {
    let arm = |name: &'static str, of: fn(&Signals) -> f64| {
        (name, rows.iter().map(|r| of(&r.signals)).collect())
    };
    vec![
        arm("bm25", |s| s.relevance),
        arm("recency", |s| s.recency),
        arm("facet", |s| s.facet),
        arm("link", |s| s.link),
        arm("entity", |s| s.entity),
        arm("harness", |s| s.harness),
        arm("feedback", |s| s.feedback),
        arm("penalty-imported", |s| -s.penalty_imported()),
        arm("penalty-foreign", |s| -s.penalty_foreign()),
        arm("validity", |s| -s.validity),
    ]
}

/// The `--explain` term name for a signal: the lexical arm is called
/// `relevance` in the term list, every other signal keeps its own name.
fn term_name(signal: &'static str) -> &'static str {
    if signal == "bm25" {
        "relevance"
    } else {
        signal
    }
}

/// The `--explain` contributions for one scored row.
#[derive(Debug, Clone)]
struct Terms {
    arms: Vec<(&'static str, f64)>,
    terms: Vec<(&'static str, f64)>,
}

/// One FTS query, no extra DB opens, no network.
pub fn context(store: &Store, question: &str, budget: usize) -> Result<Pack, CtxError> {
    context_with(store, question, budget, None, None)
}

/// Like [`context`], over the live set as of `as_of` (unix seconds)
/// when given, boosting rows from `prefer_harness` within their trust
/// tier when given. `None`/`None` is exactly [`context`].
pub fn context_with(
    store: &Store,
    question: &str,
    budget: usize,
    as_of: Option<i64>,
    prefer_harness: Option<&str>,
) -> Result<Pack, CtxError> {
    context_with_filter(store, question, budget, as_of, prefer_harness, &[], &[])
}

/// Like [`context_with`], but only rows carrying every listed facet and tag
/// are eligible (P6g, #205). Empty lists are exactly [`context_with`].
/// Neighbor expansion is deliberately not filtered: it adds surrounding
/// context to already-eligible winners, not new candidates.
pub fn context_with_filter(
    store: &Store,
    question: &str,
    budget: usize,
    as_of: Option<i64>,
    prefer_harness: Option<&str>,
    require_facets: &[String],
    require_tags: &[String],
) -> Result<Pack, CtxError> {
    Ok(context_with_filter_explained(
        store,
        question,
        budget,
        as_of,
        prefer_harness,
        require_facets,
        require_tags,
        false,
    )?
    .pack)
}

/// Like [`context_with_filter`], plus the `--explain` breakdown (issue
/// #258): the terms are captured from the same scoring path that ranks the
/// pack, never recomputed. `explain` picks whether the breakdown is built.
#[allow(clippy::too_many_arguments)]
pub fn context_with_filter_explained(
    store: &Store,
    question: &str,
    budget: usize,
    as_of: Option<i64>,
    prefer_harness: Option<&str>,
    require_facets: &[String],
    require_tags: &[String],
    explain: bool,
) -> Result<ExplainedContext, CtxError> {
    context_with_filter_fused(
        store,
        question,
        budget,
        as_of,
        prefer_harness,
        require_facets,
        require_tags,
        explain,
        None,
    )
}

/// Default packing (issue #270): the full body, byte for byte, as every
/// caller before the summary default — reflect, hook, the eval floors —
/// packs it. Callers that *are* the pack the user reads (`context` on the
/// CLI) choose [`PackDetail::Tiered`] instead.
#[allow(clippy::too_many_arguments)]
pub fn context_with_filter_fused(
    store: &Store,
    question: &str,
    budget: usize,
    as_of: Option<i64>,
    prefer_harness: Option<&str>,
    require_facets: &[String],
    require_tags: &[String],
    explain: bool,
    fusion: Option<&FusionChoice>,
) -> Result<ExplainedContext, CtxError> {
    context_with_filter_fused_detail(
        store,
        question,
        budget,
        as_of,
        prefer_harness,
        require_facets,
        require_tags,
        explain,
        fusion,
        PackDetail::Full,
    )
}

/// Like [`context_with_filter_explained`], with an explicit named fusion
/// (issue #261). `None` is exactly the default: `weighted` with every weight
/// `1.0`, whose score is the pre-fusion expression bit for bit. `Some` is
/// the caller opting in — the mode it names orders the pack and `--explain`
/// reports it. `detail` is the packing policy (issue #270, packet 4):
/// [`PackDetail::Full`] carries every stored body, [`PackDetail::Summary`]
/// every deterministic summary, [`PackDetail::Tiered`] lets the recorded
/// lifecycle tier decide per item.
#[allow(clippy::too_many_arguments)]
pub fn context_with_filter_fused_detail(
    store: &Store,
    question: &str,
    budget: usize,
    as_of: Option<i64>,
    prefer_harness: Option<&str>,
    require_facets: &[String],
    require_tags: &[String],
    explain: bool,
    fusion: Option<&FusionChoice>,
    detail: PackDetail,
) -> Result<ExplainedContext, CtxError> {
    pack_core(
        store,
        question,
        budget,
        as_of,
        prefer_harness,
        require_facets,
        require_tags,
        explain,
        fusion,
        detail,
        CoreOpts::default(),
    )
}

/// What the shared packing core does beyond ranking (#431). The default is
/// every caller before automatic recall's gate: abstain on a tied field,
/// and fill leftover budget with one-hop neighbours. The recall gate turns
/// both off — it judges each row by its own coverage of the prompt, so a
/// tie between two strong rows is not weakness, and a neighbour the prompt
/// never matched is exactly what it exists to keep out.
#[derive(Debug, Clone, Copy)]
pub(crate) struct CoreOpts {
    pub(crate) gap_check: bool,
    pub(crate) neighbors: bool,
}

impl Default for CoreOpts {
    fn default() -> Self {
        CoreOpts {
            gap_check: true,
            neighbors: true,
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn pack_core(
    store: &Store,
    question: &str,
    budget: usize,
    as_of: Option<i64>,
    prefer_harness: Option<&str>,
    require_facets: &[String],
    require_tags: &[String],
    explain: bool,
    fusion: Option<&FusionChoice>,
    detail: PackDetail,
    opts: CoreOpts,
) -> Result<ExplainedContext, CtxError> {
    let Some(match_query) = match_query(question) else {
        return Err(CtxError::Abstain("no searchable terms".to_string()));
    };
    let ranked = match as_of {
        Some(ts) => store.search_ranked_as_of(&match_query, ts, prefer_harness)?,
        None => store.search_ranked_preferring(&match_query, prefer_harness)?,
    };
    // An as-of pack judges validity and candidacy at the queried instant,
    // not at wall-clock now.
    let now = as_of.unwrap_or_else(store::now_secs);
    let linked = linked_ids(store);
    let want = prefer_harness.filter(|h| !h.trim().is_empty());
    let mentioned = query_entities(store, question);
    let aliased = aliased_ids(store, &mentioned);
    let feedback = store.feedback_scores()?;
    // Set-level, non-additive effects. The candidate list itself is the
    // tier-partitioned, harness-preferred top 50 of the ranked matches, so
    // tier order decides which rows are offered; it is still not a note,
    // because the pack re-scores every offered row and the score (not the
    // tier) decides where each one lands. The harness note is added below,
    // and only when the preference actually took hold on a row here — the
    // same rule the search notes use.
    let mut notes: Vec<&'static str> = Vec::new();
    if !require_facets.is_empty() {
        notes.push("facet-filter");
    }
    if !require_tags.is_empty() {
        notes.push("tag-filter");
    }
    // Rows that only the alias expansion pulled in: the lexical arm never
    // matched them, so `--explain` must not credit it (issue #258).
    let mut alias_only: std::collections::HashSet<String> = std::collections::HashSet::new();
    // Aliases live outside the FTS index, so a row carrying only the alias
    // would never be a BM25 candidate: add those rows back (relevance 0)
    // so the entity boost can rank them. This happens *before* the
    // emptiness check: an alias-only query has no FTS match at all and
    // must still pack its rows.
    let mut ranked = ranked;
    if !aliased.is_empty() {
        let present: std::collections::HashSet<String> =
            ranked.iter().map(|(m, _)| m.id.clone()).collect();
        for id in &aliased {
            if present.contains(id) {
                continue;
            }
            if let Some(mem) = row_in_play(store, id, as_of, now)
                && mem.created_at <= now
            {
                if explain {
                    alias_only.insert(id.clone());
                }
                ranked.push((mem, 0.0));
            }
        }
    }
    // Facet/tag filters narrow the eligible set before scoring, so a pack
    // under a filter abstains rather than quietly including a row that does
    // not match (P6g, #205).
    if !require_facets.is_empty() || !require_tags.is_empty() {
        ranked.retain(|(m, _)| store::matches_filter(m, require_facets, require_tags));
    }
    if ranked.is_empty() {
        return Err(CtxError::Abstain("no matches".to_string()));
    }
    // Every signal each candidate carries, captured once. The fusion mode
    // then decides how they combine (multiplied and summed, or ranked per
    // signal), so no two readings of a signal can drift.
    let mut scored: Vec<Scored> = ranked
        .into_iter()
        .map(|(memory, rank)| {
            let relevance = (-rank).max(0.0);
            // The penalty is the magnitude; `--explain` names it for the
            // tier that applied it.
            let (penalty, penalty_name) = match store.trust_tier(&memory) {
                Ok(store::TrustTier::Imported) => (PENALTY_IMPORTED, "penalty-imported"),
                Ok(store::TrustTier::Foreign) => (PENALTY_FOREIGN, "penalty-foreign"),
                _ => (0.0, "penalty-imported"),
            };
            let signals = Signals {
                relevance,
                recency: W_RECENCY * recency(now, memory.updated_at),
                facet: facet_boost(&memory.facets),
                link: if linked.contains(memory.id.as_str()) {
                    LINK_BOOST
                } else {
                    0.0
                },
                harness: match (
                    want,
                    store::provenance_harness(memory.provenance.as_deref()),
                ) {
                    (Some(w), Some(h)) if w == h => HARNESS_BOOST,
                    _ => 0.0,
                },
                entity: entity_boost(&memory, &mentioned, &aliased),
                feedback: FEEDBACK_WEIGHT * feedback.get(&memory.id).copied().unwrap_or(0) as f64,
                penalty,
                penalty_name,
                validity: validity_penalty(&memory, now),
            };
            Scored {
                memory,
                relevance,
                score: 0.0,
                signals,
                detail: None,
            }
        })
        .collect();
    // The default fusion is `weighted` with every weight 1.0, and a weight
    // of 1.0 is an exact multiplier — so the default sum here is
    // bit-identical to the score the pre-fusion ranking used.
    let mut default_weights = Weights::default();
    let weights = match fusion {
        Some(choice) => &choice.weights,
        None => &mut default_weights,
    };
    let mode = fusion.map(|c| c.mode).unwrap_or(Fusion::Weighted);
    let report = fusion.map(|c| c.report(&WEIGHT_ORDER));
    // In RRF the per-signal contributions also stand in for the `terms`
    // breakdown, so they are captured once here rather than recomputed.
    let mut rrf_detail: Option<FusedTerms> = None;
    match mode {
        Fusion::Weighted => {
            for row in &mut scored {
                row.score = row.signals.weighted_score(weights);
            }
        }
        Fusion::Rrf => {
            let ids: Vec<String> = scored.iter().map(|r| r.memory.id.clone()).collect();
            let arms = rrf_arms(&scored);
            let (scores, detail) = rrf_fuse(&arms, &ids, weights, explain);
            for (row, score) in scored.iter_mut().zip(scores) {
                row.score = score;
            }
            rrf_detail = Some(detail);
        }
    }
    if explain {
        for (i, row) in scored.iter_mut().enumerate() {
            // The lexical arm retrieved this row unless an alias pulled it
            // in; then it reports no arm at all.
            let arms = if alias_only.contains(&row.memory.id) {
                Vec::new()
            } else {
                vec![("bm25", W_BM25 * row.relevance)]
            };
            let terms = match &rrf_detail {
                Some(detail) => detail[i]
                    .iter()
                    .map(|(name, value)| (term_name(name), *value))
                    .collect(),
                None => row.signals.weighted_terms(weights),
            };
            row.detail = Some(Terms { arms, terms });
        }
    }
    if explain
        && want.is_some_and(|w| {
            scored
                .iter()
                .any(|row| store::provenance_harness(row.memory.provenance.as_deref()) == Some(w))
        })
    {
        notes.push("harness-preference");
    }
    // Score ties break by id, so packing is deterministic even for rows
    // that only entered through an alias (relevance 0).
    scored.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.memory.id.cmp(&b.memory.id))
    });

    // Field-strength guard on relevance, not score order: trust penalties
    // reorder scores by design, so measuring the gap in score order would
    // abstain on every penalty-flipped field — even a decisive one. It only
    // applies when something matched lexically: an entity-named query whose
    // candidates came from an alias is curated by that alias, not by BM25,
    // and must not abstain just because every relevance is zero.
    if opts.gap_check && scored.len() >= 2 && scored.iter().any(|row| row.relevance > 0.0) {
        let mut rels: Vec<f64> = scored.iter().map(|row| row.relevance).collect();
        rels.sort_by(|a, b| b.total_cmp(a));
        if rels[0] <= 0.0 || (rels[0] - rels[1]) / rels[0].max(f64::EPSILON) < MIN_REL_GAP {
            return Err(CtxError::Abstain("weak score gap".to_string()));
        }
    }

    // First-fit in score order: take what fits, skip what doesn't. The
    // skipped rows keep their id so `--explain` can report them.
    let mut items: Vec<Item> = Vec::new();
    let mut item_detail: Vec<Option<Terms>> = Vec::new();
    let mut item_displaced: Vec<Option<usize>> = Vec::new();
    let mut skipped: Vec<String> = Vec::new();
    let mut used_chars = 0usize;
    let mut packed: std::collections::HashSet<String> = std::collections::HashSet::new();
    for row in scored {
        match pack_item(&row.memory, row.score, detail, budget - used_chars) {
            Some((item, displaced)) => {
                used_chars += item.memory.body.chars().count();
                packed.insert(row.memory.id.clone());
                if explain {
                    item_detail.push(row.detail);
                }
                items.push(item);
                item_displaced.push(displaced);
            }
            // Nothing of this row fits what is left: the pre-#270 outcome,
            // and what `--explain` still reports as over budget.
            None if explain => skipped.push(row.memory.id),
            None => {}
        }
    }
    // One-hop expansion: neighbors of packed winners fill leftover
    // budget in neighbor-creation order (never re-ranked, never
    // exceeding budget). Chains surface without graph traversal.
    if opts.neighbors && used_chars < budget {
        for item in items.clone() {
            let neighbors = store.neighbors(&item.memory.id)?;
            for n in neighbors {
                if packed.contains(&n.id) {
                    continue;
                }
                // A row entering the pack outside the candidate list still
                // has to be judged at the pack's instant: `row_in_play` is
                // the as-of reader when the pack is one, so the item carries
                // the tier of then (packet 4, #280), and a neighbour that did
                // not exist yet is left out rather than packed as now.
                let Some(mem) = row_in_play(store, &n.id, as_of, now) else {
                    continue;
                };
                if let Some((item, displaced)) = pack_item(&mem, 0.0, detail, budget - used_chars) {
                    used_chars += item.memory.body.chars().count();
                    packed.insert(mem.id.clone());
                    if explain {
                        // Filled leftover budget: no arms, no terms, score 0.
                        item_detail.push(None);
                    }
                    items.push(item);
                    item_displaced.push(displaced);
                }
            }
            if used_chars >= budget {
                break;
            }
        }
    }
    let explain = if explain {
        let mut out: Vec<Explain> = items
            .iter()
            .zip(item_detail)
            .zip(item_displaced)
            .map(|((item, detail), displaced)| {
                let e = match detail {
                    Some(t) => Explain::scored(
                        item.memory.id.clone(),
                        &t.arms,
                        &t.terms,
                        &notes,
                        Some(true),
                    ),
                    None => Explain::scored(item.memory.id.clone(), &[], &[], &[], Some(true)),
                };
                e.with_summary_displaced(displaced)
                    .with_fusion(report.clone())
            })
            .collect();
        out.extend(
            skipped
                .into_iter()
                .map(Explain::over_budget)
                .map(|e| e.with_fusion(report.clone())),
        );
        out
    } else {
        Vec::new()
    };
    Ok(ExplainedContext {
        pack: Pack {
            items,
            budget,
            used_chars,
            semantic: None,
            semantic_candidates: None,
        },
        explain,
    })
}

/// The most rows a time-scoped recall packs (J5, #344).
pub const RECENT_LIMIT: usize = 8;

/// Pack the newest live rows written in the last `window_secs` seconds,
/// newest first, within `budget` body characters and [`RECENT_LIMIT`] rows
/// (J5, #344). It reads the store's timeline query (`since` + newest first),
/// then keeps only what normal recall would not discount: a quarantined
/// (Imported) or Foreign row is skipped, as is one outside its validity
/// window. Abstains when nothing is left, so a quiet store injects nothing.
pub fn recent_context(store: &Store, window_secs: i64, budget: usize) -> Result<Pack, CtxError> {
    let now = store::now_secs();
    let page = store.search_ranked_preferring_page_with(
        "*",
        None,
        // Headroom over RECENT_LIMIT: skipped rows must not starve the pack.
        RECENT_LIMIT * 8,
        0,
        store::RankingOptions {
            since: Some(now.saturating_sub(window_secs)),
            newest_first: true,
            ..Default::default()
        },
    )?;
    let mut items: Vec<Item> = Vec::new();
    let mut used_chars = 0usize;
    for (memory, _) in page.hits {
        if items.len() >= RECENT_LIMIT {
            break;
        }
        if memory.valid_to.is_some_and(|t| t < now) || memory.valid_from.is_some_and(|f| f > now) {
            continue;
        }
        if !matches!(
            store.trust_tier(&memory),
            Ok(store::TrustTier::User | store::TrustTier::Agent)
        ) {
            continue;
        }
        if let Some((item, _)) = pack_item(&memory, 0.0, PackDetail::Full, budget - used_chars) {
            used_chars += item.memory.body.chars().count();
            items.push(item);
        }
    }
    if items.is_empty() {
        return Err(CtxError::Abstain("nothing recent".to_string()));
    }
    Ok(Pack {
        items,
        budget,
        used_chars,
        semantic: None,
        semantic_candidates: None,
    })
}

/// Pack the memories carrying `entity` (explicit alias or `entity:<name>`
/// tag) within `budget` body characters. Abstains when none match. This is
/// a curated set, not a query: deterministic id order, no BM25.
pub fn context_entity(store: &Store, entity: &str, budget: usize) -> Result<Pack, CtxError> {
    Ok(context_entity_explained(store, entity, budget, false)?.pack)
}

/// Like [`context_entity`], plus the `--explain` breakdown (issue #258)
/// when `explain` is set: a curated row was never scored, so its entry
/// carries no arms, no terms and `total` 0.0.
pub fn context_entity_explained(
    store: &Store,
    entity: &str,
    budget: usize,
    explain: bool,
) -> Result<ExplainedContext, CtxError> {
    context_entity_explained_detail(store, entity, budget, explain, PackDetail::Full)
}

/// Like [`context_entity_explained`], with the packing policy explicit
/// (issue #270, packet 4): [`PackDetail::Full`] packs each stored body
/// itself, [`PackDetail::Summary`] the deterministic summary of it, and
/// [`PackDetail::Tiered`] the detail its recorded tier asks for.
pub fn context_entity_explained_detail(
    store: &Store,
    entity: &str,
    budget: usize,
    explain: bool,
    detail: PackDetail,
) -> Result<ExplainedContext, CtxError> {
    let name = entity.trim();
    if name.is_empty() {
        return Err(CtxError::Abstain("empty entity".to_string()));
    }
    // SQL-side match (#101): only rows carrying the alias or the
    // `entity:<name>` tag are read, in id order, so the pack does not
    // materialize the whole bank to find a handful of rows.
    let mut items = Vec::new();
    let mut detail_out: Vec<Explain> = Vec::new();
    let mut skipped: Vec<String> = Vec::new();
    let mut used_chars = 0usize;
    for memory in store.memories_for_entity(name)? {
        match pack_item(&memory, 0.0, detail, budget - used_chars) {
            Some((item, displaced)) => {
                used_chars += item.memory.body.chars().count();
                if explain {
                    detail_out.push(
                        Explain::scored(memory.id.clone(), &[], &[], &[], Some(true))
                            .with_summary_displaced(displaced),
                    );
                }
                items.push(item);
            }
            // Collected, not emitted here: `explain[i]` must describe
            // `items[i]`, so packed entries lead the array.
            None if explain => skipped.push(memory.id),
            None => {}
        }
    }
    if items.is_empty() {
        return Err(CtxError::Abstain("no memories for entity".to_string()));
    }
    // One entry per packed item, in item order, then the rows that did not
    // fit — the same layout as the ranked pack.
    detail_out.extend(skipped.into_iter().map(Explain::over_budget));
    Ok(ExplainedContext {
        pack: Pack {
            items,
            budget,
            used_chars,
            semantic: None,
            semantic_candidates: None,
        },
        explain: detail_out,
    })
}

/// Text embedder for the optional semantic recall arm. Implemented by the
/// CLI over HTTP; core stays network-free and dependency-free.
pub trait Embedder {
    /// Embed each text, same order out. `Err` → the caller falls back to BM25.
    fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, String>;
}

/// Cosine similarity in `[-1, 1]`; `0.0` on a dimension mismatch or a
/// zero-length vector.
fn cosine(a: &[f32], b: &[f32]) -> f64 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let (mut dot, mut na, mut nb) = (0.0f64, 0.0f64, 0.0f64);
    for (x, y) in a.iter().zip(b) {
        let (x, y) = (*x as f64, *y as f64);
        dot += x * y;
        na += x * x;
        nb += y * y;
    }
    if na == 0.0 || nb == 0.0 {
        0.0
    } else {
        dot / (na.sqrt() * nb.sqrt())
    }
}

/// Like [`context_with`], plus the optional semantic arm (issue #60): the
/// query and every live body are embedded through `embedder`, and each row is
/// scored `W_BM25 * bm25_relevance + W_SEMANTIC * cosine`. If the embedder
/// fails, the pack falls back to BM25 and is tagged `semantic: "fallback"`;
/// a successful arm is tagged `semantic: "ran"`. Off by default — callers opt
/// in per run, and `remember` never calls it.
///
/// `require_facets`/`require_tags` narrow the eligible rows exactly as they
/// do on the lexical path, and under `--semantic` they run **before** the
/// bodies are embedded (#260): a row the filter excludes is never a scored
/// candidate and is never sent to the embedder. The BM25 fallback keeps the
/// lexical path's behaviour, including its deliberately unfiltered one-hop
/// neighbour expansion. Empty lists are exactly the unfiltered arm.
#[allow(clippy::too_many_arguments)]
pub fn context_with_semantic(
    store: &Store,
    question: &str,
    budget: usize,
    as_of: Option<i64>,
    prefer_harness: Option<&str>,
    candidate_cap: usize,
    require_facets: &[String],
    require_tags: &[String],
    embedder: &dyn Embedder,
) -> Result<Pack, CtxError> {
    Ok(context_with_semantic_explained(
        store,
        question,
        budget,
        as_of,
        prefer_harness,
        candidate_cap,
        require_facets,
        require_tags,
        embedder,
        false,
    )?
    .pack)
}

/// Like [`context_with_semantic`], plus the `--explain` breakdown (issue
/// #258) when `explain` is set. The lexical and semantic arms report their
/// own contribution, and the `relevance` term is their sum — the same value
/// the score carries.
#[allow(clippy::too_many_arguments)]
pub fn context_with_semantic_explained(
    store: &Store,
    question: &str,
    budget: usize,
    as_of: Option<i64>,
    prefer_harness: Option<&str>,
    candidate_cap: usize,
    require_facets: &[String],
    require_tags: &[String],
    embedder: &dyn Embedder,
    explain: bool,
) -> Result<ExplainedContext, CtxError> {
    context_with_semantic_explained_detail(
        store,
        question,
        budget,
        as_of,
        prefer_harness,
        candidate_cap,
        require_facets,
        require_tags,
        embedder,
        explain,
        PackDetail::Full,
    )
}

/// Like [`context_with_semantic_explained`], with the packing policy
/// explicit (issue #270, packet 4): [`PackDetail::Full`] packs each stored
/// body itself, [`PackDetail::Summary`] the deterministic summary of it, and
/// [`PackDetail::Tiered`] the detail its recorded tier asks for. The BM25
/// fallback honours the policy too.
#[allow(clippy::too_many_arguments)]
pub fn context_with_semantic_explained_detail(
    store: &Store,
    question: &str,
    budget: usize,
    as_of: Option<i64>,
    prefer_harness: Option<&str>,
    candidate_cap: usize,
    require_facets: &[String],
    require_tags: &[String],
    embedder: &dyn Embedder,
    explain: bool,
    detail: PackDetail,
) -> Result<ExplainedContext, CtxError> {
    if budget == 0 {
        return Err(CtxError::Abstain("budget must be > 0".to_string()));
    }
    // BM25 relevance per id (0.0 when the query does not match a row).
    let mut bm25: std::collections::HashMap<String, f64> = std::collections::HashMap::new();
    if let Some(q) = match_query(question) {
        let ranked = match as_of {
            Some(ts) => store.search_ranked_as_of(&q, ts, prefer_harness)?,
            None => store.search_ranked_preferring(&q, prefer_harness)?,
        };
        for (m, rank) in ranked {
            bm25.insert(m.id, (-rank).max(0.0));
        }
    }
    let live = match as_of {
        Some(ts) => store.list_live_as_of(ts)?,
        None => store.list_live()?,
    };
    // Facet/tag filters narrow the eligible set before anything is ranked or
    // embedded (P6g #205, #260): a row without the requested facet/tag is
    // never a candidate of this arm, so it is neither scored nor embedded.
    // The BM25 fallback below re-enters the lexical path, whose one-hop
    // neighbour expansion is deliberately not filtered.
    let live: Vec<Memory> = if require_facets.is_empty() && require_tags.is_empty() {
        live
    } else {
        live.into_iter()
            .filter(|m| store::matches_filter(m, require_facets, require_tags))
            .collect()
    };
    if live.is_empty() {
        return Err(CtxError::Abstain("no matches".to_string()));
    }
    let mentioned = query_entities(store, question);
    let aliased = aliased_ids(store, &mentioned);
    let feedback = store.feedback_scores()?;
    // P3a (#136): embed a bounded candidate set, not the whole bank. With
    // lexical matches, those come first, best-BM25 first; with no match at
    // all (a pure paraphrase), the newest rows stand in so the arm can
    // still recall something. Either way the count is reported.
    let cap = candidate_cap.max(1);
    let mut idx: Vec<usize> = (0..live.len()).collect();
    if bm25.is_empty() {
        idx.sort_by(|a, b| live[*b].created_at.cmp(&live[*a].created_at));
    } else {
        // Alias-only rows are not in the FTS index but are still
        // entity candidates (they enter at relevance 0 and are boosted).
        idx.retain(|i| bm25.contains_key(&live[*i].id) || aliased.contains(&live[*i].id));
        idx.sort_by(|a, b| {
            let (x, y) = (
                bm25.get(&live[*a].id).copied().unwrap_or(0.0),
                bm25.get(&live[*b].id).copied().unwrap_or(0.0),
            );
            y.total_cmp(&x)
        });
    }
    idx.truncate(cap);
    let candidates: Vec<&Memory> = idx.iter().map(|i| &live[*i]).collect();
    // Nothing to embed: a filter can leave the live set non-empty while
    // excluding every row the query matched. Abstaining here is the same
    // outcome the arm reached after the round trip, minus the bill.
    if candidates.is_empty() {
        return Err(CtxError::Abstain("no matches".to_string()));
    }
    let embedded = candidates.len();
    let mut texts = Vec::with_capacity(embedded + 1);
    texts.push(question.to_string());
    texts.extend(candidates.iter().map(|m| m.body.clone()));
    let vectors = match embedder.embed(&texts) {
        Ok(v) if v.len() == texts.len() => v,
        _ => {
            // Endpoint down or a bad payload: BM25 only, flagged. The arm
            // did not run, so the breakdown carries no semantic arm. The
            // filters travel with the fallback: the flags must hold on
            // both arms (#260).
            let mut fallback = context_with_filter_fused_detail(
                store,
                question,
                budget,
                as_of,
                prefer_harness,
                require_facets,
                require_tags,
                explain,
                None,
                detail,
            )?;
            fallback.pack.semantic = Some("fallback");
            return Ok(fallback);
        }
    };
    let qv = &vectors[0];
    let mut notes: Vec<&'static str> = vec!["semantic-arm"];
    if !require_facets.is_empty() {
        notes.push("facet-filter");
    }
    if !require_tags.is_empty() {
        notes.push("tag-filter");
    }
    let now = as_of.unwrap_or_else(store::now_secs);
    let mut scored: Vec<SemanticScored> = Vec::new();
    for (i, memory) in candidates.into_iter().enumerate() {
        // Same tier rule as `context_with`: quarantined and foreign rows are
        // down-ranked, never hidden.
        let (penalty, penalty_term) = match store.trust_tier(memory) {
            Ok(store::TrustTier::Imported) => {
                (PENALTY_IMPORTED, ("penalty-imported", -PENALTY_IMPORTED))
            }
            Ok(store::TrustTier::Foreign) => {
                (PENALTY_FOREIGN, ("penalty-foreign", -PENALTY_FOREIGN))
            }
            _ => (0.0, ("penalty-imported", 0.0)),
        };
        let rel = bm25.get(&memory.id).copied().unwrap_or(0.0);
        let sim = cosine(qv, &vectors[i + 1]);
        let entity = entity_boost(memory, &mentioned, &aliased);
        let feedback_term = FEEDBACK_WEIGHT * feedback.get(&memory.id).copied().unwrap_or(0) as f64;
        let validity = validity_penalty(memory, now);
        let lexical = W_BM25 * rel;
        let semantic = W_SEMANTIC * sim;
        let score = lexical + semantic - penalty + entity + feedback_term - validity;
        let detail = explain.then(|| {
            // Every candidate was embedded, so the semantic arm produced
            // each of them; the lexical arm only those it matched.
            let mut arms = vec![("semantic", semantic)];
            if lexical != 0.0 {
                arms.push(("bm25", lexical));
            }
            Terms {
                arms,
                terms: vec![
                    ("relevance", lexical + semantic),
                    ("entity", entity),
                    ("feedback", feedback_term),
                    penalty_term,
                    ("validity", -validity),
                ],
            }
        });
        scored.push(SemanticScored {
            memory: memory.clone(),
            score,
            detail,
        });
    }
    // The same rule as the lexical path: the note reports a preference that
    // actually took hold on a candidate here.
    if explain
        && prefer_harness
            .filter(|h| !h.trim().is_empty())
            .is_some_and(|w| {
                scored.iter().any(|row| {
                    store::provenance_harness(row.memory.provenance.as_deref()) == Some(w)
                })
            })
    {
        notes.push("harness-preference");
    }
    scored.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.memory.id.cmp(&b.memory.id))
    });
    if scored.is_empty() || scored[0].score <= 0.0 {
        return Err(CtxError::Abstain("no matches".to_string()));
    }
    let mut items = Vec::new();
    let mut item_detail: Vec<Option<Terms>> = Vec::new();
    let mut item_displaced: Vec<Option<usize>> = Vec::new();
    let mut skipped: Vec<String> = Vec::new();
    let mut used_chars = 0usize;
    for row in scored {
        match pack_item(&row.memory, row.score, detail, budget - used_chars) {
            Some((item, displaced)) => {
                used_chars += item.memory.body.chars().count();
                if explain {
                    item_detail.push(row.detail);
                }
                items.push(item);
                item_displaced.push(displaced);
            }
            None if explain => skipped.push(row.memory.id),
            None => {}
        }
    }
    if items.is_empty() {
        return Err(CtxError::Abstain("nothing fits the budget".to_string()));
    }
    let explain = if explain {
        let mut out: Vec<Explain> = items
            .iter()
            .zip(item_detail)
            .zip(item_displaced)
            .map(|((item, detail), displaced)| {
                let e = match detail {
                    Some(t) => Explain::scored(
                        item.memory.id.clone(),
                        &t.arms,
                        &t.terms,
                        &notes,
                        Some(true),
                    ),
                    None => Explain::scored(item.memory.id.clone(), &[], &[], &[], Some(true)),
                };
                e.with_summary_displaced(displaced)
            })
            .collect();
        out.extend(skipped.into_iter().map(Explain::over_budget));
        out
    } else {
        Vec::new()
    };
    Ok(ExplainedContext {
        pack: Pack {
            items,
            budget,
            used_chars,
            semantic: Some("ran"),
            semantic_candidates: Some(embedded),
        },
        explain,
    })
}

/// Ids carrying any link edge (either direction). Failures degrade to
/// no boost (ranking still works, links just nudge).
fn linked_ids(store: &Store) -> std::collections::HashSet<String> {
    store.linked_id_set().unwrap_or_default()
}

/// Turn a question into an FTS5 `MATCH` string (`term OR term ...`),
/// or `None` when nothing searchable remains.
fn match_query(question: &str) -> Option<String> {
    let mut terms: Vec<String> = Vec::new();
    for raw in question.split(|c: char| !c.is_alphanumeric()) {
        let term = raw.to_lowercase();
        if term.chars().count() < 3 || STOPWORDS.contains(&term.as_str()) {
            continue;
        }
        // Quote each term so FTS5 syntax in input cannot break the query.
        terms.push(format!("\"{}\"", term.replace('"', "\"\"")));
    }
    terms.sort();
    terms.dedup();
    if terms.is_empty() {
        return None;
    }
    Some(terms.join(" OR "))
}

/// Exponential recency decay with a 30-day half-life. Future timestamps
/// clamp to full freshness.
fn recency(now: i64, updated_at: i64) -> f64 {
    let age = (now - updated_at).max(0) as f64;
    0.5f64.powf(age / HALF_LIFE_SECS)
}

/// Facet/importance boost: known facets carry weight, custom ones a little.
fn facet_boost(facets: &[String]) -> f64 {
    facets
        .iter()
        .map(|f| match f.as_str() {
            "project" => 0.5,
            "preference" => 0.4,
            "global" => 0.3,
            "tech" => 0.25,
            "page" => 0.2,
            "idea" => 0.15,
            _ => 0.1,
        })
        .sum()
}
