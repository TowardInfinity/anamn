//! `anamn doctor` (P5a slice 14): the local store health report. Body moved
//! verbatim from `main.rs` (#103).

use std::path::{Path, PathBuf};

use anamn_core::keystore::KeySource;
use anamn_core::store::Store;

use anamn_core::store::now_secs;

use crate::{Failure, LlmProbe, doctor_report, emit};

/// Report store health, optionally with vault-side note checks.
#[allow(clippy::too_many_arguments)]
pub fn run(
    store: &Store,
    path: &Path,
    key_source: KeySource,
    vault: Option<PathBuf>,
    rebuild_fts: bool,
    rebuild_sketches: bool,
    probe: bool,
    json: bool,
) -> Result<(), Failure> {
    let report = doctor_report(
        path,
        store,
        key_source.name(),
        vault,
        rebuild_fts,
        rebuild_sketches,
        if probe {
            LlmProbe::All
        } else {
            LlmProbe::Local
        },
    )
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
        // Packet 4 (#280): the lifecycle census, and how many memories the
        // next `maintain` pass would move (the dry run lists them). The line
        // is byte-identical to `profile`'s, so a reader can compare them.
        out.push_str(&format!(
            "\nlifecycle: working {}, episodic {}, long-term {} ({} would move on the next maintain pass)",
            r.lifecycle.working, r.lifecycle.episodic, r.lifecycle.long_term, r.lifecycle.would_move
        ));
        if let Some(at) = r.lifecycle.backfilled_at {
            // The `--as-of` boundary, visible without reading docs: this
            // store's tiers were derived at migration, so an instant before
            // it is answered by that derivation, not by a replay.
            out.push_str(&format!(
                "\nlifecycle backfilled: {at} (tiers derived at migration; --as-of before that instant answers the derived tier, not a replayed one)"
            ));
        }
        if let Some(n) = r.sketches_rebuilt {
            out.push_str(&format!("\nsketches_rebuilt: {n}"));
        }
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
        if let Some(w) = r.key_warning.as_deref() {
            out.push_str(&format!("\nkey_warning: {w}"));
        }
        out.push_str(&format!("\nwiring: {}", wiring_line(&r.wiring)));
        out.push_str(&format!("\nhooks: {}", hooks_line(&r.hooks)));
        out.push_str(&format!("\nllm: {}", llm_line(&r.llm)));
        out.push_str(&matrix_table(&r.harnesses, now_secs()));
        out
    });
    Ok(())
}

/// One human line for the wiring report (#256): `pi wired`, `omp not-wired`,
/// `hermes foreign (…/config.yaml)`. Anything a user has to look at is named.
fn wiring_line(wiring: &serde_json::Value) -> String {
    let Some(harnesses) = wiring["harnesses"].as_array() else {
        return "unknown".to_string();
    };
    let mut parts = Vec::new();
    for h in harnesses {
        let name = h["name"].as_str().unwrap_or("?");
        let state = h["config_state"].as_str().unwrap_or("unknown");
        let mut part = format!("{name} {state}");
        // A target with no config (the settle timers, #330) names the first
        // of its files that is not as anamn wrote it.
        let path = h["config"].as_str().or_else(|| {
            h["files"]
                .as_array()?
                .iter()
                .find(|f| f["state"] != "ours" && state != "wired")?["path"]
                .as_str()
        });
        // The MCP server is opt-in (#306), so say when it is there.
        if state == "wired" && h["surfaces"]["mcp"].as_bool() == Some(true) {
            part.push_str(" with mcp");
        }
        if let Some(path) = path
            && state != "not-wired"
            && state != "absent"
        {
            part.push_str(&format!(" ({path})"));
        }
        let companion_is_skill = h["companion"]
            .as_str()
            .is_some_and(|p| p.ends_with("/anamn-memory/SKILL.md"));
        if state == "wired"
            && !companion_is_skill
            && let Some(c) = h["companion_state"].as_str()
            && c != "ours"
            && !c.is_empty()
        {
            part.push_str(&format!(", companion {c}"));
        }
        if state == "wired"
            && let Some(s) = h["surfaces"]["skill"].as_str()
            && s != "ours"
        {
            part.push_str(&format!(", skill {s}"));
        }
        // An install from before the allow rule (#425) works without it.
        if let Some(hint) = h["hint"].as_str() {
            part.push_str(&format!(", {hint}"));
        }
        // A host that skips hooks it holds no consent for (#374).
        if state == "wired"
            && let Some(c) = h["consent"].as_str()
            && c != "consented"
        {
            part.push_str(&format!(
                ", hooks {c}: run --install {} to record consent",
                h["name"].as_str().unwrap_or("?")
            ));
        }
        // The owner's own hooks that run anamn (J6, #345): named, and the
        // duplicate flagged when the plugin carries the same hook.
        let foreign = h["foreign_hooks"].as_array().map_or(0, Vec::len);
        if foreign > 0 {
            if h["foreign_hooks_overlap"].as_bool() == Some(true) {
                part.push_str(&format!(
                    ", DUPLICATE: {foreign} anamn hook(s) in settings.json also run from the \
                     plugin; run --install claude to drop the plugin's"
                ));
            } else {
                part.push_str(&format!(
                    ", {foreign} anamn hook(s) in settings.json (yours)"
                ));
            }
        }
        parts.push(part);
    }
    if !wiring["record_readable"].as_bool().unwrap_or(true) {
        parts.push("record unreadable".to_string());
    }
    parts.join(", ")
}

/// `llm: ollama gemma3:4b at http://… (tailnet)`, `llm: refused …`, or
/// `llm: not configured` (#340).
fn llm_line(llm: &serde_json::Value) -> String {
    if let Some(e) = llm["error"].as_str() {
        return format!("unusable ({e})");
    }
    if !llm["configured"].as_bool().unwrap_or(false) {
        return "not configured (LLM steps are skipped)".to_string();
    }
    let transport = llm["transport"].as_str().unwrap_or("?");
    let mut out = format!(
        "{} {} at {} ({transport})",
        llm["provider"].as_str().unwrap_or("?"),
        llm["model"].as_str().unwrap_or("?"),
        llm["base_url"].as_str().unwrap_or("?"),
    );
    if transport == "refused" {
        out.push_str(
            ": the guard refuses this base; list a tailnet host in [extract] allow_hosts or use https:// or loopback",
        );
    } else if llm["probe"] == "skipped-remote" {
        out.push_str(", not probed (remote; run doctor --probe)");
    } else if let Some(reachable) = llm["reachable"].as_bool() {
        let probe = llm["probe"].as_str().unwrap_or("");
        out.push_str(&if reachable {
            format!(", reachable ({probe})")
        } else {
            format!(", UNREACHABLE ({probe})")
        });
    }
    out
}

/// The jobs a harness can have wired, in the order `doctor` shows them.
const JOBS: [&str; 5] = ["recall", "capture", "settle", "cue", "compact"];

/// Per recorded or wired harness, which jobs its recipe wires and when each
/// last fired (J10, #348). `wiring` is `wiring::report()` (the jobs come
/// from the recipe's own bytes) and `hooks` is the `hooks` section (the
/// `hook_fired` rows and the `[hooks]` switches). A job that is not wired is
/// never reported as fired by this harness's name alone: `wired` says what
/// install put there, `last_at` says what actually ran.
pub fn harness_matrix(wiring: &serde_json::Value, hooks: &serde_json::Value) -> serde_json::Value {
    let fired = hooks["fired"].as_array().cloned().unwrap_or_default();
    let rows: Vec<serde_json::Value> = wiring["harnesses"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|h| h["recorded"].as_bool() == Some(true) || h["wired"].as_bool() == Some(true))
        .map(|h| {
            let name = h["name"].as_str().unwrap_or("?");
            let wired = h["wired"].as_bool() == Some(true);
            let mut jobs = serde_json::Map::new();
            for job in JOBS {
                let recipe = h["jobs"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|j| j["job"] == job);
                let last = fired
                    .iter()
                    .find(|f| f["job"] == job && f["harness"] == name);
                // The `[hooks]` switches turn capture and cue off in the
                // hook itself; the recipe still carries them.
                let enabled = hooks["switches"][job].as_bool().unwrap_or(true);
                jobs.insert(
                    job.to_string(),
                    serde_json::json!({
                        "wired": wired && recipe.is_some(),
                        "enabled": enabled,
                        "tracked": recipe.is_none_or(|j| j["tracked"] == true),
                        "last_at": last.map(|f| f["last_at"].clone()),
                        "count": last.map_or(0, |f| f["count"].as_i64().unwrap_or(0)),
                    }),
                );
            }
            serde_json::json!({
                "name": name,
                "wired": wired,
                "state": h["config_state"],
                "jobs": jobs,
            })
        })
        .collect();
    serde_json::Value::Array(rows)
}

/// How long ago, in one short token: `9s`, `4m`, `3h`, `2d`.
pub(crate) fn ago(now: i64, at: i64) -> String {
    let d = (now - at).max(0);
    match d {
        0..=59 => format!("{d}s"),
        60..=3599 => format!("{}m", d / 60),
        3600..=86399 => format!("{}h", d / 3600),
        _ => format!("{}d", d / 86400),
    }
}

/// The compact table: one row per harness, one column per job. A cell is
/// `-` (not wired), `off` (wired, switched off in `[hooks]`), `never` (wired,
/// no run noted), `wired` (wired; this job leaves no run to note) or
/// `<age> ago xN`. Empty when no harness is recorded.
fn matrix_table(harnesses: &serde_json::Value, now: i64) -> String {
    let rows = match harnesses.as_array() {
        Some(r) if !r.is_empty() => r,
        _ => return String::new(),
    };
    let mut table: Vec<Vec<String>> = vec![
        std::iter::once("harness".to_string())
            .chain(JOBS.iter().map(|j| j.to_string()))
            .collect(),
    ];
    for h in rows {
        let mut cells = vec![format!(
            "{}{}",
            h["name"].as_str().unwrap_or("?"),
            if h["wired"].as_bool() == Some(true) {
                String::new()
            } else {
                format!(" ({})", h["state"].as_str().unwrap_or("?"))
            }
        )];
        for job in JOBS {
            let j = &h["jobs"][job];
            cells.push(if j["wired"].as_bool() != Some(true) {
                "-".to_string()
            } else if j["enabled"].as_bool() == Some(false) {
                "off".to_string()
            } else if let Some(at) = j["last_at"].as_i64() {
                format!("{} ago x{}", ago(now, at), j["count"])
            } else if j["tracked"].as_bool() == Some(false) {
                "wired".to_string()
            } else {
                "never".to_string()
            });
        }
        table.push(cells);
    }
    let widths: Vec<usize> = (0..=JOBS.len())
        .map(|c| table.iter().map(|r| r[c].len()).max().unwrap_or(0))
        .collect();
    let mut out = String::from("\nharnesses (job wired / last fired):");
    for row in &table {
        let line: Vec<String> = row
            .iter()
            .zip(&widths)
            .map(|(cell, w)| format!("{cell:<w$}"))
            .collect();
        out.push_str(&format!("\n  {}", line.join("  ").trim_end()));
    }
    out
}

/// One human line for the hooks report (A12): `capture on, cue off; recall
/// pi @1790000000 x12, capture claude @1790000100 x3; settle @1790000200
/// (sync ran)`. A config that fails to load is named first.
fn hooks_line(hooks: &serde_json::Value) -> String {
    let on = |k: &str| {
        if hooks["switches"][k].as_bool().unwrap_or(false) {
            "on"
        } else {
            "off"
        }
    };
    let mut out = String::new();
    if let Some(e) = hooks["config_error"].as_str() {
        out.push_str(&format!("config.toml does not load ({e}), so "));
    }
    out.push_str(&format!("capture {}, cue {}", on("capture"), on("cue")));
    let fired: Vec<String> = hooks["fired"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|f| {
            format!(
                "{} {} @{} x{}",
                f["job"].as_str().unwrap_or("?"),
                f["harness"].as_str().unwrap_or("?"),
                f["last_at"],
                f["count"]
            )
        })
        .collect();
    if fired.is_empty() {
        out.push_str("; never fired");
    } else {
        out.push_str(&format!("; {}", fired.join(", ")));
    }
    if let Some(at) = hooks["settle"]["last_at"].as_i64() {
        let sync = &hooks["settle"]["report"]["sync"];
        let state = if sync["ran"].as_bool() == Some(true) {
            "sync ran".to_string()
        } else if let Some(r) = sync["reason"].as_str() {
            format!("sync {r}")
        } else if sync["error"].is_string() {
            "sync failed".to_string()
        } else {
            "no report".to_string()
        };
        out.push_str(&format!("; settle @{at} ({state})"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_wired_harness_without_companions_names_none() {
        let w = json!({"harnesses": [
            {"name": "claude", "config_state": "wired", "config": "/c", "companion_state": ""},
            {"name": "pi", "config_state": "wired", "config": "/p", "companion_state": "foreign"},
        ]});
        assert_eq!(
            wiring_line(&w),
            "claude wired (/c), pi wired (/p), companion foreign"
        );
    }

    #[test]
    fn a_wired_harness_names_its_server_and_a_skill_that_is_not_ours() {
        let skill = "/h/.claude/skills/anamn-memory/SKILL.md";
        let w = json!({"harnesses": [
            {"name": "pi", "config_state": "wired", "config": "/p", "companion_state": "ours",
             "surfaces": {"skill": "ours", "mcp": true}},
            // A config still wired is judged on its own; the skill beside it
            // is named.
            {"name": "hermes", "config_state": "wired", "config": "/y",
             "companion": "/h/.hermes/agent-hooks/anamn-recall.py", "companion_state": "ours",
             "surfaces": {"skill": "changed", "mcp": false}},
            // With no config, the skill is the file the state comes from.
            {"name": "claude", "config_state": "changed", "config": null,
             "companion": skill, "companion_state": "changed",
             "files": [{"path": skill, "state": "changed"}],
             "surfaces": {"skill": "changed", "mcp": false}},
        ]});
        assert_eq!(
            wiring_line(&w),
            "pi wired with mcp (/p), hermes wired (/y), skill changed, \
             claude changed (/h/.claude/skills/anamn-memory/SKILL.md)"
        );
    }

    #[test]
    fn a_timer_names_its_file_only_when_there_is_something_to_look_at() {
        let w = json!({"harnesses": [
            {"name": "launchd", "config_state": "wired", "config": null,
             "files": [{"path": "/l", "state": "ours"}]},
            {"name": "systemd", "config_state": "changed", "config": null,
             "files": [{"path": "/s", "state": "ours"}, {"path": "/t", "state": "absent"}]},
            {"name": "other", "config_state": "absent", "config": null,
             "files": [{"path": "/o", "state": "absent"}]},
        ]});
        assert_eq!(
            wiring_line(&w),
            "launchd wired, systemd changed (/t), other absent"
        );
    }

    #[test]
    fn the_hooks_line_names_each_fired_job_and_the_settle_outcome() {
        let h = json!({
            "switches": {"capture": true, "cue": false},
            "fired": [
                {"job": "recall", "harness": "pi", "last_at": 10, "count": 12},
                {"job": "settle", "harness": "hermes", "last_at": 20, "count": 1},
            ],
            "settle": {"last_at": 20, "report": {"sync": {"ran": true}}},
        });
        assert_eq!(
            hooks_line(&h),
            "capture on, cue off; recall pi @10 x12, settle hermes @20 x1; settle @20 (sync ran)"
        );
        let failed = json!({"switches": {}, "fired": [],
            "settle": {"last_at": 5, "report": {"sync": {"error": "offline"}}}});
        assert_eq!(
            hooks_line(&failed),
            "capture off, cue off; never fired; settle @5 (sync failed)"
        );
        let bare = json!({"switches": {}, "fired": [], "settle": {"last_at": 5, "report": null}});
        assert!(hooks_line(&bare).ends_with("(no report)"));
        let bad =
            json!({"config_error": "unknown key", "switches": {}, "fired": [], "settle": null});
        assert_eq!(
            hooks_line(&bad),
            "config.toml does not load (unknown key), so capture off, cue off; never fired"
        );
    }
}
