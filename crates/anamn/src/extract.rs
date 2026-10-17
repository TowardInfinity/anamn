//! Optional LLM extract. remember/search/context never call this.

use anamn_core::store::Error;

use crate::config::{ExtractSettings, Protocol};

/// The system prompt a plain `--text` extraction uses. Shared with the bench
/// (#262) so it measures the prompt the product sends, not a copy.
pub(crate) const SYSTEM_DEFAULT: &str = "Extract durable facts worth remembering as a short paragraph. No preamble, no markdown fences.";
const SYSTEM_NOTE: &str = "Extract the core architectural decisions, specifications, or key durable insights from this note as a concise paragraph (<=280 words) suitable for an AI long-term memory index card. Omit transient status and conversational preamble. No markdown fences.";

pub fn distill(
    settings: &ExtractSettings,
    text: &str,
    system_prompt: Option<&str>,
) -> Result<String, Error> {
    check_input(text)?;
    let sys = system_prompt.unwrap_or(SYSTEM_DEFAULT);
    complete(settings, sys, text, "extract-error", "extract", None)
}

/// The input rule for the paths that take *user text*: an empty (or
/// whitespace-only) input is refused before any request is sent. `--dry-run`
/// calls this too, so a preview cannot exit 0 on work the call refuses (#262
/// review).
///
/// `reflect` is the other LLM path and needs no equivalent: its payload is
/// store-derived (a context pack, or `--ids`), it returns before any call when
/// there is nothing to reflect on, and the store refuses an empty body on write
/// (`body must not be empty`), so the pack it would send is never empty.
pub(crate) fn check_input(text: &str) -> Result<(), Error> {
    if text.trim().is_empty() {
        return Err(Error::Invalid(
            "extract: text must not be empty".to_string(),
        ));
    }
    Ok(())
}

pub fn note_system_prompt() -> &'static str {
    SYSTEM_NOTE
}

/// The transport a base URL selects, under the same predicate the guard
/// enforces: `https://` is `public-tls` (the scheme authenticates the peer
/// and the payload is not readable in transit), cleartext `http://` to an
/// exact-loopback host is `loopback`, cleartext to a tailnet host named in
/// `[extract] allow_hosts` is `tailnet` (#340), and everything else is
/// `refused`.
/// Named so a `--dry-run` preview can print it and a refusal can carry it
/// (#262): a preview that promises a POST the call refuses is worse than no
/// preview.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportClass {
    Loopback,
    PublicTls,
    Tailnet,
    Refused,
}

impl TransportClass {
    pub fn as_str(self) -> &'static str {
        match self {
            TransportClass::Loopback => "loopback",
            TransportClass::PublicTls => "public-tls",
            TransportClass::Tailnet => "tailnet",
            TransportClass::Refused => "refused",
        }
    }
}

/// Classify the transport for a base URL. The split is exact by
/// construction: `anamn_sync::tls_or_loopback` accepts `https://…` or
/// cleartext to an exact-loopback host, so the two accepted classes are the
/// whole accepted set (pinned by the unit test below). `allow` adds one more:
/// cleartext to a host it names exactly, which must be a tailnet IPv4 (#340).
pub fn transport_class(base_url: &str, allow: &[String]) -> TransportClass {
    if !anamn_sync::tls_or_loopback(base_url) {
        return match cleartext_host(base_url) {
            Some(host)
                if crate::config::is_tailnet_ipv4(host) && allow.iter().any(|a| a == host) =>
            {
                TransportClass::Tailnet
            }
            _ => TransportClass::Refused,
        };
    }
    if base_url.trim().to_ascii_lowercase().starts_with("https://") {
        TransportClass::PublicTls
    } else {
        TransportClass::Loopback
    }
}

/// The host of a cleartext `http://host[:port][/path]` URL, or `None` for any
/// other scheme or a URL carrying userinfo. No prefix tricks: the host is the
/// whole authority up to the port.
fn cleartext_host(base_url: &str) -> Option<&str> {
    let trimmed = base_url.trim();
    let rest = trimmed
        .get(..7)
        .filter(|scheme| scheme.eq_ignore_ascii_case("http://"))
        .map(|_| &trimmed[7..])?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.contains('@') {
        return None;
    }
    let host = authority.split(':').next().unwrap_or("");
    (!host.is_empty()).then_some(host)
}

/// The closed set of outcomes one model call can have. The transport path
/// (`complete_classified`) returns every variant except `ParseFailure`, which
/// the caller that interprets the answer reports (the bench's task parsers):
/// naming the classes in one place is what lets a report say *why* a call
/// failed instead of matching on message text (#262).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CallClass {
    /// A usable, non-empty answer.
    Ok,
    /// The answer carried no text: an empty `content`, no `content` at all,
    /// or none of the protocol's text fields held any.
    EmptyResponse,
    /// The answer was text but not the shape the task asked for. The
    /// transport never reports this; the task's parser does.
    ParseFailure,
    /// 2xx with a body that is not the protocol's JSON envelope.
    BadJson,
    /// HTTP 404 whose body does not identify a model: the path prefix is not
    /// served (Ollama answers `{base}/chat/completions`, OpenAI
    /// `{base}/v1/chat/completions`).
    WrongPath404,
    /// HTTP 404 whose body names a missing model (Ollama:
    /// `{"error":{"message":"model 'x' not found","type":"not_found_error"}}`).
    /// The path is right; the model is not pulled or is misspelled, and
    /// reading this as `wrong-path-404` would send the reader to fix the URL.
    MissingModel,
    /// Any other non-2xx status.
    HttpError,
    /// The request hit the configured timeout.
    Timeout,
    /// Any other transport failure (connection refused, DNS, TLS).
    TransportError,
    /// The TLS-or-loopback guard refused the base URL.
    TransportRefused,
}

impl CallClass {
    /// Every class, in report order. `Ok` first; the rest are failures.
    pub(crate) const ALL: [CallClass; 10] = [
        CallClass::Ok,
        CallClass::EmptyResponse,
        CallClass::ParseFailure,
        CallClass::BadJson,
        CallClass::WrongPath404,
        CallClass::MissingModel,
        CallClass::HttpError,
        CallClass::Timeout,
        CallClass::TransportError,
        CallClass::TransportRefused,
    ];

    /// The report name: kebab-case, a closed vocabulary.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            CallClass::Ok => "ok",
            CallClass::EmptyResponse => "empty-response",
            CallClass::ParseFailure => "parse-failure",
            CallClass::BadJson => "bad-json",
            CallClass::WrongPath404 => "wrong-path-404",
            CallClass::MissingModel => "missing-model",
            CallClass::HttpError => "http-error",
            CallClass::Timeout => "timeout",
            CallClass::TransportError => "transport-error",
            CallClass::TransportRefused => "transport-refused",
        }
    }

    /// True for every class but `Ok`.
    pub(crate) fn is_failure(self) -> bool {
        self != CallClass::Ok
    }
}

/// A failed call with its class: the message `complete` surfaces to a user,
/// plus the class a report can name.
#[derive(Debug)]
pub(crate) struct CallFailure {
    pub(crate) class: CallClass,
    pub(crate) error: Error,
}

impl CallFailure {
    fn new(class: CallClass, ns: &str, detail: impl std::fmt::Display) -> Self {
        debug_assert!(class.is_failure(), "CallFailure must carry a failure class");
        CallFailure {
            class,
            error: Error::Invalid(format!("{ns}: {detail}")),
        }
    }
}

/// TLS-or-loopback guard for every LLM POST (same rule as the sync
/// transport, `anamn_sync::tls_or_loopback`). The memory text and the
/// user's question must not traverse cleartext to a remote host, and the
/// rule is about where the payload goes, not whether a key is set — so
/// the keyless case is refused too. Returns the accepted class, which
/// `--dry-run` prints and the refusal names.
pub(crate) fn guard_base_url(
    ns_transport: &str,
    base_url: &str,
    allow: &[String],
) -> Result<TransportClass, CallFailure> {
    let class = transport_class(base_url, allow);
    if class == TransportClass::Refused {
        // Only the LLM steps read `[extract] allow_hosts`; the semantic
        // embedder never does, so it is not offered there (#340).
        let tailnet = if ns_transport == "semantic" {
            ""
        } else {
            ", or a tailnet host listed in [extract] allow_hosts"
        };
        return Err(CallFailure::new(
            CallClass::TransportRefused,
            ns_transport,
            format!(
                "refuse cleartext HTTP to a non-loopback host ({base_url}); use https:// or a loopback address{tailnet} (transport: {})",
                class.as_str()
            ),
        ));
    }
    Ok(class)
}

/// The endpoint `complete` would POST to for these settings. Shared, so a
/// `--dry-run` preview cannot drift from the real call (P4f, #173).
pub fn endpoint(settings: &ExtractSettings) -> String {
    match settings.protocol {
        Protocol::ChatCompletions => format!("{}/chat/completions", settings.base_url),
        Protocol::Responses => format!("{}/responses", settings.base_url),
    }
}

/// One model turn over either protocol, classified. `complete` is this with
/// the class dropped, so the two cannot drift. The messages are the ones
/// `complete` has always returned, with one addition: a guard refusal now ends
/// with `(transport: refused)`, so every caller that prints it names the class
/// (a superset; no caller compares the old string).
/// `timeout` is the single global request timeout: `LLM_TIMEOUT` for every
/// product call, a caller's own where a short one is the point (the bench
/// measures a hanging provider without waiting 30s per case).
pub(crate) fn complete_classified(
    settings: &ExtractSettings,
    system: &str,
    user: &str,
    ns_transport: &str,
    ns_content: &str,
    temperature: Option<f64>,
    timeout: std::time::Duration,
) -> Result<String, CallFailure> {
    guard_base_url(ns_transport, &settings.base_url, &settings.allow_hosts)?;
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
            let value = post_json_classified(
                &url,
                settings.api_key.as_deref(),
                body,
                ns_transport,
                timeout,
            )?;
            let content = value["choices"][0]["message"]["content"]
                .as_str()
                .ok_or_else(|| {
                    CallFailure::new(
                        CallClass::EmptyResponse,
                        ns_content,
                        "missing choices[0].message.content",
                    )
                })?
                .trim()
                .to_string();
            if content.is_empty() {
                return Err(CallFailure::new(
                    CallClass::EmptyResponse,
                    ns_content,
                    "empty model content",
                ));
            }
            Ok(content)
        }
        Protocol::Responses => {
            let url = endpoint(settings);
            let mut body = serde_json::json!({
                "model": settings.model,
                "input": format!("{system}\n\n{user}"),
            });
            // Same field and the same `Option` rule as the chat arm above: the
            // judge's determinism rests on temperature 0, and omitting it here
            // silently applied the provider's default instead (#267). A caller
            // that passes `None` still writes nothing, so its body is
            // byte-identical.
            if let Some(t) = temperature {
                body["temperature"] = t.into();
            }
            let value = post_json_classified(
                &url,
                settings.api_key.as_deref(),
                body,
                ns_transport,
                timeout,
            )?;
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
            Err(CallFailure::new(
                CallClass::EmptyResponse,
                ns_content,
                "missing responses output_text",
            ))
        }
    }
}

/// One model turn over either protocol; the error message is all a product
/// caller needs, so they get that and not the class.
pub(crate) fn complete(
    settings: &ExtractSettings,
    system: &str,
    user: &str,
    ns_transport: &str,
    ns_content: &str,
    temperature: Option<f64>,
) -> Result<String, Error> {
    complete_classified(
        settings,
        system,
        user,
        ns_transport,
        ns_content,
        temperature,
        LLM_TIMEOUT,
    )
    .map_err(|f| f.error)
}

/// How long `doctor` waits for the configured LLM to answer (J10, #348):
/// short enough that an offline machine does not stall a health report.
pub const PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// The outcome of [`probe`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Probe {
    /// The server answered an HTTP request (any status: a 401 or a 404 on
    /// `/models` still proves something is listening and speaking HTTP).
    Reachable { status: u16 },
    /// The guard refuses this base; nothing was sent.
    Refused,
    /// No answer within the timeout.
    Timeout,
    /// The connection failed (closed port, DNS, TLS).
    Unreachable(String),
}

/// A bounded reachability check of the endpoint `settings` names: the same
/// guard as every LLM POST, then one `GET {base_url}/models` with
/// [`PROBE_TIMEOUT`]. It sends no memory text and asks for no completion,
/// so it costs no tokens. Only called for a base the owner named
/// (`config::extract_named`); `doctor` never probes the default remote preset.
pub fn probe(settings: &ExtractSettings, timeout: std::time::Duration) -> Probe {
    if guard_base_url("extract", &settings.base_url, &settings.allow_hosts).is_err() {
        return Probe::Refused;
    }
    let url = format!("{}/models", settings.base_url.trim_end_matches('/'));
    // A redirect is an answer, not a hop to follow: the guard judged this
    // base, not wherever it points.
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .user_agent(concat!("anamn-extract/", env!("CARGO_PKG_VERSION")))
        .http_status_as_error(false)
        .proxy(None)
        .max_redirects(0)
        .timeout_global(Some(timeout))
        .build()
        .into();
    let mut req = agent.get(&url);
    if let Some(k) = settings.api_key.as_deref() {
        req = req.header("Authorization", &format!("Bearer {k}"));
    }
    match req.call() {
        Ok(resp) => Probe::Reachable {
            status: resp.status().as_u16(),
        },
        Err(ureq::Error::Timeout(_)) => Probe::Timeout,
        Err(e) => Probe::Unreachable(e.to_string()),
    }
}

/// The one global request timeout every product LLM call uses.
pub(crate) const LLM_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// LLM POST agent: one global timeout (the caller's), and non-2xx responses
/// are returned rather than raised so the error message can still carry the
/// truncated body (the pre-ureq-3 shape).
fn llm_agent(timeout: std::time::Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .user_agent(concat!("anamn-extract/", env!("CARGO_PKG_VERSION")))
        .http_status_as_error(false)
        // Never let an env proxy intercept loopback/self-hosted LLM traffic.
        .proxy(None)
        .timeout_global(Some(timeout))
        .build()
        .into()
}

/// One POST, classified. Non-2xx statuses are *returned* rather than raised
/// so the message can still carry the truncated body, and every failure
/// carries the class a report names (#262).
fn post_json_classified(
    url: &str,
    api_key: Option<&str>,
    body: serde_json::Value,
    ns: &str,
    timeout: std::time::Duration,
) -> Result<serde_json::Value, CallFailure> {
    let mut req = llm_agent(timeout)
        .post(url)
        .header("content-type", "application/json");
    if let Some(k) = api_key {
        req = req.header("Authorization", &format!("Bearer {k}"));
    }
    let mut resp = req.send_json(body).map_err(|e| {
        let class = match &e {
            ureq::Error::Timeout(_) => CallClass::Timeout,
            _ => CallClass::TransportError,
        };
        CallFailure::new(class, ns, e)
    })?;
    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        // Classify on the whole body, then truncate for the message: a
        // truncated JSON error is exactly the case that would misread a
        // missing model as a wrong path.
        let raw = resp.body_mut().read_to_string().unwrap_or_default();
        let class = if status == 404 {
            // A 404 is the path prefix unless the body says otherwise. Ollama
            // answers a missing model with `404 {"error":{"message":"model 'x'
            // not found","type":"not_found_error"}}` on *both* base shapes, so
            // a status-only rule sent an operator to fix the URL when the
            // model was the problem.
            if missing_model_404(&raw) {
                CallClass::MissingModel
            } else {
                CallClass::WrongPath404
            }
        } else {
            CallClass::HttpError
        };
        let body: String = raw.chars().take(512).collect();
        return Err(CallFailure::new(
            class,
            ns,
            format!("HTTP {status}: {body}"),
        ));
    }
    resp.body_mut()
        .read_json()
        .map_err(|e| CallFailure::new(CallClass::BadJson, ns, format!("bad json: {e}")))
}

/// Does this 404 body identify a missing model? The rule is the body's
/// message, because that is the only field that names the model: Ollama says
/// `{"error":{"message":"model 'x' not found, try pulling it first",
/// "type":"not_found_error"}}`, its native `/api/chat` says
/// `{"error":"model 'x' not found"}`, and OpenAI-compatible servers say a model
/// "does not exist" — `fm serve` pairs a `not_found` type with such a message
/// too. A body that is not JSON, that names no model, or that only carries a
/// `not_found_error` *type* is left to the wrong-path class: a gateway can 404
/// an unknown route with that shape, and reading it as a model problem is the
/// misdirection this split exists to prevent.
fn missing_model_404(body: &str) -> bool {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(body) else {
        return false;
    };
    let error = value.get("error").unwrap_or(&value);
    // `error` is a string in some dialects, an object in others.
    let message = match error {
        serde_json::Value::String(text) => Some(text.as_str()),
        _ => error
            .get("message")
            .or_else(|| value.get("message"))
            .and_then(|m| m.as_str()),
    };
    let message = message.unwrap_or("").to_ascii_lowercase();
    message.contains("model")
        && (message.contains("not found")
            || message.contains("does not exist")
            || message.contains("no such model"))
}

/// The POST the embedder uses: a message, no class.
pub(crate) fn post_json_as(
    url: &str,
    api_key: Option<&str>,
    body: serde_json::Value,
    ns: &str,
) -> Result<serde_json::Value, Error> {
    post_json_classified(url, api_key, body, ns, LLM_TIMEOUT).map_err(|f| f.error)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// P1a (#182): the guard accepts TLS always and `http://` only for an
    /// exact-loopback host — the same predicate the sync transport uses.
    #[test]
    fn guard_accepts_https_and_exact_loopback_only() {
        assert!(guard_base_url("extract", "https://api.example.com/v1", &[]).is_ok());
        assert!(guard_base_url("extract", "http://127.0.0.1:8080", &[]).is_ok());
        assert!(guard_base_url("extract", "http://localhost:9", &[]).is_ok());
        assert!(guard_base_url("extract", "http://[::1]:9", &[]).is_ok());
        assert!(guard_base_url("extract", "http://198.51.100.7", &[]).is_err());
        assert!(guard_base_url("extract", "http://127.0.0.1.evil.com", &[]).is_err());
        assert!(guard_base_url("extract", "http://user@127.0.0.1", &[]).is_err());
        assert!(guard_base_url("extract", "file:///tmp/x", &[]).is_err());
    }

    /// #262: the accepted/refused split and the class names are the same
    /// predicate, so a preview that prints a class cannot disagree with the
    /// guard the call runs.
    #[test]
    fn transport_class_matches_the_guard() {
        let matrix = [
            ("https://api.example.com/v1", TransportClass::PublicTls),
            ("HTTPS://API.EXAMPLE.COM/v1", TransportClass::PublicTls),
            ("http://127.0.0.1:8080", TransportClass::Loopback),
            ("http://localhost:9", TransportClass::Loopback),
            ("http://[::1]:9", TransportClass::Loopback),
            ("http://198.51.100.7", TransportClass::Refused),
            ("http://127.0.0.1.evil.com", TransportClass::Refused),
            ("http://user@127.0.0.1", TransportClass::Refused),
            ("file:///tmp/x", TransportClass::Refused),
        ];
        for (url, want) in matrix {
            // The class is the guard's own split: accepted classes are the
            // ones the guard returns, `refused` is the one it rejects.
            let guard = guard_base_url("extract", url, &[]);
            assert_eq!(transport_class(url, &[]), want, "{url}");
            match want {
                TransportClass::Refused => {
                    let failure = guard.expect_err("refused URL");
                    assert_eq!(failure.class, CallClass::TransportRefused, "{url}");
                    assert!(
                        failure.error.to_string().contains("transport: refused"),
                        "the refusal names the class: {}",
                        failure.error
                    );
                }
                _ => assert_eq!(guard.expect("accepted URL"), want, "{url}"),
            }
        }
    }

    /// #340: `allow_hosts` admits cleartext to exactly the tailnet hosts it
    /// names, and nothing else — not an unlisted tailnet host, not a listed
    /// name smuggled past the authority, not a public address listed anyway.
    #[test]
    fn allow_hosts_admits_only_the_listed_tailnet_host() {
        let allow = vec!["100.110.92.31".to_string(), "198.51.100.7".to_string()];
        let matrix = [
            ("http://100.110.92.31:11434/v1", TransportClass::Tailnet),
            ("HTTP://100.110.92.31:11434/v1", TransportClass::Tailnet),
            ("http://100.110.92.31", TransportClass::Tailnet),
            ("http://100.110.92.32:11434/v1", TransportClass::Refused),
            ("http://100.110.92.31.evil.com/v1", TransportClass::Refused),
            ("http://user@100.110.92.31/v1", TransportClass::Refused),
            ("http://evil.com/100.110.92.31", TransportClass::Refused),
            ("http://100.110.92.31.", TransportClass::Refused),
            ("http://100.110.92.31\\@evil.com", TransportClass::Refused),
            ("http://100.110.92.31#@evil.com", TransportClass::Tailnet),
            ("http://100.110.92.31?@evil.com", TransportClass::Tailnet),
            ("http://[::ffff:100.110.92.31]/v1", TransportClass::Refused),
            ("http://100.110.092.31/v1", TransportClass::Refused),
            // Listed, but outside 100.64.0.0/10: the list never widens the
            // guard past the tailnet.
            ("http://198.51.100.7/v1", TransportClass::Refused),
            ("https://100.110.92.31/v1", TransportClass::PublicTls),
            ("http://127.0.0.1:9", TransportClass::Loopback),
        ];
        for (url, want) in matrix {
            assert_eq!(transport_class(url, &allow), want, "{url}");
            let guard = guard_base_url("extract", url, &allow);
            match want {
                TransportClass::Refused => assert!(guard.is_err(), "{url}"),
                _ => assert_eq!(guard.expect("accepted"), want, "{url}"),
            }
        }
        assert_eq!(
            transport_class("http://100.110.92.31:11434/v1", &[]),
            TransportClass::Refused,
            "no list, no tailnet"
        );
        let semantic =
            guard_base_url("semantic", "http://100.110.92.31/v1", &[]).expect_err("refused");
        assert!(
            !semantic.error.to_string().contains("allow_hosts"),
            "the embedder cannot use the list, so it is not offered: {}",
            semantic.error
        );
    }

    /// #262: the guard's failure is the transport-refused class, and the
    /// classification reaches a caller without a request being attempted
    /// (TEST-NET-2 would sit on the 30s timeout).
    #[test]
    fn refused_transport_is_classified_before_any_request() {
        let settings = ExtractSettings {
            provider: "ollama".to_string(),
            model: "m".to_string(),
            base_url: "http://198.51.100.7:11434".to_string(),
            api_key: None,
            protocol: Protocol::ChatCompletions,
            allow_hosts: Vec::new(),
        };
        let started = std::time::Instant::now();
        let failure = complete_classified(
            &settings,
            "sys",
            "user",
            "extract-error",
            "extract",
            None,
            LLM_TIMEOUT,
        )
        .expect_err("cleartext remote must be refused");
        assert_eq!(failure.class, CallClass::TransportRefused);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "the guard must fail before any request"
        );
        // `complete` reports the same message (parity, no class).
        let message = complete(&settings, "sys", "user", "extract-error", "extract", None)
            .expect_err("cleartext remote must be refused")
            .to_string();
        assert_eq!(message, failure.error.to_string());
    }

    /// The closed vocabulary is what a report prints: every variant of the
    /// enum appears in `ALL` exactly once, `Ok` is the only non-failure and
    /// the names are the documented kebab-case set.
    #[test]
    fn call_classes_are_a_closed_vocabulary() {
        let names: Vec<&str> = CallClass::ALL.iter().map(|c| c.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "ok",
                "empty-response",
                "parse-failure",
                "bad-json",
                "wrong-path-404",
                "missing-model",
                "http-error",
                "timeout",
                "transport-error",
                "transport-refused",
            ]
        );
        assert_eq!(
            CallClass::ALL
                .iter()
                .filter(|c| !c.is_failure())
                .copied()
                .collect::<Vec<_>>(),
            vec![CallClass::Ok]
        );
    }

    /// The 404 split, both directions: a body that names a missing model is its
    /// own class, and anything that does not stays the wrong path. A
    /// status-only rule would send the reader to fix the URL (#262 review).
    #[test]
    fn a_404_body_identifies_a_missing_model_only_when_it_names_one() {
        // Ollama, verbatim (live shape on 2.0.68).
        assert!(missing_model_404(
            r#"{"error":{"message":"model 'definitely-not-pulled-xyz' not found, try pulling it first","type":"not_found_error"}}"#
        ));
        // Same identification without the type field, the OpenAI wording, and
        // Ollama's native `/api/chat` shape, where `error` is a bare string.
        assert!(missing_model_404(
            r#"{"error":{"message":"model 'x' not found"}}"#
        ));
        assert!(missing_model_404(
            r#"{"error":{"message":"The model `x` does not exist"}}"#
        ));
        assert!(missing_model_404(r#"{"error":"model 'x' not found"}"#));
        // A top-level message, no `error` wrapper at all.
        assert!(missing_model_404(r#"{"message":"model 'x' not found"}"#));
        // A wrong path: Go's plain page, an empty body, HTML, and JSON that
        // names something else.
        assert!(!missing_model_404("404 page not found\n"));
        assert!(!missing_model_404(""));
        assert!(!missing_model_404("<html><body>not found</body></html>"));
        assert!(!missing_model_404(r#"{"error":"not found"}"#));
        assert!(!missing_model_404(
            r#"{"error":{"message":"invalid api key","type":"invalid_request_error"}}"#
        ));
        // "model" without a missing-model phrase is not an identification: a
        // server complaining about a *parameter* must not read as one.
        assert!(!missing_model_404(
            r#"{"error":{"message":"model is required"}}"#
        ));
        // A `not_found_error` *type* alone names no model, so it stays the
        // wrong-path class: a gateway can 404 an unknown route with this shape.
        assert!(!missing_model_404(
            r#"{"error":{"type":"not_found_error"}}"#
        ));
        // Nor does a "not found" message that names no model: the rule is
        // "names a model", not "says not found".
        assert!(!missing_model_404(
            r#"{"error":{"message":"not found","type":"not_found_error"}}"#
        ));
    }
}
