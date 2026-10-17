//! XDG config.toml. Secrets never live in the file (ADR-0005).

use std::fmt;
use std::path::PathBuf;

use serde::Deserialize;

use anamn_core::recommend;
use anamn_core::store::Error;

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FileConfig {
    pub extract: ExtractFile,
    /// Ranking policy for `search` (issue #261).
    pub search: RankingFile,
    /// Ranking policy for `context` (issue #261).
    pub context: RankingFile,
    /// Packing policy for `context` (packet 4, #280).
    pub lifecycle: LifecycleFile,
    /// The automatic jobs a harness hook may run (#320).
    pub hooks: HooksFile,
}

/// `[hooks]`: which automatic jobs this device runs (#320). Capture and cues
/// are on unless the file turns them off (#341: the owner's answer to #308);
/// `capture = false` or `cue = false` opts out. Recall and settle are not
/// switched here.
#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HooksFile {
    /// `hook capture` stores salient turns (and `hook recall` keeps the
    /// prompt for it).
    pub capture: bool,
    /// `hook cue` surfaces cued memories at tool time (A7).
    pub cue: bool,
    /// `hook capture` condenses a correction or a long explicit turn to one
    /// fact with the `[extract]` LLM, when one is configured (#343).
    pub distil: bool,
}

impl Default for HooksFile {
    fn default() -> Self {
        Self {
            capture: true,
            cue: true,
            distil: true,
        }
    }
}

/// Whether `[hooks] <job>` is on. A missing file or key is on; an
/// unreadable or invalid file is off (a hook never fails on its config, and
/// `doctor` reports the error).
pub fn hook_enabled(job: &str) -> bool {
    load_file().is_ok_and(|c| match job {
        "capture" => c.hooks.capture,
        "cue" => c.hooks.cue,
        "distil" => c.hooks.distil,
        _ => false,
    })
}

/// Whether an LLM is named at all: a provider or base URL in `[extract]` or
/// `ANAMN_EXTRACT_PROVIDER`/`ANAMN_EXTRACT_BASE_URL`. `resolve_extract`
/// falls back to a default remote provider; an automatic job (a hook) and
/// `doctor` go by this instead, so nothing is sent unless the user chose
/// where (#343).
pub fn extract_named(file: &FileConfig) -> bool {
    // Empty strings name nothing: `resolve_extract` skips them and falls
    // back to the default (remote) preset, which a hook must never reach.
    let set = |v: &Option<String>| v.as_deref().is_some_and(|s| !s.trim().is_empty());
    set(&file.extract.provider)
        || set(&file.extract.base_url)
        || ["ANAMN_EXTRACT_PROVIDER", "ANAMN_EXTRACT_BASE_URL"]
            .iter()
            .any(|k| std::env::var(k).is_ok_and(|v| !v.trim().is_empty()))
}

/// `[lifecycle]`: how much of a memory `context` packs. The tier itself is
/// always recorded and always reported by `profile`/`doctor` — this is only
/// the packing policy, and it is the switch the plan's L3 safe stop names:
/// `summary` restores the pre-packet behaviour byte for byte (every item
/// carries its deterministic summary unless `--detail` asked for bodies).
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LifecycleFile {
    /// `tiered` (default) or `summary`. A closed vocabulary: an unknown
    /// value is refused, never ignored.
    pub packing: Option<String>,
}

/// Resolve the packing mode in force: `--detail` first (a flag always beats
/// the file), then `[lifecycle] packing`, then the default.
pub fn resolve_packing(
    file: &LifecycleFile,
    detail_flag: bool,
) -> Result<recommend::PackDetail, Error> {
    if detail_flag {
        return Ok(recommend::PackDetail::Full);
    }
    match file.packing.as_deref() {
        None | Some("tiered") => Ok(recommend::PackDetail::Tiered),
        Some("summary") => Ok(recommend::PackDetail::Summary),
        Some(other) => Err(Error::Invalid(format!(
            "config.toml: unknown [lifecycle] packing {other:?}; expected tiered or summary"
        ))),
    }
}

/// `[search]` / `[context]`: non-secret ranking policy (issue #261) — the
/// named fusion and its weights, which are policy, not credentials, so they
/// live here and keys never do. Absent is the default: `weighted` with every
/// weight `1.0`, the ordering this CLI always had.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RankingFile {
    /// `weighted` (default) or `rrf`.
    pub fusion: Option<String>,
    /// Named weight overrides. A name the command has no signal for is
    /// refused, never ignored.
    pub weights: std::collections::BTreeMap<String, f64>,
}

/// Resolve the fusion in force for one command: the built-in default, then
/// the config file, then the flags (flags win). `None` means nothing was set
/// anywhere, and the caller then takes the pre-fusion path, whose output is
/// byte-identical (issue #261).
///
/// `allowed` are the signals the command ranks by; `armed` the subset *this
/// invocation* can actually apply (for `search`, the recency arm only exists
/// when `--recency-half-life` arms it). A **flag** naming a signal outside
/// `armed` is refused — typed and dropped is the accept-and-ignore class this
/// repo refuses — while the **file** may carry it, because weights there are
/// policy for every run of the command, including the ones that arm the arm.
pub fn resolve_fusion(
    file: &RankingFile,
    fusion_flag: Option<&str>,
    weight_flags: &[String],
    allowed: &[&str],
    armed: &[&str],
) -> Result<Option<recommend::FusionChoice>, Error> {
    let mut choice = recommend::FusionChoice {
        mode: recommend::Fusion::Weighted,
        weights: recommend::Weights::default(),
    };
    let mut set = false;
    if let Some(raw) = file.fusion.as_deref() {
        choice.mode = recommend::Fusion::parse(raw).ok_or_else(|| {
            Error::Invalid(format!(
                "config.toml: unknown fusion {raw:?}; expected weighted or rrf"
            ))
        })?;
        set = true;
    }
    for (name, value) in &file.weights {
        apply_weight(&mut choice.weights, name, *value, allowed, "config.toml")?;
        set = true;
    }
    if let Some(raw) = fusion_flag {
        choice.mode = recommend::Fusion::parse(raw).ok_or_else(|| {
            Error::Invalid(format!(
                "--fusion: unknown value {raw:?}; expected weighted or rrf"
            ))
        })?;
        set = true;
    }
    for raw in weight_flags {
        let (name, value) = parse_weight_flag(raw)?;
        // Name and value first: an unknown name must be refused for being
        // unknown, never as an unarmed arm with advice about the flag that
        // would arm one.
        apply_weight(&mut choice.weights, name, value, allowed, "--weight")?;
        // Zero is honest for an arm this run does not have — it is what the
        // arm contributes anyway — so it is how a caller turns off a weight
        // the file set. Anything else would be reported as in force while
        // having no effect, which is the accept-and-ignore class this refuses.
        if !armed.contains(&name) && value != 0.0 {
            return Err(Error::Invalid(format!(
                "--weight {name}: that signal is not in play for this run ({}); 0 is the only value that applies",
                if armed.is_empty() {
                    "no signal applies".to_string()
                } else {
                    format!("this run ranks by {}", armed.join(", "))
                }
            )));
        }
        set = true;
    }
    Ok(set.then_some(choice))
}

/// One named weight: the name must be a signal this command ranks by, and
/// the value finite and non-negative (RRF has no meaning for a negative
/// weight, and both modes are deterministic only for finite ones).
fn apply_weight(
    weights: &mut recommend::Weights,
    name: &str,
    value: f64,
    allowed: &[&str],
    origin: &str,
) -> Result<(), Error> {
    if !allowed.contains(&name) {
        return Err(Error::Invalid(format!(
            "{origin}: unknown ranking weight {name:?}; this command ranks by {}",
            allowed.join(", ")
        )));
    }
    if !value.is_finite() || value < 0.0 {
        return Err(Error::Invalid(format!(
            "{origin}: weight {name} must be a finite number >= 0, got {value}"
        )));
    }
    weights.set(name, value);
    Ok(())
}

/// `NAME=VALUE`, exactly one `=`.
fn parse_weight_flag(raw: &str) -> Result<(&str, f64), Error> {
    let (name, value) = raw
        .split_once('=')
        .ok_or_else(|| Error::Invalid(format!("--weight must be NAME=VALUE, got {raw:?}")))?;
    let value: f64 = value
        .trim()
        .parse()
        .map_err(|_| Error::Invalid(format!("--weight {name}: {value:?} is not a number")))?;
    Ok((name.trim(), value))
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ExtractFile {
    pub provider: Option<String>,
    pub model: Option<String>,
    pub base_url: Option<String>,
    pub api_key_env: Option<String>,
    /// `chat` (default) or `responses`; explicit, never sniffed from the
    /// model name (P4f, #158).
    pub protocol: Option<String>,
    /// Tailnet hosts (IPv4 in 100.64.0.0/10) an LLM step may reach over
    /// cleartext `http://` (#340): WireGuard carries the payload, and only a
    /// host named here is accepted. Never a default.
    pub allow_hosts: Option<Vec<String>>,
}

#[derive(Clone)]
pub struct ExtractSettings {
    pub provider: String,
    pub model: String,
    pub base_url: String,
    pub api_key: Option<String>,
    pub protocol: Protocol,
    /// `[extract] allow_hosts`, validated: each one a tailnet IPv4 (#340).
    pub allow_hosts: Vec<String>,
}

impl fmt::Debug for ExtractSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExtractSettings")
            .field("provider", &self.provider)
            .field("model", &self.model)
            .field("base_url", &self.base_url)
            .field("api_key", &self.api_key.as_ref().map(|_| "…"))
            .field("protocol", &self.protocol)
            .field("allow_hosts", &self.allow_hosts)
            .finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    ChatCompletions,
    Responses,
}

impl Protocol {
    /// Parse the explicit setting: `chat`/`chat-completions` or
    /// `responses`. An unknown value is an error, never a silent default
    /// (P4f, #158).
    pub fn parse(s: &str) -> Option<Protocol> {
        match s.trim().to_ascii_lowercase().as_str() {
            "chat" | "chat-completions" => Some(Protocol::ChatCompletions),
            "responses" => Some(Protocol::Responses),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Protocol::ChatCompletions => "chat",
            Protocol::Responses => "responses",
        }
    }
}

pub fn config_path() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME")
        && !xdg.is_empty()
    {
        return PathBuf::from(xdg).join("anamn").join("config.toml");
    }
    #[cfg(windows)]
    {
        if let Ok(app) = std::env::var("APPDATA") {
            if !app.is_empty() {
                return PathBuf::from(app).join("anamn").join("config.toml");
            }
        }
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
    PathBuf::from(home)
        .join(".config")
        .join("anamn")
        .join("config.toml")
}

pub fn load_file() -> Result<FileConfig, Error> {
    let path = config_path();
    if !path.exists() {
        return Ok(FileConfig::default());
    }
    let raw = std::fs::read_to_string(&path)?;
    reject_secret_fields(&raw)?;
    toml::from_str(&raw).map_err(|e| Error::Invalid(format!("config.toml: {e}")))
}

/// Reject any key that names a secret, however it is spelled. TOML keys
/// are case-sensitive and may be quoted, and a user may write `api-key`
/// where the docs say `api_key`, so the check normalizes case and `-`/`_`
/// and also catches compounds such as `access_token` or `private_key`
/// (P5c, #144). `api_key_env` — the supported indirection — stays legal.
fn reject_secret_fields(raw: &str) -> Result<(), Error> {
    for line in raw.lines() {
        let line = line.trim();
        if line.starts_with('#') || line.is_empty() || line.starts_with('[') {
            continue;
        }
        // One line can hold several assignments: a plain `key = value`, a
        // dotted `extract.api_key = value`, or an inline table
        // `extract = { api_key = value }`. Scan every `key =` fragment and
        // judge the leaf name (W5 review).
        for fragment in line.split(['{', ',', '}']) {
            let Some((left, _)) = fragment.split_once('=') else {
                continue;
            };
            let key = left
                .trim()
                .rsplit('.')
                .next()
                .unwrap_or("")
                .trim()
                .trim_matches(|c| c == '"' || c == '\'')
                .trim()
                .to_ascii_lowercase()
                .replace('-', "_")
                .replace(' ', "");
            let names_a_secret = matches!(
                key.as_str(),
                "api_key" | "apikey" | "api_secret" | "token" | "secret" | "password" | "key"
            ) || key.ends_with("_key")
                || key.ends_with("_token")
                || key.ends_with("_secret")
                || key.ends_with("_password");
            if names_a_secret {
                return Err(Error::Invalid(format!(
                    "config.toml must not contain {key}; set api_key_env to an environment variable name"
                )));
            }
        }
    }
    Ok(())
}

/// Resolve extract settings. Flags override env override file override presets.
pub fn resolve_extract(
    file: &FileConfig,
    provider: Option<String>,
    model: Option<String>,
    base_url: Option<String>,
    protocol: Option<String>,
) -> Result<ExtractSettings, Error> {
    let provider = first_nonempty([
        provider,
        env_opt("ANAMN_EXTRACT_PROVIDER"),
        file.extract.provider.clone(),
    ])
    .unwrap_or_else(|| "opencode-zen".to_string());

    let preset = preset(&provider)?;
    let model = first_nonempty([
        model,
        env_opt("ANAMN_EXTRACT_MODEL"),
        file.extract.model.clone(),
        Some(preset.model.to_string()),
    ])
    .ok_or_else(|| Error::Invalid("extract: model required (--model or config)".to_string()))?;

    let base_url = first_nonempty([
        base_url,
        env_opt("ANAMN_EXTRACT_BASE_URL"),
        file.extract.base_url.clone(),
        Some(preset.base_url.to_string()),
    ])
    .ok_or_else(|| Error::Invalid("extract: base_url required".to_string()))?;

    // Explicit protocol first: a bad flag should be reported before an
    // environment problem, and the preset default applies only after the
    // explicit sources are exhausted (P4f, #158).
    let protocol = first_nonempty([
        protocol,
        env_opt("ANAMN_EXTRACT_PROTOCOL"),
        file.extract.protocol.clone(),
    ])
    .map(|s| {
        Protocol::parse(&s).ok_or_else(|| {
            Error::Invalid(format!(
                "extract: unknown protocol `{s}` (want chat|responses)"
            ))
        })
    })
    .transpose()?
    .or(preset.protocol)
    .unwrap_or(Protocol::ChatCompletions);

    let key_env = first_nonempty([
        env_opt("ANAMN_EXTRACT_API_KEY_ENV"),
        file.extract.api_key_env.clone(),
        Some(preset.key_env.to_string()),
    ])
    .unwrap_or_default();

    let api_key = if key_env.is_empty() {
        None
    } else {
        match std::env::var(&key_env) {
            Ok(v) if !v.is_empty() => Some(v),
            _ => None,
        }
    };

    if !preset.key_env.is_empty() && api_key.is_none() {
        return Err(Error::Invalid(format!(
            "extract: set {key_env} (API keys are never read from config.toml)"
        )));
    }

    let base_url = base_url.trim_end_matches('/').to_string();
    // The scheme guard lives in `extract::complete` (one place, covers
    // keyless calls too and every caller); nothing to check here.

    let allow_hosts = match env_opt("ANAMN_EXTRACT_ALLOW_HOSTS") {
        Some(list) => list
            .split(',')
            .map(|h| h.trim().to_string())
            .filter(|h| !h.is_empty())
            .collect(),
        None => file.extract.allow_hosts.clone().unwrap_or_default(),
    };
    for host in &allow_hosts {
        if !is_tailnet_ipv4(host) {
            return Err(Error::Invalid(format!(
                "extract: allow_hosts entry `{host}` is not a tailnet address (an IPv4 in 100.64.0.0/10)"
            )));
        }
    }

    Ok(ExtractSettings {
        provider,
        model,
        base_url,
        api_key,
        protocol,
        allow_hosts,
    })
}

/// Whether `host` is written as an IPv4 address in the tailnet's CGNAT range
/// 100.64.0.0/10 — the only hosts `allow_hosts` may name (#340).
pub fn is_tailnet_ipv4(host: &str) -> bool {
    match host.parse::<std::net::Ipv4Addr>() {
        Ok(ip) => {
            let [a, b, _, _] = ip.octets();
            a == 100 && (64..128).contains(&b) && ip.to_string() == host
        }
        Err(_) => false,
    }
}

struct Preset {
    base_url: &'static str,
    key_env: &'static str,
    model: &'static str,
    /// Protocol its own default model speaks; an explicit setting wins.
    protocol: Option<Protocol>,
}

fn preset(provider: &str) -> Result<Preset, Error> {
    Ok(match provider {
        "opencode-zen" => Preset {
            base_url: "https://opencode.ai/zen/v1",
            key_env: "OPENCODE_API_KEY",
            model: "muse-spark-1.3-contributor-free",
            protocol: Some(Protocol::Responses),
        },
        "openrouter" => Preset {
            base_url: "https://openrouter.ai/api/v1",
            key_env: "OPENROUTER_API_KEY",
            model: "",
            protocol: None,
        },
        "ollama" => Preset {
            base_url: "http://127.0.0.1:11434/v1",
            key_env: "",
            model: "",
            protocol: None,
        },
        "openai-compatible" => Preset {
            base_url: "",
            key_env: "ANAMN_LLM_API_KEY",
            model: "",
            protocol: None,
        },
        other => {
            return Err(Error::Invalid(format!(
                "extract: unknown provider {other} (opencode-zen|openrouter|ollama|openai-compatible; apple-fm is judge-only: maintain --with-llm --provider apple-fm)"
            )));
        }
    })
}

fn env_opt(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|s| !s.is_empty())
}

fn first_nonempty(vals: impl IntoIterator<Item = Option<String>>) -> Option<String> {
    vals.into_iter().flatten().find(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {

    /// #340: an `allow_hosts` entry must be a tailnet IPv4 written plainly.
    #[test]
    fn tailnet_ipv4_is_the_cgnat_range_only() {
        for ok in ["100.64.0.1", "100.110.92.31", "100.127.255.254"] {
            assert!(is_tailnet_ipv4(ok), "{ok}");
        }
        for bad in [
            "100.63.255.255",
            "100.128.0.1",
            "10.0.0.1",
            "198.51.100.7",
            "100.110.092.31",
            "mac-1",
            "100.110.92.31:11434",
            "",
        ] {
            assert!(!is_tailnet_ipv4(bad), "{bad}");
        }
    }

    use super::*;

    /// Resolution reads the process environment, which every test in this
    /// binary shares, so env-touching tests serialize themselves rather
    /// than forcing the whole suite onto one thread (P5b, #204).
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Set `vars` and return what to restore afterwards, so a test never
    /// leaves the environment changed for the next one (W5 review).
    fn set_env(vars: &[(&str, &str)]) -> Vec<(String, Option<String>)> {
        let saved: Vec<(String, Option<String>)> = vars
            .iter()
            .map(|(k, _)| ((*k).to_string(), std::env::var(k).ok()))
            .collect();
        for (k, v) in vars {
            unsafe { std::env::set_var(k, v) };
        }
        saved
    }

    fn restore_env(saved: Vec<(String, Option<String>)>) {
        for (k, v) in saved {
            unsafe {
                match v {
                    Some(v) => std::env::set_var(&k, v),
                    None => std::env::remove_var(&k),
                }
            };
        }
    }

    #[test]
    fn reject_api_key_in_toml() {
        let err = reject_secret_fields("api_key = \"sk-live\"\n").unwrap_err();
        assert!(err.to_string().contains("api_key"));
    }

    /// P5c (#144): the check was case-sensitive, so `API_KEY` slipped
    /// through a control whose whole job is to keep secrets out of the
    /// file.
    #[test]
    fn secret_keys_are_rejected_however_they_are_spelled() {
        for raw in [
            "API_KEY = \"sk-live\"\n",
            "\"api-key\" = \"sk-live\"\n",
            "Secret = \"x\"\n",
            "TOKEN = \"x\"\n",
            "password = \"x\"\n",
            "access_token = \"x\"\n",
            "private_key = \"x\"\n",
            "[extract]\napi_token = \"x\"\n",
            // Dotted and inline-table spellings, and no separator at all
            // (W5 review).
            "extract.api_key = \"x\"\n",
            "extract = { api_key = \"x\" }\n",
            "apikey = \"x\"\n",
            "extract = { model = \"m\", token = \"x\" }\n",
        ] {
            let err = match reject_secret_fields(raw) {
                Ok(()) => panic!("accepted: {raw:?}"),
                Err(e) => e,
            };
            assert!(err.to_string().contains("must not contain"), "{raw}");
        }

        // The supported indirection and ordinary settings stay legal.
        for raw in [
            "api_key_env = \"MY_KEY\"\n",
            "extract.api_key_env = \"MY_KEY\"\n",
            "extract = { model = \"m\" }\n",
            "[extract]\nprovider = \"opencode-zen\"\nmodel = \"m\"\nbase_url = \"https://x/v1\"\nprotocol = \"chat\"\n",
            "# key = \"commented out\"\n",
        ] {
            assert!(reject_secret_fields(raw).is_ok(), "{raw:?}");
        }
    }

    #[test]
    fn hooks_are_on_unless_the_file_turns_them_off() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("anamn-hooks-cfg-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("anamn")).expect("dir");
        let saved = set_env(&[("XDG_CONFIG_HOME", dir.to_str().expect("utf-8"))]);
        let file = dir.join("anamn/config.toml");
        let _ = std::fs::remove_file(&file);
        assert!(
            hook_enabled("capture") && hook_enabled("cue"),
            "no file: on"
        );
        std::fs::write(&file, "[hooks]\n").expect("write");
        assert!(hook_enabled("capture") && hook_enabled("cue"), "absent: on");
        std::fs::write(&file, "[hooks]\ncapture = false\n").expect("write");
        assert!(!hook_enabled("capture") && hook_enabled("cue"), "opt out");
        std::fs::write(&file, "[hooks]\ncue = false\n").expect("write");
        assert!(hook_enabled("capture") && !hook_enabled("cue"), "opt out");
        std::fs::write(&file, "[hooks]\ncapture = \"yes\"\n").expect("write");
        assert!(!hook_enabled("capture"), "a bad value is off, never on");
        std::fs::write(&file, "[hooks]\ncaptur = true\n").expect("write");
        assert!(load_file().is_err(), "unknown keys are refused");
        assert!(!hook_enabled("cue"), "an invalid file is off");
        assert!(!hook_enabled("other"), "an unknown job is off");
        restore_env(saved);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_file_is_default() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let saved = set_env(&[("XDG_CONFIG_HOME", "/no/such/anamn-config-dir-xyz")]);
        let cfg = load_file().expect("missing ok");
        assert!(cfg.extract.provider.is_none());
        restore_env(saved);
    }

    #[test]
    fn zen_default_is_muse_responses() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let saved = set_env(&[("OPENCODE_API_KEY", "test-zen-key")]);
        let s = resolve_extract(&FileConfig::default(), None, None, None, None).expect("zen");
        assert_eq!(
            s.protocol,
            Protocol::Responses,
            "the preset's own default model speaks responses"
        );
        assert_eq!(s.model, "muse-spark-1.3-contributor-free");
        assert_eq!(s.base_url, "https://opencode.ai/zen/v1");
        assert!(!format!("{s:?}").contains("test-zen-key"));
        restore_env(saved);
    }

    /// The scheme guard lives in `extract::complete`, which runs for
    /// every call (keyed or keyless) and every caller, so resolution no
    /// longer duplicates it. The refusal itself is pinned end-to-end in
    /// `tests/extract.rs` (keyless and keyed).
    #[test]
    fn remote_http_resolution_defers_the_scheme_guard_to_the_transport() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let saved = set_env(&[("ANAMN_LLM_API_KEY", "sk-live")]);
        for base in [
            "http://evil.example/v1",
            "http://127.0.0.1.evil.com/v1",
            "http://127.0.0.1:9/v1",
        ] {
            let s = resolve_extract(
                &FileConfig::default(),
                Some("openai-compatible".into()),
                Some("stub".into()),
                Some(base.into()),
                None,
            )
            .unwrap_or_else(|e| panic!("{base}: resolve must not guard: {e}"));
            assert_eq!(s.base_url, base);
            assert_eq!(s.protocol, Protocol::ChatCompletions);
        }
        restore_env(saved);
    }

    /// P4f (#158): the protocol is an explicit setting — a flag wins over
    /// the preset, an unknown value is an error, and a model name no
    /// longer decides anything.
    #[test]
    fn protocol_is_explicit_never_sniffed() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let saved = set_env(&[
            ("OPENCODE_API_KEY", "test-zen-key"),
            // The openai-compatible preset wants this before it resolves at all.
            ("ANAMN_LLM_API_KEY", "sk-test-key"),
        ]);
        let file = FileConfig::default();

        // The flag overrides the Zen preset's responses default.
        let s = resolve_extract(
            &file,
            Some("opencode-zen".into()),
            None,
            None,
            Some("chat".into()),
        )
        .expect("explicit chat");
        assert_eq!(s.protocol, Protocol::ChatCompletions);

        // A non-default model on the preset does not change it by itself:
        // the preset still supplies responses until told otherwise.
        let s = resolve_extract(
            &file,
            Some("opencode-zen".into()),
            Some("some-other-model".into()),
            None,
            None,
        )
        .expect("preset default");
        assert_eq!(s.protocol, Protocol::Responses);

        // Explicit responses on a chat-default provider.
        let s = resolve_extract(
            &FileConfig::default(),
            Some("openai-compatible".into()),
            Some("stub".into()),
            Some("https://example.test/v1".into()),
            Some("responses".into()),
        )
        .expect("explicit responses");
        assert_eq!(s.protocol, Protocol::Responses);

        // Garbage is an error, not a silent default.
        let err = resolve_extract(
            &FileConfig::default(),
            Some("openai-compatible".into()),
            Some("stub".into()),
            Some("https://example.test/v1".into()),
            Some("grpc".into()),
        )
        .expect_err("unknown protocol");
        assert!(err.to_string().contains("chat|responses"), "{err}");
        restore_env(saved);
    }
}
