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
pub(crate) fn complete(
    settings: &ExtractSettings,
    system: &str,
    user: &str,
    ns_transport: &str,
    ns_content: &str,
    temperature: Option<f64>,
) -> Result<String, Error> {
    match settings.protocol {
        Protocol::ChatCompletions => {
            let url = format!("{}/chat/completions", settings.base_url);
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
            let url = format!("{}/responses", settings.base_url);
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

pub(crate) fn post_json_as(
    url: &str,
    api_key: Option<&str>,
    body: serde_json::Value,
    ns: &str,
) -> Result<serde_json::Value, Error> {
    let mut req = ureq::post(url)
        .timeout(std::time::Duration::from_secs(30))
        .set("content-type", "application/json");
    if let Some(k) = api_key {
        req = req.set("Authorization", &format!("Bearer {k}"));
    }
    let resp = match req.send_json(body) {
        Ok(r) => r,
        Err(ureq::Error::Status(code, resp)) => {
            let body = resp.into_string().unwrap_or_default();
            let body: String = body.chars().take(512).collect();
            return Err(Error::Invalid(format!("{ns}: HTTP {code}: {body}")));
        }
        Err(e) => return Err(Error::Invalid(format!("{ns}: {e}"))),
    };
    resp.into_json()
        .map_err(|e| Error::Invalid(format!("{ns}: bad json: {e}")))
}
