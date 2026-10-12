//! `anamn import-git` (epic #201 item 11): deterministic offline ingestion
//! of a repository's commit history as memories.
//!
//! One memory per commit, keyed on the full commit hash, so a re-import
//! records conflicts instead of duplicating. Merge commits are skipped
//! (their message is a branch name, not content) and only the newest
//! `--limit` commits are read. `git` runs locally: nothing leaves the
//! machine and no network is touched.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;

use anamn_core::scrub::{scrub, scrub_noise, NoiseMode, ScrubMode};
use anamn_core::store::{Error, NewMemory, Store, WriteResult};

use crate::import_md::{provenance_name, stable_id_str};
use crate::{emit, Failure};

use super::import::parse_mode;

/// Commit bodies larger than this are skipped, like `import-md`'s file cap.
const MAX_BODY_BYTES: usize = 256 * 1024;
/// Upper bound on `--limit`, so one invocation cannot ingest a decade of
/// history by accident.
const MAX_LIMIT: usize = 2000;
/// Field separator inside one `git log` record (US, 0x1f).
const FIELD_SEP: char = '\u{1f}';

/// The `import-git` flags.
pub struct ImportGitOptions {
    pub repo: PathBuf,
    pub limit: usize,
    pub after: Option<String>,
    pub facets: Vec<String>,
    pub tags: Vec<String>,
    pub dry_run: bool,
    pub scrub: Option<String>,
    pub noise: Option<String>,
}

/// `anamn import-git`: read `git log` and store one memory per commit.
pub fn run(store: &mut Store, opts: ImportGitOptions, json: bool) -> Result<(), Failure> {
    let ImportGitOptions {
        repo,
        limit,
        after,
        facets,
        tags,
        dry_run,
        scrub: scrub_flag,
        noise: noise_flag,
    } = opts;

    let scrub_mode = parse_mode("--scrub", scrub_flag.as_deref(), ScrubMode::parse)?;
    let noise_mode = parse_mode("--scrub-noise", noise_flag.as_deref(), NoiseMode::parse)?;
    if limit == 0 || limit > MAX_LIMIT {
        return Err(Failure::new(Error::Invalid(format!(
            "import-git: --limit must be 1..={MAX_LIMIT}"
        ))));
    }
    // `--after` is spliced into `REV..HEAD`, so a value starting with `-`
    // could reach git as an option (for example `--output=<file>`). Refuse
    // it before any git call.
    let after = match after.as_deref() {
        None => None,
        Some(rev) => {
            let rev = rev.trim();
            if rev.is_empty() || rev.starts_with('-') {
                return Err(Failure::new(Error::Invalid(format!(
                    "import-git: --after must be a revision, not an option: `{rev}`"
                ))));
            }
            Some(rev.to_string())
        }
    };
    let repo = repo.canonicalize().map_err(|e| {
        Failure::new(Error::Invalid(format!(
            "import-git: {}: {e}",
            repo.display()
        )))
    })?;
    if !repo.is_dir() {
        return Err(Failure::new(Error::Invalid(format!(
            "import-git: {} is not a directory",
            repo.display()
        ))));
    }
    // A missing `git`, a directory that is not a repository, and an empty
    // repository are three different things; only the middle one is an
    // error.
    let inside = git(&repo, ["rev-parse", "--is-inside-work-tree"])?;
    if !inside.status.success() {
        return Err(Failure::new(Error::Invalid(format!(
            "import-git: {} is not a git repository",
            repo.display()
        ))));
    }
    let head = git(&repo, ["rev-parse", "--verify", "--quiet", "HEAD"])?;
    let log = if head.status.success() {
        // `-z` separates commits with NUL, which cannot appear in a commit
        // message, so records split unambiguously.
        let mut args: Vec<String> = vec![
            "log".to_string(),
            "--no-merges".to_string(),
            format!("--max-count={limit}"),
            // `%ct` is the commit time in unix seconds: it becomes the
            // row's world-time validity start, which the recommender uses to
            // down-rank a not-yet-valid row. `--as-of` is write time, not
            // this window, so it is not a history cursor.
            "--format=%H\u{1f}%ct\u{1f}%s\u{1f}%b".to_string(),
            "-z".to_string(),
        ];
        if let Some(rev) = &after {
            args.push(format!("{rev}..HEAD"));
        }
        let out = git(&repo, args)?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            let msg = err.lines().next().unwrap_or("git log failed").to_string();
            return Err(Failure::new(Error::Invalid(format!("import-git: {msg}"))));
        }
        String::from_utf8_lossy(&out.stdout).into_owned()
    } else {
        String::new()
    };

    let repo_name = provenance_name(&repo);
    let facets = if facets.is_empty() {
        vec!["project".to_string()]
    } else {
        facets
    };
    let mut commits = 0usize;
    let mut imported: Vec<String> = Vec::new();
    let mut conflict_ids: Vec<String> = Vec::new();
    let mut skipped: Vec<(String, String)> = Vec::new();
    let mut scrubbed: BTreeSet<&'static str> = BTreeSet::new();
    let mut noised: BTreeSet<&'static str> = BTreeSet::new();

    for record in log.split('\0') {
        if record.is_empty() {
            continue;
        }
        commits += 1;
        // `splitn` keeps a field separator that a commit body itself
        // contains in the body, rather than truncating it.
        let mut fields = record.splitn(4, FIELD_SEP);
        let (Some(sha), Some(ts), Some(subject), Some(body)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            skipped.push(("?".to_string(), "malformed-record".to_string()));
            continue;
        };
        // `sha` is hex from git, but a malformed record must not panic on a
        // byte slice: take the first seven bytes only at a char boundary.
        let short = sha.get(..7).unwrap_or(sha);
        let valid_from = ts.trim().parse::<i64>().ok();
        let mut text = subject.trim().to_string();
        let body = body.trim();
        if !body.is_empty() {
            if !text.is_empty() {
                text.push_str("\n\n");
            }
            text.push_str(body);
        }
        if text.trim().is_empty() {
            skipped.push((short.to_string(), "empty-message".to_string()));
            continue;
        }
        if text.len() > MAX_BODY_BYTES {
            skipped.push((short.to_string(), "too-large".to_string()));
            continue;
        }
        // The same opt-in scans as the other importers, secrets first.
        if let Some(mode) = scrub_mode {
            let s = scrub(&text, mode);
            if mode == ScrubMode::Block && s.secret_hits() > 0 {
                skipped.push((
                    short.to_string(),
                    format!("scrub:blocked ({})", s.labels.join(", ")),
                ));
                continue;
            }
            for label in s.labels {
                scrubbed.insert(label);
            }
            text = s.text;
        }
        if let Some(mode) = noise_mode {
            let s = scrub_noise(&text, mode);
            if s.noise_only {
                skipped.push((
                    short.to_string(),
                    format!("noise:skipped ({})", s.noise.join(", ")),
                ));
                continue;
            }
            if mode == NoiseMode::Block && s.noise_hits() > 0 {
                skipped.push((
                    short.to_string(),
                    format!("noise:blocked ({})", s.noise.join(", ")),
                ));
                continue;
            }
            for label in s.noise {
                noised.insert(label);
            }
            text = s.text;
        }
        let id = stable_id_str(&format!("git:{sha}"));
        if dry_run {
            imported.push(id);
            continue;
        }
        match store
            .remember(NewMemory {
                id: Some(id),
                body: text,
                facets: facets.clone(),
                tags: tags.clone(),
                provenance: Some(format!("git:{repo_name}@{short}")),
                valid_from,
                ..Default::default()
            })
            .map_err(Failure::new)?
        {
            WriteResult::Created(mem) => imported.push(mem.id),
            WriteResult::Conflict(c) => conflict_ids.push(c.id),
        }
    }

    let skipped_json: Vec<serde_json::Value> = skipped
        .iter()
        .map(|(sha, reason)| serde_json::json!({"sha": sha, "reason": reason}))
        .collect();
    let report = serde_json::json!({
        "repo": repo.display().to_string(),
        "commits": commits,
        "imported": imported,
        "conflicts": conflict_ids.len(),
        "conflict_ids": conflict_ids,
        "skipped": skipped_json,
        "scrubbed": scrubbed.iter().copied().collect::<Vec<_>>(),
        "noise": noised.iter().copied().collect::<Vec<_>>(),
        "dry_run": dry_run,
    });
    emit(json, &report, |r| {
        let mut out = format!(
            "import-git: {} commits, {} imported, {} conflicts, {} skipped{}",
            r["commits"],
            r["imported"].as_array().map(|a| a.len()).unwrap_or(0),
            r["conflicts"],
            r["skipped"].as_array().map(|a| a.len()).unwrap_or(0),
            if r["dry_run"] == serde_json::json!(true) {
                " (dry-run)"
            } else {
                ""
            }
        );
        if let Some(arr) = r["noise"].as_array() {
            let labels: Vec<&str> = arr.iter().filter_map(|v| v.as_str()).collect();
            if !labels.is_empty() {
                out.push_str(&format!(" (noise: {})", labels.join(", ")));
            }
        }
        // Name every skip and why: the count alone hides which commit.
        if let Some(arr) = r["skipped"].as_array() {
            for s in arr {
                out.push('\n');
                out.push_str(&format!(
                    "  skipped {}: {}",
                    s["sha"].as_str().unwrap_or("?"),
                    s["reason"].as_str().unwrap_or("?")
                ));
            }
        }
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
    Ok(())
}

/// Run `git -C <repo>` with `args`. A missing binary and a failed command
/// are different failures: the first is a setup problem, the second carries
/// git's own message.
fn git<I, S>(repo: &Path, args: I) -> Result<std::process::Output, Failure>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(repo)
        // Never block on a credential prompt: `git log` needs none, and a
        // hook or alias must not hang the CLI.
        .env("GIT_TERMINAL_PROMPT", "0");
    for a in args {
        cmd.arg(a);
    }
    cmd.output().map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => Failure::new(Error::Invalid(
            "import-git: git is not installed or not on PATH".to_string(),
        )),
        _ => Failure::new(Error::Invalid(format!("import-git: cannot run git: {e}"))),
    })
}
