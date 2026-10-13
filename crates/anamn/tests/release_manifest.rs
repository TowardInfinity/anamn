//! Release-manifest integrity (#181, #249): the signed `anamn-sha256sums.txt`
//! must cover `install.sh` — the file that carries the pinned release key — and
//! `THIRD-PARTY-NOTICES.md`, the generated notice the permissive licences ride
//! on; a release must not go live unless the attached manifest verifies against
//! the trust root and the attached installer *and* notices file are the ones
//! that manifest attests; and `sums` must refuse to hash a notices file that no
//! longer matches the locked graph, before anything can be signed or uploaded.
//!
//! `scripts/release.sh` runs unchanged here: a stubbed `gh` earlier on `PATH`
//! serves the asset list and the downloads, so the real script logic is under
//! test rather than a copy of it. Signing uses a throwaway Ed25519 key, the
//! same trick `crates/anamn/tests/update.rs` uses, reached through the
//! `ANAMN_RELEASE_PUBKEY` knob the script documents. The cases that need a
//! *deliberately* broken checkout run against a throwaway copy of the tree
//! (`stage_checkout`), because the repository's own notices file is hashed by
//! the other tests and they run in parallel.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use ed25519_dalek::{Signer, SigningKey};
use sha2::{Digest, Sha256};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

const TAG: &str = "anamn-v0.6.0-1";

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// Fixed throwaway key (the repo uses `[42u8; 32]` for its other signed tests).
const TEST_KEY: [u8; 32] = [42u8; 32];

/// Ed25519 SPKI prefix (RFC 8410), as `crates/anamn/src/update.rs` uses.
const SPKI_PREFIX: [u8; 12] = [
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
];

const CANON: [&str; 5] = [
    "anamn-linux-aarch64.tar.gz",
    "anamn-linux-x86_64.tar.gz",
    "anamn-windows-x86_64.zip",
    "anamn-darwin-aarch64.tar.gz",
    "anamn-darwin-x86_64.tar.gz",
];

/// The generated third-party notices, which joins the manifest as a release
/// document next to `install.sh` (#249).
const NOTICES: &str = "THIRD-PARTY-NOTICES.md";

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn hex(bytes: &[u8]) -> String {
    // sha2 0.11 dropped `LowerHex`, so the render is hand-rolled (W1.5).
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn sha256_of(path: &Path) -> String {
    let bytes = fs::read(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    hex(&Sha256::digest(&bytes))
}

/// A throwaway copy of the release checkout: the workspace manifests, the lock,
/// both release documents, and the two scripts that read them. `sums` and
/// `gen-notices.sh` resolve everything from the directory they live in, so this
/// is enough to drive them — and it lets a test break the tree on purpose
/// without touching the repository's own notices file, which the other tests in
/// this binary hash while they run in parallel.
fn stage_checkout(tag: &str) -> PathBuf {
    let root = repo_root();
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "anamn-release-stage-{}-{}-{tag}.d",
        std::process::id(),
        n
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("scripts")).unwrap();
    for member in ["anamn", "anamn-core", "anamn-sync"] {
        let to = dir.join("crates").join(member);
        fs::create_dir_all(&to).unwrap();
        fs::copy(
            root.join("crates").join(member).join("Cargo.toml"),
            to.join("Cargo.toml"),
        )
        .unwrap();
    }
    for file in ["Cargo.toml", "Cargo.lock", "install.sh", NOTICES] {
        fs::copy(root.join(file), dir.join(file)).unwrap();
    }
    for script in ["gen-notices.sh", "release.sh"] {
        let to = dir.join("scripts").join(script);
        fs::copy(root.join("scripts").join(script), &to).unwrap();
        // `release.sh` executes `gen-notices.sh` directly.
        fs::set_permissions(&to, fs::Permissions::from_mode(0o755)).unwrap();
    }
    dir
}

/// A stubbed `gh`: it serves the release's asset names and its body, copies
/// fixture files for downloads, records every mutating call, and applies
/// `--notes` to the body the way the real command does.
const STUB_GH: &str = r#"#!/bin/sh
case "$1 $2" in
"release view")
  for a in "$@"; do
    if [ "$a" = "body" ]; then cat "$STUB_BODY"; exit 0; fi
  done
  cat "$STUB_ASSETS"
  ;;
"release download")
  pat=""
  dir=""
  while [ $# -gt 0 ]; do
    case "$1" in
    --pattern) pat="$2"; shift 2 ;;
    --dir) dir="$2"; shift 2 ;;
    *) shift ;;
    esac
  done
  [ -n "$pat" ] && [ -f "$STUB_FILES/$pat" ] || exit 1
  cp "$STUB_FILES/$pat" "$dir/$pat"
  ;;
"release edit" | "release create" | "release upload")
  echo "$@" >>"$STUB_LOG"
  prev=""
  for a in "$@"; do
    if [ "$prev" = "--notes" ]; then printf '%s' "$a" >"$STUB_BODY"; fi
    prev="$a"
  done
  ;;
esac
exit 0
"#;

struct Release {
    dir: PathBuf,
    bin: PathBuf,
    assets: PathBuf,
    log: PathBuf,
    body: PathBuf,
    pubkey: PathBuf,
    signing: SigningKey,
}

impl Release {
    fn setup(tag: &str) -> Self {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "anamn-release-manifest-{}-{}-{tag}.d",
            std::process::id(),
            n
        ));
        let _ = fs::remove_dir_all(&dir);
        let bin = dir.join("bin");
        fs::create_dir_all(dir.join("files")).unwrap();
        fs::create_dir_all(&bin).unwrap();
        for asset in CANON {
            fs::write(dir.join("files").join(asset), format!("fixture {asset}\n")).unwrap();
        }
        // The release ships the checkout's own notices file, exactly as it
        // ships the checkout's installer.
        fs::write(
            dir.join("files").join(NOTICES),
            fs::read(repo_root().join(NOTICES)).unwrap(),
        )
        .unwrap();
        let stub = bin.join("gh");
        fs::write(&stub, STUB_GH).unwrap();
        fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).unwrap();
        let assets = dir.join("assets.txt");
        fs::write(
            &assets,
            format!(
                "anamn-sha256sums.txt\nanamn-sha256sums.txt.sig\ninstall.sh\n{NOTICES}\n{}\n",
                CANON.join("\n")
            ),
        )
        .unwrap();
        let body = dir.join("body.txt");
        fs::write(&body, "release notes\n").unwrap();
        // Seeded, so "no mutating call happened" is a real assertion rather
        // than an artifact of the file not existing.
        let log = dir.join("gh.log");
        fs::write(&log, "start\n").unwrap();

        let signing = SigningKey::from_bytes(&TEST_KEY);
        let mut der = SPKI_PREFIX.to_vec();
        der.extend_from_slice(signing.verifying_key().as_bytes());
        let pubkey = dir.join("release.pub");
        fs::write(
            &pubkey,
            format!(
                "-----BEGIN PUBLIC KEY-----\n{}\n-----END PUBLIC KEY-----\n",
                B64.encode(&der)
            ),
        )
        .unwrap();

        Release {
            dir,
            bin,
            assets,
            log,
            body,
            pubkey,
            signing,
        }
    }

    fn files(&self) -> PathBuf {
        self.dir.join("files")
    }

    fn manifest(&self) -> PathBuf {
        self.files().join("anamn-sha256sums.txt")
    }

    fn run(&self, args: &[&str]) -> (i32, String, String) {
        self.run_script(&repo_root(), "scripts/release.sh", args)
    }

    /// The same, in a checkout of the test's choosing — `sums` and
    /// `gen-notices.sh` resolve everything from the directory they live in, so
    /// `stage_checkout` can drive them against a tree the test may break.
    fn run_in(&self, cwd: &Path, args: &[&str]) -> (i32, String, String) {
        self.run_script(cwd, "scripts/release.sh", args)
    }

    fn run_script(&self, cwd: &Path, script: &str, args: &[&str]) -> (i32, String, String) {
        let path = format!(
            "{}:{}",
            self.bin.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let out = Command::new("sh")
            .arg(script)
            .args(args)
            .current_dir(cwd)
            .env("PATH", path)
            .env("STUB_FILES", self.files())
            .env("STUB_ASSETS", &self.assets)
            .env("STUB_LOG", &self.log)
            .env("STUB_BODY", &self.body)
            .env("ANAMN_RELEASE_PUBKEY", &self.pubkey)
            .output()
            .expect("run scripts/release.sh");
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    /// Write `install.sh` the release will ship.
    fn write_installer(&self, content: &[u8]) {
        fs::write(self.files().join("install.sh"), content).unwrap();
    }

    /// Write the notices file the release will ship.
    fn write_notices(&self, content: &[u8]) {
        fs::write(self.files().join(NOTICES), content).unwrap();
    }

    /// Drop one asset from the release's asset list, leaving the rest attached.
    fn detach(&self, asset: &str) {
        let text = fs::read_to_string(&self.assets).unwrap();
        let kept: Vec<&str> = text
            .lines()
            .filter(|l| !l.is_empty() && *l != asset)
            .collect();
        fs::write(&self.assets, format!("{}\n", kept.join("\n"))).unwrap();
    }

    /// The sums `sums` would print for the checkout's own release documents:
    /// `(install.sh, notices)`.
    fn checkout_sums(&self) -> (String, String) {
        (
            sha256_of(&repo_root().join("install.sh")),
            sha256_of(&repo_root().join(NOTICES)),
        )
    }

    /// Ship the checkout's own release documents, byte for byte, as the release
    /// that ran `sums` does. `setup` copies the notices file but not the
    /// installer, because most tests choose the installer themselves.
    fn ship_checkout_documents(&self) {
        self.write_installer(&fs::read(repo_root().join("install.sh")).unwrap());
        self.write_notices(&fs::read(repo_root().join(NOTICES)).unwrap());
    }

    /// Write and sign the manifest. Each `Option` is the sum of a checkout
    /// document the manifest should attest; `None` leaves that entry out, which
    /// is how the pre-#181 (no installer) and pre-#249 (no notices) shapes are
    /// built.
    fn write_manifest(&self, installer_hash: Option<&str>, notices_hash: Option<&str>) {
        let mut body = String::new();
        for asset in CANON {
            let h = sha256_of(&self.files().join(asset));
            body.push_str(&format!("{h}  {asset}\n"));
        }
        if let Some(h) = installer_hash {
            body.push_str(&format!("{h}  install.sh\n"));
        }
        if let Some(h) = notices_hash {
            body.push_str(&format!("{h}  {NOTICES}\n"));
        }
        let sig = self.signing.sign(body.as_bytes()).to_bytes();
        fs::write(self.manifest(), &body).unwrap();
        fs::write(self.files().join("anamn-sha256sums.txt.sig"), sig).unwrap();
    }

    /// Rewrite the installer's line *after* signing — the attack the manifest
    /// signature is there to catch: whoever can replace release assets replaces
    /// both files and lets them agree.
    fn rewrite_installer_line(&self, hash: &str) {
        let text = fs::read_to_string(self.manifest()).unwrap();
        let rewritten: String = text
            .lines()
            .map(|l| {
                if l.ends_with("  install.sh") {
                    format!("{hash}  install.sh")
                } else {
                    l.to_string()
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(self.manifest(), format!("{rewritten}\n")).unwrap();
    }

    fn log(&self) -> String {
        fs::read_to_string(&self.log).unwrap()
    }

    fn body(&self) -> String {
        fs::read_to_string(&self.body).unwrap()
    }

    fn assert_never_went_live(&self, context: &str) {
        let log = self.log();
        assert!(
            !log.contains("--draft=false"),
            "{context}: a refused release must stay a draft; gh calls: {log}"
        );
        assert!(
            !log.contains("edit"),
            "{context}: a refused release must not be edited at all; gh calls: {log}"
        );
    }
}

/// The manifest the release publishes has to cover the installer: whoever
/// serves `install.sh` otherwise controls the pinned key, so a user has no
/// out-of-band value to compare against. Since #249 it covers the notices file
/// the release also attaches, for the same reason.
#[test]
fn sums_covers_the_installer_and_the_notices_the_release_ships() {
    let r = Release::setup("sums");
    let (code, out, err) = r.run(&["sums", TAG]);
    assert_eq!(code, 0, "sums failed: {err}");

    let lines: Vec<&str> = out.lines().filter(|l| !l.is_empty()).collect();
    assert_eq!(lines.len(), 7, "five archives + both documents:\n{out}");
    for asset in CANON {
        let h = sha256_of(&r.files().join(asset));
        assert!(
            lines.contains(&format!("{h}  {asset}").as_str()),
            "manifest lost {asset}:\n{out}"
        );
    }
    let (installer, notices) = r.checkout_sums();
    assert!(
        lines.contains(&format!("{installer}  install.sh").as_str()),
        "the manifest must hash the checkout's installer:\n{out}"
    );
    assert!(
        lines.contains(&format!("{notices}  {NOTICES}").as_str()),
        "the manifest must hash the checkout's notices file:\n{out}"
    );
}

/// A rewritten manifest cannot be caught by comparing the two published files,
/// because an attacker replaces both. The signature is what catches it.
#[test]
fn publish_refuses_a_rewritten_manifest_even_when_the_pair_agrees() {
    let r = Release::setup("rewritten");
    // Signed while attesting the legitimate installer and notices file...
    r.ship_checkout_documents();
    let (legit, notices) = r.checkout_sums();
    r.write_manifest(Some(&legit), Some(&notices));
    // ...then the published files are swapped, so each pair agrees but the
    // signature no longer covers the manifest.
    r.write_installer(b"#!/bin/sh\n# backdoored installer\n");
    let backdoor = sha256_of(&r.files().join("install.sh"));
    r.rewrite_installer_line(&backdoor);
    r.write_notices(b"# Third-party notices\n\nbackdoored\n");

    let (code, _out, err) = r.run(&["publish", TAG]);
    assert_ne!(code, 0, "publish must refuse an unverified manifest");
    assert!(
        err.contains("does not verify"),
        "the refusal must blame the signature: {err}"
    );
    r.assert_never_went_live("rewritten manifest");
}

/// A stale checkout must not be able to sign one installer and ship another.
#[test]
fn publish_refuses_an_installer_that_does_not_match_its_signed_sum() {
    let r = Release::setup("mismatch");
    r.ship_checkout_documents();
    let (attested, notices) = r.checkout_sums();
    r.write_manifest(Some(&attested), Some(&notices));
    r.write_installer(b"#!/bin/sh\n# not the attested installer\n");

    let (code, _out, err) = r.run(&["publish", TAG]);
    assert_ne!(code, 0, "publish must refuse a mismatched installer");
    assert!(
        err.contains("does not match its signed sum"),
        "the refusal must name the mismatch: {err}"
    );
    r.assert_never_went_live("mismatched installer");
}

/// The hole itself: a manifest that says nothing about the installer.
#[test]
fn publish_refuses_a_manifest_without_the_installer_entry() {
    let r = Release::setup("noentry");
    r.ship_checkout_documents();
    let (_installer, notices) = r.checkout_sums();
    r.write_manifest(None, Some(&notices));

    let (code, _out, err) = r.run(&["publish", TAG]);
    assert_ne!(code, 0, "publish must refuse an uncovered installer");
    assert!(
        err.contains("names no install.sh"),
        "the refusal must name the missing entry: {err}"
    );
    r.assert_never_went_live("uncovered installer");
}

/// The same hole, one asset later (#249): a manifest that says nothing about
/// the notices file must not go live either — the installer check would pass,
/// so this is what keeps the notices entry load-bearing.
#[test]
fn publish_refuses_a_manifest_without_the_notices_entry() {
    let r = Release::setup("nonoticesentry");
    r.ship_checkout_documents();
    let (installer, _notices) = r.checkout_sums();
    r.write_manifest(Some(&installer), None);

    let (code, _out, err) = r.run(&["publish", TAG]);
    assert_ne!(code, 0, "publish must refuse an unattested notices file");
    assert!(
        err.contains(&format!("names no {NOTICES}")),
        "the refusal must name the missing entry: {err}"
    );
    r.assert_never_went_live("unattested notices");
}

/// And the shipped notices file must be the one the signed manifest names: a
/// checkout that regenerated it after signing (or an attacker's copy) would
/// otherwise publish a notice nobody verified.
#[test]
fn publish_refuses_a_notices_file_that_does_not_match_its_signed_sum() {
    let r = Release::setup("noticesmismatch");
    r.ship_checkout_documents();
    let (installer, notices) = r.checkout_sums();
    r.write_manifest(Some(&installer), Some(&notices));
    // Same shape, different bytes — what one more dependency would look like.
    r.write_notices(format!("# Third-party notices\n\n{notices}\n").as_bytes());

    let (code, _out, err) = r.run(&["publish", TAG]);
    assert_ne!(code, 0, "publish must refuse a mismatched notices file");
    assert!(
        err.contains(&format!("{NOTICES} on {TAG} does not match its signed sum")),
        "the refusal must name the mismatch: {err}"
    );
    r.assert_never_went_live("mismatched notices");
}

/// The notices file is a required asset now, so a release that attached the
/// pre-#249 set (six of seven) must not un-draft.
#[test]
fn publish_refuses_a_release_without_the_notices_asset() {
    let r = Release::setup("noticesasset");
    r.ship_checkout_documents();
    let (installer, notices) = r.checkout_sums();
    r.write_manifest(Some(&installer), Some(&notices));
    r.detach(NOTICES);

    let (code, _out, err) = r.run(&["publish", TAG]);
    assert_ne!(code, 0, "publish must refuse a release without the notices");
    assert!(
        err.contains(&format!("missing asset on {TAG}: {NOTICES}")),
        "the refusal must name the missing asset: {err}"
    );
    r.assert_never_went_live("notices asset missing");
}

/// When the pair agrees and the manifest verifies, the release goes live and
/// the entry names the hash — exactly once, however often publish is re-run.
#[test]
fn publish_un_drafts_and_names_the_hash_once() {
    let r = Release::setup("agree");
    // The checkout that ran `sums` is the one that shipped these files.
    r.ship_checkout_documents();
    let (shipped, notices) = r.checkout_sums();
    r.write_manifest(Some(&shipped), Some(&notices));

    let (code, _out, err) = r.run(&["publish", TAG]);
    assert_eq!(code, 0, "publish failed: {err}");
    assert!(
        r.log().contains("--draft=false"),
        "must un-draft: {}",
        r.log()
    );
    let entry = r.body();
    assert!(
        entry.contains(&format!("install.sh sha256: {shipped}")),
        "the release entry must name the installer hash: {entry}"
    );

    let (code2, _o2, e2) = r.run(&["publish", TAG]);
    assert_eq!(code2, 0, "second publish failed: {e2}");
    assert_eq!(
        r.body().matches("install.sh sha256:").count(),
        1,
        "the entry must keep exactly one hash line: {}",
        r.body()
    );
    assert!(
        !r.body().contains("release notes\n\n\n"),
        "re-running must not pile up blank lines: {:?}",
        r.body()
    );
}

/// #249: nothing may be signed from a checkout whose notices file no longer
/// matches the locked graph. `sums` runs the regeneration check first, so a
/// stale file fails before a single sum is printed — which is what keeps it out
/// of `anamn-sha256sums.txt`, and out of the signature over that file.
///
/// The breakage happens in a staged copy of the tree, and the check is shown
/// green on that copy first, so the failure below is caused by the touched
/// version and not by the copy being wrong.
#[test]
fn sums_refuses_a_stale_notices_file_before_it_prints_a_manifest() {
    let r = Release::setup("stale");
    let staged = stage_checkout("stale");
    let staged_notices = staged.join(NOTICES);
    let repo_before = sha256_of(&repo_root().join(NOTICES));

    let (code, _out, err) = r.run_script(&staged, "scripts/gen-notices.sh", &["--check"]);
    assert_eq!(code, 0, "the staged copy must start out current: {err}");

    // One version bumped in the file, which is what a dependency change that
    // landed without regenerating it leaves behind.
    let text = fs::read_to_string(&staged_notices).unwrap();
    let touched = text.replacen("| `aead` | 0.5.2 |", "| `aead` | 0.5.1 |", 1);
    assert_ne!(touched, text, "fixture: the aead row moved");
    fs::write(&staged_notices, &touched).unwrap();

    let (code, _out, err) = r.run_script(&staged, "scripts/gen-notices.sh", &["--check"]);
    assert_eq!(code, 1, "a stale notices file must fail the check: {err}");
    assert!(err.contains("is stale"), "the check must say why: {err}");
    assert!(
        err.contains("aead"),
        "the check must show the row that moved: {err}"
    );

    let (code, out, err) = r.run_in(&staged, &["sums", TAG]);
    assert_ne!(code, 0, "sums must refuse a stale notices file");
    assert!(
        out.is_empty(),
        "nothing may be printed for signing or uploading, got:\n{out}"
    );
    assert!(err.contains("is stale"), "sums must say why: {err}");
    assert_eq!(
        r.log(),
        "start\n",
        "a refused sums must not call gh at all: {}",
        r.log()
    );

    // The repository's own copy — hashed by the other tests in this binary —
    // was never touched, so there is nothing to restore and the bytes are the
    // ones the checkout started with.
    assert_eq!(
        sha256_of(&repo_root().join(NOTICES)),
        repo_before,
        "the shared checkout's notices file must be left alone"
    );
    assert_eq!(repo_before, r.checkout_sums().1);
}

/// #249: the same guard catches a checkout that lost the file entirely, so a
/// release cannot publish "no notices" either.
#[test]
fn sums_refuses_a_missing_notices_file() {
    let r = Release::setup("missingnotices");
    let staged = stage_checkout("missing");
    fs::remove_file(staged.join(NOTICES)).unwrap();

    let (code, out, err) = r.run_in(&staged, &["sums", TAG]);
    assert_ne!(code, 0, "sums must refuse a missing notices file");
    assert!(out.is_empty(), "nothing may be printed:\n{out}");
    assert!(
        err.contains("is missing"),
        "the refusal must name the missing file: {err}"
    );
    assert_eq!(r.log(), "start\n", "no gh call for a refused sums");
}

/// The live mirror, as the formula must point at it.
const LIVE_MIRROR: &str = "TowardInfinity/release";
/// The tag a release cut in the new home would use.
const NEW_TAG: &str = "anamn-v0.7.0-1";

/// Seed a tap-style formula that still points at the archived mirror and an
/// old tag — what a tap looks like when it is carried over from the archive.
/// The shape (4-space `url`/`sha256` under `on_macos`/`on_linux`, the revision
/// note, the "ships arm64" line) mirrors the real formula, because the
/// rewriting step's patterns anchor on it.
fn write_formula(r: &Release, repo: &str, tag: &str) -> PathBuf {
    let body = format!(
        r#"class Anamn < Formula
  desc "Local-first AI-memory CLI"
  homepage "https://github.com/TowardInfinity/anamn"
  version "0.6.0"
  license "MIT"
  depends_on arch: :arm64
  # Mirror-tag revision note: URLs embed the tag that carries the assets
  # ({tag}). Any re-roll = new tag suffix + url+sha bump in the same PR.
  # URLs are per-OS (not per-arch): v0.6.0 ships arm64 only, and
  # `depends_on arch: :arm64` above is the install-time guard for Intel.
  on_macos do
    url "https://github.com/{repo}/releases/download/{tag}/anamn-darwin-aarch64.tar.gz"
    sha256 "0000000000000000000000000000000000000000000000000000000000000000"
  end
  on_linux do
    url "https://github.com/{repo}/releases/download/{tag}/anamn-linux-aarch64.tar.gz"
    sha256 "1111111111111111111111111111111111111111111111111111111111111111"
  end

  def install
    bin.install "anamn"
  end
end
"#
    );
    fs::create_dir_all(r.dir.join("Formula")).unwrap();
    let path = r.dir.join("Formula/anamn.rb");
    fs::write(&path, &body).unwrap();
    path
}

/// The tap formula is the one artifact a release *rewrites* rather than
/// publishes, and it embeds full download URLs. Rewriting only the tag (which
/// is what the step used to do) would leave a formula served from the new tap
/// downloading from the archive, so this pins repo *and* tag.
#[test]
fn the_tap_formula_is_rewritten_to_the_live_mirror_and_tag() {
    let r = Release::setup("formula");
    let path = write_formula(&r, "TowardInfinity/dots-releases", "anamn-v0.6.0-1");
    let tap = r.dir.to_string_lossy().to_string();

    let (code, out, err) = r.run(&["formula", "--tap", &tap, "--tag", NEW_TAG]);
    assert_eq!(code, 0, "the formula step failed: {err}\n{out}");

    let f = fs::read_to_string(&path).unwrap();
    for asset in ["anamn-darwin-aarch64.tar.gz", "anamn-linux-aarch64.tar.gz"] {
        let want = format!("https://github.com/{LIVE_MIRROR}/releases/download/{NEW_TAG}/{asset}");
        assert!(f.contains(&want), "formula must point at {want}:\n{f}");
    }
    assert!(
        !f.contains("dots-releases"),
        "the rewritten formula still points at the archived mirror:\n{f}"
    );
    assert!(
        f.contains("  version \"0.7.0\""),
        "version not bumped:\n{f}"
    );
    assert!(
        f.contains(&format!("({NEW_TAG}).")),
        "the revision note did not follow the tag:\n{f}"
    );
    assert!(
        f.contains("v0.7.0 ships arm64 only"),
        "the prose version did not follow:\n{f}"
    );
    // The hashes it writes come from the release assets, not from the old file.
    for asset in ["anamn-darwin-aarch64.tar.gz", "anamn-linux-aarch64.tar.gz"] {
        let want = sha256_of(&r.files().join(asset));
        assert!(f.contains(&want), "sha256 for {asset} not rewritten:\n{f}");
    }
}
