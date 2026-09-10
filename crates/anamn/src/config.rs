//! XDG config.toml. Secrets never live in the file (ADR-0005).

use std::fmt;
use std::path::PathBuf;

use serde::Deserialize;

use anamn_core::store::Error;

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FileConfig {
    pub extract: ExtractFile,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ExtractFile {
    pub provider: Option<String>,
    pub model: Option<String>,
    pub base_url: Option<String>,
    pub api_key_env: Option<String>,
}

#[derive(Clone)]
pub struct ExtractSettings {
    pub provider: String,
    pub model: String,
    pub base_url: String,
    pub api_key: Option<String>,
    pub protocol: Protocol,
}

impl fmt::Debug for ExtractSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExtractSettings")
            .field("provider", &self.provider)
            .field("model", &self.model)
            .field("base_url", &self.base_url)
            .field("api_key", &self.api_key.as_ref().map(|_| "…"))
            .field("protocol", &self.protocol)
            .finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    ChatCompletions,
    Responses,
}

pub fn config_path() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        if !xdg.is_empty() {
            return PathBuf::from(xdg).join("anamn").join("config.toml");
        }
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

fn reject_secret_fields(raw: &str) -> Result<(), Error> {
    for line in raw.lines() {
        let line = line.trim();
        if line.starts_with('#') || line.is_empty() {
            continue;
        }
        let key = line.split('=').next().unwrap_or("").trim();
        if matches!(key, "api_key" | "token" | "secret" | "password" | "key") {
            return Err(Error::Invalid(format!(
                "config.toml must not contain {key}; set api_key_env to an environment variable name"
            )));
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

    let protocol = if provider == "opencode-zen" && model.contains("muse-spark") {
        Protocol::Responses
    } else {
        Protocol::ChatCompletions
    };

    let base_url = base_url.trim_end_matches('/').to_string();
    reject_cleartext_remote_key(&base_url, api_key.is_some())?;

    Ok(ExtractSettings {
        provider,
        model,
        base_url,
        api_key,
        protocol,
    })
}

fn reject_cleartext_remote_key(base_url: &str, has_key: bool) -> Result<(), Error> {
    if !has_key {
        return Ok(());
    }
    if anamn_sync::tls_or_loopback(base_url) {
        return Ok(());
    }
    Err(Error::Invalid(
        "extract: refuse HTTP (non-loopback) when an API key is set; use https://".into(),
    ))
}

struct Preset {
    base_url: &'static str,
    key_env: &'static str,
    model: &'static str,
}

fn preset(provider: &str) -> Result<Preset, Error> {
    Ok(match provider {
        "opencode-zen" => Preset {
            base_url: "https://opencode.ai/zen/v1",
            key_env: "OPENCODE_API_KEY",
            model: "muse-spark-1.3-contributor-free",
        },
        "openrouter" => Preset {
            base_url: "https://openrouter.ai/api/v1",
            key_env: "OPENROUTER_API_KEY",
            model: "",
        },
        "ollama" => Preset {
            base_url: "http://127.0.0.1:11434/v1",
            key_env: "",
            model: "",
        },
        "openai-compatible" => Preset {
            base_url: "",
            key_env: "ANAMN_LLM_API_KEY",
            model: "",
        },
        other => {
            return Err(Error::Invalid(format!(
                "extract: unknown provider {other} (opencode-zen|openrouter|ollama|openai-compatible; apple-fm is judge-only: maintain --with-llm --provider apple-fm)"
            )))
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
    use super::*;

    #[test]
    fn reject_api_key_in_toml() {
        let err = reject_secret_fields("api_key = \"sk-live\"\n").unwrap_err();
        assert!(err.to_string().contains("api_key"));
    }

    #[test]
    fn missing_file_is_default() {
        std::env::set_var("XDG_CONFIG_HOME", "/no/such/anamn-config-dir-xyz");
        let cfg = load_file().expect("missing ok");
        assert!(cfg.extract.provider.is_none());
    }

    #[test]
    fn zen_default_is_muse_responses() {
        std::env::set_var("OPENCODE_API_KEY", "test-zen-key");
        let s = resolve_extract(&FileConfig::default(), None, None, None).expect("zen");
        assert_eq!(s.protocol, Protocol::Responses);
        assert_eq!(s.model, "muse-spark-1.3-contributor-free");
        assert_eq!(s.base_url, "https://opencode.ai/zen/v1");
        assert!(!format!("{s:?}").contains("test-zen-key"));
    }

    #[test]
    fn remote_http_with_key_is_rejected() {
        std::env::set_var("ANAMN_LLM_API_KEY", "sk-live");
        let err = resolve_extract(
            &FileConfig::default(),
            Some("openai-compatible".into()),
            Some("stub".into()),
            Some("http://evil.example/v1".into()),
        )
        .unwrap_err();
        assert!(err.to_string().contains("https://"));
        let prefix = resolve_extract(
            &FileConfig::default(),
            Some("openai-compatible".into()),
            Some("stub".into()),
            Some("http://127.0.0.1.evil.com/v1".into()),
        )
        .unwrap_err();
        assert!(prefix.to_string().contains("https://"));
        let ok = resolve_extract(
            &FileConfig::default(),
            Some("openai-compatible".into()),
            Some("stub".into()),
            Some("http://127.0.0.1:9/v1".into()),
        )
        .expect("loopback http ok");
        assert_eq!(ok.protocol, Protocol::ChatCompletions);
    }
}
