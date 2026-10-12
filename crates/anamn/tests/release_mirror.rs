//! The release mirror moved from `TowardInfinity/dots-releases` to
//! `TowardInfinity/release` (it is the shared mirror that `dots` already uses,
//! "mirror-only: Release objects, assets, Formula/"). Three things must agree
//! on the destination or the move breaks in a way nobody sees until a user
//! hits it: the installer people run, the release script, and the updater
//! compiled into the binary. A user-copyable URL left pointing at the archived
//! mirror is the same class of bug.
//!
//! These assert configuration, not logic — deliberately: they are the guard
//! that a future move flips every reference at once, and the reason they are
//! tests rather than a checklist is that a checklist does not run in the gate.

use std::collections::BTreeSet;

/// The live mirror. Moving again means changing this, the three constants it
/// guards, and the archived name below, in one change.
const LIVE_MIRROR: &str = "TowardInfinity/release";

/// The retired mirror: it stays online as the archive for everything published
/// up to `anamn-v0.6.0-1`, but nothing new may point at it.
const ARCHIVED_MIRROR: &str = "TowardInfinity/dots-releases";

const UPDATE_RS: &str = include_str!("../../../crates/anamn/src/update.rs");
const INSTALL_SH: &str = include_str!("../../../install.sh");
const RELEASE_SH: &str = include_str!("../../../scripts/release.sh");
const README: &str = include_str!("../../../README.md");
const SECURITY: &str = include_str!("../../../SECURITY.md");

/// `const DEFAULT_REPO: &str = "owner/repo";`
fn updater_repo() -> String {
    let line = UPDATE_RS
        .lines()
        .find(|l| l.trim_start().starts_with("const DEFAULT_REPO"))
        .expect("update.rs declares DEFAULT_REPO");
    line.split('"')
        .nth(1)
        .expect("DEFAULT_REPO has a string literal")
        .to_string()
}

/// `SRC_REPO="${ANAMN_SOURCE_REPO:-owner/repo}"`
fn installer_repo() -> String {
    let line = INSTALL_SH
        .lines()
        .find(|l| l.trim_start().starts_with("SRC_REPO="))
        .expect("install.sh declares SRC_REPO");
    let after = line.split(":-").nth(1).expect("SRC_REPO has a default");
    after.trim_end_matches(['}', '"']).to_string()
}

/// `REPO="owner/repo"`
fn release_script_repo() -> String {
    let line = RELEASE_SH
        .lines()
        .find(|l| l.trim_start().starts_with("REPO="))
        .expect("release.sh declares REPO");
    line.split('"')
        .nth(1)
        .expect("REPO has a string literal")
        .to_string()
}

/// Every `github.com/<owner>/<repo>/releases/...` URL in a document, as
/// `owner/repo`. Only release URLs count — the same documents legitimately
/// link other repositories elsewhere. Each segment stops at the first
/// character that cannot be part of a repo name, so a URL followed by prose
/// does not swallow it.
fn release_url_repos(text: &str) -> BTreeSet<String> {
    fn segment(rest: &str) -> &str {
        let end = rest
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.'))
            .unwrap_or(rest.len());
        &rest[..end]
    }
    let mut out = BTreeSet::new();
    let mut rest = text;
    while let Some(i) = rest.find("github.com/") {
        rest = &rest[i + "github.com/".len()..];
        let owner = segment(rest);
        rest = rest.get(owner.len() + 1..).unwrap_or("");
        let repo = segment(rest);
        rest = rest.get(repo.len()..).unwrap_or("");
        if !owner.is_empty() && !repo.is_empty() && rest.starts_with("/releases/") {
            out.insert(format!("{owner}/{repo}"));
        }
    }
    out
}

#[test]
fn installer_updater_and_release_script_agree_on_the_mirror() {
    let (installer, updater, script) = (installer_repo(), updater_repo(), release_script_repo());
    assert_eq!(
        installer, updater,
        "install.sh SRC_REPO ({installer}) and update.rs DEFAULT_REPO ({updater}) must match: \
         otherwise an install and an update fetch from different mirrors"
    );
    assert_eq!(
        script, updater,
        "release.sh REPO ({script}) and update.rs DEFAULT_REPO ({updater}) must match: \
         otherwise a release is published somewhere the updater never looks"
    );
}

#[test]
fn no_user_copyable_url_points_at_the_archived_mirror() {
    for (name, text) in [
        ("README.md", README),
        ("SECURITY.md", SECURITY),
        ("install.sh", INSTALL_SH),
    ] {
        let repos = release_url_repos(text);
        assert!(
            !repos.is_empty(),
            "{name}: expected at least one release URL to check"
        );
        assert_eq!(
            repos,
            BTreeSet::from([LIVE_MIRROR.to_string()]),
            "{name}: every release URL must be the live mirror"
        );
    }
    // The release script is behaviour, not prose: it must not name the archive
    // at all, in a constant or in a message.
    assert!(
        !RELEASE_SH.contains(ARCHIVED_MIRROR),
        "scripts/release.sh still names the archived mirror"
    );
    for (name, got) in [
        ("install.sh SRC_REPO", installer_repo()),
        ("release.sh REPO", release_script_repo()),
        ("update.rs DEFAULT_REPO", updater_repo()),
    ] {
        assert_eq!(
            got, LIVE_MIRROR,
            "{name} must be the live mirror, not {got}"
        );
    }
}
