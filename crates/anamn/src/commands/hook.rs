//! `anamn hook ...` (W4, #206): the pre-turn injector and its wrapper.
//!
//! Handled before the store is opened: a missing key, an unreadable store
//! or a dead endpoint must inject nothing and exit 0, never break the
//! caller's turn.

use anamn_core::maintain;
use anamn_core::salience::{self, Salience};
use anamn_core::scrub::ScrubMode;
use anamn_core::store::{NewMemory, Store, WriteResult, now_secs};

use crate::{Failure, HookAction, caller_harness, emit, recommend};

/// The longest `hook recall` waits on another writer to record its serve
/// (#310): a skipped record only delays reuse evidence to the next turn.
const SERVE_LOG_WAIT: std::time::Duration = std::time::Duration::from_millis(150);

/// Run a hook action. Injection failures are swallowed by design; the only
/// errors are JSON-emission ones the caller reports.
pub fn run(action: &HookAction, json: bool) -> Result<(), Failure> {
    match action {
        HookAction::Recall { budget, question } => {
            let prompt = if question.is_empty() {
                // Never block an interactive turn: only read stdin when it
                // is piped (W4 review).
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
            if !prompt.is_empty() {
                // Any failure — no key, unreadable store, abstention —
                // injects nothing. Success prints the bare bodies the
                // caller can paste into the prompt.
                if let Ok(path) = Store::default_path()
                    && let Ok((mut store, _)) = Store::open_with_resolved_key(&path)
                {
                    // The pack reads under the store's own busy wait, so a
                    // writer's lock delays recall rather than emptying it.
                    let mut served: Vec<(String, String)> = Vec::new();
                    if *budget > 0 {
                        let prefer = caller_harness(None);
                        if let Ok(pack) = recommend::context_with(
                            &store,
                            &prompt,
                            *budget,
                            None,
                            prefer.as_deref(),
                        ) {
                            for item in &pack.items {
                                println!("{}", item.memory.body);
                            }
                            served = pack
                                .items
                                .iter()
                                .map(|i| (i.memory.id.clone(), i.stored_body.clone()))
                                .collect();
                        }
                    }
                    // The writes come after the pack is out, each best-effort
                    // under SERVE_LOG_WAIT: another writer's lock (a long
                    // `maintain --apply`, a sync) costs the turn at most that,
                    // not the store's 5 s busy wait.
                    // The stash only serves capture, so it is kept only
                    // when capture is on (#320).
                    let session = env_session().filter(|_| crate::config::hook_enabled("capture"));
                    if (session.is_some() || !served.is_empty())
                        && store.set_busy_timeout(SERVE_LOG_WAIT).is_ok()
                    {
                        // A2: keep the prompt for the session's turn-end
                        // `hook capture`, whose payload may lack it (Claude's
                        // `Stop`). Scrubbed before it touches disk.
                        if let Some(session) = session {
                            let clean = anamn_core::scrub::scrub(&prompt, ScrubMode::Redact).text;
                            let _ = store.stash_prompt(&session, &clean, now_secs());
                        }
                        // #310: a hook serve is reuse evidence, the same
                        // serve log `context --record` writes, so the
                        // lifecycle rules see automatic recall as use. The
                        // log upserts one row per body, so a memory served
                        // every turn refreshes its time and never piles up.
                        if !served.is_empty() {
                            let _ = store.record_served(&served, now_secs());
                        }
                    }
                }
            }
        }
        HookAction::Capture { all } => {
            // Swallowed like recall: a missing key, an unreadable store or
            // a malformed payload stores nothing, prints nothing (unless
            // --json asked for the report) and exits 0.
            let mut raw = String::new();
            use std::io::{IsTerminal as _, Read as _};
            if std::io::stdin().is_terminal()
                || std::io::stdin()
                    .take(PAYLOAD_MAX_BYTES)
                    .read_to_string(&mut raw)
                    .is_err()
            {
                return Ok(());
            }
            let Ok(payload) = serde_json::from_str::<serde_json::Value>(&raw) else {
                return Ok(());
            };
            if let Some(report) = capture(&payload, *all)
                && json
            {
                emit(json, &report, |_| String::new());
            }
        }
        HookAction::Settle { every } => {
            // Swallowed like capture: settle runs after the session, and a
            // failure leaves the next one to try.
            if let Some(report) = settle(*every)
                && json
            {
                emit(json, &report, |_| String::new());
            }
        }
        HookAction::Install { hermes } => {
            let snippet = snippet(*hermes);
            let report = serde_json::json!({
                "harness": if *hermes { "hermes" } else { "generic" },
                "snippet": snippet,
            });
            emit(json, &report, |r| {
                r["snippet"].as_str().unwrap_or("").to_string()
            });
        }
    }
    Ok(())
}

/// The longest reply excerpt a correction (or an `--all` turn) keeps: enough
/// to say what the assistant got right after being corrected, not the whole
/// answer.
const REPLY_EXCERPT_CHARS: usize = 600;

/// The longest user turn a capture keeps: a pasted log is not a memory.
const CAPTURE_MAX_CHARS: usize = 4000;

/// The most payload a capture reads: a turn-end event is a few KB, and a
/// pipe that never closes must not grow without bound.
const PAYLOAD_MAX_BYTES: u64 = 1 << 20;

/// A session id as one provenance token: whitespace becomes `_`, so a
/// session can never smuggle a `harness:` token in, capped at 128 chars.
fn clean_session(raw: &str) -> Option<String> {
    let s: String = raw
        .trim()
        .chars()
        .map(|c| if c.is_whitespace() { '_' } else { c })
        .take(128)
        .collect();
    (!s.is_empty()).then_some(s)
}

/// The session `ANAMN_SESSION` names, if any.
fn env_session() -> Option<String> {
    std::env::var("ANAMN_SESSION")
        .ok()
        .and_then(|s| clean_session(&s))
}

/// The first non-empty string among `keys` of `payload`.
fn field(payload: &serde_json::Value, keys: &[&str]) -> Option<String> {
    keys.iter()
        .filter_map(|k| payload.get(*k)?.as_str())
        .map(str::trim)
        .find(|s| !s.is_empty())
        .map(str::to_string)
}

/// Encode one turn (A2). `None` when the store cannot be opened or written:
/// the caller stays silent. Otherwise the report `--json` prints.
fn capture(payload: &serde_json::Value, all: bool) -> Option<serde_json::Value> {
    use serde_json::json;
    let skipped = |reason: &str| Some(json!({"stored": false, "reason": reason}));

    // Opt-in until the owner settles promotion (#308) and extraction (#309):
    // `[hooks] capture = true` in config.toml (#320).
    if !crate::config::hook_enabled("capture") {
        return skipped("capture off");
    }

    // Only the primary agent's turns: a Claude subagent's `SubagentStop`
    // carries `agent_id`, and harnesses that run cron or flush turns name
    // them in `agent_context` (never retain those, #62).
    if payload.get("agent_id").is_some_and(|v| !v.is_null()) {
        return skipped("subagent");
    }
    if let Some(ctx) = field(payload, &["agent_context"]) {
        let ctx = ctx.to_ascii_lowercase();
        if ctx != "primary" {
            return skipped(&format!("agent_context={ctx}"));
        }
    }

    let payload_session =
        field(payload, &["session", "session_id"]).and_then(|s| clean_session(&s));
    let env = env_session();
    let session = payload_session.clone().or_else(|| env.clone());
    let path = Store::default_path().ok()?;
    let (mut store, _) = Store::open_with_resolved_key(&path).ok()?;
    store.set_busy_timeout(SERVE_LOG_WAIT).ok()?;

    // The payload's own prompt wins; otherwise the one `hook recall`
    // stashed for this session. Taken either way, so a turn is captured
    // once and a stale prompt never pairs with a later reply.
    // The payload's session first, then `ANAMN_SESSION` (the key `hook
    // recall` stashed under), so a wrapper that sets the env to something
    // other than the harness's own id still pairs.
    let mut stashed = None;
    for key in [payload_session.as_deref(), env.as_deref()]
        .into_iter()
        .flatten()
    {
        if stashed.is_none() {
            stashed = store.take_prompt(key, now_secs()).ok()?;
        }
    }
    let Some(user) = field(payload, &["user", "prompt", "user_message"]).or(stashed) else {
        return skipped("no user turn");
    };
    let salience = salience::assess(&user);
    if salience.is_none() && !all {
        return skipped("not salient");
    }
    if user.chars().count() > CAPTURE_MAX_CHARS {
        return skipped("oversize");
    }

    // An explicit instruction is the user's own words; a correction keeps
    // the start of the reply, which is where the corrected fact lands.
    // Each part is scrubbed whole before the reply is cut, so a cut can
    // never leave a secret's prefix the scrubber no longer recognises.
    let mut body = anamn_core::scrub::scrub(&user, ScrubMode::Redact).text;
    if salience != Some(Salience::Explicit)
        && let Some(reply) = field(
            payload,
            &["assistant", "last_assistant_message", "assistant_response"],
        )
    {
        let reply = anamn_core::scrub::scrub(&reply, ScrubMode::Redact).text;
        let excerpt: String = reply.chars().take(REPLY_EXCERPT_CHARS).collect();
        body = format!("{body}\n\n{excerpt}");
    }

    // Reinforce rather than duplicate: saying it again is retrieval
    // practice, recorded in the serve log the lifecycle rules read (#310).
    if let Some((id, similarity)) =
        maintain::near_duplicate_of(&store, &body, maintain::DUP_JACCARD_THRESHOLD).ok()?
    {
        let stored_body = store.get(&id).ok()?.body;
        store
            .record_served(&[(id.clone(), stored_body)], now_secs())
            .ok()?;
        return Some(json!({
            "stored": false,
            "reinforced": id,
            "similarity": similarity,
        }));
    }

    let mut tags = vec!["capture".to_string()];
    if let Some(s) = salience {
        tags.push(format!("salience:{}", s.name()));
    }
    // `import:` keeps the row quarantined until a human promotes it (#308);
    // the harness and session tokens say where it came from.
    let provenance = match crate::compose_provenance(None, session.as_deref()) {
        Some(p) => format!("import:capture {p}"),
        None => "import:capture".to_string(),
    };
    match store
        .remember(NewMemory {
            id: None,
            body,
            facets: vec!["experience".to_string()],
            tags,
            provenance: Some(provenance),
            valid_from: None,
            valid_to: None,
        })
        .ok()?
    {
        WriteResult::Created(mem) => Some(json!({
            "stored": true,
            "id": mem.id,
            "salience": salience.map(Salience::name),
        })),
        _ => skipped("not created"),
    }
}

/// The `hook_runs` job `hook settle` claims.
const SETTLE_JOB: &str = "settle";

/// Consolidate after a session (A4). `None` when the store cannot be opened
/// or the window claimed: the caller stays silent. Otherwise the report
/// `--json` prints, also kept in `hook_runs` for `doctor`.
fn settle(every_minutes: u64) -> Option<serde_json::Value> {
    use serde_json::json;
    let path = Store::default_path().ok()?;
    let (mut store, _) = Store::open_with_resolved_key(&path).ok()?;
    let now = now_secs();
    let every = i64::try_from(every_minutes)
        .unwrap_or(i64::MAX)
        .saturating_mul(60);
    if let Some(last_at) = store.claim_hook_run(SETTLE_JOB, now, every).ok()? {
        return Some(json!({"settled": false, "reason": "rate-limited", "last_at": last_at}));
    }

    // Proposals only: settle never applies one. Quarantined captures stay
    // quarantined until a human promotes them (#308); `maintain --apply`
    // and `review` remain the owner's.
    let proposals = maintain::maintain_proposals(&store, now, maintain::DEFAULT_STALE_SECS)
        .map(|props| {
            let mut counts = serde_json::Map::new();
            for p in &props {
                let kind = serde_json::to_value(p.kind)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_string))
                    .unwrap_or_default();
                let n = counts
                    .get(&kind)
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0);
                counts.insert(kind, json!(n + 1));
            }
            serde_json::Value::Object(counts)
        })
        .unwrap_or_else(|e| json!({"error": e.to_string()}));

    // A failed round still holds the window: an offline device is not
    // retried on every session close, and the next window tries again.
    let mut warnings = Vec::new();
    let sync = match crate::commands::sync::sync_once(&mut store, &mut |w| warnings.push(w)) {
        Ok(round) => json!({"ran": true, "report": round.to_json(), "warnings": warnings}),
        Err(f) if f.code == "sync-not-on" || f.code == "sync-off" => {
            json!({"ran": false, "reason": f.code})
        }
        Err(f) => json!({"ran": false, "error": f.message}),
    };

    let report = json!({
        "settled": true,
        "at": now,
        "proposals": proposals,
        "sync": sync,
    });
    let _ = store.finish_hook_run(SETTLE_JOB, &report.to_string());
    Some(report)
}

/// The wrapper a harness calls. `hook recall` is silent and safe by
/// construction, so the wrapper only has to forward the prompt.
fn snippet(hermes: bool) -> String {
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
