//! Release-manifest integrity (#181): the signed `anamn-sha256sums.txt` must
//! cover `install.sh` — the file that carries the pinned release key — and a
//! release must not go live when the installer attached to it is not the one
//! the signed manifest attests.
//!
//! `scripts/release.sh` runs unchanged here: a stubbed `gh` earlier on `PATH`
//! serves the asset list and the downloads, so the real script logic is under
//! test rather than a copy of it.

use sha2::{Digest, Sha256};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

const TAG: &str = "anamn-v0.6.0-1";

static COUNTER: AtomicU64 = AtomicU64::new(0);

const CANON: [&str; 5] = [
    "anamn-linux-aarch64.tar.gz",
    "anamn-linux-x86_64.tar.gz",
    "anamn-windows-x86_64.zip",
    "anamn-darwin-aarch64.tar.gz",
    "anamn-darwin-x86_64.tar.gz",
];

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

/// A stubbed `gh`: it serves the release's asset names and its body, copies
/// fixture files for downloads, and records every mutating call.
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
        fs::write(dir.join("files").join("anamn-sha256sums.txt.sig"), "sig\n").unwrap();
        let stub = bin.join("gh");
        fs::write(&stub, STUB_GH).unwrap();
        fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).unwrap();
        let assets = dir.join("assets.txt");
        fs::write(
            &assets,
            format!(
                "anamn-sha256sums.txt\nanamn-sha256sums.txt.sig\ninstall.sh\n{}\n",
                CANON.join("\n")
            ),
        )
        .unwrap();
        let body = dir.join("body.txt");
        fs::write(&body, "release notes\n").unwrap();
        let log = dir.join("gh.log");
        let _ = fs::remove_file(&log);
        Release {
            dir,
            bin,
            assets,
            log,
            body,
        }
    }

    fn files(&self) -> PathBuf {
        self.dir.join("files")
    }

    fn run(&self, args: &[&str]) -> (i32, String, String) {
        let path = format!(
            "{}:{}",
            self.bin.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let out = Command::new("sh")
            .arg("scripts/release.sh")
            .args(args)
            .current_dir(repo_root())
            .env("PATH", path)
            .env("STUB_FILES", self.files())
            .env("STUB_ASSETS", &self.assets)
            .env("STUB_LOG", &self.log)
            .env("STUB_BODY", &self.body)
            .output()
            .expect("run scripts/release.sh");
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    /// Write the release's signed manifest. `installer_hash` is `None` for the
    /// pre-#181 shape (archives only).
    fn write_manifest(&self, installer_hash: Option<&str>) {
        let mut body = String::new();
        for asset in CANON {
            let h = sha256_of(&self.files().join(asset));
            body.push_str(&format!("{h}  {asset}\n"));
        }
        if let Some(h) = installer_hash {
            body.push_str(&format!("{h}  install.sh\n"));
        }
        fs::write(self.files().join("anamn-sha256sums.txt"), body).unwrap();
    }

    fn write_installer(&self, content: &str) {
        fs::write(self.files().join("install.sh"), content).unwrap();
    }

    fn log(&self) -> String {
        fs::read_to_string(&self.log).unwrap_or_default()
    }
}

/// The manifest the release publishes has to cover the installer: whoever
/// serves `install.sh` otherwise controls the pinned key, so a user has no
/// out-of-band value to compare against.
#[test]
fn sums_covers_the_installer_the_release_ships() {
    let r = Release::setup("sums");
    let (code, out, err) = r.run(&["sums", TAG]);
    assert_eq!(code, 0, "sums failed: {err}");
    let want = sha256_of(&repo_root().join("install.sh"));
    assert!(
        out.lines().any(|l| l == format!("{want}  install.sh")),
        "the signed manifest must name install.sh; got:\n{out}"
    );
    for asset in CANON {
        let h = sha256_of(&r.files().join(asset));
        assert!(
            out.lines().any(|l| l == format!("{h}  {asset}")),
            "manifest lost {asset}:\n{out}"
        );
    }
}

/// A stale checkout must not be able to sign one installer and ship another.
#[test]
fn publish_refuses_an_installer_that_does_not_match_its_signed_sum() {
    let r = Release::setup("mismatch");
    let attested = sha256_of(&repo_root().join("install.sh"));
    r.write_manifest(Some(&attested));
    r.write_installer("#!/bin/sh\n# not the attested installer\n");

    let (code, _out, err) = r.run(&["publish", TAG]);
    assert_ne!(code, 0, "publish must refuse a mismatched installer");
    assert!(
        err.contains("install.sh"),
        "the refusal must name the installer: {err}"
    );
    assert!(
        !r.log().contains("--draft=false"),
        "a refused release must stay a draft; gh calls: {}",
        r.log()
    );
}

/// The hole itself: a manifest that says nothing about the installer.
#[test]
fn publish_refuses_a_manifest_without_the_installer_entry() {
    let r = Release::setup("noentry");
    r.write_manifest(None);
    r.write_installer("#!/bin/sh\necho installer\n");

    let (code, _out, err) = r.run(&["publish", TAG]);
    assert_ne!(code, 0, "publish must refuse an uncovered installer");
    assert!(err.contains("install.sh"), "refusal must name it: {err}");
    assert!(!r.log().contains("--draft=false"), "gh calls: {}", r.log());
}

/// When the pair agrees the release goes live, and the entry itself names the
/// hash so a reader can compare without opening the manifest.
#[test]
fn publish_un_drafts_and_names_the_hash_when_the_pair_agrees() {
    let r = Release::setup("agree");
    // The checkout that ran `sums` is the one that shipped this installer.
    r.write_installer("#!/bin/sh\necho installer\n");
    let shipped = sha256_of(&r.files().join("install.sh"));
    r.write_manifest(Some(&shipped));

    let (code, _out, err) = r.run(&["publish", TAG]);
    assert_eq!(code, 0, "publish failed: {err}");
    let log = r.log();
    assert!(log.contains("--draft=false"), "must un-draft: {log}");
    assert!(
        log.contains(&format!("install.sh sha256: {shipped}")),
        "the release entry must name the installer hash: {log}"
    );

    // Running it again must not stack duplicate hash lines.
    let before = log.matches("install.sh sha256:").count();
    let (code2, _o2, e2) = r.run(&["publish", TAG]);
    assert_eq!(code2, 0, "second publish failed: {e2}");
    let after = r.log().matches("install.sh sha256:").count();
    assert_eq!(before, after, "annotation must be idempotent");
    assert_eq!(before, 1, "exactly one annotated entry: {}", r.log());
}
