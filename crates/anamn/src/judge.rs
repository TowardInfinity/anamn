//! Opt-in LLM verdicts on Duplicate proposals (L1). The deterministic
//! pass always runs first and bounds the scope; the model only sees
//! ambiguous duplicate pairs and answers true-duplicate or not.
//!
//! Same HTTP pattern as `extract` (chat completions over ureq, no
//! provider crates). Provider ladder with zero setup:
//! explicit `--provider` > Apple `fm serve` probe > Ollama probe >
//! error. Cloud presets are explicit opt-in only: candidate text
//! leaves the machine, so the help and docs carry the warning.

use anamn_core::store::Error;

use crate::config::{self, ExtractSettings};

/// Probe timeout: local servers answer instantly or not at all.
const PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(1);

/// Default Apple FM base URL (`fm serve` conventional port; override
/// with `ANAMN_APPLE_FM_BASE_URL` when serving elsewhere).
const APPLE_DEFAULT_BASE: &str = "http://127.0.0.1:1976/v1";
/// Default Ollama base URL (override with `ANAMN_OLLAMA_BASE_URL`).
const OLLAMA_DEFAULT_BASE: &str = "http://127.0.0.1:11434";

/// One model verdict on a duplicate pair.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    pub duplicate: bool,
    pub reason: String,
}

/// Parse a verdict from model output. Strict: anything but exact JSON
/// with a boolean `duplicate` fails closed (the deterministic proposal
/// stands, the command errors before writing anything).
pub fn parse_verdict(text: &str) -> Result<Verdict, Error> {
    let v: serde_json::Value = serde_json::from_str(text.trim()).map_err(|_| {
        Error::Invalid("judge: model did not return JSON (re-run without --with-llm)".to_string())
    })?;
    let duplicate = v
        .get("duplicate")
        .and_then(|b| b.as_bool())
        .ok_or_else(|| {
            Error::Invalid("judge: verdict JSON needs a boolean `duplicate` field".to_string())
        })?;
    let reason = v
        .get("reason")
        .and_then(|r| r.as_str())
        .unwrap_or("")
        .chars()
        .take(200)
        .collect();
    Ok(Verdict { duplicate, reason })
}

/// Resolve judge settings: explicit provider wins, else auto-discover
/// local servers (Apple FM, then Ollama). `model_override` is
/// `--model` / `ANAMN_MAINTAIN_MODEL`.
pub fn resolve_judge(
    provider: Option<String>,
    model_override: Option<String>,
    protocol: Option<String>,
) -> Result<ExtractSettings, Error> {
    if let Some(p) = provider.filter(|s| !s.trim().is_empty()) {
        let name = p.trim().to_string();
        match name.as_str() {
            // Explicit local rungs skip discovery and probe only that
            // server (still loopback; still no keys).
            "apple-fm" => {
                return match probe_apple(model_override)? {
                    AppleProbe::Ready(s) => Ok(s),
                    _ => Err(Error::Invalid(
                        "judge: Apple FM not answering with a model (start `fm serve` or omit --provider for auto-discovery)".to_string(),
                    )),
                };
            }
            "ollama" => {
                return probe_ollama(model_override)?.ok_or_else(|| {
                    Error::Invalid(
                        "judge: Ollama not answering on 127.0.0.1:11434 (start it or omit --provider)".to_string(),
                    )
                });
            }
            // Cloud presets via the shared extractor config (keys from
            // env only; candidate text leaves the machine).
            _ => {
                return config::resolve_extract(
                    &config::load_file()
                        .map_err(|e| Error::Invalid(format!("judge: cannot load config: {e}")))?,
                    Some(name),
                    model_override,
                    None,
                    protocol,
                )
                .map_err(|e| Error::Invalid(format!("judge: {e}")));
            }
        }
    }
    let model = model_override.filter(|s| !s.trim().is_empty()).or_else(|| {
        std::env::var("ANAMN_MAINTAIN_MODEL")
            .ok()
            .filter(|s| !s.trim().is_empty())
    });
    // One probe per rung: Apple-up-but-modeless falls through to Ollama
    // (friendlier than blocking on an empty server).
    match probe_apple(model.clone())? {
        AppleProbe::Ready(s) => Ok(s),
        AppleProbe::UpButEmpty => {
            if let Some(s) = probe_ollama(model)? {
                return Ok(s);
            }
            Err(Error::Invalid(
                "judge: Apple FM listed no models and Ollama is absent (set ANAMN_MAINTAIN_MODEL or pull a model)".to_string(),
            ))
        }
        AppleProbe::Down => {
            if let Some(s) = probe_ollama(model)? {
                return Ok(s);
            }
            Err(Error::Invalid(
                "judge: no local provider found (start `fm serve` or Ollama, or pass --provider for a cloud preset)".to_string(),
            ))
        }
    }
}

/// Apple probe outcome: a healthy server without models must not block
/// the Ollama rung.
#[derive(Debug, Clone)]
enum AppleProbe {
    Ready(ExtractSettings),
    Down,
    UpButEmpty,
}

/// The verdict prompt. Shared with the bench (#262) so the measurement uses
/// the prompt the product sends.
pub(crate) const JUDGE_SYSTEM: &str = "You judge whether two memories are true duplicates (same fact, same meaning — not merely related). Reply ONLY with JSON: {\"duplicate\": true|false, \"reason\": \"<10 words\"}. No other text.";

/// The verdict temperature. One const, not a literal at the call site: the
/// bench fixture uses the same value, so a measured verdict describes the call
/// `judge_pair` makes (a bench that sampled at the server's default would
/// report a parse-failure for a model that only emits the strict verdict here).
pub(crate) const JUDGE_TEMPERATURE: f64 = 0.0;

/// Ask for a verdict on one duplicate pair. Pure HTTP; no store access.
/// Runs over whichever protocol the settings carry (chat or responses).
pub fn judge_pair(settings: &ExtractSettings, a: &str, b: &str) -> Result<Verdict, Error> {
    let content = crate::extract::complete(
        settings,
        JUDGE_SYSTEM,
        &format!("A:\n{a}\n\nB:\n{b}"),
        "judge",
        "judge",
        Some(JUDGE_TEMPERATURE),
    )?;
    parse_verdict(&content)
}

/// Probe Apple `fm serve`: health endpoint reports status and models as
/// `{"status": "fm serve is running", "models": [{"name": "system",
/// "available": true}]}`. Returns Ready with the first available model (or
/// the override), Down when nothing answers, or UpButEmpty when healthy
/// but modeless/unavailable.
/// Probe agent: short global timeout; a claim of failure is always a
/// "not available" answer, never a fatal error.
fn probe_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .user_agent(concat!("anamn-maintain/", env!("CARGO_PKG_VERSION")))
        // Probes are local by design: never via an env proxy.
        .proxy(None)
        .timeout_global(Some(PROBE_TIMEOUT))
        .build()
        .into()
}

/// Probe URLs obey the same TLS-or-loopback rule as the extraction
/// transport: discovery must not reach a cleartext remote host either.
fn guard_probe_base(what: &str, base: &str) -> Result<(), Error> {
    if anamn_sync::tls_or_loopback(base) {
        return Ok(());
    }
    Err(Error::Invalid(format!(
        "{what}: refuse cleartext HTTP to a non-loopback host ({base}); use https:// or a loopback address"
    )))
}

fn probe_apple(model_override: Option<String>) -> Result<AppleProbe, Error> {
    let base = std::env::var("ANAMN_APPLE_FM_BASE_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| APPLE_DEFAULT_BASE.to_string());
    let base = base.trim_end_matches('/').to_string();
    guard_probe_base("judge (apple-fm)", &base)?;
    let health_url = format!("{}/health", base.strip_suffix("/v1").unwrap_or(&base));
    let body: serde_json::Value = match probe_agent().get(&health_url).call() {
        Ok(mut resp) => match resp.body_mut().read_json() {
            Ok(v) => v,
            Err(_) => return Ok(AppleProbe::Down),
        },
        Err(_) => return Ok(AppleProbe::Down),
    };
    let discovered = body
        .get("models")
        .and_then(|m| m.as_array())
        .and_then(|a| {
            a.iter().find_map(|m| {
                if let Some(s) = m.as_str() {
                    Some(s.to_string())
                } else {
                    let available = m.get("available").and_then(|v| v.as_bool()).unwrap_or(true);
                    if !available {
                        return None;
                    }
                    m.get("name").and_then(|n| n.as_str()).map(str::to_string)
                }
            })
        })
        .or_else(|| {
            body.get("model")
                .and_then(|m| m.as_str())
                .map(str::to_string)
        });
    let Some(model) = model_override.or(discovered) else {
        return Ok(AppleProbe::UpButEmpty);
    };
    Ok(AppleProbe::Ready(ExtractSettings {
        provider: "apple-fm".to_string(),
        model,
        base_url: base,
        api_key: None,
        protocol: config::Protocol::ChatCompletions,
        allow_hosts: Vec::new(),
    }))
}

/// Probe Ollama: `/api/tags` lists pulled models; use the first unless
/// overridden. No key ever (loopback).
fn probe_ollama(model_override: Option<String>) -> Result<Option<ExtractSettings>, Error> {
    let base = std::env::var("ANAMN_OLLAMA_BASE_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| OLLAMA_DEFAULT_BASE.to_string());
    let base = base.trim_end_matches('/').to_string();
    guard_probe_base("judge (ollama)", &base)?;
    let tags: serde_json::Value = match probe_agent().get(&format!("{base}/api/tags")).call() {
        Ok(mut resp) => match resp.body_mut().read_json() {
            Ok(v) => v,
            Err(_) => return Ok(None),
        },
        Err(_) => return Ok(None),
    };
    let model = model_override
        .or_else(|| {
            tags.get("models")
                .and_then(|m| m.as_array())
                .and_then(|a| a.first())
                .and_then(|m| m.get("name"))
                .and_then(|n| n.as_str().map(str::to_string))
        })
        .ok_or_else(|| {
            Error::Invalid(
                "judge: Ollama answered but has no models pulled (set ANAMN_MAINTAIN_MODEL or pull one)".to_string(),
            )
        })?;
    Ok(Some(ExtractSettings {
        provider: "ollama".to_string(),
        model,
        base_url: format!("{base}/v1"),
        api_key: None,
        protocol: config::Protocol::ChatCompletions,
        allow_hosts: Vec::new(),
    }))
}

/// True for loopback base URLs (same rule as `extract`: only loopback
/// providers are silent; anything else gets the warning).
pub fn is_local(settings: &ExtractSettings) -> bool {
    anamn_sync::tls_or_loopback(&settings.base_url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verdict_parses_strict_json() {
        let v = parse_verdict(r#"{"duplicate": true, "reason": "same deploy fact"}"#).unwrap();
        assert!(v.duplicate);
        assert_eq!(v.reason, "same deploy fact");
        let v =
            parse_verdict(r#"  {"duplicate": false, "reason": "different projects"}  "#).unwrap();
        assert!(!v.duplicate);
    }

    #[test]
    fn verdict_rejects_non_json_and_missing_flag() {
        assert!(parse_verdict("Sure, they look the same!").is_err());
        assert!(parse_verdict(r#"{"duplicate": "yes"}"#).is_err());
        assert!(parse_verdict(r#"{"reason": "no flag"}"#).is_err());
        assert!(parse_verdict("").is_err());
    }

    #[test]
    fn verdict_reason_missing_ok_capped() {
        let v = parse_verdict(r#"{"duplicate": true}"#).unwrap();
        assert!(v.duplicate);
        assert_eq!(v.reason, "");
        let long = "x".repeat(500);
        let v = parse_verdict(&format!(r#"{{"duplicate": true, "reason": "{long}"}}"#)).unwrap();
        assert_eq!(v.reason.chars().count(), 200);
    }
}
