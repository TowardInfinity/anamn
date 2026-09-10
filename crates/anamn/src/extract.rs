//! Optional LLM extract. remember/search/context never call this.

use anamn_core::store::Error;

use crate::config::{ExtractSettings, Protocol};

const SYSTEM: &str = "Extract durable facts worth remembering as a short paragraph. No preamble, no markdown fences.";

pub fn distill(settings: &ExtractSettings, text: &str) -> Result<String, Error> {
    if text.trim().is_empty() {
        return Err(Error::Invalid(
            "extract: text must not be empty".to_string(),
        ));
    }
    match settings.protocol {
        Protocol::ChatCompletions => chat_completions(settings, text),
        Protocol::Responses => responses(settings, text),
    }
}

fn chat_completions(settings: &ExtractSettings, text: &str) -> Result<String, Error> {
    let url = format!("{}/chat/completions", settings.base_url);
    let body = serde_json::json!({
        "model": settings.model,
        "messages": [
            {"role": "system", "content": SYSTEM},
            {"role": "user", "content": text},
        ],
    });
    let value = post_json(&url, settings.api_key.as_deref(), body)?;
    let content = value["choices"][0]["message"]["content"]
        .as_str()
        .ok_or_else(|| Error::Invalid("extract: missing choices[0].message.content".to_string()))?
        .trim()
        .to_string();
    if content.is_empty() {
        return Err(Error::Invalid("extract: empty model content".to_string()));
    }
    Ok(content)
}

fn responses(settings: &ExtractSettings, text: &str) -> Result<String, Error> {
    let url = format!("{}/responses", settings.base_url);
    let body = serde_json::json!({
        "model": settings.model,
        "input": format!("{SYSTEM}\n\n{text}"),
    });
    let value = post_json(&url, settings.api_key.as_deref(), body)?;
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
    Err(Error::Invalid(
        "extract: missing responses output_text".to_string(),
    ))
}

pub(crate) fn post_json(
    url: &str,
    api_key: Option<&str>,
    body: serde_json::Value,
) -> Result<serde_json::Value, Error> {
    post_json_as(url, api_key, body, "extract-error")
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
