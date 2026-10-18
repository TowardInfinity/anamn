//! The release mirror is shared with another product (`dots`), and a busy
//! sibling can fill a page of the release list with its own tags. Looking up
//! "the newest `anamn-v*`" must therefore keep paging instead of concluding
//! there is no anamn release at all (#252).
//!
//! A throwaway HTTP server stands in for the GitHub API: page 1 is entirely
//! foreign releases, page 2 carries ours. `update --check` downloads nothing,
//! so the assertion is on what it *found*.

mod common;

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Command;

const TAG: &str = "anamn-v9.9.9-1";

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_anamn"))
}

fn tmp_base(tag: &str) -> common::TempPath {
    common::dir(&format!("anamn-update-paging-{tag}"))
}

/// A full page (100 entries, GitHub's maximum) of another product's releases.
fn foreign_page() -> String {
    let items: Vec<String> = (0..100)
        .map(|i| format!(r#"{{"tag_name":"dots-v0.9.{i}"}}"#))
        .collect();
    format!("[{}]", items.join(","))
}

fn our_page() -> String {
    format!(r#"[{{"tag_name":"{TAG}"}}]"#)
}

/// Routes: page 1 foreign-only, page 2 ours, tag detail for ours.
fn serve() -> String {
    serve_pages(foreign_page(), our_page(), TAG)
}

/// Routes: `list1` for page 1, `list2` for page 2, tag detail for `tag`.
fn serve_pages(list1: String, list2: String, tag: &str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let base = format!("http://{}", listener.local_addr().expect("addr"));
    let tags = format!(r#"{{"tag_name":"{tag}","assets":[]}}"#);
    std::thread::spawn(move || {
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
            let body: Option<String> = if path.starts_with("/repos/test/repo/releases/tags/") {
                Some(tags.clone())
            } else if path.starts_with("/repos/test/repo/releases") {
                // Match the query token, not a substring: "per_page=20" would
                // otherwise read as "page=2" and hide the bug this test exists
                // for.
                let page_two = path.split('&').any(|q| q == "page=2") || path.ends_with("?page=2");
                if page_two {
                    Some(list2.clone())
                } else {
                    Some(list1.clone())
                }
            } else {
                None
            };
            match body {
                Some(body) => {
                    let _ = write!(
                        s,
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                }
                None => {
                    let _ = s.write_all(
                        b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                    );
                }
            }
        }
    });
    base
}

#[test]
fn update_looks_past_a_page_of_another_products_releases() {
    let base = serve();
    let db = tmp_base("db");
    let cfg = tmp_base("cfg");
    let out = Command::new(bin())
        .args(["update", "--check", "--json"])
        .env("ANAMN_API_BASE", &base)
        .env("ANAMN_SOURCE_REPO", "test/repo")
        .env("ANAMN_DB", db.join("a.db"))
        .env("XDG_CONFIG_HOME", &cfg)
        .env("ANAMN_KEY", "paging-test-key")
        .output()
        .expect("run anamn update --check");

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "update --check failed (stderr: {stderr}) because a page of foreign releases hid ours; \
         stdout: {stdout}"
    );
    let value: serde_json::Value =
        serde_json::from_str(stdout.trim()).unwrap_or_else(|e| panic!("not JSON ({e}): {stdout}"));
    assert_eq!(
        value["data"]["latest_tag"], TAG,
        "expected the anamn tag from page 2, got: {stdout}"
    );
    assert_eq!(
        value["data"]["update_available"], true,
        "9.9.9 is newer than any built version: {stdout}"
    );
}

/// #387: the API does not list releases newest-version-first (it listed
/// `anamn-v0.9.0-1` before `anamn-v0.10.0-1`), so "latest" is the highest
/// version across every page, compared numerically, then by build suffix;
/// prereleases and drafts never count.
#[test]
fn update_picks_the_highest_version_not_the_first_listed() {
    let mut page1: Vec<String> = (0..96)
        .map(|i| format!(r#"{{"tag_name":"dots-v0.9.{i}"}}"#))
        .collect();
    page1.extend([
        r#"{"tag_name":"anamn-v9.9.0-1"}"#.to_string(),
        r#"{"tag_name":"anamn-v9.10.0-1"}"#.to_string(),
        r#"{"tag_name":"anamn-v99.0.0-1","prerelease":true}"#.to_string(),
        r#"{"tag_name":"anamn-v98.0.0-1","draft":true}"#.to_string(),
    ]);
    let page2 = r#"[{"tag_name":"anamn-v9.10.0-2"},{"tag_name":"anamn-v9.2.0-7"},{"tag_name":"anamn-vbogus"}]"#;
    let want = "anamn-v9.10.0-2";
    let base = serve_pages(format!("[{}]", page1.join(",")), page2.to_string(), want);
    let db = tmp_base("order-db");
    let cfg = tmp_base("order-cfg");
    let out = Command::new(bin())
        .args(["update", "--check", "--json"])
        .env("ANAMN_API_BASE", &base)
        .env("ANAMN_SOURCE_REPO", "test/repo")
        .env("ANAMN_DB", db.join("a.db"))
        .env("XDG_CONFIG_HOME", &cfg)
        .env("ANAMN_KEY", "paging-test-key")
        .output()
        .expect("run anamn update --check");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "stderr: {stderr}; stdout: {stdout}");
    let value: serde_json::Value =
        serde_json::from_str(stdout.trim()).unwrap_or_else(|e| panic!("not JSON ({e}): {stdout}"));
    assert_eq!(value["data"]["latest_tag"], want, "{stdout}");
    assert_eq!(value["data"]["latest"], "9.10.0", "{stdout}");
}
