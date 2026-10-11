//! Optional LLM extract. remember/search/context never call this.

use anamn_core::store::Error;

use crate::config::{ExtractSettings, Protocol};

const SYSTEM_DEFAULT: &str =
    "Extract durable facts worth remembering as a short paragraph. No preamble, no markdown fences.";
const SYSTEM_NOTE: &str =
    "Extract the core architectural decisions, specifications, or key durable insights from this note as a concise paragraph (<=280 words) suitable for an AI long-term memory index card. Omit transient status and conversational preamble. No markdown fences.";

pub fn distill(
    settings: &ExtractSettings,
    text: &str,
    system_prompt: Option<&str>,
) -> Result<String, Error> {
    if text.trim().is_empty() {
        return Err(Error::Invalid(
            "extract: text must not be empty".to_string(),
        ));
    }
    let sys = system_prompt.unwrap_or(SYSTEM_DEFAULT);
    complete(settings, sys, text, "extract-error", "extract", None)
}

pub fn note_system_prompt() -> &'static str {
    SYSTEM_NOTE
}

/// One model turn over either protocol. `system`/`user` become messages
/// (chat) or `SYSTEM\n\nuser` input (responses); `temperature` is sent
/// only when given so existing callers keep byte-identical bodies.
/// Shared by `distill` and the maintain judge (no duplicated parse).
/// TLS-or-loopback guard for every LLM POST (same rule as the sync
/// transport, `anamn_sync::tls_or_loopback`). The memory text and the
/// user's question must not traverse cleartext to a remote host, and the
/// rule is about where the payload goes, not whether a key is set — so
/// the keyless case is refused too.
fn guard_base_url(ns_transport: &str, base_url: &str) -> Result<(), Error> {
    if anamn_sync::tls_or_loopback(base_url) {
        return Ok(());
    }
    Err(Error::Invalid(format!(
        "{ns_transport}: refuse cleartext HTTP to a non-loopback host ({base_url}); use https:// or a loopback address"
    )))
}

/// The endpoint `complete` would POST to for these settings. Shared, so a
/// `--dry-run` preview cannot drift from the real call (P4f, #173).
pub fn endpoint(settings: &ExtractSettings) -> String {
    match settings.protocol {
        Protocol::ChatCompletions => format!("{}/chat/completions", settings.base_url),
        Protocol::Responses => format!("{}/responses", settings.base_url),
    }
}

pub(crate) fn complete(
    settings: &ExtractSettings,
    system: &str,
    user: &str,
    ns_transport: &str,
    ns_content: &str,
    temperature: Option<f64>,
) -> Result<String, Error> {
    guard_base_url(ns_transport, &settings.base_url)?;
    match settings.protocol {
        Protocol::ChatCompletions => {
            let url = endpoint(settings);
            let mut body = serde_json::json!({
                "model": settings.model,
                "stream": false,
                "messages": [
                    {"role": "system", "content": system},
                    {"role": "user", "content": user},
                ],
            });
            if let Some(t) = temperature {
                body["temperature"] = t.into();
            }
            let value = post_json_as(&url, settings.api_key.as_deref(), body, ns_transport)?;
            let content = value["choices"][0]["message"]["content"]
                .as_str()
                .ok_or_else(|| {
                    Error::Invalid(format!("{ns_content}: missing choices[0].message.content"))
                })?
                .trim()
                .to_string();
            if content.is_empty() {
                return Err(Error::Invalid(format!("{ns_content}: empty model content")));
            }
            Ok(content)
        }
        Protocol::Responses => {
            let url = endpoint(settings);
            let body = serde_json::json!({
                "model": settings.model,
                "input": format!("{system}\n\n{user}"),
            });
            let value = post_json_as(&url, settings.api_key.as_deref(), body, ns_transport)?;
            if let Some(s) = value["output_text"].as_str() {
                let s = s.trim();
                if !s.is_empty() {
                    return Ok(s.to_string());
                }
            }
            if let Some(arr) = value["output"].as_array() {
                let mut out = String::new();
                for item in arr {
                    if let Some(parts) = item["content"].as_array() {
                        for p in parts {
                            if let Some(t) = p["text"].as_str() {
                                if !out.is_empty() {
                                    out.push('\n');
                                }
                                out.push_str(t);
                            }
                        }
                    }
                }
                let out = out.trim().to_string();
                if !out.is_empty() {
                    return Ok(out);
                }
            }
            Err(Error::Invalid(format!(
                "{ns_content}: missing responses output_text"
            )))
        }
    }
}

/// LLM POST agent: one global 30s timeout, and non-2xx responses are
/// returned rather than raised so the error message can still carry the
/// truncated body (the pre-ureq-3 shape).
fn llm_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .user_agent(concat!("anamn-extract/", env!("CARGO_PKG_VERSION")))
        .http_status_as_error(false)
        // Never let an env proxy intercept loopback/self-hosted LLM traffic.
        .proxy(None)
        .timeout_global(Some(std::time::Duration::from_secs(30)))
        .build()
        .into()
}

pub(crate) fn post_json_as(
    url: &str,
    api_key: Option<&str>,
    body: serde_json::Value,
    ns: &str,
) -> Result<serde_json::Value, Error> {
    let mut req = llm_agent()
        .post(url)
        .header("content-type", "application/json");
    if let Some(k) = api_key {
        req = req.header("Authorization", &format!("Bearer {k}"));
    }
    let mut resp = req
        .send_json(body)
        .map_err(|e| Error::Invalid(format!("{ns}: {e}")))?;
    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        let body = resp.body_mut().read_to_string().unwrap_or_default();
        let body: String = body.chars().take(512).collect();
        return Err(Error::Invalid(format!("{ns}: HTTP {status}: {body}")));
    }
    resp.body_mut()
        .read_json()
        .map_err(|e| Error::Invalid(format!("{ns}: bad json: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// P1a (#182): the guard accepts TLS always and `http://` only for an
    /// exact-loopback host — the same predicate the sync transport uses.
    #[test]
    fn guard_accepts_https_and_exact_loopback_only() {
        assert!(guard_base_url("extract", "https://api.example.com/v1").is_ok());
        assert!(guard_base_url("extract", "http://127.0.0.1:8080").is_ok());
        assert!(guard_base_url("extract", "http://localhost:9").is_ok());
        assert!(guard_base_url("extract", "http://[::1]:9").is_ok());
        assert!(guard_base_url("extract", "http://198.51.100.7").is_err());
        assert!(guard_base_url("extract", "http://127.0.0.1.evil.com").is_err());
        assert!(guard_base_url("extract", "http://user@127.0.0.1").is_err());
        assert!(guard_base_url("extract", "file:///tmp/x").is_err());
    }
}
