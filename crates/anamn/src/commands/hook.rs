//! `anamn hook ...` (W4, #206): the pre-turn injector and its wrapper.
//!
//! Handled before the store is opened: a missing key, an unreadable store
//! or a dead endpoint must inject nothing and exit 0, never break the
//! caller's turn.

use anamn_core::store::{Store, now_secs};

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
            if !prompt.is_empty() && *budget > 0 {
                // Any failure — no key, unreadable store, abstention —
                // injects nothing. Success prints the bare bodies the
                // caller can paste into the prompt.
                if let Ok(path) = Store::default_path()
                    && let Ok((mut store, _)) = Store::open_with_resolved_key(&path)
                {
                    let prefer = caller_harness(None);
                    if let Ok(pack) =
                        recommend::context_with(&store, &prompt, *budget, None, prefer.as_deref())
                    {
                        for item in &pack.items {
                            println!("{}", item.memory.body);
                        }
                        // #310: a hook serve is reuse evidence, the same
                        // serve log `context --record` writes, so the
                        // lifecycle rules see automatic recall as use. The
                        // log upserts one row per body, so a memory served
                        // every turn refreshes its time and never piles up.
                        // A failed write is swallowed: the pack is out.
                        // Another writer's lock (a long `maintain --apply`,
                        // a sync) costs the turn at most SERVE_LOG_WAIT, not
                        // the store's 5 s busy wait.
                        let served: Vec<(String, String)> = pack
                            .items
                            .iter()
                            .map(|i| (i.memory.id.clone(), i.stored_body.clone()))
                            .collect();
                        if !served.is_empty() && store.set_busy_timeout(SERVE_LOG_WAIT).is_ok() {
                            let _ = store.record_served(&served, now_secs());
                        }
                    }
                }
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
