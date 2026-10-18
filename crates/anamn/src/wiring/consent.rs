//! Hermes hook consent (#374). Hermes runs a configured shell hook only once
//! its `(event, command)` pair is in `$HERMES_HOME/shell-hooks-allowlist.json`
//! (or a blanket opt-in is set, or someone answers a TTY prompt). A gateway
//! never prompts, so the hooks `setup --install hermes` wired were skipped
//! there on every session. The owner's install is the consent: it records
//! one approval per anamn hook, in the shape Hermes' own
//! `agent/shell_hooks.py` writes (`_record_approval`), and uninstall removes
//! exactly those pairs — never another approval, never `hooks_auto_accept`.
//!
//! **Evidence:** Hermes Agent's `agent/shell_hooks.py` and `utils.py`
//! (`atomic_json_write`: `indent=2`, `sort_keys=True`, raw UTF-8), read at
//! `~/.hermes/hermes-agent` (26f1b275305, 2026-10-17). serde_json's pretty
//! form with its sorted map writes the same bytes, so a file Hermes wrote
//! round-trips unchanged.

use std::path::{Path, PathBuf};

use super::{Error, Harness, Value, Wiring, path_in};

/// Hermes' allowlist, under its home.
const ALLOWLIST: &str = "shell-hooks-allowlist.json";

/// The `(event, command)` pairs a harness's hook entries need consent for:
/// Hermes' `hooks.<event>` entries, each naming one of our scripts. Empty
/// for every other harness.
pub(super) fn pairs(h: &Harness) -> Result<Vec<(String, String)>, Error> {
    if h.name != "hermes" {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for e in h.entries() {
        if let (
            Wiring::Nested {
                key: "hooks",
                nested,
                ..
            },
            Value::AbsPath(file),
        ) = (&e.wiring, &e.value)
        {
            out.push((nested.to_string(), path_in(h, file)?.display().to_string()));
        }
    }
    Ok(out)
}

fn allowlist(h: &Harness) -> Result<PathBuf, Error> {
    path_in(h, ALLOWLIST)
}

/// The allowlist as Hermes reads it: `Ok(None)` when absent, `Err` with a
/// reason when it is not a JSON object holding an `approvals` list (Hermes
/// then trusts none of it, and neither do we: it is left alone).
fn read(path: &Path) -> Result<Option<serde_json::Map<String, serde_json::Value>>, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{} is unreadable ({e})", path.display())),
    };
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    match serde_json::from_str::<serde_json::Value>(text) {
        Ok(serde_json::Value::Object(map))
            if map.get("approvals").is_some_and(|a| a.is_array()) =>
        {
            Ok(Some(map))
        }
        _ => Err(format!(
            "{} is not an allowlist Hermes can read",
            path.display()
        )),
    }
}

fn approvals(map: &mut serde_json::Map<String, serde_json::Value>) -> &mut Vec<serde_json::Value> {
    map.entry("approvals")
        .or_insert_with(|| serde_json::Value::Array(Vec::new()))
        .as_array_mut()
        .expect("read() checked the approvals list")
}

fn matches(entry: &serde_json::Value, event: &str, command: &str) -> bool {
    entry["event"] == event && entry["command"] == command
}

/// Hold Hermes' own lock while we read, change and write, when Hermes has
/// made one: a lock file we would create ourselves is left uncreated, so an
/// uninstall leaves the directory as it found it.
fn lock(path: &Path) -> Option<std::fs::File> {
    let lock_path = PathBuf::from(format!("{}.lock", path.display()));
    let file = std::fs::OpenOptions::new()
        .append(true)
        .open(lock_path)
        .ok()?;
    file.lock().ok()?;
    Some(file)
}

/// Write the allowlist the way Hermes does: atomically, mode 0600.
fn write(path: &Path, map: &serde_json::Map<String, serde_json::Value>) -> Result<(), Error> {
    let text =
        serde_json::to_string_pretty(map).map_err(|e| Error::Invalid(format!("allowlist: {e}")))?;
    let tmp = path.with_file_name(format!(".{ALLOWLIST}.anamn-{}", std::process::id()));
    let written = anamn_core::fs::write_private_file(&tmp, text.as_bytes())
        .and_then(|()| std::fs::rename(&tmp, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written?;
    Ok(())
}

/// Record consent for every pair not yet approved. `Ok(Some(path))` when
/// the allowlist changed, `Ok(None)` when every pair was already there (or
/// the harness has none), `Err(reason)` when the allowlist is left alone.
pub(super) fn grant(h: &Harness) -> Result<Option<String>, String> {
    let want = pairs(h).map_err(|e| e.to_string())?;
    if want.is_empty() {
        return Ok(None);
    }
    let path = allowlist(h).map_err(|e| e.to_string())?;
    let _held = lock(&path);
    let mut map = read(&path)?.unwrap_or_default();
    let list = approvals(&mut map);
    let mut changed = false;
    for (event, command) in &want {
        let mtime = std::fs::metadata(command)
            .and_then(|m| m.modified())
            .ok()
            .map(iso_utc);
        // An approval of ours for a script anamn has since rewritten is
        // renewed, as Hermes' own re-approval would: doctor warns otherwise.
        if let Some(e) = list.iter_mut().find(|e| matches(e, event, command)) {
            if e["script_mtime_at_approval"].as_str() != mtime.as_deref() {
                e["approved_at"] = iso_utc(std::time::SystemTime::now()).into();
                e["script_mtime_at_approval"] = mtime.into();
                changed = true;
            }
            continue;
        }
        list.push(serde_json::json!({
            "event": event,
            "command": command,
            "approved_at": iso_utc(std::time::SystemTime::now()),
            "script_mtime_at_approval": mtime,
        }));
        changed = true;
    }
    if !changed {
        return Ok(None);
    }
    write(&path, &map).map_err(|e| e.to_string())?;
    Ok(Some(path.display().to_string()))
}

/// Remove exactly our pairs. A file left holding nothing but an empty
/// `approvals` list was ours alone, and goes. `Ok(Some(path))` when the
/// allowlist changed.
pub(super) fn revoke(h: &Harness) -> Result<Option<String>, String> {
    let ours = pairs(h).map_err(|e| e.to_string())?;
    if ours.is_empty() {
        return Ok(None);
    }
    let path = allowlist(h).map_err(|e| e.to_string())?;
    let _held = lock(&path);
    let Some(mut map) = read(&path)? else {
        return Ok(None);
    };
    let list = approvals(&mut map);
    let before = list.len();
    list.retain(|e| !ours.iter().any(|(ev, cmd)| matches(e, ev, cmd)));
    if list.len() == before {
        return Ok(None);
    }
    if list.is_empty() && map.len() == 1 {
        std::fs::remove_file(&path).map_err(|e| e.to_string())?;
    } else {
        write(&path, &map).map_err(|e| e.to_string())?;
    }
    Ok(Some(path.display().to_string()))
}

/// Whether every pair is approved: `None` for a harness with none.
pub(super) fn state(h: &Harness) -> Option<&'static str> {
    let want = pairs(h).ok()?;
    if want.is_empty() {
        return None;
    }
    let Ok(path) = allowlist(h) else {
        return Some("unknown");
    };
    Some(match read(&path) {
        Ok(Some(mut map)) => {
            let list = approvals(&mut map);
            if want
                .iter()
                .all(|(ev, cmd)| list.iter().any(|e| matches(e, ev, cmd)))
            {
                "consented"
            } else {
                "not-consented"
            }
        }
        Ok(None) => "not-consented",
        Err(_) => "unreadable",
    })
}

/// What a grant or revoke did, for a report: `null` for a harness with no
/// hook to consent to.
pub(super) fn shown(h: &Harness, done: &Result<Option<String>, String>) -> serde_json::Value {
    if pairs(h).map_or(true, |p| p.is_empty()) {
        return serde_json::Value::Null;
    }
    let path = allowlist(h).ok().map(|p| p.display().to_string());
    match done {
        Ok(changed) => serde_json::json!({"allowlist": path, "changed": changed.is_some()}),
        Err(why) => serde_json::json!({"allowlist": path, "changed": false, "error": why}),
    }
}

/// A grant's line for the human report, if it has one.
pub(super) fn granted_line(done: &Result<Option<String>, String>) -> Option<String> {
    match done {
        Ok(Some(path)) => Some(format!("recorded hook consent in {path}")),
        Ok(None) => None,
        Err(why) => Some(format!(
            "warning: hook consent not recorded ({why}); a gateway skips the hooks until \
             `hermes` asks once at a terminal"
        )),
    }
}

/// What a dry run would record: `null` for a harness with no hook.
pub(super) fn would(h: &Harness) -> serde_json::Value {
    match state(h) {
        None => serde_json::Value::Null,
        Some(s) => serde_json::json!({
            "allowlist": allowlist(h).ok().map(|p| p.display().to_string()),
            "state": s,
        }),
    }
}

/// `t` as Python's `datetime.fromtimestamp(t, tz=UTC).isoformat()` with
/// `+00:00` as `Z`, which is how Hermes stamps an approval: microseconds
/// rounded half-even from the float, and left out when zero.
fn iso_utc(t: std::time::SystemTime) -> String {
    let d = t.duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    // st_mtime as CPython builds it: whole seconds plus nanoseconds * 1e-9.
    let f = d.as_secs() as f64 + f64::from(d.subsec_nanos()) * 1e-9;
    let mut secs = f.trunc() as i64;
    let mut micros = ((f - f.trunc()) * 1e6).round_ties_even() as i64;
    if micros >= 1_000_000 {
        secs += 1;
        micros -= 1_000_000;
    }
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let (y, m, day) = civil(days);
    let base = format!(
        "{y:04}-{m:02}-{day:02}T{:02}:{:02}:{:02}",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    );
    if micros == 0 {
        format!("{base}Z")
    } else {
        format!("{base}.{micros:06}Z")
    }
}

/// Days since 1970-01-01 to a proleptic Gregorian date (Howard Hinnant's
/// `civil_from_days`).
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stamps_read_like_python_isoformat() {
        let at = |s: u64, n: u32| std::time::UNIX_EPOCH + std::time::Duration::new(s, n);
        assert_eq!(iso_utc(at(0, 0)), "1970-01-01T00:00:00Z");
        assert_eq!(iso_utc(at(1_792_265_772, 0)), "2026-10-17T19:36:12Z");
        assert_eq!(
            iso_utc(at(951_782_400, 500_000_000)),
            "2000-02-29T00:00:00.500000Z"
        );
    }
}
