//! `anamn bench` (#262): the LLM bench.
//!
//! It drives the single LLM choke point (`extract::complete_classified`)
//! over a labeled fixture for the task kinds ADR-memory-0009 routes on —
//! extraction, dedup/verdict, reflection, rerank — and reports, per task ×
//! provider × model: quality, cold and warm latency, and a closed set of
//! failure classes. A provider or model choice becomes a measurement instead
//! of an opinion, and a failure says *why* it failed.
//!
//! What this module deliberately is not:
//!
//! - **Not a routing default.** Nothing calls it; it runs only when asked.
//! - **Not published.** The numbers stay internal (roadmap decision).
//! - **Not what CI runs.** CI runs the stub-driven half
//!   (`crates/anamn/tests/bench_llm.rs`) against a committed baseline; the
//!   live measurement is opt-in and local. A live run is local by
//!   construction: the base URL goes through the same transport guard as
//!   every other call, so cleartext to a non-loopback host is refused.
//! - **Not a new prompt for the routed tasks.** Extraction, dedup and
//!   reflection use the product's own system prompts (`extract::distill`'s
//!   default, `judge::JUDGE_SYSTEM`, `REFLECT_SYSTEM`) and the product's own
//!   parses, so the measurement is of the call the product makes. Rerank has
//!   no routed path yet, so its prompt is pinned here.

use std::time::{Duration, Instant};

use crate::config::{self, ExtractSettings};
use crate::extract::{self, CallClass};
use crate::{Failure, emit};

/// The task kinds the fixture labels, in report order.
const TASK_IDS: [&str; 4] = ["extraction", "dedup", "reflection", "rerank"];

/// Rerank has no product path yet, so this prompt is the bench's own: it is
/// pinned here (and in the fixture digest) rather than in the product, and
/// exists so ADR-memory-0009 has numbers before it routes anything here.
const RERANK_SYSTEM: &str = "You rerank candidate memories for a query. Reply ONLY with a JSON array of the candidate numbers, best first, for example [2,1,3]. No other text.";

/// Rerank's temperature, for the same reason: there is no product call to
/// match, so the bench pins its own.
const RERANK_TEMPERATURE: f64 = 0.0;

/// One labeled fixture case: the user turn the bench sends, and what a
/// correct answer must satisfy.
struct Case<'a> {
    input: &'a str,
    label: Label<'a>,
}

/// What a correct answer satisfies, per task kind.
enum Label<'a> {
    /// Extraction and reflection: the durable facts a complete answer must
    /// carry, one labeled phrase per fact. A fact counts when at least half
    /// of its content words (4+ characters, case-insensitive) appear in the
    /// answer — see `fact_present` for why verbatim containment is not the
    /// rule. Score = the fraction of facts present.
    Facts(&'a [&'a str]),
    /// Dedup/verdict: this pair is (or is not) a true duplicate. Scored with
    /// the product's own `judge::parse_verdict`.
    Duplicate(bool),
    /// Rerank: the wanted order, as the candidate numbers in the prompt.
    /// Score = the fraction of positions the model got right.
    Order(&'a [u32]),
}

struct Task<'a> {
    id: &'static str,
    system: &'static str,
    /// What the product sends for this task, and nothing more: the verdict call
    /// is `judge::judge_pair` → `complete(…, Some(0.0))`, and
    /// `complete_classified` writes the field only when it is given, so a task
    /// without a temperature posts the body the product posts.
    temperature: Option<f64>,
    cases: &'a [Case<'a>],
}

const EXTRACTION_CASES: &[Case<'static>] = &[
    Case {
        input: "Decision: the sync worker stores ciphertext only, and the key never leaves the device.",
        label: Label::Facts(&["stores ciphertext only", "key never leaves the device"]),
    },
    Case {
        input: "Note: prefer uv over pip in this repo, and cargo deny runs inside the gate.",
        label: Label::Facts(&["prefer uv over pip", "cargo deny runs inside the gate"]),
    },
];

const DEDUP_CASES: &[Case<'static>] = &[
    Case {
        input: "A:\nuse uv not pip\n\nB:\nwe should prefer uv rather than pip",
        label: Label::Duplicate(true),
    },
    Case {
        input: "A:\nsync binds 127.0.0.1 only\n\nB:\nthe dash token is minted from 32 CSPRNG bytes",
        label: Label::Duplicate(false),
    },
];

const REFLECTION_CASES: &[Case<'static>] = &[
    Case {
        input: "1. the gate is scripts/validate.sh\n2. the gate runs clippy with -D warnings",
        label: Label::Facts(&["scripts/validate.sh", "clippy with -D warnings"]),
    },
    Case {
        input: "1. release 0.7.0 published the crates.io tarball\n2. the release manifest pins the installer hash",
        label: Label::Facts(&["0.7.0", "manifest pins the installer hash"]),
    },
];

const RERANK_CASES: &[Case<'static>] = &[
    Case {
        input: "Query: how do I run the gate?\nCandidates:\n1. the vault import walk\n2. scripts/validate.sh runs fmt, clippy and tests\n3. the release manifest pins the installer hash\nReply with the candidate numbers, best first, as a JSON array.",
        label: Label::Order(&[2, 1, 3]),
    },
    Case {
        input: "Query: how does a device pair?\nCandidates:\n1. the sync worker keeps ciphertext\n2. a pairing offer mints a token\n3. the bench records latency per task\nReply with the candidate numbers, best first, as a JSON array.",
        label: Label::Order(&[2, 1, 3]),
    },
];

/// The fixture. The digest below covers every field, so editing a case, a
/// label or a prompt without re-recording the baseline fails the stub test.
const TASKS: &[Task<'static>] = &[
    Task {
        id: "extraction",
        system: extract::SYSTEM_DEFAULT,
        // `distill` passes no temperature.
        temperature: None,
        cases: EXTRACTION_CASES,
    },
    Task {
        id: "dedup",
        system: crate::judge::JUDGE_SYSTEM,
        // `judge_pair` asks for a deterministic verdict.
        temperature: Some(crate::judge::JUDGE_TEMPERATURE),
        cases: DEDUP_CASES,
    },
    Task {
        id: "reflection",
        system: crate::commands::reflect::REFLECT_SYSTEM,
        // `reflect` passes no temperature.
        temperature: None,
        cases: REFLECTION_CASES,
    },
    Task {
        id: "rerank",
        system: RERANK_SYSTEM,
        // No product path yet; the prompt and the temperature are the bench's.
        temperature: Some(RERANK_TEMPERATURE),
        cases: RERANK_CASES,
    },
];

/// The `bench` flags.
pub struct BenchOptions {
    pub provider: Option<String>,
    pub model: String,
    /// Required for every OpenAI-compatible provider; `apple-fm` resolves its
    /// own base (the judge probe's default or `ANAMN_APPLE_FM_BASE_URL`), so
    /// passing this with `apple-fm` is refused rather than ignored.
    pub base_url: Option<String>,
    pub protocol: Option<String>,
    /// Task kinds to measure; empty means every kind.
    pub tasks: Vec<String>,
    /// Attempts per fixture case. The first is the cold sample for that
    /// case, the rest are warm.
    pub attempts: usize,
    /// Per-request timeout, in seconds. The product uses 30 (`LLM_TIMEOUT`);
    /// a shorter one measures a slow or hanging provider without waiting it
    /// out per case.
    pub timeout_secs: u64,
}

fn invalid(message: impl std::fmt::Display) -> Failure {
    Failure {
        code: "invalid".to_string(),
        message: message.to_string(),
    }
}

/// Measure one provider × model × task set and report it.
pub fn run(opts: BenchOptions, json: bool) -> Result<(), Failure> {
    let BenchOptions {
        provider,
        model,
        base_url,
        protocol,
        tasks,
        attempts,
        timeout_secs,
    } = opts;
    if attempts == 0 {
        return Err(invalid("bench: --attempts must be at least 1"));
    }
    if timeout_secs == 0 {
        return Err(invalid("bench: --timeout-secs must be at least 1"));
    }
    let selected: Vec<&Task> = if tasks.is_empty() {
        TASKS.iter().collect()
    } else {
        let mut picked = Vec::new();
        for name in &tasks {
            let task = TASKS.iter().find(|t| t.id == name.trim()).ok_or_else(|| {
                invalid(format!(
                    "bench: unknown task `{name}` (want {})",
                    TASK_IDS.join("|")
                ))
            })?;
            if !picked.iter().any(|t: &&Task| t.id == task.id) {
                picked.push(task);
            }
        }
        picked
    };

    let settings = match provider.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
        // The Apple rung is judge-only in `config::resolve_extract`, so it
        // resolves through the same probe `maintain --with-llm --provider
        // apple-fm` uses: the bench then measures that rung as it really
        // resolves (`ANAMN_APPLE_FM_BASE_URL` or the `fm serve` default;
        // model literal `system` unless overridden).
        Some("apple-fm") => {
            if base_url.is_some() {
                return Err(invalid(
                    "bench: --provider apple-fm resolves its own base (set ANAMN_APPLE_FM_BASE_URL); \
                     --base-url is for the OpenAI-compatible providers",
                ));
            }
            crate::judge::resolve_judge(Some("apple-fm".to_string()), Some(model), protocol)
                .map_err(Failure::new)?
        }
        _ => {
            let base_url = base_url.ok_or_else(|| invalid("bench: --base-url is required"))?;
            let file = config::load_file().map_err(Failure::new)?;
            config::resolve_extract(&file, provider, Some(model), Some(base_url), protocol)
                .map_err(Failure::new)?
        }
    };
    // Fail fast, naming the transport class: every case would refuse, and a
    // report of N identical refusals says less than the guard's own message.
    let transport = extract::guard_base_url("bench", &settings.base_url, &settings.allow_hosts)
        .map_err(|f| Failure::new(f.error))?;
    let timeout = Duration::from_secs(timeout_secs);

    let mut rows = Vec::with_capacity(selected.len());
    for task in selected {
        rows.push(run_task(task, &settings, attempts, timeout));
    }
    let digest = fixture_digest(TASKS);
    let report = serde_json::json!({
        "provider": settings.provider,
        "model": settings.model,
        "protocol": settings.protocol.name(),
        "base_url": settings.base_url,
        "endpoint": extract::endpoint(&settings),
        "transport": transport.as_str(),
        "timeout_secs": timeout_secs,
        "attempts": attempts,
        "fixture_digest": digest,
        "tasks": rows.iter().map(Row::to_json).collect::<Vec<_>>(),
    });
    emit(json, &report, human_report);
    Ok(())
}

/// One task's measurements.
struct Row {
    task: &'static str,
    cases: usize,
    attempts: usize,
    ok: usize,
    quality_sum: f64,
    cold_ms: Vec<f64>,
    warm_ms: Vec<f64>,
    /// Failure counts, indexed by `CallClass` position in `CallClass::ALL`.
    failures: [usize; CallClass::ALL.len()],
}

impl Row {
    fn new(task: &Task<'_>, attempts: usize) -> Self {
        Row {
            task: task.id,
            cases: task.cases.len(),
            attempts: task.cases.len() * attempts,
            ok: 0,
            quality_sum: 0.0,
            cold_ms: Vec::new(),
            warm_ms: Vec::new(),
            failures: [0; CallClass::ALL.len()],
        }
    }

    fn count(&mut self, class: CallClass) {
        let index = CallClass::ALL
            .iter()
            .position(|c| *c == class)
            .expect("class in ALL");
        self.failures[index] += 1;
    }

    /// Mean score over every attempt, failures scoring zero: a model that
    /// fails half its attempts cannot report a healthy quality.
    fn quality(&self) -> f64 {
        if self.attempts == 0 {
            return 0.0;
        }
        self.quality_sum / self.attempts as f64
    }

    fn failures_total(&self) -> usize {
        self.failures.iter().sum()
    }

    fn to_json(&self) -> serde_json::Value {
        let mut failures = serde_json::Map::new();
        for (index, class) in CallClass::ALL.iter().enumerate() {
            let count = self.failures[index];
            if class.is_failure() && count > 0 {
                failures.insert(class.as_str().to_string(), count.into());
            }
        }
        serde_json::json!({
            "task": self.task,
            "cases": self.cases,
            "attempts": self.attempts,
            "ok": self.ok,
            "quality": round(self.quality(), 4),
            "cold_ms": mean(&self.cold_ms).map(|ms| round(ms, 2)),
            "warm_ms": mean(&self.warm_ms).map(|ms| round(ms, 2)),
            "failures": serde_json::Value::Object(failures),
            "failures_total": self.failures_total(),
        })
    }
}

fn run_task(
    task: &Task<'_>,
    settings: &ExtractSettings,
    attempts: usize,
    timeout: Duration,
) -> Row {
    let mut row = Row::new(task, attempts);
    for case in task.cases {
        for attempt in 0..attempts {
            let started = Instant::now();
            let outcome = extract::complete_classified(
                settings,
                task.system,
                case.input,
                "bench",
                "bench",
                task.temperature,
                timeout,
            );
            let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
            if attempt == 0 {
                row.cold_ms.push(elapsed_ms);
            } else {
                row.warm_ms.push(elapsed_ms);
            }
            match outcome {
                Ok(content) => match score(&case.label, &content) {
                    Some(quality) => {
                        row.ok += 1;
                        row.quality_sum += quality;
                    }
                    None => row.count(CallClass::ParseFailure),
                },
                Err(failure) => row.count(failure.class),
            }
        }
    }
    row
}

/// Score one answer against its label. `None` is a parse failure: the answer
/// arrived but is not the shape the task asked for.
fn score(label: &Label<'_>, content: &str) -> Option<f64> {
    match label {
        Label::Facts(facts) => {
            if facts.is_empty() {
                return Some(1.0);
            }
            let haystack = content.to_ascii_lowercase();
            let present = facts
                .iter()
                .filter(|fact| fact_present(&haystack, fact))
                .count();
            Some(present as f64 / facts.len() as f64)
        }
        Label::Duplicate(want) => {
            // The product's own parser: a verdict the product would reject
            // must not score here either.
            let verdict = crate::judge::parse_verdict(content).ok()?;
            Some(if verdict.duplicate == *want { 1.0 } else { 0.0 })
        }
        Label::Order(want) => {
            let got: Vec<u32> = serde_json::from_str(content.trim()).ok()?;
            if want.is_empty() && got.is_empty() {
                return Some(1.0);
            }
            let right = want.iter().zip(got.iter()).filter(|(w, g)| w == g).count();
            Some(right as f64 / want.len().max(got.len()) as f64)
        }
    }
}

/// Is this labeled fact in the answer? At least half of the fact's content
/// words (4+ characters) must appear in the answer (both lowercased); a fact
/// with no content word of its own (a version like `0.7.0`, an id) falls back
/// to exact containment.
///
/// Verbatim containment of the whole phrase is deliberately *not* the rule.
/// Measured live on 2026-10-13 against loopback Ollama: `qwen3:8b` answered
/// the ciphertext case with "The sync worker stores ciphertext exclusively
/// and the encryption key remains securely within the device, never being
/// transmitted or stored externally" — faithful to the input, and a verbatim
/// rule scored it 0.0. The word rule reads that as both facts present, and
/// still reads a fact the answer drops entirely as absent (the unit tests
/// pin both directions, and the stub answers are partial so the committed
/// baseline keeps exercising the scorer).
fn fact_present(answer_lower: &str, fact: &str) -> bool {
    let words: Vec<String> = fact
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| word.chars().count() >= 4)
        .map(|word| word.to_ascii_lowercase())
        .collect();
    if words.is_empty() {
        return answer_lower.contains(&fact.to_ascii_lowercase());
    }
    let hits = words
        .iter()
        .filter(|word| answer_lower.contains(word.as_str()))
        .count();
    hits * 2 >= words.len()
}

fn mean(samples: &[f64]) -> Option<f64> {
    if samples.is_empty() {
        return None;
    }
    Some(samples.iter().sum::<f64>() / samples.len() as f64)
}

fn round(value: f64, places: u32) -> f64 {
    let scale = 10f64.powi(places as i32);
    (value * scale).round() / scale
}

fn human_report(report: &serde_json::Value) -> String {
    let field = |key: &str| report[key].as_str().unwrap_or("").to_string();
    let mut out = format!(
        "bench: provider={} model={} protocol={} transport={} timeout={}s attempts={}\n",
        field("provider"),
        field("model"),
        field("protocol"),
        field("transport"),
        report["timeout_secs"],
        report["attempts"],
    );
    out.push_str(&format!("bench: endpoint {}\n", field("endpoint")));
    out.push_str("task        ok/att   quality  cold_ms  warm_ms  failures\n");
    for row in report["tasks"].as_array().into_iter().flatten() {
        let failures: Vec<String> = row["failures"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(name, count)| format!("{name}:{count}"))
            .collect();
        let latency = |key: &str| match row[key].as_f64() {
            Some(ms) => format!("{ms:.1}"),
            None => "-".to_string(),
        };
        out.push_str(&format!(
            "{:<11} {:<8} {:<8} {:<8} {:<8} {}\n",
            row["task"].as_str().unwrap_or(""),
            format!(
                "{}/{}",
                row["ok"].as_u64().unwrap_or(0),
                row["attempts"].as_u64().unwrap_or(0)
            ),
            format!("{:.4}", row["quality"].as_f64().unwrap_or(0.0)),
            latency("cold_ms"),
            latency("warm_ms"),
            if failures.is_empty() {
                "-".to_string()
            } else {
                failures.join(" ")
            },
        ));
    }
    out.push_str(&format!(
        "bench: fixture digest {}; numbers stay internal (never published)",
        report["fixture_digest"].as_str().unwrap_or("")
    ));
    out
}

// --- fixture digest ---------------------------------------------------------

fn fnv1a_bytes(hash: &mut u64, bytes: &[u8]) {
    for b in bytes {
        *hash ^= *b as u64;
        *hash = hash.wrapping_mul(0x100000001b3);
    }
}

/// Feed one field with its byte length first, so no field can be shifted into
/// its neighbour and hash the same: case inputs are multi-line by design
/// (the dedup pairs carry `A:`/`B:` on their own lines).
fn fnv1a_field(hash: &mut u64, field: &str) {
    fnv1a_bytes(hash, format!("{}:", field.len()).as_bytes());
    fnv1a_bytes(hash, field.as_bytes());
    fnv1a_bytes(hash, b"\n");
}

/// FNV-1a over every fixture field: task id, system prompt, temperature, each
/// case input and each label. The committed baseline stores this digest, so a
/// fixture edit fails the stub test until the baseline is re-recorded.
fn fixture_digest(tasks: &[Task<'_>]) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for task in tasks {
        fnv1a_field(&mut hash, task.id);
        fnv1a_field(&mut hash, task.system);
        match task.temperature {
            Some(temperature) => fnv1a_field(&mut hash, &format!("temperature:{temperature}")),
            None => fnv1a_field(&mut hash, "temperature:none"),
        }
        for case in task.cases {
            fnv1a_field(&mut hash, case.input);
            match case.label {
                Label::Facts(facts) => {
                    fnv1a_field(&mut hash, "facts");
                    for fact in facts {
                        fnv1a_field(&mut hash, fact);
                    }
                }
                Label::Duplicate(duplicate) => {
                    fnv1a_field(
                        &mut hash,
                        if duplicate {
                            "duplicate:true"
                        } else {
                            "duplicate:false"
                        },
                    );
                }
                Label::Order(order) => {
                    fnv1a_field(&mut hash, "order");
                    for candidate in order {
                        fnv1a_field(&mut hash, &candidate.to_string());
                    }
                }
            }
        }
    }
    format!("{hash:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One synthetic task, so the digest's sensitivity is asserted field by
    /// field: a digest that covered only, say, the case inputs would let a
    /// label edit through.
    fn digest_of<'a>(system: &'static str, cases: &'a [Case<'a>]) -> String {
        digest_of_task("t", system, None, cases)
    }

    fn digest_of_task<'a>(
        id: &'static str,
        system: &'static str,
        temperature: Option<f64>,
        cases: &'a [Case<'a>],
    ) -> String {
        fixture_digest(&[Task {
            id,
            system,
            temperature,
            cases,
        }])
    }

    fn phrase_case<'a>(input: &'a str, facts: &'a [&'a str]) -> Case<'a> {
        Case {
            input,
            label: Label::Facts(facts),
        }
    }

    #[test]
    fn digest_changes_with_every_field_of_a_case() {
        let base = digest_of("sys", &[phrase_case("the input", &["a", "b"])]);
        assert_ne!(
            base,
            digest_of("sys", &[phrase_case("the input", &["a", "c"])]),
            "labels"
        );
        assert_ne!(
            base,
            digest_of("sys", &[phrase_case("the input", &["a"])]),
            "label count"
        );
        assert_ne!(
            base,
            digest_of("sys", &[phrase_case("other input", &["a", "b"])]),
            "case input"
        );
        assert_eq!(
            base,
            digest_of("sys", &[phrase_case("the input", &["a", "b"])]),
            "stable"
        );
    }

    #[test]
    fn digest_covers_the_prompts_and_task_ids() {
        let one = [Case {
            input: "i",
            label: Label::Duplicate(true),
        }];
        let flipped = [Case {
            input: "i",
            label: Label::Duplicate(false),
        }];
        let a = digest_of("sys", &one);
        assert_ne!(a, digest_of("other", &one), "system prompt");
        assert_ne!(a, digest_of_task("u", "sys", None, &one), "task id");
        assert_ne!(a, digest_of("sys", &flipped), "duplicate label");
        // The temperature is part of the fixture: a task that posts a different
        // body is a different measurement.
        assert_ne!(
            a,
            digest_of_task("t", "sys", Some(0.0), &one),
            "temperature"
        );
        assert_ne!(
            digest_of_task("t", "sys", Some(0.0), &one),
            digest_of_task("t", "sys", Some(0.7), &one),
            "temperature value"
        );

        let ordered = [Case {
            input: "i",
            label: Label::Order(&[2, 1, 3]),
        }];
        let reordered = [Case {
            input: "i",
            label: Label::Order(&[2, 3, 1]),
        }];
        assert_ne!(
            digest_of("sys", &ordered),
            digest_of("sys", &reordered),
            "expected order"
        );
    }

    #[test]
    fn quality_counts_failures_as_zero() {
        let mut row = Row::new(&TASKS[0], 2);
        assert_eq!(row.attempts, 4);
        row.ok = 2;
        row.quality_sum = 1.5;
        assert_eq!(row.quality(), 0.375);
        row.count(CallClass::EmptyResponse);
        assert_eq!(row.failures_total(), 1);
        assert!(row.failures[0] == 0, "Ok is not a failure slot");
        // The closed set is what `failures` serializes, so an unknown class
        // cannot appear.
        let json = row.to_json();
        assert_eq!(json["failures"]["empty-response"], 1);
        assert!(json["failures"].get("ok").is_none());
    }

    #[test]
    fn scoring_is_partial_and_parse_strict() {
        // All content words present -> the fact is there, verbatim or not.
        assert_eq!(
            score(&Label::Facts(&["uv", "pip"]), "UV and pip").unwrap(),
            1.0
        );
        // A fact with no 4+ char word of its own is matched verbatim; two
        // facts, one of them absent -> half.
        assert_eq!(
            score(&Label::Facts(&["uv", "pip"]), "uv only").unwrap(),
            0.5
        );
        assert_eq!(score(&Label::Facts(&["uv"]), "").unwrap(), 0.0);
        assert_eq!(
            score(&Label::Duplicate(true), r#"{"duplicate": true}"#).unwrap(),
            1.0
        );
        assert_eq!(
            score(&Label::Duplicate(false), r#"{"duplicate": true}"#).unwrap(),
            0.0
        );
        assert!(score(&Label::Duplicate(true), "sure, they look alike").is_none());
        assert_eq!(score(&Label::Order(&[2, 1, 3]), "[2,1,3]").unwrap(), 1.0);
        assert_eq!(
            score(&Label::Order(&[2, 1, 3]), "[2,3,1]").unwrap(),
            1.0 / 3.0
        );
        assert_eq!(
            score(&Label::Order(&[2, 1, 3]), "[1,2,3]").unwrap(),
            1.0 / 3.0
        );
        assert_eq!(score(&Label::Order(&[2, 1, 3]), "[3,2,1]").unwrap(), 0.0);
        assert!(
            score(&Label::Order(&[2, 1, 3]), "2,1,3").is_none(),
            "a bare list is not the JSON array the prompt asked for"
        );
    }

    /// Both directions of the fact rule, with the live answer that motivated
    /// it: a faithful paraphrase must count (a verbatim rule read it as 0.0),
    /// and a fact the answer drops must not.
    #[test]
    fn fact_rule_reads_paraphrase_but_not_a_dropped_fact() {
        // Live `qwen3:8b` answer, 2026-10-13, loopback Ollama.
        let paraphrase = "The sync worker stores ciphertext exclusively and the \
                          encryption key remains securely within the device, never \
                          being transmitted or stored externally.";
        assert_eq!(
            score(
                &Label::Facts(&["stores ciphertext only", "key never leaves the device"]),
                paraphrase
            )
            .unwrap(),
            1.0,
            "a faithful paraphrase is a correct extraction"
        );
        // The same answer for the tooling case drops both facts.
        assert_eq!(
            score(
                &Label::Facts(&["prefer uv over pip", "cargo deny runs inside the gate"]),
                paraphrase
            )
            .unwrap(),
            0.0
        );
        // "device" and "key" alone must not satisfy the key fact: `leaves`
        // and `never` are its content words, and neither appears.
        let unrelated = "The device stores a key in memory.";
        assert_eq!(
            score(&Label::Facts(&["key never leaves the device"]), unrelated).unwrap(),
            0.0
        );
        // A version has no content word of its own: exact containment then.
        assert_eq!(
            score(&Label::Facts(&["0.7.0"]), "released 0.7.0 today").unwrap(),
            1.0
        );
        assert_eq!(
            score(&Label::Facts(&["0.7.0"]), "released 0.7.1 today").unwrap(),
            0.0
        );
    }

    /// The length prefix is what keeps the framing injective: two fixtures
    /// whose concatenated bytes agree must still hash differently.
    #[test]
    fn digest_framing_admits_no_field_shift() {
        let left = digest_of("a\nb", &[phrase_case("c", &["d"])]);
        let right = digest_of("a", &[phrase_case("b\nc", &["d"])]);
        assert_ne!(
            left, right,
            "a field must not be shiftable into its neighbour"
        );
    }

    /// The fixture is the contract the baseline gates: pinned here so an edit
    /// that silently reorders the tasks or drops a case is visible.
    #[test]
    fn fixture_shape_is_the_routed_task_set() {
        let ids: Vec<&str> = TASKS.iter().map(|t| t.id).collect();
        assert_eq!(ids, TASK_IDS);
        for task in TASKS {
            assert!(!task.cases.is_empty(), "{} has no cases", task.id);
            for case in task.cases {
                assert!(
                    !case.input.trim().is_empty(),
                    "{}: every case needs an input the model can read",
                    task.id
                );
            }
        }
    }

    /// Each task posts what the product posts. The verdict call is the one with
    /// a temperature (`judge_pair` sends `JUDGE_TEMPERATURE`) and the fixture
    /// reads that same const, so this test can only fail if a task stops using
    /// the product's value; the value itself is pinned on the wire by
    /// `bench_llm.rs::dedup_posts_the_products_temperature`.
    #[test]
    fn fixture_temperatures_match_the_product_calls() {
        let temperatures: Vec<(&str, Option<f64>)> =
            TASKS.iter().map(|t| (t.id, t.temperature)).collect();
        assert_eq!(
            temperatures,
            vec![
                ("extraction", None),
                ("dedup", Some(crate::judge::JUDGE_TEMPERATURE)),
                ("reflection", None),
                ("rerank", Some(RERANK_TEMPERATURE)),
            ]
        );
    }
}
