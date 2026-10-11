//! `anamn update` against a local stub release server (no internet).
//!
//! The stub serves a releases list (with a decoy non-anamn tag first),
//! a tags endpoint, and three files (asset, sums, signature) signed by
//! a throwaway test key. Tampered sums must fail closed. Each command
//! gets env explicitly; temp paths are unique per process + counter.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;

static COUNTER: AtomicU64 = AtomicU64::new(0);
const TAG: &str = "anamn-v9.9.9-1";

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_anamn"))
}

fn tmp_base(tag: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!(
        "anamn-update-{}-{}-{}.d",
        std::process::id(),
        n,
        tag
    ))
}

/// Asset/member names for this host (mirrors the binary's table; the
/// table itself is unit-pinned in update.rs).
fn platform_names() -> (String, String) {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", arch) => (format!("anamn-linux-{arch}.tar.gz"), "anamn".into()),
        ("macos", arch) => (format!("anamn-darwin-{arch}.tar.gz"), "anamn".into()),
        ("windows", "x86_64") => ("anamn-windows-x86_64.zip".into(), "anamn.exe".into()),
        (os, arch) => panic!("no published build for {os}-{arch}"),
    }
}

struct Child {
    code: i32,
    stdout: String,
    stderr: String,
}

fn run(api_base: &str, args: &[&str]) -> Child {
    let out = Command::new(bin())
        .args(args)
        .env("ANAMN_SOURCE_REPO", "test/repo")
        .env("ANAMN_API_BASE", api_base)
        .env_remove("ANAMN_TEST_KEY")
        .env_remove("ANAMN_RELEASE_BASE")
        .env_remove("ANAMN_SUMS_FILE")
        .output()
        .expect("run anamn");
    Child {
        code: out.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out.stdout).to_string(),
        stderr: String::from_utf8_lossy(&out.stderr).to_string(),
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest as _;
    // sha2 0.11's digest no longer implements LowerHex; render it here.
    sha2::Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Removes the dir on drop so a failing assert cannot leak 100MB+
/// stub dirs (each embeds a full binary copy).
struct CleanDir(PathBuf);
impl Drop for CleanDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Stub {
    base: String,
    dir: PathBuf,
    member: String,
}

/// Stub serving `tag` with a signed asset. `tamper` flips a sums byte
/// after signing (signature must then fail closed).
fn stub(tag: &str, tamper: bool) -> Stub {
    use ed25519_dalek::{Signer as _, SigningKey};

    let dir = tmp_base("stub");
    std::fs::create_dir_all(&dir).expect("temp dir");
    let (asset, member) = platform_names();
    // The asset embeds the real binary: smoke `--version` passes and
    // the installed copy provably runs.
    let member_bytes = std::fs::read(bin()).expect("own binary");
    std::fs::write(dir.join(&member), &member_bytes).expect("member");
    let status = Command::new("tar")
        .arg("-czf")
        .arg(dir.join(&asset))
        .arg("-C")
        .arg(&dir)
        .arg(&member)
        .status()
        .expect("system tar packs the asset");
    assert!(status.success());
    let asset_bytes = std::fs::read(dir.join(&asset)).expect("asset bytes");

    let signing = SigningKey::from_bytes(&[42u8; 32]);
    let mut sums_bytes = format!("{}  {asset}\n", sha256_hex(&asset_bytes)).into_bytes();
    let sig_bytes = signing.sign(&sums_bytes).to_bytes().to_vec();
    if tamper {
        sums_bytes[0] ^= 0xff;
    }

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let base = format!("http://{}", listener.local_addr().expect("addr"));
    let tags = serde_json::json!({
        "tag_name": tag,
        "assets": [
            {"name": asset, "browser_download_url": format!("{base}/files/{asset}")},
            {"name": "anamn-sha256sums.txt", "browser_download_url": format!("{base}/files/sums")},
            {"name": "anamn-sha256sums.txt.sig", "browser_download_url": format!("{base}/files/sig")},
        ],
    });
    let list = serde_json::json!([
        {"tag_name": "v9.0.0"},
        {"tag_name": tag},
    ]);
    let mut routes: HashMap<String, (String, Vec<u8>)> = HashMap::new();
    routes.insert(
        "LIST".into(),
        (
            "application/json".into(),
            serde_json::to_vec(&list).unwrap(),
        ),
    );
    routes.insert(
        "TAGS".into(),
        (
            "application/json".into(),
            serde_json::to_vec(&tags).unwrap(),
        ),
    );
    routes.insert(
        format!("/files/{asset}"),
        ("application/octet-stream".into(), asset_bytes),
    );
    routes.insert("/files/sums".into(), ("text/plain".into(), sums_bytes));
    routes.insert(
        "/files/sig".into(),
        ("application/octet-stream".into(), sig_bytes),
    );
    thread::spawn(move || {
        for incoming in listener.incoming().take(16) {
            let mut s = match incoming {
                Ok(s) => s,
                Err(_) => continue,
            };
            let mut req = Vec::new();
            let mut buf = [0u8; 4096];
            while let Ok(n) = s.read(&mut buf) {
                if n == 0 {
                    break;
                }
                req.extend_from_slice(&buf[..n]);
                if req.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            let text = String::from_utf8_lossy(&req);
            let path = text
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("/")
                .to_string();
            let route = if path.starts_with("/repos/test/repo/releases/tags/") {
                routes.get("TAGS")
            } else if path.starts_with("/repos/test/repo/releases") {
                routes.get("LIST")
            } else {
                routes.get(&path)
            };
            match route {
                Some((ctype, body)) => {
                    let _ = write!(
                        s,
                        "HTTP/1.1 200 OK\r\ncontent-type: {ctype}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = s.write_all(body);
                }
                None => {
                    let _ = s.write_all(
                        b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                    );
                }
            }
        }
    });
    Stub { base, dir, member }
}

#[test]
fn check_reports_available_without_downloading() {
    let st = stub(TAG, false);
    let _clean = CleanDir(st.dir.clone());
    let r = run(&st.base, &["update", "--check", "--json"]);
    assert_eq!(r.code, 0, "check: {}", r.stderr);
    let env: serde_json::Value = serde_json::from_str(&r.stdout).expect("envelope");
    assert_eq!(env["data"]["latest"], "9.9.9");
    assert_eq!(env["data"]["update_available"], true);
    assert_eq!(env["data"]["applied"], false);
    let _ = std::fs::remove_dir_all(&st.dir);
}

#[test]
fn check_reports_current_when_releases_match() {
    let st = stub("anamn-v0.2.0-0", false);
    let _clean = CleanDir(st.dir.clone());
    let r = run(&st.base, &["update", "--check"]);
    assert_eq!(r.code, 0, "check: {}", r.stderr);
    assert!(r.stdout.contains("already current"), "got: {}", r.stdout);
    let _ = std::fs::remove_dir_all(&st.dir);
}

#[test]
fn explicit_old_pin_errors_instead_of_noop() {
    let st = stub("anamn-v0.2.0-0", false);
    let _clean = CleanDir(st.dir.clone());
    let r = run(
        &st.base,
        &["update", "--version", "anamn-v0.2.0-0", "--json"],
    );
    assert_ne!(r.code, 0, "old pin must error");
    assert!(r.stdout.contains("not newer"), "got: {}", r.stdout);
    let _ = std::fs::remove_dir_all(&st.dir);
}

#[test]
fn apply_needs_yes() {
    let st = stub(TAG, false);
    let _clean = CleanDir(st.dir.clone());
    let r = run(&st.base, &["update", "--version", TAG, "--json"]);
    assert_ne!(r.code, 0, "must refuse without --yes");
    assert!(r.stdout.contains("--yes"), "got: {}", r.stdout);
    let _ = std::fs::remove_dir_all(&st.dir);
}

/// The stub signs with a throwaway key the binary does not trust:
/// apply must refuse with a signature error and install nothing.
/// (A foreign key is exactly what an attacker serves.) The success
/// path with a trusted key is covered in-module
/// (`stage_installs_signed_asset_end_to_end`), since the production
/// private key must never exist in tests.
#[test]
fn foreign_key_signed_asset_refused() {
    let st = stub(TAG, false);
    let out = tmp_base("out");
    let (_clean_st, _clean_out) = (CleanDir(st.dir.clone()), CleanDir(out.clone()));
    let r = run(
        &st.base,
        &[
            "update",
            "--version",
            TAG,
            "--yes",
            "--dir",
            out.to_str().unwrap(),
            "--json",
        ],
    );
    assert_ne!(r.code, 0, "untrusted key must refuse");
    assert!(
        r.stdout.contains("bad release signature"),
        "got: {}",
        r.stdout
    );
    assert!(!out.join(&st.member).exists(), "nothing must install");
    let _ = std::fs::remove_dir_all(&st.dir);
    let _ = std::fs::remove_dir_all(&out);
}

#[test]
fn tampered_sums_fail_closed() {
    let st = stub(TAG, true);
    let out = tmp_base("out");
    let (_clean_st, _clean_out) = (CleanDir(st.dir.clone()), CleanDir(out.clone()));
    let r = run(
        &st.base,
        &[
            "update",
            "--version",
            TAG,
            "--yes",
            "--dir",
            out.to_str().unwrap(),
        ],
    );
    assert_ne!(r.code, 0, "tampered sums must refuse");
    assert!(
        r.stderr.contains("bad release signature"),
        "got: {}",
        r.stderr
    );
    assert!(!out.join(&st.member).exists(), "nothing must install");
    let _ = std::fs::remove_dir_all(&st.dir);
    let _ = std::fs::remove_dir_all(&out);
}

/// Like `run`, but with `ANAMN_RELEASE_BASE` set (P1b, #191).
fn run_with_release_base(api_base: &str, release_base: &str, args: &[&str]) -> Child {
    let out = Command::new(bin())
        .args(args)
        .env("ANAMN_SOURCE_REPO", "test/repo")
        .env("ANAMN_API_BASE", api_base)
        .env("ANAMN_RELEASE_BASE", release_base)
        .env_remove("ANAMN_TEST_KEY")
        .env_remove("ANAMN_SUMS_FILE")
        .output()
        .expect("run anamn");
    Child {
        code: out.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out.stdout).to_string(),
        stderr: String::from_utf8_lossy(&out.stderr).to_string(),
    }
}

/// P1b (#191): a cleartext non-loopback release base would let an
/// attacker serve the bytes the Ed25519 check then vouches for.
#[test]
fn release_base_refuses_cleartext_non_loopback() {
    let started = std::time::Instant::now();
    let r = run_with_release_base(
        "http://127.0.0.1:9",
        "http://198.51.100.7",
        &["update", "--version", TAG, "--json"],
    );
    let elapsed = started.elapsed();
    assert_ne!(r.code, 0, "cleartext remote base must be refused");
    let env: serde_json::Value = serde_json::from_str(&r.stdout).expect("error envelope");
    assert_eq!(env["error"]["code"], "invalid");
    let msg = env["error"]["message"].as_str().expect("message");
    assert!(msg.contains("ANAMN_RELEASE_BASE"), "names the rule: {msg}");
    assert!(msg.contains("198.51.100.7"), "names the value: {msg}");
    assert!(
        elapsed < std::time::Duration::from_secs(5),
        "fails before any request, took {elapsed:?}"
    );
}

/// Prefix tricks must not smuggle a remote host past the loopback rule.
#[test]
fn release_base_refuses_loopback_prefix_tricks() {
    let r = run_with_release_base(
        "http://127.0.0.1:9",
        "http://127.0.0.1.evil.com",
        &["update", "--version", TAG, "--json"],
    );
    assert_ne!(r.code, 0);
    let env: serde_json::Value = serde_json::from_str(&r.stdout).expect("error envelope");
    let msg = env["error"]["message"].as_str().expect("message");
    assert!(msg.contains("ANAMN_RELEASE_BASE"), "{msg}");
}

/// Loopback stays allowed — a non-regression guard for existing stub
/// workflows (it would also pass without the guard, since the base was
/// previously unchecked); the discriminating cases are the two refusal
/// tests above.
#[test]
fn release_base_allows_loopback() {
    let r = run_with_release_base(
        "http://127.0.0.1:9",
        "http://127.0.0.1:9",
        &["update", "--version", TAG, "--yes", "--json"],
    );
    assert_ne!(r.code, 0);
    let env: serde_json::Value = serde_json::from_str(&r.stdout).expect("error envelope");
    let msg = env["error"]["message"].as_str().expect("message");
    assert!(
        !msg.contains("ANAMN_RELEASE_BASE must be"),
        "loopback is allowed by the rule: {msg}"
    );
    assert!(
        msg.contains("127.0.0.1:9"),
        "it must fail at the download instead: {msg}"
    );
}
