//! Self-update from signed release artifacts (mirrors install.sh).
//!
//! Flow: resolve tag (latest via API, or `--version`) → download asset,
//! sums, and signature → Ed25519-verify the sums against the pinned
//! trust root (`keys/release.pub`, shared with install.sh) → checksum
//! the asset → extract the single member → smoke-test `new --version`
//! → install. Every step fails closed.
//!
//! Network use is explicit (`update` only); everything else stays
//! offline. Tokens come from `GH_TOKEN`/`GITHUB_TOKEN` env, never argv.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anamn_core::store::Error;
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use ed25519_dalek::{Signature, Verifier, VerifyingKey};

/// Pinned release trust root (vendored copy of the repo-root
/// `keys/release.pub`; a test pins them byte-equal).
const RELEASE_PUB_PEM: &str = include_str!("../keys/release.pub");

/// Public mirror (no auth needed), same default as install.sh.
const DEFAULT_REPO: &str = "TowardInfinity/release";
const GITHUB_API: &str = "https://api.github.com";
const SUMS_NAME: &str = "anamn-sha256sums.txt";

/// SPKI DER prefix for an Ed25519 public key (the 32 key bytes follow).
const SPKI_PREFIX: [u8; 12] = [
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
];

static STAGE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Options for [`run_update`].
pub struct UpdateOptions {
    pub check: bool,
    pub yes: bool,
    pub version: Option<String>,
    pub dir: Option<PathBuf>,
    /// Test override: API base (default [`GITHUB_API`]).
    pub api_base: Option<String>,
    /// Test override: trust-root PEM (default [`RELEASE_PUB_PEM`]).
    pub trust_pem: Option<String>,
}

/// Machine-readable update report (also the `--json` payload).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct UpdateReport {
    pub current: String,
    pub latest_tag: String,
    pub latest: String,
    pub update_available: bool,
    pub applied: bool,
    pub path: Option<String>,
}

/// Update (or check) the running binary. Never touches the store.
pub fn run_update(opts: &UpdateOptions) -> Result<UpdateReport, Error> {
    let current = env!("CARGO_PKG_VERSION").to_string();
    let repo = std::env::var("ANAMN_SOURCE_REPO").unwrap_or_else(|_| DEFAULT_REPO.to_string());

    let target = install_target(opts)?;
    // Fail fast on an unusable override: no network, no staged files.
    let release_base = release_base_override()?;

    let tag = match &opts.version {
        Some(t) => t.clone(),
        None => {
            if release_base.is_some() {
                return Err(Error::Invalid(
                    "update: ANAMN_RELEASE_BASE needs --version (no latest endpoint)".to_string(),
                ));
            }
            latest_tag(&api_base(opts), &repo)?
        }
    };
    let latest = tag_version(&tag)
        .ok_or_else(|| Error::Invalid(format!("update: cannot parse version from tag {tag:?}")))?;
    let current_v = parse_triplet(&current)
        .ok_or_else(|| Error::Invalid(format!("update: cannot parse own version {current:?}")))?;
    let available = latest > current_v;
    let mut report = UpdateReport {
        current: current.clone(),
        latest_tag: tag.clone(),
        latest: format_triplet(latest),
        update_available: available,
        applied: false,
        path: None,
    };
    if !available || opts.check {
        // An explicit pin that resolves to nothing new is a user error,
        // not a quiet no-op. (Check mode still just reports.)
        if opts.version.is_some() && !opts.check {
            return Err(Error::Invalid(format!(
                "update: {} is not newer than current {}",
                tag, current
            )));
        }
        return Ok(report);
    }
    // Externally managed installs must not be replaced in place: each
    // method owns its files (brew cellar, cargo registry metadata).
    // Checked after --check so managed installs can still probe.
    if opts.dir.is_none() {
        match install_method(&target) {
            InstallMethod::Brew => {
                return Err(Error::Invalid(
                    "update: this anamn is managed by Homebrew; run `brew upgrade anamn` instead"
                        .to_string(),
                ));
            }
            InstallMethod::Cargo => {
                return Err(Error::Invalid(
                    "update: this anamn was installed by cargo; run `cargo install anamn` instead"
                        .to_string(),
                ));
            }
            InstallMethod::Standalone => {}
        }
    }
    if !opts.yes {
        return Err(Error::Invalid(
            "update: a newer release is available; re-run with --yes to apply".to_string(),
        ));
    }

    if opts.dir.is_none() {
        let current =
            std::env::current_exe().map_err(|e| Error::Invalid(format!("update: {e}")))?;
        ensure_running(&target, &current)?;
    }
    let stage = stage_dir()?;
    let path = apply_update(opts, &repo, &tag, &stage, &target).inspect_err(|_| {
        eprintln!("anamn: update failed, stage kept at {}", stage.display());
    })?;
    report.applied = true;
    report.path = Some(path.display().to_string());
    let _ = std::fs::remove_dir_all(&stage);
    Ok(report)
}

/// Where the new binary lands: `--dir DIR` installs `DIR/anamn` (an
/// explicit request for a fresh copy); otherwise the running binary
/// itself, with symlinks resolved.
fn install_target(opts: &UpdateOptions) -> Result<PathBuf, Error> {
    if let Some(dir) = &opts.dir {
        std::fs::create_dir_all(dir).map_err(Error::from)?;
        return Ok(dir.join(bin_name()));
    }
    let current = std::env::current_exe().map_err(|e| Error::Invalid(format!("update: {e}")))?;
    running_target(&current)
}

/// The file an in-place update may replace: `current` with every
/// symlink resolved. A symlink such as `~/bin/anamn -> /opt/anamn/anamn`
/// stays a symlink and the file it points at is replaced, so the link
/// keeps working and no second copy appears. The install is never
/// derived from the file name (`anamn.bin` behind an `anamn` wrapper
/// script is replaced as `anamn.bin`, the wrapper is untouched, #339).
fn running_target(current: &Path) -> Result<PathBuf, Error> {
    std::fs::canonicalize(current).map_err(|e| {
        Error::Invalid(format!(
            "update: cannot resolve running binary {}: {e}",
            current.display()
        ))
    })
}

/// Refuse any in-place install whose target is not the running
/// executable (after resolving symlinks), naming both paths.
fn ensure_running(target: &Path, current: &Path) -> Result<(), Error> {
    let resolved = running_target(current)?;
    if target != resolved {
        return Err(Error::Invalid(format!(
            "update: refusing to write {}: it is not the running executable {}",
            target.display(),
            resolved.display()
        )));
    }
    Ok(())
}

/// How this binary was installed: each method owns its files, so
/// `update` only self-replaces [`InstallMethod::Standalone`] (script
/// installs into `~/.local/bin` or `--dir`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallMethod {
    Brew,
    Cargo,
    Standalone,
}

impl InstallMethod {
    pub fn name(&self) -> &'static str {
        match self {
            InstallMethod::Brew => "brew",
            InstallMethod::Cargo => "cargo",
            InstallMethod::Standalone => "script",
        }
    }
}

/// Classify the running binary by path: a `Cellar` component means
/// Homebrew (current_exe resolves the prefix symlink into the
/// cellar); `$CARGO_HOME/bin` or `~/.cargo/bin` means cargo. Anything
/// else is a script install we own.
pub fn install_method(path: &Path) -> InstallMethod {
    if path
        .components()
        .any(|c| c.as_os_str().eq_ignore_ascii_case("Cellar"))
    {
        return InstallMethod::Brew;
    }
    if let Some(parent) = path.parent()
        && parent.file_name().map(|n| n == "bin").unwrap_or(false)
    {
        let home_cargo = parent
            .parent()
            .map(|g| g.ends_with(".cargo"))
            .unwrap_or(false);
        let cargo_home = std::env::var("CARGO_HOME")
            .map(PathBuf::from)
            .map(|h| h.join("bin") == parent)
            .unwrap_or(false);
        if home_cargo || cargo_home {
            return InstallMethod::Cargo;
        }
    }
    InstallMethod::Standalone
}

fn bin_name() -> &'static str {
    if cfg!(windows) { "anamn.exe" } else { "anamn" }
}

/// `(asset, member)` for this platform, matching install.sh publishing.
/// Every platform listed here has a canonical asset; a test pins this table
/// against `release.sh`'s CANON so the two cannot drift (#92, #188).
fn platform_asset() -> Result<(&'static str, &'static str), Error> {
    asset_names(std::env::consts::OS, std::env::consts::ARCH)
}

/// Testable core of [`platform_asset`].
#[doc(hidden)]
pub fn asset_names(os: &str, arch: &str) -> Result<(&'static str, &'static str), Error> {
    match (os, arch) {
        ("linux", "aarch64") => Ok(("anamn-linux-aarch64.tar.gz", "anamn")),
        ("linux", "x86_64") => Ok(("anamn-linux-x86_64.tar.gz", "anamn")),
        ("macos", "aarch64") => Ok(("anamn-darwin-aarch64.tar.gz", "anamn")),
        ("macos", "x86_64") => Ok(("anamn-darwin-x86_64.tar.gz", "anamn")),
        ("windows", "x86_64") => Ok(("anamn-windows-x86_64.zip", "anamn.exe")),
        _ => Err(Error::Invalid(format!(
            "update: no published build for {os}-{arch}"
        ))),
    }
}

fn api_base(opts: &UpdateOptions) -> String {
    if let Some(base) = &opts.api_base {
        return base.clone();
    }
    // Mirror/test override (install.sh parity for repos; base for stubs).
    if let Ok(base) = std::env::var("ANAMN_API_BASE")
        && !base.trim().is_empty()
    {
        return base;
    }
    GITHUB_API.to_string()
}

/// GitHub's maximum page size. Asking for less wastes requests and hands a
/// busy sibling product the ability to hide our releases behind its own.
const RELEASES_PER_PAGE: usize = 100;
/// Bound on the walk: either product would need 300 releases newer than ours
/// to exhaust this, and an unbounded loop against a remote API is worse.
const RELEASE_PAGES: usize = 3;

/// Latest `anamn-v*` mirror tag. The mirror repo also hosts other products,
/// so `/latest` (newest by date, any product) is wrong: scan releases for
/// ours instead, following pages, because one product's releases can fill an
/// entire page (#252).
fn latest_tag(api_base: &str, repo: &str) -> Result<String, Error> {
    // The API does not list releases newest-version-first (it put
    // anamn-v0.9.0-1 ahead of anamn-v0.10.0-1), so take the highest version
    // across every page, never the first one listed (#387).
    let mut best: Option<((u64, u64, u64), u64, String)> = None;
    for page in 1..=RELEASE_PAGES {
        let url =
            format!("{api_base}/repos/{repo}/releases?per_page={RELEASES_PER_PAGE}&page={page}");
        let value = get_json(&url)?;
        let releases = value
            .as_array()
            .ok_or_else(|| Error::Invalid("update: releases list is not an array".to_string()))?;
        for r in releases {
            if r["draft"].as_bool() == Some(true) || r["prerelease"].as_bool() == Some(true) {
                continue;
            }
            let Some(tag) = r["tag_name"].as_str() else {
                continue;
            };
            let Some(version) = tag_version(tag) else {
                continue;
            };
            let key = (version, tag_build(tag));
            if best.as_ref().is_none_or(|(v, n, _)| key > (*v, *n)) {
                best = Some((key.0, key.1, tag.to_string()));
            }
        }
        if releases.len() < RELEASES_PER_PAGE {
            break; // a short page means there is nothing older to scan
        }
    }
    best.map(|(_, _, tag)| tag)
        .ok_or_else(|| Error::Invalid("update: no anamn-v release found".to_string()))
}

/// The `-N` build suffix of a mirror tag (`anamn-v0.10.0-2` → 2), 0 if none.
fn tag_build(tag: &str) -> u64 {
    tag.rsplit_once('-')
        .and_then(|(v, n)| v.contains('.').then(|| n.parse().ok()).flatten())
        .unwrap_or(0)
}

/// Download URLs for the release files: from the API asset list, or
/// from `ANAMN_RELEASE_BASE` when set (with `--version`).
fn file_urls(
    opts: &UpdateOptions,
    repo: &str,
    tag: &str,
    names: &[&str],
) -> Result<Vec<String>, Error> {
    if let Some(base) = release_base_override()? {
        return Ok(names.iter().map(|n| format!("{base}/{n}")).collect());
    }
    let url = format!("{}/repos/{repo}/releases/tags/{tag}", api_base(opts));
    let value = get_json(&url)?;
    let assets = value["assets"]
        .as_array()
        .ok_or_else(|| Error::Invalid(format!("update: release {tag} lists no assets")))?;
    names
        .iter()
        .map(|want| {
            assets
                .iter()
                .filter(|a| a["name"].as_str() == Some(want))
                .find_map(|a| a["browser_download_url"].as_str().map(str::to_string))
                .ok_or_else(|| Error::Invalid(format!("update: release {tag} has no asset {want}")))
        })
        .collect()
}

/// `ANAMN_RELEASE_BASE` override, validated like a mailbox URL: `https://`
/// always, `http://` only for an exact-loopback host. The download path
/// must be at least as strict as sync — otherwise the Ed25519 check is a
/// signature over attacker-controlled bytes fetched in the clear.
fn release_base_override() -> Result<Option<String>, Error> {
    let Ok(raw) = std::env::var("ANAMN_RELEASE_BASE") else {
        return Ok(None);
    };
    let base = raw.trim().trim_end_matches('/').to_string();
    if !anamn_sync::tls_or_loopback(&base) {
        return Err(Error::Invalid(format!(
            "update: ANAMN_RELEASE_BASE must be https:// or an exact-loopback http:// URL (got {raw:?}); prefix tricks and other schemes are refused"
        )));
    }
    Ok(Some(base))
}

/// True only for canonical GitHub hosts. A token must never be attached
/// to a user-supplied mirror (`ANAMN_RELEASE_BASE`/`ANAMN_API_BASE`).
fn is_canonical_gh_host(url: &str) -> bool {
    let rest = match url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
    {
        Some(rest) => rest,
        None => return false,
    };
    if rest.contains('@') {
        return false;
    }
    let hostport = rest.split('/').next().unwrap_or("");
    let host = if let Some(inner) = hostport.strip_prefix('[') {
        inner.split(']').next().unwrap_or("")
    } else {
        hostport.split(':').next().unwrap_or("")
    };
    host == "github.com"
        || host.ends_with(".github.com")
        || host == "githubusercontent.com"
        || host.ends_with(".githubusercontent.com")
}

/// Update agent factory: `timeout_global` covers the whole request, so
/// the API calls get 30s and a single artifact download 120s.
fn update_agent(timeout: std::time::Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .user_agent(concat!("anamn-update/", env!("CARGO_PKG_VERSION")))
        // ureq 2 without env-proxy ignored proxies; keep that contract.
        .proxy(None)
        .timeout_global(Some(timeout))
        .build()
        .into()
}

fn auth_header(
    req: ureq::RequestBuilder<ureq::typestate::WithoutBody>,
    url: &str,
) -> ureq::RequestBuilder<ureq::typestate::WithoutBody> {
    if !is_canonical_gh_host(url) {
        return req;
    }
    match std::env::var("GH_TOKEN").or_else(|_| std::env::var("GITHUB_TOKEN")) {
        Ok(t) if !t.trim().is_empty() => {
            req.header("Authorization", &format!("Bearer {}", t.trim()))
        }
        _ => req,
    }
}

fn get_json(url: &str) -> Result<serde_json::Value, Error> {
    let mut resp = auth_header(
        update_agent(std::time::Duration::from_secs(30))
            .get(url)
            .header("Accept", "application/vnd.github+json"),
        url,
    )
    .call()
    .map_err(|e| Error::Invalid(format!("update: GET {url}: {e}")))?;
    resp.body_mut()
        .read_json()
        .map_err(|e| Error::Invalid(format!("update: bad json from {url}: {e}")))
}
/// Hard cap on a single downloaded file: a hostile mirror must not
/// OOM us before signature verification runs.
const MAX_DOWNLOAD_BYTES: u64 = 64 * 1024 * 1024;

fn download(url: &str) -> Result<Vec<u8>, Error> {
    let mut resp = auth_header(
        update_agent(std::time::Duration::from_secs(120)).get(url),
        url,
    )
    .call()
    .map_err(|e| Error::Invalid(format!("update: download {url}: {e}")))?;
    let bytes = resp
        .body_mut()
        .with_config()
        .limit(MAX_DOWNLOAD_BYTES + 1)
        .read_to_vec()
        .map_err(|e| match e {
            // The limit itself raises; keep the message the pre-bump
            // reader produced instead of ureq's internal text.
            ureq::Error::BodyExceedsLimit(_) => {
                Error::Invalid(format!("update: {url} exceeds {MAX_DOWNLOAD_BYTES} bytes"))
            }
            other => Error::Invalid(format!("update: read {url}: {other}")),
        })?;
    if bytes.len() as u64 > MAX_DOWNLOAD_BYTES {
        return Err(Error::Invalid(format!(
            "update: {url} exceeds {MAX_DOWNLOAD_BYTES} bytes"
        )));
    }
    Ok(bytes)
}

/// Parse `anamn-v0.2.0-1` (mirror tag) to `(0, 2, 0)`. Only a numeric
/// `-N` mirror suffix is stripped: `anamn-v1.2.3-rc1` is not a release
/// and must not parse (explicit pins of it error instead of
/// installing a prerelease under a release version).
fn tag_version(tag: &str) -> Option<(u64, u64, u64)> {
    let rest = tag.strip_prefix("anamn-v")?;
    let dotted = match rest.rsplit_once('-') {
        Some((v, sfx)) if v.contains('.') && sfx.chars().all(|c| c.is_ascii_digit()) => v,
        _ => rest,
    };
    parse_triplet(dotted)
}
fn parse_triplet(s: &str) -> Option<(u64, u64, u64)> {
    let mut it = s.split('.');
    let (a, b, c) = (it.next()?, it.next()?, it.next()?);
    if it.next().is_some() {
        return None;
    }
    Some((a.parse().ok()?, b.parse().ok()?, c.parse().ok()?))
}

fn format_triplet((a, b, c): (u64, u64, u64)) -> String {
    format!("{a}.{b}.{c}")
}

/// Trust root: raw 32 bytes out of the SPKI PEM (fixed 12-byte prefix).
fn trust_root(pem: &str) -> Result<VerifyingKey, Error> {
    let b64: String = pem
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("-----"))
        .collect();
    let der = B64
        .decode(&b64)
        .map_err(|e| Error::Invalid(format!("update: bad trust-root PEM: {e}")))?;
    if der.len() != SPKI_PREFIX.len() + 32 || der[..SPKI_PREFIX.len()] != SPKI_PREFIX {
        return Err(Error::Invalid(
            "update: trust root is not an Ed25519 SPKI key".to_string(),
        ));
    }
    VerifyingKey::from_bytes(
        der[SPKI_PREFIX.len()..]
            .try_into()
            .map_err(|_| Error::Invalid("update: bad trust-root length".to_string()))?,
    )
    .map_err(|e| Error::Invalid(format!("update: bad trust root: {e}")))
}

/// Ed25519-verify the sums file (raw 64-byte `.sig`, like install.sh).
fn verify_sums(sums: &[u8], sig: &[u8], pem: &str) -> Result<(), Error> {
    let key = trust_root(pem)?;
    let sig: [u8; 64] = sig
        .try_into()
        .map_err(|_| Error::Invalid(format!("update: bad signature length {}", sig.len())))?;
    key.verify(sums, &Signature::from_bytes(&sig))
        .map_err(|_| Error::Invalid("update: bad release signature".to_string()))
}

/// `hex  name` lookup for `asset` (same rule as install.sh).
fn sums_lookup(sums: &[u8], asset: &str) -> Result<String, Error> {
    let text = std::str::from_utf8(sums)
        .map_err(|_| Error::Invalid("update: sums file is not UTF-8".to_string()))?;
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        match (parts.next(), parts.next()) {
            (Some(hex), Some(name)) if name == asset => return Ok(hex.to_string()),
            _ => {}
        }
    }
    Err(Error::Invalid(format!(
        "update: no checksum entry for {asset}"
    )))
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest as _;
    // sha2 0.11's digest no longer implements LowerHex; render it here.
    sha2::Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn stage_dir() -> Result<PathBuf, Error> {
    let n = STAGE_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("anamn-update-{}-{}.d", std::process::id(), n));
    std::fs::create_dir_all(&dir).map_err(Error::from)?;
    Ok(dir)
}

fn apply_update(
    opts: &UpdateOptions,
    repo: &str,
    tag: &str,
    stage: &Path,
    target: &Path,
) -> Result<PathBuf, Error> {
    let (asset, member) = platform_asset()?;
    let sums_name = std::env::var("ANAMN_SUMS_FILE").unwrap_or_else(|_| SUMS_NAME.to_string());
    let urls = file_urls(
        opts,
        repo,
        tag,
        &[asset, &sums_name, &format!("{sums_name}.sig")],
    )?;
    eprintln!("anamn: downloading release {tag} ({asset})...");
    let asset_bytes = download(&urls[0])?;
    eprintln!("anamn: downloading checksums and signature...");
    let sums_bytes = download(&urls[1])?;
    let sig_bytes = download(&urls[2])?;
    eprintln!("anamn: verifying Ed25519 signature and sha256 checksum...");
    let pem = opts
        .trust_pem
        .clone()
        .unwrap_or_else(|| RELEASE_PUB_PEM.to_string());
    install_from_stage(
        &pem,
        asset,
        member,
        &asset_bytes,
        &sums_bytes,
        &sig_bytes,
        stage,
        target,
    )
}

/// Verify and install already-fetched stage bytes. Split from
/// [`apply_update`] so tests can drive the whole trust chain without
/// a network: signature → checksum → extract → smoke → install.
#[allow(clippy::too_many_arguments)]
fn install_from_stage(
    pem: &str,
    asset: &str,
    member: &str,
    asset_bytes: &[u8],
    sums_bytes: &[u8],
    sig_bytes: &[u8],
    stage: &Path,
    target: &Path,
) -> Result<PathBuf, Error> {
    verify_sums(sums_bytes, sig_bytes, pem)?;
    let want = sums_lookup(sums_bytes, asset)?;
    if sha256_hex(asset_bytes) != want.to_ascii_lowercase() {
        return Err(Error::Invalid(format!(
            "update: checksum mismatch for {asset}"
        )));
    }
    let staged = extract_member(asset_bytes, asset, member, stage)?;
    smoke_version(&staged)?;
    eprintln!("anamn: installing new binary into {}...", target.display());
    install_binary(&staged, target)
}

/// Extract the single expected member; refuse symlinks. `tar` reads
/// tar.gz everywhere and zip on Windows (bsdtar); `unzip` is the
/// Windows fallback, mirroring install.sh.
fn extract_member(
    asset_bytes: &[u8],
    asset: &str,
    member: &str,
    stage: &Path,
) -> Result<PathBuf, Error> {
    let asset_path = stage.join(asset);
    anamn_core::fs::write_private_file(&asset_path, asset_bytes)?;
    let mut tried = Vec::new();
    let tar_ok = std::process::Command::new("tar")
        .arg("-xf")
        .arg(&asset_path)
        .arg("-C")
        .arg(stage)
        .arg(member)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !tar_ok {
        tried.push("tar");
    }
    if !tar_ok && cfg!(windows) {
        let unzip_ok = std::process::Command::new("unzip")
            .arg("-q")
            .arg("-j")
            .arg(&asset_path)
            .arg(member)
            .arg("-d")
            .arg(stage)
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !unzip_ok {
            tried.push("unzip");
        } else {
            return checked_member(stage, member);
        }
    }
    if !tar_ok {
        return Err(Error::Invalid(format!(
            "update: cannot extract {member} (tried {})",
            tried.join(", ")
        )));
    }
    checked_member(stage, member)
}

fn checked_member(stage: &Path, member: &str) -> Result<PathBuf, Error> {
    let path = stage.join(member);
    let meta = std::fs::symlink_metadata(&path)
        .map_err(|_| Error::Invalid(format!("update: {member} missing from asset")))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(Error::Invalid(format!(
            "update: unexpected {member} member in asset"
        )));
    }
    Ok(path)
}

/// The new binary must at least report a version before it replaces us.
fn smoke_version(bin: &Path) -> Result<(), Error> {
    let out = std::process::Command::new(bin)
        .arg("--version")
        .output()
        .map_err(|e| Error::Invalid(format!("update: cannot run new binary: {e}")))?;
    if !out.status.success() {
        return Err(Error::Invalid(
            "update: new binary failed --version".to_string(),
        ));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    if !text.trim_start().starts_with("anamn ") {
        return Err(Error::Invalid(format!(
            "update: unexpected --version output: {text:?}"
        )));
    }
    Ok(())
}

/// Install over `target` with rollback. `--dir` targets land directly;
/// self-replace keeps a backup until the new binary is in place.
/// Move `src` onto `dst`, falling back to copy+remove when the two live
/// on different filesystems. Plain `rename` fails with EXDEV there —
/// exactly the `anamn update` layout where the stage sits under TMPDIR
/// and the target under ~/.local/bin on another mount (seen on macOS).
/// `std::fs::copy` preserves the permission bits set above, so the
/// 0755 staged binary stays executable through the fallback path.
fn rename_or_copy(src: &Path, dst: &Path) -> std::io::Result<()> {
    match std::fs::rename(src, dst) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::CrossesDevices => {
            std::fs::copy(src, dst)?;
            std::fs::remove_file(src)?;
            Ok(())
        }
        Err(e) => Err(e),
    }
}
fn install_binary(staged: &Path, target: &Path) -> Result<PathBuf, Error> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(staged)
            .map_err(Error::from)?
            .permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(staged, perms).map_err(Error::from)?;
    }
    if let Some(parent) = target.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(Error::from)?;
    }
    let replacing_self = std::env::current_exe()
        .and_then(std::fs::canonicalize)
        .map(|cur| cur == *target)
        .unwrap_or(false);
    if !replacing_self {
        rename_or_copy(staged, target).map_err(Error::from)?;
        return Ok(target.to_path_buf());
    }
    // Windows cannot overwrite a running exe: rotate through .old.
    #[cfg(windows)]
    {
        let old = target.with_extension("old.exe");
        let _ = std::fs::remove_file(&old);
        std::fs::rename(target, &old).map_err(Error::from)?;
        if let Err(e) = rename_or_copy(staged, target) {
            let _ = std::fs::rename(&old, target);
            return Err(Error::from(e));
        }
        let _ = std::fs::remove_file(&old);
        return Ok(target.to_path_buf());
    }
    #[cfg(not(windows))]
    {
        // Append, never replace the extension: `anamn.bin` backs up as
        // `anamn.bin.bak`, not `anamn.bak`.
        let mut bak_name = target.as_os_str().to_os_string();
        bak_name.push(".bak");
        let bak = PathBuf::from(bak_name);
        std::fs::rename(target, &bak).map_err(Error::from)?;
        if let Err(e) = rename_or_copy(staged, target) {
            let _ = std::fs::rename(&bak, target);
            return Err(Error::from(e));
        }
        let _ = std::fs::remove_file(&bak);
        Ok(target.to_path_buf())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// P1b (#191): the bearer is attached only to canonical GitHub hosts,
    /// so an `ANAMN_RELEASE_BASE`/`ANAMN_API_BASE` override never sees it.
    #[test]
    fn bearer_scope_is_canonical_github_only() {
        assert!(is_canonical_gh_host("https://api.github.com/repos/x/y"));
        assert!(is_canonical_gh_host("https://github.com/x/y/releases"));
        assert!(is_canonical_gh_host(
            "https://objects.githubusercontent.com/x"
        ));
        assert!(!is_canonical_gh_host("https://github.evil.com/x"));
        assert!(!is_canonical_gh_host("http://127.0.0.1:8080/files/x"));
        assert!(!is_canonical_gh_host("https://evil.com/github.com/x"));
        assert!(!is_canonical_gh_host("https://user@github.com/x"));
        assert!(!is_canonical_gh_host("file:///tmp/x"));
    }

    /// #92/#188: every platform the updater knows about must be in
    /// `release.sh`'s canonical set, and every canonical asset must map
    /// back to a platform. Before this, `publish` required only three
    /// archives while `update` mapped five, so Intel users got "no asset".
    #[test]
    fn platform_table_matches_the_canonical_release_set() {
        let script = include_str!("../../../scripts/release.sh");
        let canon = script
            .lines()
            .find(|l| l.starts_with("CANON="))
            .expect("release.sh declares CANON");
        let listed: Vec<&str> = canon
            .trim_start_matches("CANON=")
            .trim()
            .trim_matches('"')
            .split_whitespace()
            .collect();
        for (os, arch) in [
            ("linux", "aarch64"),
            ("linux", "x86_64"),
            ("macos", "aarch64"),
            ("macos", "x86_64"),
            ("windows", "x86_64"),
        ] {
            let (asset, _) = asset_names(os, arch).expect("published platform");
            assert!(
                listed.contains(&asset),
                "CANON is missing {asset} ({os}-{arch})"
            );
        }
        for token in listed {
            let mapped = ["linux", "macos", "windows"].iter().any(|os| {
                ["aarch64", "x86_64"]
                    .iter()
                    .any(|arch| asset_names(os, arch).ok().map(|(a, _)| a) == Some(token))
            });
            assert!(mapped, "CANON has an asset no platform maps to: {token}");
        }
    }

    #[test]
    fn mirror_tags_parse() {
        assert_eq!(tag_version("anamn-v0.2.0-1"), Some((0, 2, 0)));
        assert_eq!(tag_version("anamn-v1.10.3-12"), Some((1, 10, 3)));
        assert_eq!(tag_version("anamn-v0.1.0"), Some((0, 1, 0)));
        assert_eq!(tag_version("anamn-v1.2.3-rc1"), None);
        assert_eq!(tag_version("v0.2.0"), None);
        assert_eq!(tag_version("anamn-v0.2-1"), None);
        assert_eq!(tag_version("anamn-v0.2.x-1"), None);
    }
    #[test]
    fn triplets_order_numerically() {
        assert!(parse_triplet("0.10.0") > parse_triplet("0.9.9"));
        assert_eq!(parse_triplet("1.2"), None);
        assert_eq!(parse_triplet("1.2.3.4"), None);
    }

    #[test]
    fn baked_trust_root_parses() {
        // Guards against key-file corruption: must stay a valid key.
        assert!(trust_root(RELEASE_PUB_PEM).is_ok());
        assert!(trust_root("-----BEGIN PUBLIC KEY-----\nAAAA\n-----END PUBLIC KEY-----").is_err());
    }

    #[test]
    fn vendored_key_matches_root() {
        // The crate copy must never drift from the repo trust root.
        // Packaged tarballs lack the root file: nothing to compare there.
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../keys/release.pub");
        let Ok(root_pem) = std::fs::read_to_string(&root) else {
            return;
        };
        assert_eq!(root_pem, RELEASE_PUB_PEM);
    }

    #[test]
    fn install_methods_classified_by_path() {
        use InstallMethod::{Brew, Cargo, Standalone};
        assert_eq!(
            install_method(Path::new("/opt/homebrew/Cellar/anamn/0.1.0/bin/anamn")),
            Brew
        );
        assert_eq!(
            install_method(Path::new(
                "/home/linuxbrew/.linuxbrew/Cellar/anamn/0.1.0/bin/anamn"
            )),
            Brew
        );
        assert_eq!(install_method(Path::new("/home/u/.cargo/bin/anamn")), Cargo);
        assert_eq!(
            install_method(Path::new("/Users/a/.local/bin/anamn")),
            Standalone
        );
        assert_eq!(
            install_method(Path::new("C:\\tools\\anamn\\anamn.exe")),
            Standalone
        );
    }

    /// P-dep2c: the hand-rolled hex render must match install.sh's
    /// `sha256sum` format exactly (64 lowercase, zero-padded chars).
    #[test]
    fn sha256_hex_matches_install_sh_format() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn sums_lookup_matches_install_rule() {
        let sums = b"abc123  anamn-linux-aarch64.tar.gz\ndef456  other.txt\n";
        assert_eq!(
            sums_lookup(sums, "anamn-linux-aarch64.tar.gz").unwrap(),
            "abc123"
        );
        assert!(sums_lookup(sums, "anamn-linux-aarch64.tar").is_err());
    }

    #[test]
    fn asset_table_matches_install_sh() {
        assert_eq!(
            asset_names("linux", "aarch64").unwrap(),
            ("anamn-linux-aarch64.tar.gz", "anamn")
        );
        assert_eq!(
            asset_names("macos", "aarch64").unwrap(),
            ("anamn-darwin-aarch64.tar.gz", "anamn")
        );
        assert_eq!(
            asset_names("windows", "x86_64").unwrap(),
            ("anamn-windows-x86_64.zip", "anamn.exe")
        );
        assert!(asset_names("windows", "aarch64").is_err());
        assert!(asset_names("freebsd", "x86_64").is_err());
    }

    /// Compatibility (P-dep2c, #211): a detached release signature
    /// produced by ed25519-dalek 2.x must still verify after the 3.x
    /// bump. The bytes below were produced with ed25519-dalek 2.2.0 from
    /// the fixed test key `[42u8; 32]`; only the verifier changed.
    #[cfg(unix)]
    #[test]
    fn v2_signed_sums_still_verify_after_the_major_bump() {
        use ed25519_dalek::SigningKey;
        const SIG_HEX: &str = "004f961c008722a52bf462260cc7e4716f01cab4878ea70f3e416d564df476e2b2e61996b864286cdb628b3f6c24ccf6d9d56bedc7cd2d16c1d942144a2e7b0b";
        let sums = b"deadbeef  anamn-linux-aarch64.tar.gz\n";
        let sig: Vec<u8> = (0..64)
            .map(|i| u8::from_str_radix(&SIG_HEX[i * 2..i * 2 + 2], 16).expect("hex"))
            .collect();
        let key = SigningKey::from_bytes(&[42u8; 32]);
        let pem = test_pem(&key.verifying_key());
        verify_sums(sums, &sig, &pem).expect("a pre-bump signature must still verify");
        // The check is real, not vacuous: a flipped byte must fail.
        let mut bad = sig.clone();
        bad[0] ^= 0xff;
        assert!(verify_sums(sums, &bad, &pem).is_err());
    }

    /// Test-only SPKI PEM builder (mirrors [`trust_root`] parsing).
    #[cfg(unix)]
    fn test_pem(key: &VerifyingKey) -> String {
        let mut der = SPKI_PREFIX.to_vec();
        der.extend_from_slice(key.as_bytes());
        let b64 = B64.encode(&der);
        format!("-----BEGIN PUBLIC KEY-----\n{b64}\n-----END PUBLIC KEY-----\n")
    }

    /// Whole trust chain without a network: sign → verify → checksum
    /// → tar extract → smoke → install. Needs system `tar` (as does
    /// the real path).
    #[cfg(unix)]
    #[test]
    fn stage_installs_signed_asset_end_to_end() {
        use ed25519_dalek::{Signer, SigningKey};

        let dir = std::env::temp_dir().join(format!(
            "anamn-update-unit-{}-{}.d",
            std::process::id(),
            "stage"
        ));
        std::fs::create_dir_all(&dir).unwrap();
        // Fake member binary: reports a version, exits 0.
        let member_path = dir.join("anamn");
        std::fs::write(&member_path, "#!/bin/sh\necho 'anamn 9.9.9-test'\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut p = std::fs::metadata(&member_path).unwrap().permissions();
            p.set_mode(0o755);
            std::fs::set_permissions(&member_path, p).unwrap();
        }
        let asset = "anamn-test.tar.gz";
        let status = std::process::Command::new("tar")
            .arg("-czf")
            .arg(dir.join(asset))
            .arg("-C")
            .arg(&dir)
            .arg("anamn")
            .status()
            .expect("system tar packs the asset");
        assert!(status.success());
        let asset_bytes = std::fs::read(dir.join(asset)).unwrap();

        let signing = SigningKey::from_bytes(&[42u8; 32]);
        let sums = format!("{}  {asset}\n", sha256_hex(&asset_bytes));
        let sig = signing.sign(sums.as_bytes()).to_bytes().to_vec();

        let stage = dir.join("stage");
        std::fs::create_dir_all(&stage).unwrap();
        let target = dir.join("out").join("anamn");
        let installed = install_from_stage(
            &test_pem(&signing.verifying_key()),
            asset,
            "anamn",
            &asset_bytes,
            sums.as_bytes(),
            &sig,
            &stage,
            &target,
        )
        .expect("signed stage installs");
        assert_eq!(installed, target);
        let out = std::process::Command::new(&target)
            .arg("--version")
            .output()
            .expect("run installed");
        assert!(out.status.success());
        assert!(String::from_utf8_lossy(&out.stdout).contains("anamn 9.9.9-test"));

        // Tampered sums fail closed: same bytes, flipped digest line.
        let bad_sums = format!("{}  {asset}\n", "0".repeat(64));
        let err = install_from_stage(
            &test_pem(&signing.verifying_key()),
            asset,
            "anamn",
            &asset_bytes,
            bad_sums.as_bytes(),
            &sig,
            &stage,
            &dir.join("out2").join("anamn"),
        )
        .expect_err("tampered sums must refuse");
        assert!(matches!(err, Error::Invalid(_)));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// EXDEV regression (macOS `anamn update` failure): stage on one
    /// filesystem, target on another. `/dev/shm` is tmpfs while the
    /// temp dir is disk-backed on Linux CI, so a plain `rename`
    /// across them fails with CrossesDevices and only the copy
    /// fallback can succeed. Skips where `/dev/shm` is absent
    /// (e.g. macOS) or unwritable.
    #[cfg(unix)]
    #[test]
    fn rename_or_copy_survives_cross_device_move() {
        let shm = std::path::Path::new("/dev/shm");
        if !shm.is_dir() {
            return;
        }
        let src = shm.join(format!("anamn-xdev-src-{}", std::process::id()));
        let _ = std::fs::remove_file(&src);
        if std::fs::write(&src, b"cross-device-payload").is_err() {
            return;
        }
        let dst_dir = std::env::temp_dir().join(format!("anamn-xdev-{}-d", std::process::id()));
        let _ = std::fs::create_dir_all(&dst_dir);
        let dst = dst_dir.join("moved");
        let _ = std::fs::remove_file(&dst);
        rename_or_copy(&src, &dst).expect("cross-device move must succeed via copy fallback");
        assert_eq!(std::fs::read(&dst).unwrap(), b"cross-device-payload");
        assert!(!src.exists(), "source removed after copy fallback");
        let _ = std::fs::remove_file(&dst);
        let _ = std::fs::remove_dir(&dst_dir);
    }

    /// Signed one-member asset: (asset name, bytes, trust PEM, sums ++ sig).
    #[cfg(unix)]
    fn signed_fixture(dir: &Path) -> (String, Vec<u8>, String, Vec<u8>) {
        use ed25519_dalek::{Signer, SigningKey};
        use std::os::unix::fs::PermissionsExt;
        let member = dir.join("anamn");
        std::fs::write(&member, "#!/bin/sh\necho 'anamn 9.9.9-test'\n").unwrap();
        let mut p = std::fs::metadata(&member).unwrap().permissions();
        p.set_mode(0o755);
        std::fs::set_permissions(&member, p).unwrap();
        let asset = "anamn-test.tar.gz";
        let ok = std::process::Command::new("tar")
            .arg("-czf")
            .arg(dir.join(asset))
            .arg("-C")
            .arg(dir)
            .arg("anamn")
            .status()
            .expect("system tar")
            .success();
        assert!(ok);
        let bytes = std::fs::read(dir.join(asset)).unwrap();
        let signing = SigningKey::from_bytes(&[42u8; 32]);
        let sums = format!("{}  {asset}\n", sha256_hex(&bytes));
        let sig = signing.sign(sums.as_bytes()).to_bytes().to_vec();
        (
            asset.to_string(),
            bytes,
            test_pem(&signing.verifying_key()),
            [sums.into_bytes(), sig].concat(),
        )
    }

    /// Install the fixture over `target` (`sums ++ 64-byte sig` is split).
    #[cfg(unix)]
    fn install_fixture(
        dir: &Path,
        fx: &(String, Vec<u8>, String, Vec<u8>),
        target: &Path,
    ) -> Result<PathBuf, Error> {
        let (asset, bytes, pem, both) = fx;
        let (sums, sig) = both.split_at(both.len() - 64);
        let stage = dir.join("stage");
        std::fs::create_dir_all(&stage).unwrap();
        install_from_stage(pem, asset, "anamn", bytes, sums, sig, &stage, target)
    }

    /// #339: `anamn` is a wrapper script exec'ing `anamn.bin`. Updating
    /// the running `anamn.bin` must leave the wrapper byte-identical.
    #[cfg(unix)]
    #[test]
    fn update_replaces_running_bin_not_wrapper() {
        let dir = std::env::temp_dir().join(format!("anamn-upd339-{}-wrap", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let fx_dir = dir.join("fx");
        let bin_dir = dir.join("bin");
        std::fs::create_dir_all(&fx_dir).unwrap();
        std::fs::create_dir_all(&bin_dir).unwrap();
        let fx = signed_fixture(&fx_dir);
        let wrapper = b"#!/bin/sh\nexec \"$(dirname \"$0\")/anamn.bin\" \"$@\"\n";
        std::fs::write(bin_dir.join("anamn"), wrapper).unwrap();
        std::fs::write(bin_dir.join("anamn.bin"), b"old-binary").unwrap();

        let target = running_target(&bin_dir.join("anamn.bin")).unwrap();
        assert_eq!(target.file_name().unwrap(), "anamn.bin");
        let done = install_fixture(&dir, &fx, &target).expect("installs");
        assert_eq!(done, target);
        assert_eq!(std::fs::read(bin_dir.join("anamn")).unwrap(), wrapper);
        let text = std::fs::read_to_string(bin_dir.join("anamn.bin")).unwrap();
        assert!(text.contains("anamn 9.9.9-test"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A symlink to the running binary is resolved: the real file is
    /// replaced and the link stays a link.
    #[cfg(unix)]
    #[test]
    fn update_resolves_symlink_to_real_binary() {
        let dir = std::env::temp_dir().join(format!("anamn-upd339-{}-sym", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let fx_dir = dir.join("fx");
        let real_dir = dir.join("opt");
        let link_dir = dir.join("bin");
        for d in [&fx_dir, &real_dir, &link_dir] {
            std::fs::create_dir_all(d).unwrap();
        }
        let fx = signed_fixture(&fx_dir);
        let real = real_dir.join("anamn-real");
        std::fs::write(&real, b"old-binary").unwrap();
        let link = link_dir.join("anamn");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        let target = running_target(&link).unwrap();
        assert_eq!(target, std::fs::canonicalize(&real).unwrap());
        install_fixture(&dir, &fx, &target).expect("installs");
        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(std::fs::read_link(&link).unwrap(), real);
        let text = std::fs::read_to_string(&real).unwrap();
        assert!(text.contains("anamn 9.9.9-test"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A target that is not the running executable is refused, both
    /// paths named.
    #[cfg(unix)]
    #[test]
    fn ensure_running_refuses_other_paths() {
        let dir = std::env::temp_dir().join(format!("anamn-upd339-{}-ref", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("anamn"), b"wrapper").unwrap();
        std::fs::write(dir.join("anamn.bin"), b"bin").unwrap();
        let cur = dir.join("anamn.bin");
        let resolved = running_target(&cur).unwrap();
        ensure_running(&resolved, &cur).expect("running binary is allowed");
        let wrapper = std::fs::canonicalize(dir.join("anamn")).unwrap();
        let err = ensure_running(&wrapper, &cur).expect_err("wrapper refused");
        let msg = err.to_string();
        assert!(msg.contains(&wrapper.display().to_string()), "{msg}");
        assert!(msg.contains(&resolved.display().to_string()), "{msg}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
